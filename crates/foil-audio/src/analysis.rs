//! Measures the mix and every channel heard in it, and how they cover each other, from one
//! offline render.

use std::{io, num::NonZero, ops::Range, panic, thread};

use foil_dsp::{
    analysis::{MixMeasurement, MixMeter},
    loudness::LoudnessError,
    masking::{Masking, MaskingMeter},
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
    #[error("The analysis was cancelled.")]
    Cancelled,
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("The song is too quiet or too short to measure")]
    Unmeasurable,
    #[error(
        "No measured gain kept the true peak under the ceiling. Turn down the mix or use High Quality."
    )]
    PeakCeiling,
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
            RangeError::Cancelled => Self::Cancelled,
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
    /// The positions in `channels` of those that play into the same output, two or more.
    mixed: Vec<Vec<usize>>,
}

impl AnalysisJob {
    /// Measures Master and every channel that plays into it, each after its effects, fader and
    /// pan. Channels that are muted, or silenced by a solo, are left out. With `mastered`, and
    /// mastering on, what comes out of mastering is measured before them.
    pub fn prepare(
        session: &Session,
        range: &ExportRange,
        rate_hz: u32,
        mastered: bool,
    ) -> Result<Self, AnalysisError> {
        if session.silenced(ChannelId::Master) {
            return Err(AnalysisError::MasterMuted);
        }
        let mut range = RangePlan::prepare(session, range, rate_hz)?;
        let mut channels = Vec::new();
        if !mastered {
            range.plan.mix.routing.mastering.clear();
        } else if session.mastering_on() {
            // The mix is then what mastering returns, so Master needs an output of its own.
            range.add_stem(ChannelId::Master, false)?;
            channels.push(ChannelId::Master);
        }
        let mut outputs: Vec<(ChannelId, Vec<usize>)> = Vec::new();
        for channel in session.channels() {
            let id = channel.id();
            if id == ChannelId::Master || session.silenced(id) || session.send_only(id) {
                continue;
            }
            range.add_stem(id, false)?;
            let index = channels.len();
            channels.push(id);
            match outputs.iter_mut().find(|(id, _)| *id == channel.output()) {
                Some((_, mixed)) => mixed.push(index),
                None => outputs.push((channel.output(), vec![index])),
            }
        }
        let mixed = outputs.into_iter().map(|(_, mixed)| mixed);
        Ok(Self {
            range,
            rate_hz,
            channels,
            mixed: mixed.filter(|mixed| mixed.len() > 1).collect(),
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
            mixed,
        } = self;
        let render = RangeRender::prepare(
            &range.plan,
            range.opener,
            range.frames.clone(),
            rate_hz,
            || true,
        )?
        .ok_or(RangeError::Cancelled)?;
        // The first meter takes the mix, the others take the stems.
        let mix = if channels.first() == Some(&ChannelId::Master) {
            ChannelId::Mastering
        } else {
            ChannelId::Master
        };
        Ok(AnalysisRun {
            render,
            frames: range.frames,
            rate_hz,
            mixed: mixed
                .into_iter()
                .map(|mixed| {
                    let ids = mixed.iter().map(|&index| channels[index]).collect();
                    // The mix is measured first.
                    let meters = mixed.into_iter().map(|index| index + 1).collect();
                    (meters, MaskingMeter::new(ids, rate_hz))
                })
                .collect(),
            channels: std::iter::once(mix)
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
    /// The mix, then one for each output of `render`.
    channels: Vec<ChannelMeter>,
    /// The positions in `channels` of those that are mixed in one place.
    mixed: Vec<(Vec<usize>, MaskingMeter<ChannelId>)>,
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

    /// Measures what is pending in every channel, then compares the same windows of all.
    fn measure(&mut self) -> Result<(), AnalysisError> {
        measure_pending(&mut self.channels)?;
        let bands: Vec<_> = self
            .channels
            .iter_mut()
            .map(|channel| channel.meter.take_bands())
            .collect();
        for (mixed, meter) in &mut self.mixed {
            let bands: Vec<_> = mixed.iter().map(|&index| bands[index].as_slice()).collect();
            meter.add(&bands);
        }
        Ok(())
    }

    /// Measures at least `min_frames` more frames, or up to the end.
    pub fn advance(self, min_frames: u64) -> Result<Self, AnalysisError> {
        self.advance_cancellable(min_frames, || false)
    }

    /// `advance` that also stops inside a source read once `cancelled` holds, with
    /// `AnalysisError::Cancelled`.
    pub fn advance_cancellable(
        mut self,
        min_frames: u64,
        cancelled: impl Fn() -> bool,
    ) -> Result<Self, AnalysisError> {
        let target = self
            .done_frames()
            .saturating_add(min_frames)
            .min(self.total_frames());
        while self.done_frames() < target {
            let first = self.frames.start + self.done_frames();
            let Some(mix) = self.render.next(|| !cancelled())? else {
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
                self.measure()?;
            }
        }
        Ok(self)
    }

    pub fn finish(mut self) -> Result<AnalysisReport, AnalysisError> {
        self.measure()?;
        let mut channels = self
            .channels
            .into_iter()
            .map(|channel| {
                Ok(ChannelAnalysis {
                    id: channel.id,
                    mix: channel.meter.finish()?,
                    masking: None,
                })
            })
            .collect::<Result<Vec<_>, LoudnessError>>()?;
        for (mixed, meter) in self.mixed {
            for (index, masking) in mixed.into_iter().zip(meter.finish()) {
                channels[index].masking = Some(masking);
            }
        }
        Ok(AnalysisReport {
            frames: self.frames,
            rate_hz: self.rate_hz,
            channels,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChannelAnalysis {
    pub id: ChannelId,
    pub mix: MixMeasurement,
    /// How much the others that play into the same output cover the channel. `None` if there are
    /// no others, and for Master and Mastering.
    pub masking: Option<Masking<ChannelId>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AnalysisReport {
    /// Project frames at `rate_hz`.
    pub frames: Range<u64>,
    pub rate_hz: u32,
    /// What goes out first: Mastering, followed by Master, or else Master. Then the channels in
    /// the order of the session.
    pub channels: Vec<ChannelAnalysis>,
}

impl AnalysisReport {
    /// Project time of a frame counted from the start of the measured range.
    pub fn time_at(&self, frame: u64) -> Time {
        Time::from_ticks(ticks_at(self.frames.start + frame, self.rate_hz))
    }
}

#[cfg(test)]
mod tests;
