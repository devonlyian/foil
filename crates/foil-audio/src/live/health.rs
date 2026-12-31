//! Live diagnostics. The output callback publishes counters only. The control thread observes
//! an already running performance; a soundcheck never acquires a device or generates audio.
use super::{LivePlayback, LiveStatus};
use std::time::Duration;

pub const PROCESSING_BUDGET: Duration = Duration::from_millis(30);
pub const ROUND_TRIP_TARGET: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LiveHealth {
    /// Render time as a percentage of the callback period, averaged over recent audio.
    /// Includes scheduling delays, not unrelated work on the machine.
    pub load_percent: Option<f32>,
    pub peak_percent: f32,
    pub overruns: u64,
    pub rendered_frames: u64,
    pub block_mismatches: u64,
    pub monitor_underruns: u64,
    /// Includes audio discarded to align the input when monitoring starts or reprimes.
    pub discarded_input_frames: u64,
    pub check: Option<Soundcheck>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckLength {
    Quick,
    Endurance,
}
impl CheckLength {
    pub fn seconds(self) -> u64 {
        match self {
            Self::Quick => 10,
            Self::Endurance => 600,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Interruptions {
    pub backing: u64,
    pub input: u64,
    pub output: u64,
    pub monitor: u64,
    pub discarded_frames: u64,
    pub plugins: u64,
    pub overruns: u64,
    pub invalid_samples: u64,
    pub block_mismatches: u64,
}

impl LiveStatus {
    pub fn interruptions(&self) -> Interruptions {
        Interruptions {
            backing: self.underruns,
            input: self.input_xruns,
            output: self.xruns,
            monitor: self.health.monitor_underruns,
            discarded_frames: self.health.discarded_input_frames,
            plugins: self.slots.iter().map(|(_, slot)| slot.dropouts).sum(),
            overruns: self.health.overruns,
            invalid_samples: self.non_finite,
            block_mismatches: self.health.block_mismatches,
        }
    }

    pub fn processing_latency(&self) -> Option<Duration> {
        (self.rate_hz != 0 && self.output.is_some())
            .then(|| Duration::from_secs_f64(self.latency_frames as f64 / f64::from(self.rate_hz)))
    }

    pub fn can_check(&self) -> bool {
        self.song.is_some()
            && self.mic_on
            && self.input.is_some()
            && self.output.is_some()
            && self.health.rendered_frames != 0
            && self.rate_hz != 0
            && !self.mic_muted
            && !self.talk
            && self.fx
            && self.bypass == 0
            && !self.vocal_failed
            && self.error.is_none()
            && self.input_error.is_none()
            && self.backing_error.is_none()
            && matches!(
                self.state,
                LivePlayback::Playing | LivePlayback::Paused | LivePlayback::Ready
            )
    }
}

impl Interruptions {
    fn since(self, start: Self) -> Self {
        Self {
            backing: self.backing.saturating_sub(start.backing),
            input: self.input.saturating_sub(start.input),
            output: self.output.saturating_sub(start.output),
            monitor: self.monitor.saturating_sub(start.monitor),
            discarded_frames: self.discarded_frames.saturating_sub(start.discarded_frames),
            plugins: self.plugins.saturating_sub(start.plugins),
            overruns: self.overruns.saturating_sub(start.overruns),
            invalid_samples: self.invalid_samples.saturating_sub(start.invalid_samples),
            block_mismatches: self.block_mismatches.saturating_sub(start.block_mismatches),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Soundcheck {
    pub length: CheckLength,
    pub elapsed: Duration,
    pub peak_percent: f32,
    pub max_latency: Option<Duration>,
    pub interrupted: bool,
    pub missing_timing: bool,
    pub mic_peak: f32,
    pub backing_peak: f32,
    pub output_peak: f32,
    pub max_reduction_db: f32,
    pub interruptions: Interruptions,
    pub external_slots: usize,
}

impl Soundcheck {
    pub fn complete(&self) -> bool {
        self.elapsed.as_secs() >= self.length.seconds()
    }
    pub fn running(&self) -> bool {
        !self.complete() && !self.interrupted
    }
}

pub(crate) struct Observation {
    generation: u64,
    setup_revision: u64,
    first: u64,
    last: u64,
    baseline: Interruptions,
    report: Soundcheck,
}
impl Observation {
    pub(crate) fn start(length: CheckLength, status: &LiveStatus, setup_revision: u64) -> Self {
        Self {
            generation: status.generation,
            setup_revision,
            first: status.health.rendered_frames,
            last: status.health.rendered_frames,
            baseline: status.interruptions(),
            report: Soundcheck {
                length,
                elapsed: Duration::ZERO,
                peak_percent: 0.,
                max_latency: None,
                interrupted: !status.can_check(),
                missing_timing: false,
                mic_peak: 0.,
                backing_peak: 0.,
                output_peak: 0.,
                max_reduction_db: 0.,
                interruptions: Interruptions::default(),
                external_slots: status.slots.len(),
            },
        }
    }
    pub(crate) fn observe(
        &mut self,
        status: &LiveStatus,
        peak: f32,
        setup_revision: u64,
    ) -> Soundcheck {
        let report = &mut self.report;
        if !status.can_check()
            || status.generation != self.generation
            || setup_revision != self.setup_revision
        {
            report.interrupted = true;
        }
        let now = status.health.rendered_frames;
        if report.running() && now > self.last {
            self.last = now;
            report.elapsed =
                Duration::from_secs_f64((now - self.first) as f64 / f64::from(status.rate_hz));
            report.interruptions = status.interruptions().since(self.baseline);
            report.peak_percent = report.peak_percent.max(peak);
            report.mic_peak = report.mic_peak.max(status.mic_peak);
            report.backing_peak = report.backing_peak.max(status.backing_peak);
            report.output_peak = report.output_peak.max(status.out_peak);
            report.max_reduction_db = report.max_reduction_db.max(status.limiter_reduction_db);
            report.max_latency = report.max_latency.max(status.measured_latency);
            report.missing_timing |= status.measured_latency.is_none();
        }
        *report
    }
}
