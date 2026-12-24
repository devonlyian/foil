//! Measures the mix and every channel heard in it, from one offline render.

use std::{num::NonZero, ops::Range, panic, thread};

use foil_dsp::{
    analysis::{MixMeasurement, MixMeter},
    loudness::LoudnessError,
};
use foil_project::{
    session::{ChannelId, Session},
    time::Time,
};

use crate::{
    AudioError, ExportRange,
    range_render::{RangeError, RangePlan, RangePlanError, RangeRender},
    ticks_at,
};

#[derive(Debug, thiserror::Error)]
pub enum AnalysisError {
    #[error(transparent)]
    Audio(#[from] AudioError),
    #[error("Unsupported analysis sample rate: {0} Hz")]
    Rate(u32),
    #[error("Media is missing ({count}). Locate it from the Project menu before analyzing")]
    MissingMedia { count: usize },
    #[error("Master is muted. Unmute it before analyzing")]
    MasterMuted,
    #[error("There are no clips to analyze")]
    Empty,
    #[error("The range to analyze is empty")]
    EmptyRange,
    #[error("{0}")]
    Media(String),
    #[error("{0}")]
    Effects(String),
    #[error("The mix is not a finite number at {seconds:.3} s. Lower the gain and analyze again")]
    NonFinite { seconds: f64 },
    #[error(transparent)]
    Loudness(#[from] LoudnessError),
}

impl From<RangePlanError> for AnalysisError {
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

impl From<RangeError> for AnalysisError {
    fn from(error: RangeError) -> Self {
        match error {
            RangeError::Cancelled => Self::Effects("The analysis was cancelled.".into()),
            RangeError::Media(message) => Self::Media(message),
            RangeError::Effects(message) => Self::Effects(message),
            RangeError::NonFinite { seconds } => Self::NonFinite { seconds },
        }
    }
}

/// One revision of the mix, prepared without I/O so later edits cannot reach the measurement.
pub struct AnalysisJob {
    range: RangePlan,
    rate_hz: u32,
    /// In the order of the stems in the plan.
    channels: Vec<ChannelId>,
}

impl AnalysisJob {
    /// Measures Master and every channel that plays into it, each after its effects, fader and
    /// pan. Channels that are muted, or silenced by a solo, are left out.
    pub fn prepare(
        session: &Session,
        range: &ExportRange,
        rate_hz: u32,
    ) -> Result<Self, AnalysisError> {
        if session.silenced(ChannelId::Master) {
            return Err(AnalysisError::MasterMuted);
        }
        let mut range = RangePlan::prepare(session, range, rate_hz)?;
        let channels: Vec<_> = session
            .channels()
            .iter()
            .map(|channel| channel.id())
            .filter(|&id| {
                id != ChannelId::Master && !session.silenced(id) && !session.send_only(id)
            })
            .collect();
        for &id in &channels {
            range.add_stem(id, false)?;
        }
        Ok(Self {
            range,
            rate_hz,
            channels,
        })
    }

    pub const fn frame_count(&self) -> u64 {
        self.range.frame_count()
    }

    pub const fn rate_hz(&self) -> u32 {
        self.rate_hz
    }

    pub fn start(self) -> Result<AnalysisRun, AnalysisError> {
        let Self {
            range,
            rate_hz,
            channels,
        } = self;
        let render = RangeRender::prepare(
            &range.plan,
            range.opener,
            range.frames.clone(),
            rate_hz,
            || true,
        )?
        .ok_or(RangeError::Cancelled)?;
        Ok(AnalysisRun {
            render,
            frames: range.frames,
            rate_hz,
            channels: std::iter::once(ChannelId::Master)
                .chain(channels)
                .map(|id| {
                    Ok(ChannelMeter {
                        id,
                        meter: MixMeter::new(rate_hz)?,
                        pending: Vec::new(),
                    })
                })
                .collect::<Result<_, LoudnessError>>()?,
        })
    }
}

/// An analysis in progress. Each step consumes the run so it can move to a worker thread.
/// Dropping it cancels the analysis.
pub struct AnalysisRun {
    render: RangeRender,
    frames: Range<u64>,
    rate_hz: u32,
    /// Master, then one for each output of `render`.
    channels: Vec<ChannelMeter>,
}

struct ChannelMeter {
    id: ChannelId,
    meter: MixMeter,
    /// Rendered but not measured yet.
    pending: Vec<[f32; 2]>,
}

/// Measures what is pending. Measuring many channels takes longer than rendering them, so they
/// share the processor cores.
fn measure_pending(channels: &mut [ChannelMeter]) -> Result<(), AnalysisError> {
    let workers = thread::available_parallelism().map_or(1, NonZero::get);
    let share = channels.len().div_ceil(workers);
    thread::scope(|scope| {
        let workers = channels
            .chunks_mut(share)
            .map(|channels| {
                thread::Builder::new()
                    .name("foil-analysis".into())
                    .spawn_scoped(scope, || {
                        channels.iter_mut().try_for_each(|channel| {
                            channel.meter.add_frames(&channel.pending)?;
                            channel.pending.clear();
                            Ok(())
                        })
                    })
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(AudioError::Thread)?;
        for worker in workers {
            let measured: Result<(), LoudnessError> = worker
                .join()
                .unwrap_or_else(|payload| panic::resume_unwind(payload));
            measured?;
        }
        Ok(())
    })
}

impl AnalysisRun {
    pub const fn done_frames(&self) -> u64 {
        self.render.done_frames()
    }

    const fn total_frames(&self) -> u64 {
        self.frames.end - self.frames.start
    }

    pub const fn is_complete(&self) -> bool {
        self.done_frames() == self.total_frames()
    }

    /// Measures at least `min_frames` more frames, or up to the end.
    pub fn advance(mut self, min_frames: u64) -> Result<Self, AnalysisError> {
        let target = self
            .done_frames()
            .saturating_add(min_frames)
            .min(self.total_frames());
        while self.done_frames() < target {
            let first = self.frames.start + self.done_frames();
            let Some(mix) = self.render.next(|| true)? else {
                break;
            };
            // The render only checks its outputs, which here are the channels.
            if let Some(index) = mix.iter().flatten().position(|sample| !sample.is_finite()) {
                return Err(AnalysisError::NonFinite {
                    seconds: (first + index as u64 / 2) as f64 / f64::from(self.rate_hz),
                });
            }
            self.channels[0].pending.extend_from_slice(mix);
            for (index, channel) in self.channels[1..].iter_mut().enumerate() {
                channel.pending.extend_from_slice(self.render.output(index));
            }
            if self.channels[0].pending.len() >= self.rate_hz as usize {
                measure_pending(&mut self.channels)?;
            }
        }
        Ok(self)
    }

    pub fn finish(mut self) -> Result<AnalysisReport, AnalysisError> {
        measure_pending(&mut self.channels)?;
        let channels = self
            .channels
            .into_iter()
            .map(|channel| Ok((channel.id, channel.meter.finish()?)))
            .collect::<Result<_, LoudnessError>>()?;
        Ok(AnalysisReport {
            frames: self.frames,
            rate_hz: self.rate_hz,
            channels,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AnalysisReport {
    /// Project frames at `rate_hz`.
    pub frames: Range<u64>,
    pub rate_hz: u32,
    /// Master first, then in the order of the session.
    pub channels: Vec<(ChannelId, MixMeasurement)>,
}

impl AnalysisReport {
    /// Project time of a frame counted from the start of the measured range.
    pub fn time_at(&self, frame: u64) -> Time {
        Time::from_ticks(ticks_at(self.frames.start + frame, self.rate_hz))
    }
}

#[cfg(test)]
mod tests;
