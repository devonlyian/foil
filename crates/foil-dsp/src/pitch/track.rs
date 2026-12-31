//! Causal F0 detection and note locking for a single voice.

use std::f64::consts::{PI, TAU};

use super::Controls;

const DECIMATION: usize = 4;
const TAPS: usize = 31;
/// Lowest selectable vocal range; fixes the number of lags kept up to date.
const LOWEST_HZ: f64 = 65.0;
/// Mean square of -60 dBFS RMS.
const SILENCE: f64 = 1e-6;

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Left,
    Right,
    Mid,
}

impl Source {
    /// Picks the detection signal from the window energies `[left, right, mid]`.
    fn choose(self, energy: [f64; 3]) -> Self {
        let [left, right, mid] = energy;
        let loud = left.max(right);
        // One silent side, or mid RMS under a quarter of the louder side.
        if left.min(right) > loud / 256.0 && mid >= loud / 16.0 {
            return Self::Mid;
        }
        // A side is only abandoned once the other leads it by 6 dB.
        match self {
            Self::Left if right < left * 4.0 => Self::Left,
            Self::Right if left < right * 4.0 => Self::Right,
            _ if left >= right => Self::Left,
            _ => Self::Right,
        }
    }
}

/// Sliding McLeod normalized autocorrelation over the decimated signal.
struct Correlation {
    /// Window stored twice so that any span of it is contiguous.
    ring: Vec<f64>,
    window: usize,
    at: usize,
    filled: usize,
    product: Vec<f64>,
    energy: Vec<f64>,
    normalized: Vec<f64>,
}

impl Correlation {
    fn new(window: usize, lags: usize) -> Self {
        Self {
            ring: vec![0.0; window * 2],
            window,
            at: 0,
            filled: 0,
            product: vec![0.0; lags + 1],
            energy: vec![0.0; lags + 1],
            normalized: vec![0.0; lags + 1],
        }
    }

    fn reset(&mut self) {
        self.product.fill(0.0);
        self.energy.fill(0.0);
        self.at = 0;
        self.filled = 0;
    }

    fn push(&mut self, sample: f64) {
        let lags = self.product.len() - 1;
        if self.filled == self.window {
            let old = self.ring[self.at];
            let partners = &self.ring[self.at + 1..=self.at + lags];
            for ((product, energy), &partner) in self.product[1..]
                .iter_mut()
                .zip(&mut self.energy[1..])
                .zip(partners)
            {
                *product -= old * partner;
                *energy -= old * old + partner * partner;
            }
        } else {
            self.filled += 1;
        }
        self.ring[self.at] = sample;
        self.ring[self.at + self.window] = sample;
        self.at = (self.at + 1) % self.window;
        let newest = self.at + self.window - 1;
        let pairs = lags.min(self.filled - 1);
        let partners = self.ring[newest - pairs..newest].iter().rev();
        for ((product, energy), &partner) in self.product[1..]
            .iter_mut()
            .zip(&mut self.energy[1..])
            .zip(partners)
        {
            *product += sample * partner;
            *energy += sample * sample + partner * partner;
        }
    }

    /// Shortest strong period, in decimated samples, and its clarity.
    fn period(&mut self, longest: usize) -> Option<(f64, f64)> {
        let longest = longest.min(self.normalized.len() - 2);
        for lag in 1..=longest + 1 {
            let energy = self.energy[lag];
            self.normalized[lag] = if energy > 0.0 {
                2.0 * self.product[lag] / energy
            } else {
                0.0
            };
        }
        let n = &self.normalized;
        // The lobe around zero lag is not a period.
        let first = (1..=longest).find(|&lag| n[lag] <= 0.0)?;
        let peaks = || {
            (first..=longest).filter_map(move |lag| {
                let (before, here, after) = (n[lag - 1], n[lag], n[lag + 1]);
                if here <= 0.0 || here <= before || here < after {
                    return None;
                }
                let curve = before - 2.0 * here + after;
                let offset = if curve < 0.0 {
                    (0.5 * (before - after) / curve).clamp(-0.5, 0.5)
                } else {
                    0.0
                };
                let height = here - 0.25 * (before - after) * offset;
                Some((lag as f64 + offset, height))
            })
        };
        let highest = peaks().map(|(_, height)| height).reduce(f64::max)?;
        peaks()
            .find(|&(_, height)| height >= 0.93 * highest)
            .map(|(period, height)| (period, height.min(1.0)))
    }
}

/// Candidate filtering between raw estimates and the reported pitch.
#[derive(Default)]
struct Lock {
    recent: [f64; 3],
    count: usize,
    next: usize,
    reading: Option<(f64, f64)>,
    /// First candidate of an entry, or of a jump away from the locked pitch.
    pending: Option<f64>,
    misses: u8,
}

fn cents(a: f64, b: f64) -> f64 {
    1200.0 * (a / b).log2().abs()
}

impl Lock {
    fn update(&mut self, candidate: Option<(f64, f64)>) -> Option<(f64, f64)> {
        let Some((hz, confidence)) = candidate else {
            self.pending = None;
            self.misses = self.misses.saturating_add(1);
            if self.misses >= 2 {
                *self = Self::default();
            }
            return self.reading;
        };
        self.misses = 0;
        match self.reading {
            None => match self.pending.replace(hz) {
                Some(first) if cents(hz, first) < 700.0 => self.enter(first, hz, confidence),
                _ => {}
            },
            Some((locked, _)) if cents(hz, locked) >= 700.0 => match self.pending.replace(hz) {
                Some(first) if cents(hz, first) <= 50.0 => self.enter(first, hz, confidence),
                _ => {}
            },
            Some(_) => {
                self.pending = None;
                self.recent[self.next] = hz;
                self.next = (self.next + 1) % 3;
                self.count = (self.count + 1).min(3);
                let [a, b, c] = self.recent;
                let median = if self.count < 3 {
                    hz
                } else {
                    a.max(b).min(a.min(b).max(c))
                };
                self.reading = Some((median, confidence));
            }
        }
        self.reading
    }

    fn enter(&mut self, first: f64, hz: f64, confidence: f64) {
        self.recent = [first, hz, 0.0];
        self.count = 2;
        self.next = 2;
        self.pending = None;
        self.reading = Some((hz, confidence));
    }
}

/// Mono pitch detector fed one stereo frame at a time; never allocates after `new`.
pub(super) struct Tracker {
    rate: f64,
    hop: usize,
    since_update: usize,

    dc_pole: f64,
    dc: [[f64; 2]; 2],

    /// Squares of `[left, right, mid]` over the analysis window.
    squares: Vec<[f64; 3]>,
    square_at: usize,
    valid: usize,
    short: usize,
    long_sum: [f64; 3],
    short_sum: [f64; 3],
    source: Source,

    taps: [f64; TAPS],
    /// Low-pass history stored twice so that it is contiguous.
    history: [f64; TAPS * 2],
    history_at: usize,
    phase: usize,

    correlation: Correlation,
    lock: Lock,
}

impl Tracker {
    pub(super) fn new(rate: u32) -> Self {
        let rate = f64::from(rate);
        let window = (0.032 * rate).round() as usize;
        let decimated = rate / DECIMATION as f64;
        let lags = (decimated / LOWEST_HZ).ceil() as usize + 1;
        let cutoff = 2.0 * 4000.0 / rate;
        let mut taps = [0.0; TAPS];
        for (index, tap) in taps.iter_mut().enumerate() {
            let x = PI * cutoff * (index as f64 - (TAPS / 2) as f64);
            let sinc = if x == 0.0 { 1.0 } else { x.sin() / x };
            let hann = 0.5 - 0.5 * (TAU * (index + 1) as f64 / (TAPS + 1) as f64).cos();
            *tap = sinc * hann;
        }
        let gain: f64 = taps.iter().sum();
        taps.iter_mut().for_each(|tap| *tap /= gain);
        Self {
            rate,
            hop: (0.002 * rate).round() as usize,
            since_update: 0,
            dc_pole: (-TAU * 40.0 / rate).exp(),
            dc: [[0.0; 2]; 2],
            squares: vec![[0.0; 3]; window],
            square_at: 0,
            valid: 0,
            short: (0.008 * rate).round() as usize,
            long_sum: [0.0; 3],
            short_sum: [0.0; 3],
            source: Source::Mid,
            taps,
            history: [0.0; TAPS * 2],
            history_at: 0,
            phase: 0,
            correlation: Correlation::new(
                (window as f64 / DECIMATION as f64).round() as usize,
                lags,
            ),
            lock: Lock::default(),
        }
    }

    pub(super) fn reset(&mut self) {
        self.since_update = 0;
        self.dc = [[0.0; 2]; 2];
        self.valid = 0;
        self.square_at = 0;
        self.long_sum = [0.0; 3];
        self.short_sum = [0.0; 3];
        self.source = Source::Mid;
        self.phase = 0;
        self.invalidate();
    }

    /// Drops everything derived from the selected detection signal.
    fn invalidate(&mut self) {
        self.history = [0.0; TAPS * 2];
        self.history_at = 0;
        self.correlation.reset();
        self.lock = Lock::default();
    }

    /// Returns `Some` every 2 ms; the inner value is the locked `(hz, confidence)`.
    pub(super) fn push(&mut self, frame: [f32; 2], c: &Controls) -> Option<Option<(f64, f64)>> {
        let mut side = [0.0; 2];
        for ((out, state), sample) in side.iter_mut().zip(&mut self.dc).zip(frame) {
            let input = if sample.is_finite() {
                f64::from(sample)
            } else {
                0.0
            };
            let [last_in, last_out] = *state;
            let mut output = input - last_in + self.dc_pole * last_out;
            if output.abs() < 1e-20 {
                output = 0.0;
            }
            *state = [input, output];
            *out = output;
        }
        let [left, right] = side;
        let mid = 0.5 * (left + right);
        self.measure([left * left, right * right, mid * mid]);

        let selected = match self.source {
            Source::Left => left,
            Source::Right => right,
            Source::Mid => mid,
        };
        self.history[self.history_at] = selected;
        self.history[self.history_at + TAPS] = selected;
        self.history_at = (self.history_at + 1) % TAPS;
        self.phase += 1;
        if self.phase == DECIMATION {
            self.phase = 0;
            let filtered = self.history[self.history_at..self.history_at + TAPS]
                .iter()
                .zip(&self.taps)
                .map(|(sample, tap)| sample * tap)
                .sum();
            self.correlation.push(filtered);
        }

        self.since_update += 1;
        if self.since_update < self.hop {
            return None;
        }
        self.since_update = 0;
        Some(self.update(c))
    }

    fn measure(&mut self, squares: [f64; 3]) {
        let length = self.squares.len();
        let leaving_long = if self.valid == length {
            self.squares[self.square_at]
        } else {
            [0.; 3]
        };
        let leaving_short = if self.valid >= self.short {
            self.squares[(self.square_at + length - self.short) % length]
        } else {
            [0.; 3]
        };
        self.valid = (self.valid + 1).min(length);
        for channel in 0..3 {
            self.long_sum[channel] += squares[channel] - leaving_long[channel];
            self.short_sum[channel] += squares[channel] - leaving_short[channel];
        }
        self.squares[self.square_at] = squares;
        self.square_at = (self.square_at + 1) % length;
    }

    fn update(&mut self, c: &Controls) -> Option<(f64, f64)> {
        let length = self.squares.len() as f64;
        let energy = self.long_sum.map(|sum| sum / length);
        if energy[0].max(energy[1]) >= SILENCE {
            let source = self.source.choose(energy);
            if source != self.source {
                self.source = source;
                self.invalidate();
                return None;
            }
        }
        let channel = match self.source {
            Source::Left => 0,
            Source::Right => 1,
            Source::Mid => 2,
        };
        if self.short_sum[channel] / (self.short as f64) < SILENCE {
            self.lock = Lock::default();
            return None;
        }
        let decimated = self.rate / DECIMATION as f64;
        let candidate =
            if energy[channel] < SILENCE || self.correlation.filled < self.correlation.window {
                None
            } else {
                self.correlation
                    .period((decimated / c.min_hz).ceil() as usize)
                    .map(|(period, clarity)| (decimated / period, clarity))
                    .filter(|&(hz, clarity)| {
                        (c.min_hz..=c.max_hz).contains(&hz) && clarity >= 0.94 - 0.002 * c.tracking
                    })
            };
        self.lock.update(candidate)
    }
}
