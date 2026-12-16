use std::{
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
    session::{ChannelId, Session, storage::remove_recovery},
    time::Time,
};

use crate::{
    AudioError, ProjectPlan, SourceOpener, frame_at,
    project::SessionMix,
    render::{Coefficients, OfflineMix},
    streaming::{PAGE_FRAMES, PageReader, Prepared},
};

mod journal;

use journal::Record;
pub use journal::{ExportJournal, LeftoverExport};

pub const EXPORT_RATES_HZ: [u32; 6] = [44_100, 48_000, 88_200, 96_000, 176_400, 192_000];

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
pub struct ExportSettings {
    /// Half-open project time. `None` is zero to the end of the last clip.
    pub range: Option<Range<Time>>,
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
    #[error("The mix is not a finite number at {seconds:.3} s. Lower the gain and export again")]
    NonFinite { seconds: f64 },
    #[error(transparent)]
    Wav(#[from] WavError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// One revision of the mix, prepared without I/O so later edits cannot reach the file.
pub struct ExportJob {
    plan: ProjectPlan,
    opener: Arc<dyn SourceOpener>,
    frames: Range<u64>,
    rate_hz: u32,
    depth: ExportDepth,
    sources: Vec<PathBuf>,
}

impl ExportJob {
    pub fn prepare(session: &Session, settings: &ExportSettings) -> Result<Self, ExportError> {
        let rate_hz = settings.rate_hz;
        if !EXPORT_RATES_HZ.contains(&rate_hz) {
            return Err(ExportError::Rate(rate_hz));
        }
        let (_, plan, opener) = SessionMix::prepare(session)?;
        if session.muted(ChannelId::Master) {
            return Err(ExportError::MasterMuted);
        }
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
        let frames = settings.range.as_ref().map_or(0..end, |range| {
            frame_at(range.start.ticks(), rate_hz)..frame_at(range.end.ticks(), rate_hz)
        });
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
            plan,
            opener,
            frames,
            rate_hz,
            depth: settings.depth,
            sources: session
                .media_sources()
                .iter()
                .map(|media| media.fingerprint().path().to_owned())
                .collect(),
        })
    }

    pub fn frame_count(&self) -> u64 {
        self.frames.end - self.frames.start
    }

    pub const fn rate_hz(&self) -> u32 {
        self.rate_hz
    }

    /// Creates a hidden temporary file beside `destination`; `ExportRun::finish` renames it.
    /// With a journal, a later launch removes the file if this process is killed first.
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
        let temp_path = destination.with_file_name(temp_name);
        // Record before creating, so no moment exists where a kill leaves an unrecorded file.
        let record = journal
            .map(|journal| journal.record(&temp_path, &id))
            .transpose()?;
        let file = match File::create_new(&temp_path) {
            Ok(file) => file,
            Err(error) => {
                // The file was never created; an existing one at that path is not ours.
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
            frame_count: self.frame_count(),
        };
        // A failed header write drops the sink, closing the file before removal.
        let writer = match WavWriter::new(BufWriter::new(file), spec) {
            Ok(writer) => writer,
            Err(error) => return Err(temp.remove(error.into())),
        };
        let prepared = Arc::new(Prepared::new(
            &self.plan.tracks,
            self.rate_hz,
            Arc::new(Coefficients::new(&self.plan.mix)),
        ));
        Ok(ExportRun {
            writer,
            temp,
            reader: PageReader::new(prepared, self.opener, self.frames.start),
            mix: OfflineMix::new(self.rate_hz),
            block: Box::new([[0.0; 2]; PAGE_FRAMES]),
            destination: destination.to_owned(),
            first_frame: self.frames.start,
            total_frames: spec.frame_count,
            done_frames: 0,
            rate_hz: self.rate_hz,
            depth: self.depth,
        })
    }
}

/// An export in progress. Each step consumes the run so it can move to a worker thread.
pub struct ExportRun {
    // Declared before `temp`: the file must be closed before it can be removed on Windows.
    writer: WavWriter<BufWriter<File>>,
    temp: TempFile,
    reader: PageReader,
    mix: OfflineMix,
    block: Box<[[f32; 2]; PAGE_FRAMES]>,
    destination: PathBuf,
    first_frame: u64,
    total_frames: u64,
    done_frames: u64,
    rate_hz: u32,
    depth: ExportDepth,
}

impl ExportRun {
    pub const fn done_frames(&self) -> u64 {
        self.done_frames
    }

    pub const fn is_complete(&self) -> bool {
        self.done_frames == self.total_frames
    }

    /// Writes at least `min_frames` more frames, or up to the end. On failure the unfinished
    /// file is removed.
    pub fn advance(mut self, min_frames: u64) -> Result<Self, ExportError> {
        let target = self
            .done_frames
            .saturating_add(min_frames)
            .min(self.total_frames);
        match self.write_until(target) {
            Ok(()) => Ok(self),
            Err(error) => {
                let Self { writer, temp, .. } = self;
                drop(writer);
                Err(temp.remove(error))
            }
        }
    }

    fn write_until(&mut self, target: u64) -> Result<(), ExportError> {
        while self.done_frames < target {
            let remaining = self.total_frames - self.done_frames;
            let frames = match self.reader.next_page().map_err(ExportError::Media)? {
                Some(page) => {
                    let frames = (page.len as u64).min(remaining) as usize;
                    let block = &mut self.block[..frames];
                    if !self.mix.mix(page, 0, block) {
                        return Err(ExportError::Media("The export mix was not ready.".into()));
                    }
                    if let Some(index) = block
                        .iter()
                        .position(|frame| !frame[0].is_finite() || !frame[1].is_finite())
                    {
                        let frame = self.first_frame + self.done_frames + index as u64;
                        return Err(ExportError::NonFinite {
                            seconds: frame as f64 / f64::from(self.rate_hz),
                        });
                    }
                    frames
                }
                // The range may extend past the last clip.
                None => {
                    let frames = remaining.min(PAGE_FRAMES as u64) as usize;
                    self.block[..frames].fill([0.0; 2]);
                    frames
                }
            };
            // PCM clips at full scale like the output callback; float keeps the overshoot.
            self.writer.write_frames(&self.block[..frames])?;
            self.done_frames += frames as u64;
        }
        Ok(())
    }

    /// Completes the file and moves it over `destination`.
    pub fn finish(self) -> Result<ExportSummary, ExportError> {
        let Self {
            writer,
            mut temp,
            mix,
            destination,
            total_frames,
            rate_hz,
            depth,
            ..
        } = self;
        let written = writer
            .finish()
            .map_err(ExportError::from)
            .and_then(|sink| sink.into_inner().map_err(|error| error.into_error().into()))
            .and_then(|file| Ok(file.sync_all()?));
        if let Err(error) = written.and_then(|()| Ok(fs::rename(&temp.path, &destination)?)) {
            return Err(temp.remove(error));
        }
        temp.settle();
        #[cfg(unix)]
        File::open(
            destination
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?
        .sync_all()?;
        Ok(ExportSummary {
            path: destination,
            frame_count: total_frames,
            rate_hz,
            depth,
            peak: mix.peak(),
        })
    }

    /// Stops the export and removes the unfinished file.
    pub fn discard(self) -> io::Result<()> {
        let Self {
            writer, mut temp, ..
        } = self;
        drop(writer);
        temp.armed = false;
        remove_recovery(&temp.path)?;
        temp.settle();
        Ok(())
    }
}

/// The unfinished export file.
struct TempFile {
    path: PathBuf,
    /// The file may still exist and no caller has been told.
    armed: bool,
    /// Held until the file is gone, so a later launch can remove a file this one could not.
    record: Option<Record>,
}

impl TempFile {
    /// The file was renamed or removed.
    fn settle(&mut self) {
        self.armed = false;
        if let Some(record) = self.record.take() {
            record.release();
        }
    }

    fn remove(mut self, error: ExportError) -> ExportError {
        self.armed = false;
        match remove_recovery(&self.path) {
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
        match remove_recovery(&self.path) {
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
    pub path: PathBuf,
    pub frame_count: u64,
    pub rate_hz: u32,
    pub depth: ExportDepth,
    /// The largest absolute Master sample before clipping.
    pub peak: f32,
}

impl ExportSummary {
    /// Whether a PCM file was clipped at full scale.
    pub fn clipped(&self) -> bool {
        self.depth != ExportDepth::Float32 && self.peak > 1.0
    }
}

#[cfg(test)]
mod tests;
