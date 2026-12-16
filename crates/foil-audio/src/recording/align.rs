use std::collections::VecDeque;

use foil_dsp::resample::InputClockResampler;

use super::{DenseRoute, StopCause, audio_offset_ns, worker::CommitBlock};
use crate::render::BLOCK_FRAMES;

const SECOND_NS: i128 = 1_000_000_000;
const MAX_RATIO: f64 = 1.002;

#[derive(Clone, Copy)]
struct SampleTime {
    frame: u64,
    ns: i64,
}

/// Regress deviations from nominal time against nominal seconds. Centering on
/// the window origin keeps the calculation well-conditioned on long runs.
struct ClockWindow {
    start: SampleTime,
    count: f64,
    mean_x: f64,
    mean_y: f64,
    xx: f64,
    xy: f64,
    yy: f64,
}

impl ClockWindow {
    fn new(start: SampleTime) -> Self {
        Self {
            start,
            count: 0.,
            mean_x: 0.,
            mean_y: 0.,
            xx: 0.,
            xy: 0.,
            yy: 0.,
        }
    }

    fn observe(&mut self, at: SampleTime, nominal_hz: u32) -> Option<ClockFit> {
        let frames = at.frame - self.start.frame;
        let x = frames as f64 / f64::from(nominal_hz);
        let y = (i128::from(at.ns) - i128::from(self.start.ns)) as f64 / SECOND_NS as f64 - x;
        self.count += 1.;
        let dx = x - self.mean_x;
        let dy = y - self.mean_y;
        self.mean_x += dx / self.count;
        self.mean_y += dy / self.count;
        self.xx += dx * (x - self.mean_x);
        self.xy += dx * (y - self.mean_y);
        self.yy += dy * (y - self.mean_y);
        if frames < u64::from(nominal_hz) || self.count <= 2. {
            return None;
        }
        let slope = self.xy / self.xx;
        let noise = ((self.yy - slope * self.xy).max(0.) / (self.count - 2.)).sqrt();
        Some(ClockFit {
            center_frame: self.start.frame as f64 + self.mean_x * f64::from(nominal_hz),
            center_seconds: self.start.ns as f64 / SECOND_NS as f64 + self.mean_x + self.mean_y,
            rate_hz: f64::from(nominal_hz) / (1. + slope),
            rate_noise: noise / self.xx.sqrt(),
            center_noise_seconds: noise / self.count.sqrt(),
        })
    }
}

struct ClockFit {
    center_frame: f64,
    center_seconds: f64,
    rate_hz: f64,
    rate_noise: f64,
    center_noise_seconds: f64,
}

impl ClockFit {
    fn seconds_at(&self, frame: f64) -> f64 {
        self.center_seconds + (frame - self.center_frame) / self.rate_hz
    }

    fn frame_at(&self, seconds: f64) -> f64 {
        self.center_frame + (seconds - self.center_seconds) * self.rate_hz
    }

    fn noise_at(&self, frame: f64) -> f64 {
        self.center_noise_seconds
            .hypot(self.rate_noise * (frame - self.center_frame) / self.rate_hz)
    }
}

#[derive(Default)]
struct Clock {
    last: Option<SampleTime>,
    fitting: Option<ClockWindow>,
    fit: Option<ClockFit>,
    window: u64,
    offsets: [i64; 8],
    offsets_len: usize,
}

impl Clock {
    fn observe(&mut self, at: SampleTime, nominal_hz: u32) -> Result<(), StopCause> {
        if let Some(last) = self.last {
            let frame_delta = at.frame.checked_sub(last.frame).ok_or(StopCause::Clock)?;
            let ns_delta = i128::from(at.ns) - i128::from(last.ns);
            let expected_ns = i128::from(audio_offset_ns(frame_delta, nominal_hz));
            // Treat scheduler jitter separately from a discontinuous sample clock.
            if ns_delta <= 0 || (ns_delta - expected_ns).abs() > 50_000_000 {
                return Err(StopCause::Clock);
            }
        }
        self.last = Some(at);
        if self.offsets_len < self.offsets.len() {
            self.offsets[self.offsets_len] =
                at.ns.saturating_sub(audio_offset_ns(at.frame, nominal_hz));
            self.offsets_len += 1;
        }
        if let Some(fit) = self
            .fitting
            .get_or_insert_with(|| ClockWindow::new(at))
            .observe(at, nominal_hz)
        {
            self.fit = Some(fit);
            self.fitting = None;
            self.window += 1;
        }
        Ok(())
    }

    fn origin_ns(&self) -> Option<i64> {
        if self.offsets_len == 0 {
            return None;
        }
        if self.offsets_len < self.offsets.len() {
            return Some(self.offsets[0]);
        }
        let mut offsets = self.offsets;
        offsets.sort_unstable();
        Some(((i128::from(offsets[3]) + i128::from(offsets[4])) / 2) as i64)
    }
}

fn aligned_frame(input_ns: i64, output_ns: i64, rate_hz: u32, correction_frames: i32) -> i64 {
    let numerator = (i128::from(input_ns) - i128::from(output_ns)) * i128::from(rate_hz);
    let frames = (numerator.abs() + SECOND_NS / 2) / SECOND_NS * numerator.signum()
        - i128::from(correction_frames);
    frames as i64
}

/// One aligned interleaved stream for all tracks. The file gate is applied *after* this
/// stage; punching and wrapping must not reset either the sinc history or clock origin.
pub(super) struct Alignment {
    hz: u32,
    channels: usize,
    correction_frames: i32,
    shared_clock: bool,
    input: Clock,
    output: Clock,
    windows: (u64, u64),
    bad_windows: u8,
    input_end: u64,
    output_end: u64,
    pending: VecDeque<f32>,
    first: i64,
    started: bool,
    mapped_input_end: f64,
    ratio: f64,
    resampler: Option<InputClockResampler>,
    scratch: Vec<f32>,
    flushed: bool,
}

impl Alignment {
    pub(super) fn new(
        hz: u32,
        channels: usize,
        correction_frames: i32,
        shared_clock: bool,
    ) -> Self {
        Self {
            hz,
            channels,
            correction_frames,
            shared_clock,
            input: Clock::default(),
            output: Clock::default(),
            windows: (0, 0),
            bad_windows: 0,
            input_end: 0,
            output_end: 0,
            pending: VecDeque::new(),
            first: 0,
            started: false,
            mapped_input_end: 0.,
            ratio: 1.,
            resampler: None,
            scratch: Vec::new(),
            flushed: false,
        }
    }

    pub(super) fn input_frames(&self) -> u64 {
        self.input_end
    }
    pub(super) fn has_origin(&self) -> bool {
        self.started
    }
    pub(super) fn projected_end(&self) -> i64 {
        self.mapped_input_end.round() as i64
    }
    pub(super) fn pending_end(&self) -> i64 {
        self.first + (self.pending.len() / self.channels) as i64
    }

    fn start(&mut self) {
        if !self.started
            && let (Some(input), Some(output)) = (self.input.origin_ns(), self.output.origin_ns())
        {
            let offset = aligned_frame(input, output, self.hz, self.correction_frames);
            self.first += offset;
            self.mapped_input_end = offset as f64 + self.input_end as f64;
            self.started = true;
        }
    }

    fn update_ratio(&mut self) -> Result<(), StopCause> {
        if self.shared_clock
            || self.flushed
            || !self.started
            || self.input.window == self.windows.0
            || self.output.window == self.windows.1
        {
            return Ok(());
        }
        let (Some(adc), Some(dac)) = (&self.input.fit, &self.output.fit) else {
            return Ok(());
        };
        self.windows = (self.input.window, self.output.window);
        let rate_ratio = dac.rate_hz / adc.rate_hz;
        let rate_deadband = (3. * adc.rate_noise.hypot(dac.rate_noise)).max(0.000_002);
        let matching_rate = (rate_ratio - 1.).abs() <= rate_deadband;
        // The first alignment is fixed. Don't convert an uncertain phase difference
        // into sample-rate conversion when the fitted rates agree (including duplex
        // devices with distinct input and output endpoint IDs).
        let ratio = if matching_rate && self.resampler.is_none() {
            1.
        } else {
            let adc_frame = self.input_end as f64;
            let mapped_adc = dac.frame_at(adc.seconds_at(adc_frame));
            let phase_frames =
                mapped_adc - f64::from(self.correction_frames) - self.mapped_input_end;
            let phase_deadband =
                (3. * adc.noise_at(adc_frame).hypot(dac.noise_at(mapped_adc)) * dac.rate_hz)
                    .max(0.5);
            let phase = if phase_frames.abs() <= phase_deadband {
                0.
            } else {
                phase_frames
            };
            (if matching_rate { 1. } else { rate_ratio }) + phase / adc.rate_hz
        };
        let bounds = 1.0 / MAX_RATIO..=MAX_RATIO;
        if bounds.contains(&ratio) && bounds.contains(&rate_ratio) {
            self.bad_windows = 0;
        } else {
            self.bad_windows += 1;
            if self.bad_windows == 2 {
                return Err(StopCause::Clock);
            }
        }
        let ratio = ratio.clamp(*bounds.start(), *bounds.end());
        if ratio != 1. && self.resampler.is_none() {
            self.resampler =
                Some(InputClockResampler::new(self.channels).map_err(|_| StopCause::Clock)?);
        }
        if let Some(resampler) = &mut self.resampler {
            resampler.set_ratio(ratio).map_err(|_| StopCause::Clock)?;
        }
        self.ratio = ratio;
        Ok(())
    }

    pub(super) fn input(
        &mut self,
        block: super::CaptureBlock,
        samples: &[f32],
    ) -> Result<(), StopCause> {
        if self.flushed {
            return Ok(());
        }
        if block.first_frame != self.input_end {
            return Err(StopCause::CaptureOverflow);
        }
        if block.callback_start {
            self.input.observe(
                SampleTime {
                    frame: block.first_frame,
                    ns: block.capture_ns,
                },
                self.hz,
            )?;
        }
        self.start();
        self.update_ratio()?;
        self.input_end += block.frames as u64;
        self.mapped_input_end += block.frames as f64 * self.ratio;
        if let Some(resampler) = &mut self.resampler {
            self.scratch.clear();
            resampler
                .process(samples, &mut self.scratch)
                .map_err(|_| StopCause::Clock)?;
            self.pending.extend(&self.scratch);
        } else {
            self.pending.extend(samples);
        }
        let max_frames = self.hz as usize * 2 + BLOCK_FRAMES;
        let frames = self.pending.len() / self.channels;
        if frames > max_frames {
            if self.started {
                return Err(StopCause::CaptureOverflow);
            }
            self.discard_before(self.first + (frames - max_frames) as i64);
        }
        Ok(())
    }

    pub(super) fn output(&mut self, block: CommitBlock) -> Result<(), StopCause> {
        if block.stream_frame != self.output_end {
            return Err(StopCause::CommitOverflow);
        }
        if block.callback_start {
            self.output.observe(
                SampleTime {
                    frame: block.stream_frame,
                    ns: block.playback_ns,
                },
                self.hz,
            )?;
        }
        self.output_end += block.frames as u64;
        self.start();
        self.update_ratio()
    }

    pub(super) fn discard_before(&mut self, frame: i64) {
        let frames = (frame.min(self.pending_end()) - self.first).max(0) as usize;
        self.pending.drain(..frames * self.channels);
        self.first += frames as i64;
    }

    pub(super) fn copy_track(&self, frame: i64, route: DenseRoute, out: &mut [f32]) {
        let channels = 1 + usize::from(route.right.is_some());
        let leading = ((self.first - frame).max(0) as usize).min(out.len() / channels);
        let (silence, signal) = out.split_at_mut(leading * channels);
        silence.fill(0.);
        let from = (frame - self.first).max(0) as usize * self.channels;
        if route.left == 0
            && route.right.is_none_or(|right| right == 1)
            && channels == self.channels
        {
            // The whole dense stream is the take's layout.
            let end = from + signal.len();
            for (dst, src) in signal.iter_mut().zip(self.pending.range(from..end)) {
                *dst = *src;
            }
        } else {
            for (frame, dst) in signal.chunks_exact_mut(channels).enumerate() {
                let src = from + frame * self.channels;
                dst[0] = self.pending[src + route.left];
                if let Some(right) = route.right {
                    dst[1] = self.pending[src + right];
                }
            }
        }
    }

    pub(super) fn flush(&mut self) -> Result<(), StopCause> {
        if !self.flushed {
            if let Some(resampler) = &mut self.resampler {
                self.scratch.clear();
                resampler
                    .finish(&mut self.scratch)
                    .map_err(|_| StopCause::Clock)?;
                self.pending.extend(&self.scratch);
            }
            self.flushed = true;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_timestamp_is_rounded_once_then_offset_is_subtracted() {
        assert_eq!(aligned_frame(10_000_000, 0, 48_000, 48), 432);
        assert_eq!(aligned_frame(10_000_000, 0, 48_000, -48), 528);
        assert_eq!(aligned_frame(-10_000_000, 0, 44_100, 48), -489);
        assert_eq!(aligned_frame(-10_417, 0, 48_000, 0), -1);
    }

    #[test]
    fn rejects_a_reversed_or_discontinuous_clock() {
        let sample = |frame, ns| SampleTime { frame, ns };
        let mut clock = Clock::default();
        clock.observe(sample(0, -1000), 48_000).unwrap();
        assert_eq!(
            clock.observe(sample(256, -2000), 48_000),
            Err(StopCause::Clock)
        );
        assert_eq!(
            clock.observe(sample(256, 80_000_000), 48_000),
            Err(StopCause::Clock)
        );
        clock.observe(sample(256, 5_332_333), 48_000).unwrap();
    }
}
