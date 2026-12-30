use std::{
    collections::{BTreeSet, HashSet},
    ffi::OsString,
    fs::{self, File},
    io::{self, BufWriter},
    ops::Range,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use foil_dsp::{
    loudness::{LoudnessError, LoudnessMeasurement, LoudnessMeter},
    wav::{SampleFormat, WavError, WavSpec, WavWriter},
};
use foil_project::{
    session::{ChannelId, Param, Session},
    time::Time,
};

use crate::{
    AudioError,
    range_render::{RangeError, RangePlan, RangePlanError, RangeRender},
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
    /// Whether the files go through the mastering stage, if it is on. Stems never do.
    pub mastering: bool,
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
    #[error("Solo silences the chosen channels. Choose one that is heard")]
    SilencedStems,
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
    Loudness(#[from] LoudnessError),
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

impl From<RangePlanError> for ExportError {
    fn from(error: RangePlanError) -> Self {
        match error {
            RangePlanError::Rate(rate_hz) => Self::Rate(rate_hz),
            RangePlanError::Audio(error) => Self::Audio(error),
            RangePlanError::MissingMedia { count } => Self::MissingMedia { count },
            RangePlanError::Empty => Self::Empty,
            RangePlanError::EmptyRange => Self::EmptyRange,
        }
    }
}

/// One revision of the mix, prepared without I/O so later edits cannot reach the files.
pub struct ExportJob {
    range: RangePlan,
    rate_hz: u32,
    depth: ExportDepth,
    sources: Vec<PathBuf>,
    /// `None` writes the mix to one file.
    stems: Option<StemFolder>,
    /// The loudness target, when the whole song is written with mastering.
    target_lufs: Option<f32>,
}

struct StemFolder {
    name: String,
    /// In the order of the stems in the plan.
    files: Vec<String>,
}

impl ExportJob {
    /// The mix as one file.
    pub fn prepare(session: &Session, settings: &ExportSettings) -> Result<Self, ExportError> {
        if session.silenced(ChannelId::Master) {
            return Err(ExportError::MasterMuted);
        }
        Self::prepare_render(session, settings)
    }

    /// One file for each of `channels`, with what the mix hears of it after its effects, fader
    /// and pan. A muted channel gives a silent file. While something is soloed, silenced channels
    /// other than Master are left out, as are channels that are no longer in the project.
    /// `name` starts the folder and every file.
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
        let mut chosen: Vec<_> = session
            .channel(ChannelId::Master)
            .into_iter()
            .chain(others)
            .filter(|channel| channels.contains(&channel.id()))
            .collect();
        if chosen.is_empty() {
            return Err(ExportError::NoStems);
        }
        if session.has_solo() {
            chosen.retain(|channel| session.heard_in_solo(channel.id()));
        }
        if chosen.is_empty() {
            return Err(ExportError::SilencedStems);
        }
        if chosen.len() > MAX_STEMS {
            return Err(ExportError::TooManyStems);
        }
        let mut job = Self::prepare_render(session, settings)?;
        job.range.plan.mix.routing.mastering.clear();
        job.target_lufs = None;
        if !channels.contains(&ChannelId::Master) {
            // No stem hears Master, so its plug-ins must not load or delay anything.
            job.range.plan.mix.routing.master.clear();
        }
        for channel in &chosen {
            job.range
                .add_stem(channel.id(), session.silenced(channel.id()))?;
        }
        job.stems = Some(StemFolder {
            name: format!("{} Stems", file_part(name, NAME_BYTES)),
            files: stem_files(name, chosen.iter().map(|channel| channel.name())),
        });
        Ok(job)
    }

    fn prepare_render(session: &Session, settings: &ExportSettings) -> Result<Self, ExportError> {
        let rate_hz = settings.rate_hz;
        let mut range = RangePlan::prepare(session, &settings.range, rate_hz)?;
        if !settings.mastering {
            range.plan.mix.routing.mastering.clear();
        }
        let whole_song = matches!(settings.range, ExportRange::Song { .. });
        WavSpec {
            sample_rate_hz: rate_hz,
            sample_format: settings.depth.sample_format(),
            frame_count: range.frame_count(),
        }
        .validate()
        .map_err(|error| match error {
            WavError::Overflow(_) => ExportError::TooLong,
            error => ExportError::Wav(error),
        })?;
        Ok(Self {
            range,
            rate_hz,
            depth: settings.depth,
            sources: session
                .media_sources()
                .iter()
                .map(|media| media.fingerprint().path().to_owned())
                .collect(),
            stems: None,
            target_lufs: (settings.mastering && whole_song && session.mastering_on())
                .then(|| session.value(Param::MasteringTarget))
                .flatten(),
        })
    }

    /// The name of the folder the stems go to, before it is made unique.
    pub fn folder(&self) -> Option<&str> {
        self.stems.as_ref().map(|stems| stems.name.as_str())
    }

    /// How many frames are rendered. A file is shorter if the tail fades out earlier.
    pub fn frame_count(&self) -> u64 {
        self.range.frame_count()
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
        let render = RangeRender::prepare(
            &self.range.plan,
            self.range.opener,
            self.range.frames.clone(),
            self.rate_hz,
            || true,
        )?
        .ok_or(ExportError::Cancelled)?;
        let meter = match self.stems {
            None => Some(FileMeter::new(self.rate_hz, self.depth)?),
            Some(_) => None,
        };
        let destination = match &self.stems {
            Some(stems) => free_path(destination, &stems.name)?,
            None => destination.to_owned(),
        };
        let (temp, file) = TempFile::create(&destination, journal, |path| {
            if self.stems.is_some() {
                fs::create_dir(path).map(|()| None)
            } else {
                File::create_new(path).map(Some)
            }
        })?;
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
            render,
            destination,
            stems,
            frames: self.range.frames,
            content_end: self.range.content_end,
            rate_hz: self.rate_hz,
            depth: self.depth,
            meter,
            target_lufs: self.target_lufs,
        })
    }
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
    /// One for each output of `render`. Declared before `temp`: a file must be closed before it
    /// can be removed on Windows.
    writers: Vec<WavWriter<BufWriter<File>>>,
    temp: TempFile,
    render: RangeRender,
    destination: PathBuf,
    /// Zero writes the mix.
    stems: usize,
    frames: Range<u64>,
    /// The file never ends before this frame. What follows is a tail, kept while it is heard.
    content_end: u64,
    rate_hz: u32,
    depth: ExportDepth,
    /// Hears what the mix file holds. `None` writes stems.
    meter: Option<FileMeter>,
    target_lufs: Option<f32>,
}

impl ExportRun {
    pub const fn done_frames(&self) -> u64 {
        self.render.done_frames()
    }

    const fn total_frames(&self) -> u64 {
        self.frames.end - self.frames.start
    }

    pub const fn is_complete(&self) -> bool {
        self.done_frames() == self.total_frames()
    }

    /// Writes at least `min_frames` more frames, or up to the end. On failure everything
    /// unfinished is removed.
    pub fn advance(self, min_frames: u64) -> Result<Self, ExportError> {
        self.advance_cancellable(min_frames, || false)
    }

    /// `advance` that also stops inside a source read once `cancelled` holds. That is
    /// `ExportError::Cancelled`, and removes everything unfinished like any failure.
    pub fn advance_cancellable(
        mut self,
        min_frames: u64,
        cancelled: impl Fn() -> bool,
    ) -> Result<Self, ExportError> {
        let target = self
            .done_frames()
            .saturating_add(min_frames)
            .min(self.total_frames());
        match self.write_until(target, &cancelled) {
            Ok(()) => Ok(self),
            Err(error) => {
                let Self { writers, temp, .. } = self;
                drop(writers);
                Err(temp.remove(error))
            }
        }
    }

    fn write_until(
        &mut self,
        target: u64,
        cancelled: &impl Fn() -> bool,
    ) -> Result<(), ExportError> {
        while self.done_frames() < target {
            if self.render.next(|| !cancelled())?.is_none() {
                break;
            }
            for (index, writer) in self.writers.iter_mut().enumerate() {
                // PCM clips at full scale like the output callback; float keeps the overshoot.
                writer.write_frames(self.render.output(index))?;
            }
            if let Some(meter) = &mut self.meter {
                // The file holds at least this much, however the render goes on.
                let end = self
                    .render
                    .heard_until()
                    .clamp(self.content_end, self.frames.end);
                let block = self.render.output(0);
                let start = self.frames.start + self.render.done_frames() - block.len() as u64;
                let kept = end.saturating_sub(start).min(block.len() as u64);
                meter.add(block, kept as usize)?;
            }
        }
        Ok(())
    }

    /// Cuts the silence after the tail, completes the files and moves them to `destination`.
    pub fn finish(self) -> Result<ExportSummary, ExportError> {
        let Self {
            writers,
            mut temp,
            render,
            destination,
            stems,
            frames,
            content_end,
            rate_hz,
            depth,
            meter,
            target_lufs,
        } = self;
        let loudness = match meter.map(|meter| meter.meter.finish()).transpose() {
            Ok(loudness) => loudness,
            Err(error) => {
                drop(writers);
                return Err(temp.remove(error.into()));
            }
        };
        let end = render.heard_until().clamp(content_end, frames.end);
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
        let peaks = render.peaks();
        let clipped_files = if depth == ExportDepth::Float32 {
            0
        } else {
            peaks.iter().filter(|&&peak| peak > 1.).count()
        };
        Ok(ExportSummary {
            path: destination,
            frame_count,
            rate_hz,
            depth,
            peak: peaks.iter().copied().fold(0., f32::max),
            clipped_files,
            stems,
            loudness,
            target_lufs,
        })
    }

    /// Stops the export and removes everything unfinished.
    pub fn discard(self) -> io::Result<()> {
        let Self { writers, temp, .. } = self;
        drop(writers);
        temp.discard()
    }
}

/// Measures the frames a file ends up with, as its sample format holds them.
struct FileMeter {
    meter: LoudnessMeter,
    format: SampleFormat,
    /// Sub-threshold audio is retained only if a later echo makes it into the file.
    pending: Vec<[f32; 2]>,
    /// Don't buffer seconds of digital silence when a tail has already ended.
    zeros: usize,
}

impl FileMeter {
    fn new(rate_hz: u32, depth: ExportDepth) -> Result<Self, LoudnessError> {
        Ok(Self {
            meter: LoudnessMeter::new(rate_hz)?,
            format: depth.sample_format(),
            pending: Vec::new(),
            zeros: 0,
        })
    }

    /// Takes the next rendered `block`. The file is known to keep its first `kept` frames.
    fn add(&mut self, block: &[[f32; 2]], kept: usize) -> Result<(), LoudnessError> {
        let (kept, tail) = block.split_at(kept);
        if !kept.is_empty() {
            if !self.pending.is_empty() {
                hear(&mut self.meter, self.format, &self.pending)?;
                self.pending.clear();
            }
            if self.zeros > 0 {
                const SILENCE: [f32; 2048] = [0.; 2048];
                while self.zeros > 0 {
                    let frames = self.zeros.min(SILENCE.len() / 2);
                    self.meter.add_frames(&SILENCE[..frames * 2])?;
                    self.zeros -= frames;
                }
            }
            hear(&mut self.meter, self.format, kept)?;
        }
        if !tail.is_empty() {
            if tail.iter().all(|frame| *frame == [0.; 2]) {
                self.zeros += tail.len();
            } else {
                self.pending
                    .resize(self.pending.len() + self.zeros, [0.; 2]);
                self.zeros = 0;
                self.pending.extend_from_slice(tail);
            }
        }
        Ok(())
    }
}

fn hear(
    meter: &mut LoudnessMeter,
    format: SampleFormat,
    frames: &[[f32; 2]],
) -> Result<(), LoudnessError> {
    let samples = frames.as_flattened();
    if format == SampleFormat::Float32 {
        return meter.add_frames(samples);
    }
    let mut stored = [0.; 512];
    for chunk in samples.chunks(stored.len()) {
        for (to, &sample) in stored.iter_mut().zip(chunk) {
            *to = format.stored(sample);
        }
        meter.add_frames(&stored[..chunk.len()])?;
    }
    Ok(())
}

pub(crate) fn finish_file(
    writer: WavWriter<BufWriter<File>>,
    frame_count: u64,
) -> Result<(), ExportError> {
    let (sink, bytes) = writer.finish_at(frame_count)?;
    let file = sink.into_inner().map_err(io::IntoInnerError::into_error)?;
    file.set_len(bytes)?;
    file.sync_all()?;
    Ok(())
}

pub(crate) fn sync_directory(_path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(_path)?.sync_all()?;
    Ok(())
}

/// The unfinished export file, or the folder of unfinished stems.
pub(crate) struct TempFile {
    pub(crate) path: PathBuf,
    /// It may still exist and no caller has been told.
    armed: bool,
    /// Held until it is gone, so a later launch can remove what this one could not.
    record: Option<Record>,
}

impl TempFile {
    /// Lets `create` make a hidden file or folder beside `destination`. With a journal, a later
    /// launch removes it if this process is killed first.
    pub(crate) fn create<T>(
        destination: &Path,
        journal: Option<&ExportJournal>,
        create: impl FnOnce(&Path) -> io::Result<T>,
    ) -> io::Result<(Self, T)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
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
        let path = destination.with_file_name(temp_name);
        // Record before creating, so no moment exists where a kill leaves an unrecorded file.
        let record = journal
            .map(|journal| journal.record(&path, &id))
            .transpose()?;
        match create(&path) {
            Ok(created) => Ok((
                Self {
                    path,
                    armed: true,
                    record,
                },
                created,
            )),
            Err(error) => {
                // Nothing was created; whatever exists at that path is not ours.
                if let Some(record) = record {
                    record.release();
                }
                Err(error)
            }
        }
    }

    /// Removes what was created.
    pub(crate) fn discard(mut self) -> io::Result<()> {
        self.armed = false;
        remove_unfinished(&self.path)?;
        self.settle();
        Ok(())
    }

    /// It was renamed or removed.
    fn settle(&mut self) {
        self.armed = false;
        if let Some(record) = self.record.take() {
            record.release();
        }
    }

    fn remove(self, error: ExportError) -> ExportError {
        let path = self.path.clone();
        match self.discard() {
            Ok(()) => error,
            Err(cleanup) => {
                let kind = match &error {
                    ExportError::Io(error) => error.kind(),
                    _ => io::ErrorKind::Other,
                };
                io::Error::new(
                    kind,
                    format!("{error}; could not remove {}: {cleanup}", path.display()),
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
    /// The loudness of the mix file. `None` for stems.
    pub loudness: Option<LoudnessMeasurement>,
    /// The mastering target, when the whole song was written with mastering.
    pub target_lufs: Option<f32>,
}

impl ExportSummary {
    /// Whether a PCM file was clipped at full scale.
    pub fn clipped(&self) -> bool {
        self.clipped_files > 0
    }
}

#[cfg(test)]
pub(crate) mod tests;
