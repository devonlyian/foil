//! True-peak limiting and the interpolator it shares with metering.

use std::f64::consts::PI;

/// Interpolated points per sample, including the sample itself.
const PHASES: usize = 8;
const TAPS: usize = 24;
/// Frames by which the interpolator's output trails its input.
const DELAY: usize = TAPS / 2;
const KAISER_BETA: f64 = 6.0;
/// The limiter aims this far below the ceiling to absorb what its detector misses.
const MARGIN_DB: f32 = 0.1;
const LOOKAHEAD_SECONDS: f64 = 0.002;
/// Frames ahead of its input frame by which the attenuation for a lower ceiling is complete:
/// the corner where the gain ramp ends rings between samples, and must do so while the old,
/// higher ceiling is still in force. Below the detector's delay, at least `DELAY`.
const SETTLE: usize = 8;

/// Zeroth-order modified Bessel function of the first kind, by its power series.
fn bessel_i0(x: f64) -> f64 {
    let (mut term, mut sum) = (1.0, 1.0);
    for n in 1..=32 {
        term *= (0.5 * x / f64::from(n)).powi(2);
        sum += term;
    }
    sum
}

// Match the engine's control quantum. Partial batches never wait for more input.
const BATCH: usize = 32;

// Vectorize across consecutive frames, not taps: the accumulation order and
// rounding of every sample stay identical to a scalar FIR.
#[inline]
fn convolve<const N: usize>(history: &[f32], filter: &[f32]) -> [f32; N] {
    let mut sums = [0.; N];
    for (&coefficient, samples) in filter.iter().zip(history.windows(N)) {
        for (sum, &sample) in sums.iter_mut().zip(samples) {
            *sum += coefficient * sample;
        }
    }
    sums
}

fn accumulate<const N: usize>(peaks: &mut [f32; N], history: &[f32], filters: &[[f32; TAPS]]) {
    for filter in filters {
        let values = convolve::<N>(history, filter);
        for (peak, value) in peaks.iter_mut().zip(values) {
            *peak = peak.max(value.abs());
        }
    }
}

/// Stereo-linked true-peak detector with 8x windowed-sinc interpolation.
///
/// Its reading trails the input by 12 frames.
#[derive(Clone, Debug)]
pub struct TruePeak {
    filters: [[f32; TAPS]; PHASES - 1],
    history: [[f32; TAPS - 1 + 2 * BATCH]; 2],
}

impl Default for TruePeak {
    fn default() -> Self {
        let filters = std::array::from_fn(|phase| {
            let fraction = (phase + 1) as f64 / PHASES as f64;
            std::array::from_fn(|index| {
                // Distance from the interpolated position to the sample `index` reads.
                let t = (TAPS - 1 - index) as f64 - DELAY as f64 + fraction;
                let inside = (1.0 - (t / DELAY as f64).powi(2)).max(0.0);
                let window = bessel_i0(KAISER_BETA * inside.sqrt()) / bessel_i0(KAISER_BETA);
                ((PI * t).sin() / (PI * t) * window) as f32
            })
        });
        Self {
            filters,
            history: [[0.0; TAPS - 1 + 2 * BATCH]; 2],
        }
    }
}

impl TruePeak {
    /// The largest linear true peak of either channel over `block`.
    pub fn process(&mut self, block: &[[f32; 2]]) -> f32 {
        let mut peak = 0_f32;
        for chunk in block.chunks(2 * BATCH) {
            let peaks = self.peaks::<{ 2 * BATCH }>(chunk);
            peak = peaks[..chunk.len()].iter().copied().fold(peak, f32::max);
        }
        peak
    }

    pub fn reset(&mut self) {
        self.history.fill([0.; TAPS - 1 + 2 * BATCH]);
    }

    fn peaks<const N: usize>(&mut self, chunk: &[[f32; 2]]) -> [f32; N] {
        let mut peaks = [0.; N];
        for (side, history) in self.history.iter_mut().enumerate() {
            for (dest, frame) in history[TAPS - 1..].iter_mut().zip(chunk) {
                *dest = frame[side];
            }
            Self::scan(&self.filters, history, chunk.len(), &mut peaks);
        }
        peaks
    }

    fn scan<const N: usize>(
        filters: &[[f32; TAPS]; PHASES - 1],
        history: &mut [f32; TAPS - 1 + 2 * BATCH],
        used: usize,
        peaks: &mut [f32; N],
    ) {
        accumulate(peaks, history, filters);
        for (peak, &sample) in peaks.iter_mut().zip(&history[TAPS - 1 - DELAY..]) {
            *peak = peak.max(sample.abs());
        }
        // Only real frames advance the FIR history, including on a short tail.
        history.copy_within(used..used + TAPS - 1, 0);
    }
}

const WIDE_TAPS: usize = 128;
const ENERGY_TAPS: usize = 49;

/// A short interpolator loses the quadrature component close to Nyquist.
/// Reconstruct the half samples first, then run the 8x interpolator at twice
/// the rate, where its transition band is well outside the original signal.
struct PeakGuard {
    history: [[f32; WIDE_TAPS - 1 + BATCH]; 2],
    half: usize,
    midpoint: [f32; WIDE_TAPS / 2],
    nyquist: [f32; ENERGY_TAPS],
    power: [f32; 2],
    fine: TruePeak,
    meter: [[f32; TAPS]; 3],
    meter_phases: usize,
}

impl PeakGuard {
    const FINE_DELAY: usize = DELAY / 2;

    fn new(rate_hz: u32, latency: usize) -> Self {
        // Share the existing latency budget with the gain ramp, including at
        // low sample rates where a full 128-tap reconstruction would not fit.
        let half = (latency * 3 / 5).min(WIDE_TAPS / 2);
        let midpoint = std::array::from_fn(|i| {
            let t = i as f64 + 0.5;
            let window = 0.5 + 0.5 * (PI * t / half as f64).cos();
            (window * (PI * t).sin() / (PI * t)) as f32
        });
        // Unit-energy, alternating Hann window: measure only the narrow band
        // around Nyquist, without filtering any samples in the audio path.
        let nyquist = std::array::from_fn(|i| {
            let length = (ENERGY_TAPS - 1) as f64;
            let hann = 0.5 - 0.5 * (2. * PI * i as f64 / length).cos();
            let normalized = (hann / (length * 3. / 8.).sqrt()) as f32;
            if i.is_multiple_of(2) {
                normalized
            } else {
                -normalized
            }
        });
        // Also cover the shorter 48-coefficient Hann reconstruction used by
        // the export meter. Its peaks need not coincide with the longer FIR's.
        let factor = if rate_hz < 96_000 { 4 } else { 2 };
        let meter = std::array::from_fn(|phase| {
            std::array::from_fn(|i| {
                let t = i as f64 - (DELAY - 1) as f64 - (phase + 1) as f64 / factor as f64;
                if phase + 1 >= factor || t.abs() >= 24. / factor as f64 {
                    return 0.;
                }
                let window = 0.5 + 0.5 * (PI * t * factor as f64 / 24.).cos();
                (window * (PI * t).sin() / (PI * t)) as f32
            })
        });
        Self {
            history: [[0.; WIDE_TAPS - 1 + BATCH]; 2],
            half,
            midpoint,
            nyquist,
            power: [0.; 2],
            fine: TruePeak::default(),
            meter,
            meter_phases: factor - 1,
        }
    }

    fn delay(&self) -> usize {
        self.half + Self::FINE_DELAY
    }

    fn reset(&mut self) {
        self.history.fill([0.; WIDE_TAPS - 1 + BATCH]);
        self.power.fill(0.);
        self.fine.reset();
    }

    fn peaks(&mut self, input: &[[f32; 2]]) -> [f32; BATCH] {
        let mut meter = [0_f32; BATCH];
        let mut fine = [0_f32; 2 * BATCH];
        let mut power = [0_f32; BATCH];
        let center = WIDE_TAPS - 1 - self.half;
        let start = WIDE_TAPS - self.delay() - DELAY;
        for (side, history) in self.history.iter_mut().enumerate() {
            for (dest, frame) in history[WIDE_TAPS - 1..].iter_mut().zip(input) {
                *dest = frame[side];
            }
            let mut between = [0_f32; BATCH];
            for (i, &c) in self.midpoint[..self.half].iter().enumerate() {
                let left = &history[center - i..][..BATCH];
                let right = &history[center + 1 + i..][..BATCH];
                for j in 0..BATCH {
                    between[j] += c * (left[j] + right[j]);
                }
            }
            let high = convolve::<BATCH>(&history[WIDE_TAPS - ENERGY_TAPS..], &self.nyquist);
            for j in 0..input.len() {
                self.power[side] += (high[j] * high[j] - self.power[side]) / 64.;
                power[j] = power[j].max(self.power[side]);
            }
            let window = &history[start..];
            accumulate(&mut meter, window, &self.meter[..self.meter_phases]);
            accumulate(&mut meter, window, &self.fine.filters);

            let doubled = &mut self.fine.history[side];
            for j in 0..BATCH {
                doubled[TAPS - 1 + 2 * j] = history[center + j];
                doubled[TAPS + 2 * j] = between[j];
            }
            TruePeak::scan(&self.fine.filters, doubled, 2 * input.len(), &mut fine);
            history.copy_within(input.len()..input.len() + WIDE_TAPS - 1, 0);
        }
        for j in 0..input.len() {
            // Reserve four RMS deviations of the missing sinc tail at 128 taps.
            let reserve = 0.30 * power[j].sqrt();
            meter[j] = meter[j].max(fine[2 * j].max(fine[2 * j + 1]) + reserve);
        }
        meter
    }
}

/// Minimum of the last `capacity` values: a monotonic queue in a fixed ring.
struct SlidingMinimum {
    /// `(frame, value)` with values increasing from the front.
    entries: Box<[(u64, f32)]>,
    front: usize,
    len: usize,
    frame: u64,
}

impl SlidingMinimum {
    fn new(capacity: usize) -> Self {
        Self {
            entries: vec![(0, 0.0); capacity].into_boxed_slice(),
            front: 0,
            len: 0,
            frame: 0,
        }
    }

    fn push(&mut self, value: f32) -> f32 {
        let capacity = self.entries.len();
        if self.len > 0 && self.entries[self.front].0 + capacity as u64 <= self.frame {
            self.front = (self.front + 1) % capacity;
            self.len -= 1;
        }
        while self.len > 0 && self.entries[(self.front + self.len - 1) % capacity].1 >= value {
            self.len -= 1;
        }
        self.entries[(self.front + self.len) % capacity] = (self.frame, value);
        self.len += 1;
        self.frame += 1;
        self.entries[self.front].1
    }

    fn reset(&mut self) {
        self.front = 0;
        self.len = 0;
        self.frame = 0;
    }
}

/// Detector choice, fixed when the audio graph is prepared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimiterQuality {
    /// 8× interpolation. Intersample peaks near Nyquist can exceed the ceiling.
    Standard,
    /// 16× interpolation with extra headroom near Nyquist.
    HighQuality,
}

enum Detector {
    Standard(Box<TruePeak>),
    HighQuality(Box<PeakGuard>),
}

/// The ceiling an input frame was given.
#[derive(Clone, Copy)]
struct Limit {
    ceiling: f32,
    /// What the gain computer aims for: the ceiling less the margin.
    target: f32,
}

/// Stereo-linked look-ahead limiter. Both detector modes have the same latency.
///
/// Gain and ceiling belong to input frames: a value set before input frame `n` is processed
/// reaches the output at frame `n + latency()`. The attenuation a lower ceiling needs is ramped
/// in over the look-ahead and complete shortly before that; a higher ceiling lets the gain
/// recover only from there. The release time acts on the gain computer at once.
pub struct Limiter {
    rate_hz: u32,
    gain: f32,
    /// The limit of the input frames from here on.
    limit: Limit,
    /// The limits of the frames in `delay`.
    limits: Box<[Limit]>,
    /// Whether any frame has been processed since the last reset.
    started: bool,
    /// One-pole coefficient of the gain's recovery.
    release: f64,
    detector: Detector,
    minimum: SlidingMinimum,
    /// The gain after the release stage.
    held: f64,
    /// The last look-ahead's worth of `held`, and their sum. The sum is exact: every term is
    /// an `f32` no larger than one.
    average: Box<[f32]>,
    average_position: usize,
    sum: f64,
    /// The signal waiting for its gain.
    delay: Box<[[f32; 2]]>,
    delay_position: usize,
    /// Frames by which the detector's reading trails the input.
    detector_delay: usize,
    /// Smallest gain since the last `take_reduction_db`.
    meter: f32,
}

impl Limiter {
    pub fn new(rate_hz: u32) -> Self {
        Self::with_quality(rate_hz, LimiterQuality::HighQuality)
    }

    pub fn with_quality(rate_hz: u32, quality: LimiterQuality) -> Self {
        let latency =
            ((LOOKAHEAD_SECONDS * f64::from(rate_hz)).round() as usize).max(1) - 1 + DELAY;
        let (detector, delay) = match quality {
            LimiterQuality::Standard => (Detector::Standard(Box::default()), DELAY),
            LimiterQuality::HighQuality => {
                let guard = Box::new(PeakGuard::new(rate_hz, latency));
                let delay = guard.delay();
                (Detector::HighQuality(guard), delay)
            }
        };
        let lookahead = latency + 1 - delay;
        let unlimited = Limit {
            ceiling: 1.0,
            target: 1.0,
        };
        let mut limiter = Self {
            rate_hz,
            gain: 1.0,
            limit: unlimited,
            limits: vec![unlimited; latency].into_boxed_slice(),
            started: false,
            detector_delay: delay,
            release: 0.0,
            detector,
            minimum: SlidingMinimum::new(lookahead),
            held: 1.0,
            average: vec![1.0; lookahead].into_boxed_slice(),
            average_position: 0,
            sum: lookahead as f64,
            delay: vec![[0.0; 2]; latency].into_boxed_slice(),
            delay_position: 0,
            meter: 1.0,
        };
        limiter.set(0.0, -1.0, 100.0);
        limiter
    }

    /// Frames by which the output trails the input.
    pub fn latency(&self) -> usize {
        self.delay.len()
    }

    pub fn set(&mut self, gain_db: f32, ceiling_dbtp: f32, release_ms: f32) {
        let linear = |db: f32| 10.0f32.powf(db / 20.0);
        self.gain = linear(gain_db);
        self.limit = Limit {
            ceiling: linear(ceiling_dbtp),
            target: linear(ceiling_dbtp - MARGIN_DB),
        };
        // The interpolator rings ahead of the first frame, which is under the same limit.
        if !self.started {
            self.limits.fill(self.limit);
        }
        self.release = (-1000.0 / (f64::from(release_ms) * f64::from(self.rate_hz))).exp();
    }

    pub fn reset(&mut self) {
        match &mut self.detector {
            Detector::Standard(detector) => detector.reset(),
            Detector::HighQuality(detector) => detector.reset(),
        }
        self.minimum.reset();
        self.held = 1.0;
        self.average.fill(1.0);
        self.average_position = 0;
        self.sum = self.average.len() as f64;
        self.delay.fill([0.0; 2]);
        self.delay_position = 0;
        self.limits.fill(self.limit);
        self.started = false;
        self.meter = 1.0;
    }

    pub fn process(&mut self, block: &mut [[f32; 2]]) {
        self.started |= !block.is_empty();
        let latency = self.delay.len();
        for chunk in block.chunks_mut(BATCH) {
            for sample in chunk.iter_mut().flatten() {
                *sample *= self.gain;
            }
            let peaks = match &mut self.detector {
                Detector::Standard(detector) => detector.peaks::<BATCH>(chunk),
                Detector::HighQuality(detector) => detector.peaks(chunk),
            };
            for (frame, peak) in chunk.iter_mut().zip(peaks) {
                // The reading is of the frame `detector_delay` behind this one, so it is held
                // to that frame's limit, or to a lower one that follows closely.
                let read = self.delay_position + latency - self.detector_delay;
                let target = self.limits[read % latency]
                    .target
                    .min(self.limits[(read + SETTLE) % latency].target);
                let wanted = if peak > target { target / peak } else { 1.0 };
                let lowest = f64::from(self.minimum.push(wanted));
                self.held = if lowest < self.held {
                    lowest
                } else {
                    lowest + self.release * (self.held - lowest)
                };
                let held = self.held as f32;
                let oldest = std::mem::replace(&mut self.average[self.average_position], held);
                self.average_position = (self.average_position + 1) % self.average.len();
                self.sum += f64::from(held) - f64::from(oldest);
                let gain = (self.sum / self.average.len() as f64) as f32;
                self.meter = self.meter.min(gain);

                let delayed = std::mem::replace(&mut self.delay[self.delay_position], *frame);
                let ceiling =
                    std::mem::replace(&mut self.limits[self.delay_position], self.limit).ceiling;
                self.delay_position = (self.delay_position + 1) % latency;
                *frame = delayed.map(|sample| (sample * gain).clamp(-ceiling, ceiling));
            }
        }
    }

    /// The largest gain reduction in dB since the previous call.
    pub fn take_reduction_db(&mut self) -> f32 {
        -20.0 * std::mem::replace(&mut self.meter, 1.0).log10()
    }
}
