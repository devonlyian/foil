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

/// Zeroth-order modified Bessel function of the first kind, by its power series.
fn bessel_i0(x: f64) -> f64 {
    let (mut term, mut sum) = (1.0, 1.0);
    for n in 1..=32 {
        term *= (0.5 * x / f64::from(n)).powi(2);
        sum += term;
    }
    sum
}

/// Stereo-linked true-peak detector with 8x windowed-sinc interpolation.
///
/// Its reading trails the input by 12 frames.
#[derive(Clone, Debug)]
pub struct TruePeak {
    /// Filters for the fractional positions; position zero is the sample itself. Ordered like
    /// the history, oldest first.
    filters: [[f32; TAPS]; PHASES - 1],
    /// Each channel's last `TAPS` samples, stored twice so they are always contiguous.
    history: [[f32; 2 * TAPS]; 2],
    position: usize,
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
            history: [[0.0; 2 * TAPS]; 2],
            position: 0,
        }
    }
}

impl TruePeak {
    /// The largest linear true peak of either channel over `block`.
    pub fn process(&mut self, block: &[[f32; 2]]) -> f32 {
        block
            .iter()
            .fold(0.0, |peak, &frame| peak.max(self.push(frame)))
    }

    pub fn reset(&mut self) {
        self.history = [[0.0; 2 * TAPS]; 2];
        self.position = 0;
    }

    /// Takes one frame and returns the peak from the sample `DELAY` frames ago up to, but not
    /// including, the next one.
    fn push(&mut self, frame: [f32; 2]) -> f32 {
        for (history, sample) in self.history.iter_mut().zip(frame) {
            history[self.position] = sample;
            history[self.position + TAPS] = sample;
        }
        self.position = (self.position + 1) % TAPS;
        let mut peak = 0.0f32;
        for history in &self.history {
            let window = &history[self.position..self.position + TAPS];
            peak = peak.max(window[TAPS - 1 - DELAY].abs());
            for filter in &self.filters {
                let value: f32 = filter.iter().zip(window).map(|(a, b)| a * b).sum();
                peak = peak.max(value.abs());
            }
        }
        peak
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

/// Stereo-linked look-ahead limiter that holds true peaks under a ceiling.
///
/// The detector cannot see all of the content close to Nyquist: full-band white noise at
/// 48 kHz can exceed the ceiling between samples by up to 0.9 dB. Sample peaks never do.
pub struct Limiter {
    rate_hz: u32,
    gain: f32,
    ceiling: f32,
    /// What the gain computer aims for: the ceiling less the margin.
    target: f32,
    /// One-pole coefficient of the gain's recovery.
    release: f64,
    detector: TruePeak,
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
    /// Smallest gain since the last `take_reduction_db`.
    meter: f32,
}

impl Limiter {
    pub fn new(rate_hz: u32) -> Self {
        let lookahead = ((LOOKAHEAD_SECONDS * f64::from(rate_hz)).round() as usize).max(1);
        let mut limiter = Self {
            rate_hz,
            gain: 1.0,
            ceiling: 1.0,
            target: 1.0,
            release: 0.0,
            detector: TruePeak::default(),
            minimum: SlidingMinimum::new(lookahead),
            held: 1.0,
            average: vec![1.0; lookahead].into_boxed_slice(),
            average_position: 0,
            sum: lookahead as f64,
            delay: vec![[0.0; 2]; lookahead - 1 + DELAY].into_boxed_slice(),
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
        self.ceiling = linear(ceiling_dbtp);
        self.target = linear(ceiling_dbtp - MARGIN_DB);
        self.release = (-1000.0 / (f64::from(release_ms) * f64::from(self.rate_hz))).exp();
    }

    pub fn reset(&mut self) {
        self.detector.reset();
        self.minimum.reset();
        self.held = 1.0;
        self.average.fill(1.0);
        self.average_position = 0;
        self.sum = self.average.len() as f64;
        self.delay.fill([0.0; 2]);
        self.delay_position = 0;
        self.meter = 1.0;
    }

    pub fn process(&mut self, block: &mut [[f32; 2]]) {
        for frame in block {
            let input = frame.map(|sample| sample * self.gain);
            let peak = self.detector.push(input);
            let wanted = if peak > self.target {
                self.target / peak
            } else {
                1.0
            };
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

            let delayed = std::mem::replace(&mut self.delay[self.delay_position], input);
            self.delay_position = (self.delay_position + 1) % self.delay.len();
            *frame = delayed.map(|sample| (sample * gain).clamp(-self.ceiling, self.ceiling));
        }
    }

    /// The largest gain reduction in dB since the previous call.
    pub fn take_reduction_db(&mut self) -> f32 {
        -20.0 * std::mem::replace(&mut self.meter, 1.0).log10()
    }
}
