//! Finds the beats in the source file of one audio clip.

use std::ops::Range;

use foil_dsp::beats::{BeatDetector, BeatError, BeatEstimate};
use foil_project::{
    session::{ClipId, Material, Session, SourceInfo},
    time::MeterChange,
};

use crate::project::checked_wav;

/// Source frames read between two cancellation checks and progress reports.
const CHUNK_FRAMES: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TempoOperation {
    /// Listens to the whole file, to describe its own tempo.
    Detect,
    /// Listens to the part of the file the clip plays, to move the song to the performance.
    Extract,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum TempoError {
    #[error("The tempo analysis was cancelled.")]
    Cancelled,
    #[error("The audio file is missing. Locate it from the Project menu before analyzing")]
    Missing,
    #[error("{0}")]
    Source(String),
    #[error("No steady beat could be found in this audio")]
    Unmeasurable,
    #[error("This audio is too long to analyze. Use a shorter excerpt")]
    Limit,
    #[error("This clip or time signature cannot be analyzed")]
    Invalid,
}

impl From<BeatError> for TempoError {
    fn from(error: BeatError) -> Self {
        match error {
            BeatError::InvalidInput => Self::Invalid,
            BeatError::NonFinite => Self::Source("The audio contains invalid samples".into()),
            BeatError::Limit => Self::Limit,
            BeatError::Unmeasurable => Self::Unmeasurable,
        }
    }
}

/// One clip's source, taken without I/O so later edits cannot reach the analysis.
#[derive(Debug)]
pub struct TempoJob {
    source: SourceInfo,
    frames: Range<u64>,
    numerator: u8,
    denominator: u8,
    /// The song's quarter-note tempo where the clip starts, to choose between half and double.
    reference_bpm: f64,
}

impl TempoJob {
    /// Takes the meter and tempo of the song where the clip starts.
    pub fn prepare(
        session: &Session,
        clip: ClipId,
        operation: TempoOperation,
    ) -> Result<Self, TempoError> {
        let clip = session.clip(clip).ok_or(TempoError::Invalid)?;
        let Material::Wav(media) = clip.material() else {
            return Err(TempoError::Invalid);
        };
        let media = session.media(*media).ok_or(TempoError::Missing)?;
        if media.is_offline() {
            return Err(TempoError::Missing);
        }
        let source = media.fingerprint().clone();
        let frames = match operation {
            TempoOperation::Detect => 0..source.total_frames(),
            TempoOperation::Extract => clip.source_frames().ok_or(TempoError::Invalid)?,
        };
        if frames.is_empty() || frames.end > source.total_frames() {
            return Err(TempoError::Invalid);
        }
        let start = clip.time_range().ok_or(TempoError::Invalid)?.start;
        let tempo = session.tempo();
        let meter = tempo.meter_at(tempo.pulse_at(start).map_err(|_| TempoError::Invalid)?);
        Ok(Self {
            source,
            frames,
            numerator: meter.numerator(),
            denominator: meter.denominator(),
            reference_bpm: tempo.bpm_at(start),
        })
    }

    /// Replaces the time signature the beats are grouped by.
    pub fn with_meter(mut self, numerator: u8, denominator: u8) -> Result<Self, TempoError> {
        MeterChange::new(1, numerator, denominator).map_err(|_| TempoError::Invalid)?;
        self.numerator = numerator;
        self.denominator = denominator;
        Ok(self)
    }

    /// The source rate, which the frames of the estimate are counted in.
    pub const fn rate_hz(&self) -> u32 {
        self.source.rate_hz()
    }

    /// Checks that the file is still the one an analysis read, before its result is applied.
    /// This reads the file system.
    pub fn verify_source(source: &SourceInfo) -> Result<(), TempoError> {
        checked_wav(source)
            .map(drop)
            .map_err(|error| failure(source, &error))
    }

    /// Reads and analyzes the source. The frames of the estimate are positions in the file.
    /// `progress` rises from 0 to 1. Nothing is returned if the file changed in the meantime.
    pub fn run(
        self,
        cancelled: impl Fn() -> bool,
        progress: impl FnMut(f32),
    ) -> Result<BeatEstimate, TempoError> {
        self.run_observing(cancelled, progress, |_| {})
    }

    /// Builds a local preview from the same validated frames as the detector.
    pub fn run_observing(
        self,
        cancelled: impl Fn() -> bool,
        mut progress: impl FnMut(f32),
        mut observe: impl FnMut(&[[f32; 2]]),
    ) -> Result<BeatEstimate, TempoError> {
        let check = || {
            if cancelled() {
                Err(TempoError::Cancelled)
            } else {
                Ok(())
            }
        };
        check()?;
        let mut wav = checked_wav(&self.source).map_err(|error| failure(&self.source, &error))?;
        let mut detector =
            BeatDetector::new(self.source.rate_hz(), self.numerator, self.denominator)?
                .with_reference_bpm(self.reference_bpm)?;
        let channels = usize::from(self.source.channels());
        let mut samples = vec![0.; CHUNK_FRAMES * channels];
        let mut frames = Vec::with_capacity(CHUNK_FRAMES);
        let total = self.frames.end - self.frames.start;
        let mut next = self.frames.start;
        while next < self.frames.end {
            check()?;
            let count = (self.frames.end - next).min(CHUNK_FRAMES as u64) as usize;
            let read = wav
                .read_at(next, &mut samples[..count * channels])
                .map_err(|error| failure(&self.source, &error))?;
            if read != count {
                return Err(TempoError::Source(format!(
                    "{}: the file ended early",
                    self.source.path().display()
                )));
            }
            frames.clear();
            frames.extend(
                samples[..count * channels]
                    .chunks_exact(channels)
                    .map(|frame| [frame[0], frame[channels - 1]]),
            );
            detector.push(&frames)?;
            observe(&frames);
            next += count as u64;
            // The last step is the analysis of what was read.
            progress(((next - self.frames.start) as f64 / total as f64 * 0.95) as f32);
        }
        check()?;
        let estimate = detector.finish()?.shifted(self.frames.start)?;
        Self::verify_source(&self.source)?;
        check()?;
        progress(1.);
        Ok(estimate)
    }
}

/// Tells a file that is gone from one that cannot be read as it was.
fn failure(source: &SourceInfo, error: &dyn std::fmt::Display) -> TempoError {
    if matches!(source.path().try_exists(), Ok(false)) {
        TempoError::Missing
    } else {
        TempoError::Source(format!("{}: {error}", source.path().display()))
    }
}

#[cfg(test)]
mod tests;
