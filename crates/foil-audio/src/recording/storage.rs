//! Take files written by the recording worker.

use std::{
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};

use foil_dsp::wav::{
    RECORDING_HEADER_BYTES, RecordingWriter, WavError, WavReader, copy_recording_prefix,
    recording_frames, recording_max_frames,
};
use foil_project::{
    session::{
        Channel, ChannelId, MAX_SOURCE_TRACKS,
        storage::{ProjectFile, StorageError, read_project, write_recovery},
    },
    time::{TICKS_PER_SECOND, Time},
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{
    RecordedMidiPass,
    journal::{
        RecordingJournal, RecordingRegistration, base_path, open_regular, recheck_file, sync_dir,
        validate_base,
    },
    midi::{MidiSchedule, MidiWriter, events_path, read_passes},
};

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum RecordingStorageError {
    #[error("{}: {source}", .path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{}: {source}", .path.display())]
    Wav {
        path: PathBuf,
        #[source]
        source: WavError,
    },
    #[error("{}: {source}", .path.display())]
    Base {
        path: PathBuf,
        #[source]
        source: StorageError,
    },
    #[error("{}: invalid recording registry entry: {source}", .path.display())]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("{}: {reason}", .path.display())]
    Invalid { path: PathBuf, reason: &'static str },
    #[error("{0}")]
    Layout(&'static str),
    #[error("WAV size limit reached")]
    SizeLimitReached,
    #[error("The recording stopped after an earlier write failed")]
    WriteStopped,
    #[error("Recording recovery failed. Originals are still in {}. Retry recovery after resolving the error: {source}", .directory.display())]
    Recovery {
        directory: PathBuf,
        #[source]
        source: Box<Self>,
    },
}

impl RecordingStorageError {
    pub(super) fn io(path: &Path, source: io::Error) -> Self {
        Self::Io {
            path: path.to_owned(),
            source,
        }
    }

    pub(super) fn invalid(path: &Path, reason: &'static str) -> Self {
        Self::Invalid {
            path: path.to_owned(),
            reason,
        }
    }

    pub(super) fn is_not_found(&self) -> bool {
        matches!(self, Self::Io { source, .. } if source.kind() == io::ErrorKind::NotFound)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordingTrack {
    track: u64,
    channels: u16,
}

impl RecordingTrack {
    pub fn new(channel: &Channel, channels: u16) -> Result<Self, RecordingStorageError> {
        let track = match channel.id() {
            ChannelId::Track(id) if channel.is_audio_track() => id,
            _ => {
                return Err(RecordingStorageError::Layout(
                    "Recordings require audio tracks",
                ));
            }
        };
        if !matches!(channels, 1 | 2) {
            return Err(RecordingStorageError::Layout(
                "Recordings must be mono or stereo",
            ));
        }
        Ok(Self { track, channels })
    }

    pub fn track(&self) -> ChannelId {
        ChannelId::Track(self.track)
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    fn path(&self, directory: &Path, finalized: bool) -> PathBuf {
        let suffix = if finalized { "wav" } else { "wav.part" };
        directory.join(format!("track-{}.{suffix}", self.track))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordingLayout {
    pub(super) rate_hz: u32,
    pub(super) tracks: Vec<RecordingTrack>,
    pub(super) first_start_frame: u64,
    pub(super) pass_frames: Option<u64>,
    pub(super) looping: bool,
    pub(super) midi: Option<MidiSchedule>,
}

impl RecordingLayout {
    pub fn new(
        rate_hz: u32,
        tracks: Vec<RecordingTrack>,
        first_start_frame: u64,
        pass_frames: Option<u64>,
        looping: bool,
    ) -> Result<Self, RecordingStorageError> {
        Self::with_midi(
            rate_hz,
            tracks,
            first_start_frame,
            pass_frames,
            looping,
            None,
        )
    }

    pub(super) fn with_midi(
        rate_hz: u32,
        tracks: Vec<RecordingTrack>,
        first_start_frame: u64,
        pass_frames: Option<u64>,
        looping: bool,
        midi: Option<MidiSchedule>,
    ) -> Result<Self, RecordingStorageError> {
        let layout = Self {
            rate_hz,
            tracks,
            first_start_frame,
            pass_frames,
            looping,
            midi,
        };
        layout.validate().map_err(RecordingStorageError::Layout)?;
        Ok(layout)
    }

    pub fn rate_hz(&self) -> u32 {
        self.rate_hz
    }
    pub fn tracks(&self) -> &[RecordingTrack] {
        &self.tracks
    }
    pub fn midi_track(&self) -> Option<ChannelId> {
        self.midi.as_ref().map(MidiSchedule::track)
    }
    pub fn first_start_frame(&self) -> u64 {
        self.first_start_frame
    }
    pub fn pass_frames(&self) -> Option<u64> {
        self.pass_frames
    }
    pub fn is_looping(&self) -> bool {
        self.looping
    }

    pub(super) fn validate(&self) -> Result<(), &'static str> {
        if !matches!(self.rate_hz, 44_100 | 48_000) {
            return Err("Recording requires 44,100 or 48,000 Hz");
        }
        if self.tracks.len() + usize::from(self.midi.is_some()) > MAX_SOURCE_TRACKS
            || (self.tracks.is_empty() && self.midi.is_none())
        {
            return Err("Invalid number of recording tracks");
        }
        for (ix, track) in self.tracks.iter().enumerate() {
            if !matches!(track.channels, 1 | 2)
                || self.tracks[..ix]
                    .iter()
                    .any(|other| other.track == track.track)
            {
                return Err("Invalid or duplicate recording track");
            }
        }
        if self.pass_frames == Some(0) || (self.looping && self.pass_frames.is_none()) {
            return Err("Invalid recording pass length");
        }
        if let Some(midi) = &self.midi {
            midi.validate(self)?;
        }
        self.validate_project_end(self.pass_frames.unwrap_or(0))
    }

    fn validate_project_end(&self, frames: u64) -> Result<(), &'static str> {
        let end = self
            .first_start_frame
            .checked_add(frames)
            .and_then(|frame| Time::from_frames(frame, self.rate_hz).ok());
        end.map(|_| ())
            .ok_or("The recording exceeds the project time range")
    }

    pub(crate) fn max_file_frames(&self) -> u64 {
        self.tracks
            .iter()
            .filter_map(|track| recording_max_frames(track.channels).ok())
            .min()
            .unwrap_or_else(|| {
                if self.looping {
                    i64::MAX as u64
                } else {
                    ((u128::from(u64::MAX) * u128::from(self.rate_hz)
                        / u128::from(TICKS_PER_SECOND)) as u64)
                        .saturating_sub(self.first_start_frame)
                }
            })
    }

    fn common_frames(&self, files: &[RecordingFile]) -> Result<u64, RecordingStorageError> {
        let frames = files
            .iter()
            .map(|file| file.frames)
            .min()
            .unwrap_or(0)
            .min(self.max_file_frames());
        let frames = if self.looping {
            frames
        } else {
            frames.min(self.pass_frames.unwrap_or(frames))
        };
        self.validate_project_end(self.pass_frames.unwrap_or(frames))
            .map_err(RecordingStorageError::Layout)?;
        Ok(frames)
    }

    /// Pass boundaries use the same integer frame grid as the recording schedule.
    pub fn passes(
        &self,
        common_frames: u64,
    ) -> Result<impl Iterator<Item = RecordingPass> + '_, RecordingStorageError> {
        if common_frames > self.max_file_frames()
            || (!self.looping
                && self
                    .pass_frames
                    .is_some_and(|frames| common_frames > frames))
        {
            return Err(RecordingStorageError::Layout(
                "The recording exceeds its pass or file length",
            ));
        }
        self.validate_project_end(self.pass_frames.unwrap_or(common_frames))
            .map_err(RecordingStorageError::Layout)?;
        let pass_frames = self.pass_frames.unwrap_or(common_frames.max(1));
        let count = if self.tracks.is_empty() {
            0
        } else {
            common_frames.div_ceil(pass_frames)
        };
        Ok((0..count).map(move |ix| {
            let source_start_frame = ix * pass_frames;
            let frames = pass_frames.min(common_frames - source_start_frame);
            RecordingPass {
                project_start_frame: self.first_start_frame,
                source_start_frame,
                frames,
                complete: frames == pass_frames,
            }
        }))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct RecordingPass {
    pub project_start_frame: u64,
    pub source_start_frame: u64,
    pub frames: u64,
    pub complete: bool,
}

impl RecordingPass {
    /// The first pass is audible even if short. A trailing partial pass after a
    /// complete pass is preserved on its own lane without replacing that pass.
    pub fn activates(&self) -> bool {
        self.complete || self.source_start_frame == 0
    }
}

/// The actual whole frames and original location of a track, even if its header is unfinished.
#[derive(Debug)]
#[non_exhaustive]
pub struct RecordingFile {
    pub track: RecordingTrack,
    pub path: PathBuf,
    pub frames: u64,
    pub finalized: bool,
}

#[derive(Debug)]
#[non_exhaustive]
pub struct RecordingSummary {
    pub files: Vec<RecordingFile>,
    pub common_frames: u64,
    /// First-generation MIDI extent before clipping it to the WAV files, if armed.
    pub midi_frames: Option<u64>,
    pub midi_passes: Vec<RecordedMidiPass>,
}

#[derive(Debug)]
pub struct StoredRecording {
    directory: PathBuf,
    summary: RecordingSummary,
    registration: Option<RecordingRegistration>,
    sync_error: Option<RecordingStorageError>,
}

impl StoredRecording {
    pub fn directory(&self) -> &Path {
        &self.directory
    }
    pub fn summary(&self) -> &RecordingSummary {
        &self.summary
    }
    pub fn registration(&self) -> Option<&RecordingRegistration> {
        self.registration.as_ref()
    }
    /// A final sync of interrupted takes can fail independently of their readable extent.
    pub fn sync_error(&self) -> Option<&RecordingStorageError> {
        self.sync_error.as_ref()
    }

    pub fn into_registration(self) -> Option<RecordingRegistration> {
        self.registration
    }

    pub(super) fn into_parts(self) -> (PathBuf, RecordingSummary, Option<RecordingRegistration>) {
        (self.directory, self.summary, self.registration)
    }
}

/// Finalization failed. Leave the registration alone until the preserved take is recovered.
#[derive(Debug, Error)]
#[error("Recording stopped. Original location: {}. {cause}", .directory.display())]
#[non_exhaustive]
pub struct RecordingFinishError {
    pub directory: PathBuf,
    #[source]
    pub cause: RecordingStorageError,
    pub preserved: Option<Box<StoredRecording>>,
    pub inspection_error: Option<RecordingStorageError>,
}

/// Single-worker take writer. Only pass data for frames whose recording gate was open.
pub struct TakeStore {
    registration: RecordingRegistration,
    pub(super) midi: Option<MidiWriter>,
    writers: Vec<RecordingWriter<File>>,
    frames: u64,
    next_sync_frame: u64,
    frame_limit: u64,
    failed: bool,
}

impl TakeStore {
    pub fn new(
        journal: &RecordingJournal,
        project_path: Option<&Path>,
        base: ProjectFile,
        layout: RecordingLayout,
    ) -> Result<Self, RecordingStorageError> {
        layout.validate().map_err(RecordingStorageError::Layout)?;
        let (registry, directory, project_path) = journal.create_run(project_path)?;
        let path = base_path(&directory);
        write_recovery(base, &path, Some(&directory)).map_err(|source| {
            RecordingStorageError::Base {
                path: path.clone(),
                source,
            }
        })?;
        let tempo = validate_base(
            read_project(&path).map_err(|source| RecordingStorageError::Base { path, source })?,
            &directory,
            &layout,
        )?;
        let mut writers = Vec::with_capacity(layout.tracks.len());
        for track in &layout.tracks {
            let part = track.path(&directory, false);
            let sink = create_file(&part)?;
            let mut writer = RecordingWriter::new(sink, layout.rate_hz, track.channels)
                .map_err(|source| wav_error(&part, source))?;
            sync_writer(&part, &mut writer, File::sync_all)?;
            writers.push(writer);
        }
        let midi = layout
            .midi
            .clone()
            .map(|schedule| MidiWriter::new(&directory, schedule))
            .transpose()?;
        sync_dir(&directory)?;
        let frame_limit = layout.max_file_frames();
        let next_sync_frame = u64::from(layout.rate_hz);
        let registration =
            RecordingJournal::register(&registry, directory, project_path, layout, tempo)?;
        Ok(Self {
            registration,
            midi,
            writers,
            frames: 0,
            next_sync_frame,
            frame_limit,
            failed: false,
        })
    }

    pub fn directory(&self) -> &Path {
        self.registration.directory()
    }
    pub fn remaining_frames(&self) -> u64 {
        self.frame_limit - self.frames
    }

    /// All slices are interleaved and in layout order. A short final slice is written
    /// evenly to every track at the RIFF limit; no caller may resume after a fault.
    pub fn write_block(&mut self, tracks: &[&[f32]]) -> Result<(), RecordingStorageError> {
        self.write_block_with_sync(tracks, File::sync_all)
    }

    fn write_block_with_sync(
        &mut self,
        tracks: &[&[f32]],
        sync: impl Fn(&File) -> io::Result<()>,
    ) -> Result<(), RecordingStorageError> {
        if self.failed {
            return Err(RecordingStorageError::WriteStopped);
        }
        let result = self.write(tracks, sync);
        if let Err(error) = &result {
            self.failed = !matches!(error, RecordingStorageError::SizeLimitReached);
        }
        result
    }

    fn write(
        &mut self,
        tracks: &[&[f32]],
        sync: impl Fn(&File) -> io::Result<()>,
    ) -> Result<(), RecordingStorageError> {
        let layout = self.registration.layout();
        let Some((first, format)) = tracks.first().zip(layout.tracks.first()) else {
            return Err(RecordingStorageError::Layout(
                "The recording block contains no tracks",
            ));
        };
        let frames = first.len() / usize::from(format.channels);
        if tracks.len() != layout.tracks.len()
            || tracks.iter().zip(&layout.tracks).any(|(samples, track)| {
                frames.checked_mul(usize::from(track.channels)) != Some(samples.len())
            })
        {
            return Err(RecordingStorageError::Layout(
                "Recording tracks must provide the same number of whole frames",
            ));
        }
        if frames == 0 {
            return Ok(());
        }
        let accepted_frames = (frames as u64).min(self.remaining_frames()) as usize;
        if !layout.looping
            && layout
                .pass_frames
                .is_some_and(|pass| self.frames + accepted_frames as u64 > pass)
        {
            return Err(RecordingStorageError::Layout(
                "Recording samples exceed the scheduled pass",
            ));
        }
        layout
            .validate_project_end(
                layout
                    .pass_frames
                    .unwrap_or(self.frames + accepted_frames as u64),
            )
            .map_err(RecordingStorageError::Layout)?;
        let mut valid_frames = accepted_frames;
        let mut invalid_sample = None;
        for (samples, format) in tracks.iter().zip(&layout.tracks) {
            let channels = usize::from(format.channels);
            if let Some(ix) = samples[..valid_frames * channels]
                .iter()
                .position(|sample| !sample.is_finite())
            {
                valid_frames = ix / channels;
                invalid_sample = Some(wav_error(
                    &format.path(self.registration.directory(), false),
                    WavError::NonFinite {
                        frame: self.frames + valid_frames as u64,
                        channel: ix % channels,
                    },
                ));
            }
        }
        let mut first_ix = 0;
        while first_ix < valid_frames {
            let frames =
                (valid_frames - first_ix).min((self.next_sync_frame - self.frames) as usize);
            let end_ix = first_ix + frames;
            for ((writer, samples), format) in
                self.writers.iter_mut().zip(tracks).zip(&layout.tracks)
            {
                let channels = usize::from(format.channels);
                writer
                    .write_interleaved(&samples[first_ix * channels..end_ix * channels])
                    .map_err(|source| {
                        wav_error(&format.path(self.registration.directory(), false), source)
                    })?;
            }
            self.frames += frames as u64;
            first_ix = end_ix;
            if self.frames == self.next_sync_frame {
                for (writer, format) in self.writers.iter_mut().zip(&layout.tracks) {
                    sync_writer(
                        &format.path(self.registration.directory(), false),
                        writer,
                        &sync,
                    )?;
                }
                self.next_sync_frame += u64::from(layout.rate_hz);
            }
        }
        if let Some(error) = invalid_sample {
            return Err(error);
        }
        if self.remaining_frames() == 0 {
            return Err(RecordingStorageError::SizeLimitReached);
        }
        Ok(())
    }

    /// Stop after a fault without publishing unfinished WAVs. Count preserved frames
    /// from disk, not from the last successful `write_block` call.
    pub fn abandon(mut self) -> Result<StoredRecording, RecordingStorageError> {
        let mut sync_error = self.sync_midi().err();
        let Self {
            registration,
            writers,
            ..
        } = self;
        for (writer, track) in writers.into_iter().zip(registration.layout().tracks()) {
            // The sink is an unbuffered File. A failed sample write can leave a valid
            // prefix in it even when the WAV writer will no longer accept a flush.
            if let Err(error) = writer.get_ref().sync_all()
                && sync_error.is_none()
            {
                sync_error = Some(RecordingStorageError::io(
                    &track.path(registration.directory(), false),
                    error,
                ));
            }
        }
        let summary = registration.summary()?;
        let mut stored = stored(registration, summary);
        stored.sync_error = sync_error;
        Ok(stored)
    }

    /// Finalize all tracks before publishing any. A normal stop with no recorded
    /// frames discards only this run's empty files and registration.
    pub fn finish(mut self) -> Result<StoredRecording, Box<RecordingFinishError>> {
        let result = self.sync_midi().and_then(|()| {
            if self.failed {
                return Err(RecordingStorageError::WriteStopped);
            }
            if self.frames != 0 {
                return self.finalize().map(|summary| (summary, false));
            }
            let summary = self.registration.summary()?;
            if !summary.midi_passes.is_empty()
                || (!summary.files.is_empty()
                    && summary.midi_frames.is_some_and(|frames| frames > 0))
            {
                return Ok((summary, false));
            }
            self.cancel_empty(summary).map(|summary| (summary, true))
        });
        match result {
            Ok((summary, true)) => {
                let directory = self.directory().to_owned();
                self.registration.release().map_err(|cause| {
                    Box::new(RecordingFinishError {
                        directory: directory.clone(),
                        cause,
                        preserved: None,
                        inspection_error: None,
                    })
                })?;
                Ok(StoredRecording {
                    directory,
                    summary,
                    registration: None,
                    sync_error: None,
                })
            }
            Ok((summary, false)) => Ok(stored(self.registration, summary)),
            Err(cause) => {
                let directory = self.directory().to_owned();
                let (preserved, inspection_error) = match self.abandon() {
                    Ok(stored) => (Some(Box::new(stored)), None),
                    Err(error) => (None, Some(error)),
                };
                Err(Box::new(RecordingFinishError {
                    directory,
                    cause,
                    preserved,
                    inspection_error,
                }))
            }
        }
    }

    fn sync_midi(&mut self) -> Result<(), RecordingStorageError> {
        if let Some(mut midi) = self.midi.take() {
            midi.flush(true)?;
        }
        Ok(())
    }

    fn cancel_empty(
        &mut self,
        summary: RecordingSummary,
    ) -> Result<RecordingSummary, RecordingStorageError> {
        for (writer, file) in self.writers.iter().zip(&summary.files) {
            let original = writer.get_ref();
            if file.finalized {
                return Err(RecordingStorageError::invalid(
                    &file.path,
                    "an empty run contains a published WAV",
                ));
            }
            recheck_file(&file.path, original)?;
            let bytes = original
                .metadata()
                .map_err(|error| RecordingStorageError::io(&file.path, error))?
                .len();
            if bytes != RECORDING_HEADER_BYTES as u64 {
                return Err(RecordingStorageError::invalid(
                    &file.path,
                    "an empty run contains unexpected audio bytes",
                ));
            }
        }
        self.writers.clear();
        for file in summary.files {
            remove_file(&file.path)?;
        }
        if self.registration.layout().midi.is_some() {
            remove_file(&events_path(self.directory()))?;
        }
        remove_file(&self.registration.base_path())?;
        let directory = self.directory();
        fs::remove_dir(directory).map_err(|error| RecordingStorageError::io(directory, error))?;
        if let Some(parent) = directory.parent() {
            sync_dir(parent)?;
        }
        Ok(RecordingSummary {
            files: Vec::new(),
            common_frames: 0,
            midi_frames: None,
            midi_passes: Vec::new(),
        })
    }

    fn finalize(&mut self) -> Result<RecordingSummary, RecordingStorageError> {
        self.registration.validate_directory()?;
        let directory = self.registration.directory();
        let layout = self.registration.layout();
        for format in layout.tracks.iter().rev() {
            let writer = self
                .writers
                .pop()
                .expect("one writer for every recording track");
            let part = format.path(directory, false);
            let file = writer.finish().map_err(|source| wav_error(&part, source))?;
            file.sync_all()
                .map_err(|error| RecordingStorageError::io(&part, error))?;
        }
        for format in &layout.tracks {
            verify_final(
                &format.path(directory, false),
                layout.rate_hz,
                *format,
                self.frames,
            )?;
        }
        let mut files = Vec::with_capacity(layout.tracks.len());
        for format in &layout.tracks {
            let part = format.path(directory, false);
            let path = format.path(directory, true);
            publish(
                &part,
                &path,
                layout.rate_hz,
                *format,
                self.frames,
                |from, to| fs::hard_link(from, to),
            )?;
            files.push(RecordingFile {
                track: *format,
                path,
                frames: self.frames,
                finalized: true,
            });
        }
        summarize(&self.registration, files)
    }
}

impl RecordingRegistration {
    /// Reads geometry from the verified source files; no original is changed.
    pub fn summary(&self) -> Result<RecordingSummary, RecordingStorageError> {
        inspect(self, |_| {})
    }

    /// Rebuilds a matching set in a new directory under the app's recovery root.
    /// The original files and journal are left untouched, including on failure.
    pub fn recover(self) -> Result<StoredRecording, RecordingStorageError> {
        self.recover_with(copy_recovered)
    }

    fn recover_with(
        self,
        copy: impl Fn(&mut File, &Path, u32, RecordingTrack, u64) -> Result<(), RecordingStorageError>,
    ) -> Result<StoredRecording, RecordingStorageError> {
        let result = (|| {
            let mut sources = Vec::with_capacity(self.layout().tracks.len());
            let mut summary = inspect(&self, |file| sources.push(file))?;
            if summary.common_frames == 0 || summary.files.is_empty() {
                return Ok((self.directory().to_owned(), summary));
            }
            let pending = tempfile::Builder::new()
                .prefix("recovered-")
                .tempdir_in(self.registry())
                .map_err(|error| RecordingStorageError::io(self.registry(), error))?;
            let copied = (|| {
                for (file, source) in summary.files.iter_mut().zip(&mut sources) {
                    let target = file.track.path(pending.path(), true);
                    copy(
                        source,
                        &target,
                        self.layout().rate_hz,
                        file.track,
                        summary.common_frames,
                    )?;
                    file.path = target;
                    file.frames = summary.common_frames;
                    file.finalized = true;
                }
                sync_dir(pending.path())?;
                sync_dir(self.registry())
            })();
            if let Err(error) = copied {
                let path = pending.path().to_owned();
                return Err(match pending.close() {
                    Ok(()) => error,
                    Err(cleanup) => with_cleanup(error, &path, cleanup),
                });
            }
            Ok((pending.keep(), summary))
        })();
        match result {
            Ok((directory, summary)) => Ok(StoredRecording {
                directory,
                summary,
                registration: Some(self),
                sync_error: None,
            }),
            Err(source) => Err(RecordingStorageError::Recovery {
                directory: self.directory().to_owned(),
                source: Box::new(source),
            }),
        }
    }
}

fn inspect(
    registration: &RecordingRegistration,
    mut keep_source: impl FnMut(File),
) -> Result<RecordingSummary, RecordingStorageError> {
    registration.validate_directory()?;
    let layout = registration.layout();
    let mut files = Vec::with_capacity(layout.tracks.len());
    for format in &layout.tracks {
        let directory = registration.directory();
        let part = format.path(directory, false);
        let final_path = format.path(directory, true);
        let partial = optional_file(&part)?;
        let published = optional_file(&final_path)?;
        let finalized = published.is_some();
        let (path, mut source) = match (partial, published) {
            (Some(mut a), Some(mut b)) => {
                // Bound the comparison before reading two independently published files.
                recording_frames(&mut a, layout.rate_hz, format.channels, false)
                    .map_err(|error| wav_error(&part, error))?;
                if !same_contents(&mut a, &mut b)
                    .map_err(|error| RecordingStorageError::io(&final_path, error))?
                {
                    return Err(RecordingStorageError::invalid(
                        &final_path,
                        "the completed and partial recording files differ; both were preserved",
                    ));
                }
                (final_path, b)
            }
            (Some(file), None) => (part, file),
            (None, Some(file)) => (final_path, file),
            (None, None) => {
                return Err(RecordingStorageError::invalid(
                    &part,
                    "the recording file is missing",
                ));
            }
        };
        let frames = recording_frames(&mut source, layout.rate_hz, format.channels, finalized)
            .map_err(|error| wav_error(&path, error))?;
        files.push(RecordingFile {
            track: *format,
            path,
            frames,
            finalized,
        });
        keep_source(source);
    }
    summarize(registration, files)
}

fn summarize(
    registration: &RecordingRegistration,
    files: Vec<RecordingFile>,
) -> Result<RecordingSummary, RecordingStorageError> {
    let layout = registration.layout();
    let wav = (!files.is_empty())
        .then(|| layout.common_frames(&files))
        .transpose()?;
    let midi = read_passes(registration.directory(), layout, registration.tempo(), wav)?;
    Ok(RecordingSummary {
        files,
        common_frames: midi.common_frames,
        midi_frames: midi.midi_frames,
        midi_passes: midi.passes,
    })
}

fn copy_recovered(
    source: &mut File,
    target: &Path,
    rate_hz: u32,
    track: RecordingTrack,
    frames: u64,
) -> Result<(), RecordingStorageError> {
    let mut sink = create_file(target)?;
    copy_recording_prefix(source, &mut sink, rate_hz, track.channels, frames)
        .map_err(|error| wav_error(target, error))?;
    sink.sync_all()
        .map_err(|error| RecordingStorageError::io(target, error))?;
    drop(sink);
    verify_final(target, rate_hz, track, frames)
}

fn publish(
    part: &Path,
    target: &Path,
    rate_hz: u32,
    track: RecordingTrack,
    frames: u64,
    link: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> Result<(), RecordingStorageError> {
    match link(part, target) {
        Ok(()) => verify_final(target, rate_hz, track, frames)?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let mut original = open_regular(part, false)?;
            let mut existing = open_regular(target, false)?;
            if !same_contents(&mut original, &mut existing)
                .map_err(|error| RecordingStorageError::io(target, error))?
            {
                return Err(RecordingStorageError::invalid(
                    target,
                    "the destination exists with different contents; both files were preserved",
                ));
            }
            verify_final(target, rate_hz, track, frames)?;
        }
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::Unsupported
                    | io::ErrorKind::CrossesDevices
                    | io::ErrorKind::PermissionDenied
            ) =>
        {
            copy_for_publish(part, target, rate_hz, track, frames)?;
        }
        Err(error) => return Err(RecordingStorageError::io(target, error)),
    }
    let parent = target.parent().ok_or_else(|| {
        RecordingStorageError::invalid(target, "the destination directory is missing")
    })?;
    // A durable final name must exist before removing the original name.
    sync_dir(parent)?;
    remove_file(part)?;
    sync_dir(parent)
}

fn copy_for_publish(
    part: &Path,
    target: &Path,
    rate_hz: u32,
    track: RecordingTrack,
    frames: u64,
) -> Result<(), RecordingStorageError> {
    let mut source = open_regular(part, false)?;
    let mut sink = create_file(target)?;
    let copied = io::copy(&mut source, &mut sink)
        .map(|_| ())
        .and_then(|()| sink.flush())
        .and_then(|()| sink.sync_all());
    drop(sink);
    if let Err(error) = copied
        .map_err(|error| RecordingStorageError::io(target, error))
        .and_then(|()| verify_final(target, rate_hz, track, frames))
    {
        return Err(match fs::remove_file(target) {
            Ok(()) => error,
            Err(cleanup) => with_cleanup(error, target, cleanup),
        });
    }
    Ok(())
}

fn verify_final(
    path: &Path,
    rate_hz: u32,
    track: RecordingTrack,
    frames: u64,
) -> Result<(), RecordingStorageError> {
    let mut file = open_regular(path, false)?;
    let actual = recording_frames(&mut file, rate_hz, track.channels, true)
        .map_err(|source| wav_error(path, source))?;
    let reader = WavReader::from_reader(file).map_err(|source| wav_error(path, source))?;
    if actual != frames || reader.info().frame_count != frames {
        return Err(RecordingStorageError::invalid(
            path,
            "the saved WAV frame count does not match",
        ));
    }
    Ok(())
}

fn same_contents(a: &mut File, b: &mut File) -> io::Result<bool> {
    let a_meta = a.metadata()?;
    let b_meta = b.metadata()?;
    if a_meta.len() != b_meta.len() {
        return Ok(false);
    }
    #[cfg(unix)]
    if super::journal::same_file(&a_meta, &b_meta) {
        return Ok(true);
    }
    a.rewind()?;
    b.rewind()?;
    let mut left = [0; 16 * 1024];
    let mut right = [0; 16 * 1024];
    let mut bytes = a_meta.len();
    while bytes > 0 {
        let count = bytes.min(left.len() as u64) as usize;
        a.read_exact(&mut left[..count])?;
        b.read_exact(&mut right[..count])?;
        if left[..count] != right[..count] {
            return Ok(false);
        }
        bytes -= count as u64;
    }
    Ok(true)
}

fn stored(registration: RecordingRegistration, summary: RecordingSummary) -> StoredRecording {
    StoredRecording {
        directory: registration.directory().to_owned(),
        summary,
        registration: Some(registration),
        sync_error: None,
    }
}

fn create_file(path: &Path) -> Result<File, RecordingStorageError> {
    File::create_new(path).map_err(|error| RecordingStorageError::io(path, error))
}

fn optional_file(path: &Path) -> Result<Option<File>, RecordingStorageError> {
    match open_regular(path, false) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.is_not_found() => Ok(None),
        Err(error) => Err(error),
    }
}

fn remove_file(path: &Path) -> Result<(), RecordingStorageError> {
    fs::remove_file(path).map_err(|error| RecordingStorageError::io(path, error))
}

fn sync_writer(
    path: &Path,
    writer: &mut RecordingWriter<File>,
    sync: impl FnOnce(&File) -> io::Result<()>,
) -> Result<(), RecordingStorageError> {
    writer.flush().map_err(|source| wav_error(path, source))?;
    sync(writer.get_ref()).map_err(|error| RecordingStorageError::io(path, error))
}

fn wav_error(path: &Path, source: WavError) -> RecordingStorageError {
    RecordingStorageError::Wav {
        path: path.to_owned(),
        source,
    }
}

fn with_cleanup(
    error: RecordingStorageError,
    path: &Path,
    cleanup: io::Error,
) -> RecordingStorageError {
    RecordingStorageError::io(
        path,
        io::Error::new(
            cleanup.kind(),
            format!("{error}; could not remove the incomplete copy: {cleanup}"),
        ),
    )
}

#[cfg(test)]
pub(super) mod tests;
