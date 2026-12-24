use std::{
    collections::{BTreeSet, HashSet},
    ffi::OsString,
    fs::{self, File},
    io::{self, BufWriter},
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use foil_dsp::wav::{SampleFormat, WavError, WavSpec, WavWriter};
use foil_project::{
    session::{Channel, ChannelId, Session},
    time::Time,
};

use crate::{
    AudioError, MixState, ProjectPlan, SourceOpener, frame_at,
    project::SessionMix,
    range_render::{RangeError, RangeRender},
    routing::{Node, Stem},
    streaming::Prepared,
};

mod journal;

pub use journal::{ExportJournal, LeftoverExport};
use journal::{Record, remove_unfinished};

pub const EXPORT_RATES_HZ: [u32; 6] = [44_100, 48_000, 88_200, 96_000, 176_400, 192_000];
/// Each stem keeps a file open, and macOS gives an app 256 descriptors.
pub const MAX_STEMS: usize = 128;
/// Longest parts of a stem's file name, so that the whole name fits any file system.
const NAME_BYTES: usize = 120;
const CHANNEL_BYTES: usize = 100;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExportDepth {
    Pcm16,
    Pcm24,
    Float32,
}

impl ExportDepth {
    const fn sample_format(self) -> SampleFormat {
        match self {
            Self::Pcm16 => SampleFormat::PcmI16,
            Self::Pcm24 => SampleFormat::PcmI24,
            Self::Float32 => SampleFormat::Float32,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExportRange {
    /// Zero to the end of the last clip, then up to `tail_seconds` more while it is still heard.
    Song { tail_seconds: u32 },
    /// Half-open project time.
    Span(Range<Time>),
}

impl ExportRange {
    pub const SONG: Self = Self::Song { tail_seconds: 0 };
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportSettings {
    pub range: ExportRange,
    pub rate_hz: u32,
    pub depth: ExportDepth,
}

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error(transparent)]
    Audio(#[from] AudioError),
    #[error("There are no clips to export")]
    Empty,
    #[error("The export range is empty")]
    EmptyRange,
    #[error("Choose at least one channel to export")]
    NoStems,
    #[error("Choose at most {MAX_STEMS} channels at a time")]
    TooManyStems,
    #[error("The export was cancelled.")]
    Cancelled,
    #[error("Unsupported export sample rate: {0} Hz")]
    Rate(u32),
    #[error("Media is missing ({count}). Locate it from the Project menu before exporting")]
    MissingMedia { count: usize },
    #[error("Master is muted. Unmute it before exporting")]
    MasterMuted,
    #[error(
        "The export is larger than a WAV file can hold. Export a shorter range, or lower the sample rate or bit depth"
    )]
    TooLong,
    #[error("That file is source media in this project. Choose another name")]
    SourceMedia,
    #[error("{0}")]
    Media(String),
    #[error("{0}")]
    Effects(String),
    #[error("The mix is not a finite number at {seconds:.3} s. Lower the gain and export again")]
    NonFinite { seconds: f64 },
    #[error(transparent)]
    Wav(#[from] WavError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<RangeError> for ExportError {
    fn from(error: RangeError) -> Self {
        match error {
            RangeError::Cancelled => Self::Cancelled,
            RangeError::Media(message) => Self::Media(message),
            RangeError::Effects(message) => Self::Effects(message),
            RangeError::NonFinite { seconds } => Self::NonFinite { seconds },
        }
    }
}

/// One revision of the mix, prepared without I/O so later edits cannot reach the files.
pub struct ExportJob {
    /// Rendered side by side. Their outputs, in order, are the files.
    plans: Vec<ProjectPlan>,
    opener: Arc<dyn SourceOpener>,
    frames: Range<u64>,
    /// The file never ends before this frame. What follows is a tail, kept while it is heard.
    content_end: u64,
    rate_hz: u32,
    depth: ExportDepth,
    sources: Vec<PathBuf>,
    /// `None` writes the mix to one file.
    stems: Option<StemFolder>,
}

struct StemFolder {
    name: String,
    files: Vec<String>,
}

impl ExportJob {
    /// The mix as one file.
    pub fn prepare(session: &Session, settings: &ExportSettings) -> Result<Self, ExportError> {
        if session.muted(ChannelId::Master) {
            return Err(ExportError::MasterMuted);
        }
        Self::prepare_render(session, settings)
    }

    /// One file for each of `channels`, as it sounds after its effects, fader and pan. Master is
    /// the mix as heard; solo does not change the others. Channels that are no longer in the
    /// project are left out. `name` starts the folder and every file.
    pub fn prepare_stems(
        session: &Session,
        settings: &ExportSettings,
        channels: &BTreeSet<ChannelId>,
        name: &str,
    ) -> Result<Self, ExportError> {
        let others = session
            .channels()
            .iter()
            .filter(|channel| channel.id() != ChannelId::Master);
        let chosen: Vec<_> = session
            .channel(ChannelId::Master)
            .into_iter()
            .chain(others)
            .filter(|channel| channels.contains(&channel.id()))
            .collect();
        if chosen.is_empty() {
            return Err(ExportError::NoStems);
        }
        if chosen.len() > MAX_STEMS {
            return Err(ExportError::TooManyStems);
        }
        let mut job = Self::prepare_render(session, settings)?;
        let mut plan = job.plans.swap_remove(0);
        plan.mix.master.mute = false;
        // Only Master follows solo, so then it needs a render of its own.
        let mix_apart = session.has_solo() && channels.contains(&ChannelId::Master);
        let rest = &chosen[usize::from(mix_apart)..];
        if mix_apart {
            job.plans.push(plan.clone());
        }
        if !rest.is_empty() {
            keep_stems(&mut plan, session, rest)?;
            job.plans.push(plan);
        }
        job.stems = Some(StemFolder {
            name: format!("{} Stems", file_part(name, NAME_BYTES)),
            files: stem_files(name, chosen.iter().map(|channel| channel.name())),
        });
        Ok(job)
    }

    fn prepare_render(session: &Session, settings: &ExportSettings) -> Result<Self, ExportError> {
        let rate_hz = settings.rate_hz;
        if !EXPORT_RATES_HZ.contains(&rate_hz) {
            return Err(ExportError::Rate(rate_hz));
        }
        let (plan, opener) = SessionMix::prepare_offline(session)?;
        // Playback renders offline media as silence; an export must not do that silently,
        // even when the clip lies outside the requested range.
        let missing = session
            .media_for_playback()
            .filter(|media| media.is_offline())
            .count();
        if missing != 0 {
            return Err(ExportError::MissingMedia { count: missing });
        }
        let end = Prepared::end_frame(&plan.tracks, rate_hz);
        if end == 0 {
            return Err(ExportError::Empty);
        }
        let (frames, content_end) = match &settings.range {
            ExportRange::Song { tail_seconds } => {
                let tail = u64::from(*tail_seconds) * u64::from(rate_hz);
                (0..end + tail, end)
            }
            ExportRange::Span(range) => {
                let end = frame_at(range.end.ticks(), rate_hz);
                (frame_at(range.start.ticks(), rate_hz)..end, end)
            }
        };
        if frames.start >= frames.end {
            return Err(ExportError::EmptyRange);
        }
        WavSpec {
            sample_rate_hz: rate_hz,
            sample_format: settings.depth.sample_format(),
            frame_count: frames.end - frames.start,
        }
        .validate()
        .map_err(|error| match error {
            WavError::Overflow(_) => ExportError::TooLong,
            error => ExportError::Wav(error),
        })?;
        Ok(Self {
            plans: vec![plan],
            opener: Arc::new(opener),
            frames,
            content_end,
            rate_hz,
            depth: settings.depth,
            sources: session
                .media_sources()
                .iter()
                .map(|media| media.fingerprint().path().to_owned())
                .collect(),
            stems: None,
        })
    }

    /// The name of the folder the stems go to, before it is made unique.
    pub fn folder(&self) -> Option<&str> {
        self.stems.as_ref().map(|stems| stems.name.as_str())
    }

    /// How many frames are rendered. A file is shorter if the tail fades out earlier.
    pub fn frame_count(&self) -> u64 {
        self.frames.end - self.frames.start
    }

    pub const fn rate_hz(&self) -> u32 {
        self.rate_hz
    }

    /// Creates a hidden temporary file beside `destination`; `ExportRun::finish` renames it.
    /// Stems go to a new folder inside `destination` instead, which stays hidden until then.
    /// With a journal, a later launch removes either if this process is killed first.
    pub fn start(
        self,
        destination: &Path,
        journal: Option<&ExportJournal>,
    ) -> Result<ExportRun, ExportError> {
        // Source paths are canonical, so this also catches a link to a source.
        if let Ok(canonical) = fs::canonicalize(destination)
            && self.sources.contains(&canonical)
        {
            return Err(ExportError::SourceMedia);
        }
        let frame_count = self.frame_count();
        let renders = self
            .plans
            .iter()
            .map(|plan| {
                let opener = Arc::clone(&self.opener);
                RangeRender::prepare(plan, opener, self.frames.clone(), self.rate_hz, || true)?
                    .ok_or(ExportError::Cancelled)
            })
            .collect::<Result<Vec<_>, _>>()?;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let destination = match &self.stems {
            Some(stems) => free_path(destination, &stems.name)?,
            None => destination.to_owned(),
        };
        let name = destination.file_name().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} has no file name", destination.display()),
            )
        })?;
        let id = format!(
            "{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let mut temp_name = OsString::from(".");
        temp_name.push(name);
        temp_name.push(format!(".tmp-{id}"));
        let temp_path = destination.with_file_name(temp_name);
        // Record before creating, so no moment exists where a kill leaves an unrecorded file.
        let record = journal
            .map(|journal| journal.record(&temp_path, &id))
            .transpose()?;
        let created = if self.stems.is_some() {
            fs::create_dir(&temp_path).map(|()| None)
        } else {
            File::create_new(&temp_path).map(Some)
        };
        let file = match created {
            Ok(file) => file,
            Err(error) => {
                // Nothing was created; whatever exists at that path is not ours.
                if let Some(record) = record {
                    record.release();
                }
                return Err(error.into());
            }
        };
        let temp = TempFile {
            path: temp_path,
            armed: true,
            record,
        };
        let spec = WavSpec {
            sample_rate_hz: self.rate_hz,
            sample_format: self.depth.sample_format(),
            frame_count,
        };
        let files = self.stems.iter().flat_map(|stems| &stems.files);
        let stems = files.clone().count();
        // A failure drops the writers so far, closing their files before removal.
        let writers = file
            .into_iter()
            .map(Ok)
            .chain(files.map(|file| File::create_new(temp.path.join(file))))
            .map(|file| Ok(WavWriter::new(BufWriter::new(file?), spec)?))
            .collect::<Result<Vec<_>, ExportError>>();
        let writers = match writers {
            Ok(writers) => writers,
            Err(error) => return Err(temp.remove(error)),
        };
        Ok(ExportRun {
            writers,
            temp,
            renders,
            destination,
            stems,
            frames: self.frames,
            content_end: self.content_end,
            rate_hz: self.rate_hz,
            depth: self.depth,
        })
    }
}

/// Makes the outputs of `plan` the stems of `chosen`, none of which hears solo.
fn keep_stems(
    plan: &mut ProjectPlan,
    session: &Session,
    chosen: &[&Channel],
) -> Result<(), ExportError> {
    let sources = &plan.tracks;
    let MixState {
        tracks, routing, ..
    } = &mut plan.mix;
    for (source, fader) in sources.iter().zip(&mut *tracks) {
        fader.audible = !session.muted(ChannelId::Track(source.id));
    }
    if chosen
        .iter()
        .all(|channel| channel.id() != ChannelId::Master)
    {
        // No stem hears Master, so its plug-ins must not load or delay anything.
        routing.master.clear();
    }
    for channel in chosen {
        let id = channel.id();
        if id == ChannelId::Master {
            routing.stems.push(Stem {
                node: None,
                detached: false,
            });
            continue;
        }
        let source = sources
            .iter()
            .position(|track| ChannelId::Track(track.id) == id);
        let bus = routing.buses.iter().position(|bus| bus.id == id);
        let (node, fader) = match (source, bus) {
            (Some(slot), _) => (Node::Source(slot), &mut tracks[slot]),
            (None, Some(slot)) => (Node::Bus(slot), &mut routing.buses[slot].mix),
            (None, None) => {
                return Err(AudioError::Plan("A stem has no channel in the mix.").into());
            }
        };
        let detached = !std::mem::replace(&mut fader.audible, true);
        if detached {
            routing.sends.retain(|send| send.source != node);
        }
        routing.stems.push(Stem {
            node: Some(node),
            detached,
        });
    }
    Ok(())
}

/// The first of `name`, `name 2`, `name 3` and so on that `directory` does not have.
fn free_path(directory: &Path, name: &str) -> io::Result<PathBuf> {
    let mut path = directory.join(name);
    let mut number = 2;
    loop {
        match path.symlink_metadata() {
            Ok(_) => path = directory.join(format!("{name} {number}")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(path),
            Err(error) => return Err(error),
        }
        number += 1;
    }
}

/// `text` as a part of a file name on any system, at most `bytes` long.
fn file_part(text: &str, bytes: usize) -> String {
    let text: String = text
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let text = text.trim();
    let part = text[..text.floor_char_boundary(bytes)].trim_end_matches([' ', '.']);
    if part.is_empty() { "_" } else { part }.to_owned()
}

/// The file name of each channel. Names that differ only in case get a number, because some
/// file systems cannot tell them apart.
fn stem_files<'a>(name: &str, channels: impl Iterator<Item = &'a str>) -> Vec<String> {
    let name = file_part(name, NAME_BYTES);
    let mut used = HashSet::new();
    channels
        .map(|channel| {
            let stem = format!("{name} - {}", file_part(channel, CHANNEL_BYTES));
            let mut file = stem.clone();
            let mut number = 2;
            while !used.insert(file.to_lowercase()) {
                file = format!("{stem} {number}");
                number += 1;
            }
            file + ".wav"
        })
        .collect()
}

/// An export in progress. Each step consumes the run so it can move to a worker thread.
pub struct ExportRun {
    /// One for each output of each of `renders`, in order. Declared before `temp`: a file must be
    /// closed before it can be removed on Windows.
    writers: Vec<WavWriter<BufWriter<File>>>,
    temp: TempFile,
    renders: Vec<RangeRender>,
    destination: PathBuf,
    /// Zero writes the mix.
    stems: usize,
    frames: Range<u64>,
    content_end: u64,
    rate_hz: u32,
    depth: ExportDepth,
}

impl ExportRun {
    pub fn done_frames(&self) -> u64 {
        self.renders
            .iter()
            .map(RangeRender::done_frames)
            .min()
            .unwrap_or(0)
    }

    const fn total_frames(&self) -> u64 {
        self.frames.end - self.frames.start
    }

    pub fn is_complete(&self) -> bool {
        self.done_frames() == self.total_frames()
    }

    /// Writes at least `min_frames` more frames, or up to the end. On failure everything
    /// unfinished is removed.
    pub fn advance(mut self, min_frames: u64) -> Result<Self, ExportError> {
        let target = self
            .done_frames()
            .saturating_add(min_frames)
            .min(self.total_frames());
        match self.write_until(target) {
            Ok(()) => Ok(self),
            Err(error) => {
                let Self { writers, temp, .. } = self;
                drop(writers);
                Err(temp.remove(error))
            }
        }
    }

    fn write_until(&mut self, target: u64) -> Result<(), ExportError> {
        let mut writers = self.writers.as_mut_slice();
        for render in &mut self.renders {
            let (own, others) = writers.split_at_mut(render.peaks().len());
            writers = others;
            while render.done_frames() < target {
                if render.next(|| true)?.is_none() {
                    break;
                }
                for (index, writer) in own.iter_mut().enumerate() {
                    // PCM clips at full scale like the output callback; float keeps the overshoot.
                    writer.write_frames(render.output(index))?;
                }
            }
        }
        Ok(())
    }

    /// Cuts the silence after the tail, completes the files and moves them to `destination`.
    pub fn finish(self) -> Result<ExportSummary, ExportError> {
        let Self {
            writers,
            mut temp,
            renders,
            destination,
            stems,
            frames,
            content_end,
            rate_hz,
            depth,
        } = self;
        let heard_until = renders.iter().map(RangeRender::heard_until).max();
        let end = heard_until.unwrap_or(0).clamp(content_end, frames.end);
        let frame_count = end - frames.start;
        let written = writers
            .into_iter()
            .try_for_each(|writer| finish_file(writer, frame_count))
            .and_then(|()| {
                if stems > 0 {
                    sync_directory(&temp.path)?;
                }
                Ok(())
            });
        if let Err(error) = written.and_then(|()| Ok(fs::rename(&temp.path, &destination)?)) {
            return Err(temp.remove(error));
        }
        temp.settle();
        sync_directory(
            destination
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?;
        let peaks = renders.iter().flat_map(RangeRender::peaks).copied();
        let clipped_files = if depth == ExportDepth::Float32 {
            0
        } else {
            peaks.clone().filter(|&peak| peak > 1.).count()
        };
        Ok(ExportSummary {
            path: destination,
            frame_count,
            rate_hz,
            depth,
            peak: peaks.fold(0., f32::max),
            clipped_files,
            stems,
        })
    }

    /// Stops the export and removes everything unfinished.
    pub fn discard(self) -> io::Result<()> {
        let Self {
            writers, mut temp, ..
        } = self;
        drop(writers);
        temp.armed = false;
        remove_unfinished(&temp.path)?;
        temp.settle();
        Ok(())
    }
}

fn finish_file(writer: WavWriter<BufWriter<File>>, frame_count: u64) -> Result<(), ExportError> {
    let (sink, bytes) = writer.finish_at(frame_count)?;
    let file = sink.into_inner().map_err(io::IntoInnerError::into_error)?;
    file.set_len(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn sync_directory(_path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(_path)?.sync_all()?;
    Ok(())
}

/// The unfinished export file, or the folder of unfinished stems.
struct TempFile {
    path: PathBuf,
    /// It may still exist and no caller has been told.
    armed: bool,
    /// Held until it is gone, so a later launch can remove what this one could not.
    record: Option<Record>,
}

impl TempFile {
    /// It was renamed or removed.
    fn settle(&mut self) {
        self.armed = false;
        if let Some(record) = self.record.take() {
            record.release();
        }
    }

    fn remove(mut self, error: ExportError) -> ExportError {
        self.armed = false;
        match remove_unfinished(&self.path) {
            Ok(()) => {
                self.settle();
                error
            }
            Err(cleanup) => {
                let kind = match &error {
                    ExportError::Io(error) => error.kind(),
                    _ => io::ErrorKind::Other,
                };
                io::Error::new(
                    kind,
                    format!(
                        "{error}; could not remove {}: {cleanup}",
                        self.path.display()
                    ),
                )
                .into()
            }
        }
    }
}

impl Drop for TempFile {
    // Reached only when nobody awaits the result any more, such as after the window closed or
    // the app quit, so there is no caller to report the failure to.
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        match remove_unfinished(&self.path) {
            Ok(()) => self.settle(),
            // The record stays, so the next launch tries again.
            Err(error) => eprintln!(
                "Could not remove the unfinished export {}: {error}. Foil tries again at the next launch.",
                self.path.display()
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExportSummary {
    /// The file, or the folder of the stems.
    pub path: PathBuf,
    pub frame_count: u64,
    pub rate_hz: u32,
    pub depth: ExportDepth,
    /// The largest absolute sample of any file before clipping.
    pub peak: f32,
    /// How many PCM files were clipped at full scale.
    pub clipped_files: usize,
    /// How many stems were written. Zero is a mix.
    pub stems: usize,
}

impl ExportSummary {
    /// Whether a PCM file was clipped at full scale.
    pub fn clipped(&self) -> bool {
        self.clipped_files > 0
    }
}

#[cfg(test)]
mod tests;
