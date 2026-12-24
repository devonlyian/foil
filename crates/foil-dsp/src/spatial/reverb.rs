//! A feedback delay network: eight modulated lines behind an all-pass diffuser on each side.

use std::f64::consts::{FRAC_1_SQRT_2, TAU};

use super::{Line, Tap, audible, mix, one_pole};
use crate::equalizer::{Band, CONTROL_FRAMES, Equalizer, Placement, Shape};

const LINES: usize = 8;
/// Lengths at 100 % size.
const LENGTHS_MS: [f32; LINES] = [31.3, 36.9, 43.5, 51.2, 60.3, 71.1, 83.8, 98.7];
/// Left, then right.
const DIFFUSERS_MS: [[f32; 4]; 2] = [[4.31, 7.13, 11.9, 17.3], [4.79, 7.57, 12.7, 16.1]];
const DIFFUSION: f32 = 0.6;
const MODULATION_MS: f32 = 0.3;
const MODULATION_HZ: f64 = 0.8;
/// The sine and cosine of each line's phase, 135° apart.
const PHASES: [(f64, f64); LINES] = [
    (0.0, 1.0),
    (FRAC_1_SQRT_2, -FRAC_1_SQRT_2),
    (-1.0, 0.0),
    (FRAC_1_SQRT_2, FRAC_1_SQRT_2),
    (0.0, -1.0),
    (-FRAC_1_SQRT_2, FRAC_1_SQRT_2),
    (1.0, 0.0),
    (-FRAC_1_SQRT_2, -FRAC_1_SQRT_2),
];
/// How much sooner than the lows the highs decay.
const HIGH_DECAY: f32 = 0.25;
/// Orthogonal, so a mono input comes out wide.
const OUTPUT_SIGNS: [[f32; LINES]; 2] = [
    [1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0],
    [1.0, -1.0, 1.0, -1.0, -1.0, 1.0, -1.0, 1.0],
];
/// Brings the level of a steady sound close to the input's.
const OUTPUT_GAIN: f32 = 0.95;
const LONGEST_PRE_DELAY_MS: f32 = 250.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReverbSettings {
    pub size_percent: f32,
    /// How long the lows take to fall by 60 dB.
    pub decay_s: f32,
    pub pre_delay_ms: f32,
    pub damping_hz: f32,
    pub low_cut_hz: f32,
    pub high_cut_hz: f32,
    pub width_percent: f32,
    pub mix_percent: f32,
}

impl Default for ReverbSettings {
    fn default() -> Self {
        Self {
            size_percent: 50.0,
            decay_s: 2.0,
            pre_delay_ms: 20.0,
            damping_hz: 6_000.0,
            low_cut_hz: 100.0,
            high_cut_hz: 12_000.0,
            width_percent: 100.0,
            mix_percent: 100.0,
        }
    }
}

struct Diffuser {
    line: Line<1>,
    frames: usize,
}

impl Diffuser {
    fn new(frames: usize) -> Self {
        Self {
            line: Line::new(frames),
            frames,
        }
    }

    #[inline]
    fn tick(&mut self, input: f32) -> f32 {
        let delayed = self.line.read(self.frames - 1, 0);
        let stored = input + DIFFUSION * delayed;
        self.line.push([stored]);
        delayed - DIFFUSION * stored
    }
}

pub struct Reverb {
    rate_hz: f32,
    settings: ReverbSettings,
    pre_delay: Line<2>,
    pre_tap: Tap<1>,
    diffusers: [[Diffuser; 4]; 2],
    tank: Line<LINES>,
    tank_tap: Tap<LINES>,
    /// Depth of the modulation in frames.
    depth: f32,
    /// Sine and cosine of the modulation and of its step per frame.
    phase: (f64, f64),
    turn: (f64, f64),
    damping: f32,
    damped: [f32; LINES],
    /// The gain of one trip through each line, for the lows and the highs.
    low: [f32; LINES],
    high: [f32; LINES],
    /// Keeps the level as the decay grows.
    norm: f32,
    cuts: Equalizer,
}

impl Reverb {
    pub fn new(rate_hz: u32) -> Self {
        let rate = rate_hz as f32;
        let frames = |ms: f32| ms * rate / 1_000.0;
        let depth = frames(MODULATION_MS);
        // The interpolation reads two frames past the longest distance.
        let longest = (frames(LENGTHS_MS[LINES - 1]) + 2.0 * depth).ceil() as usize + 2;
        let mut reverb = Self {
            rate_hz: rate,
            settings: ReverbSettings::default(),
            pre_delay: Line::new(frames(LONGEST_PRE_DELAY_MS).ceil() as usize),
            pre_tap: Tap::new(rate),
            diffusers: DIFFUSERS_MS
                .map(|side| side.map(|ms| Diffuser::new(frames(ms).round() as usize))),
            tank: Line::new(longest),
            tank_tap: Tap::new(rate),
            depth,
            phase: (0.0, 1.0),
            turn: (TAU * MODULATION_HZ / f64::from(rate_hz)).sin_cos(),
            damping: 0.0,
            damped: [0.0; LINES],
            low: [0.0; LINES],
            high: [0.0; LINES],
            norm: 0.0,
            cuts: Equalizer::new(rate_hz),
        };
        reverb.configure();
        reverb
    }

    pub fn set(&mut self, settings: ReverbSettings) {
        if self.settings != settings {
            self.settings = settings;
            self.configure();
        }
    }

    fn configure(&mut self) {
        let settings = self.settings;
        let pre_delay = settings.pre_delay_ms.clamp(0.0, LONGEST_PRE_DELAY_MS);
        self.pre_tap.set(
            [(pre_delay * self.rate_hz / 1_000.0).round()],
            self.pre_delay.valid == 0,
        );
        let scale = 0.2 + 0.8 * settings.size_percent.clamp(0.0, 100.0) / 100.0;
        let lengths = LENGTHS_MS.map(|ms| ms * scale * self.rate_hz / 1_000.0);
        self.tank_tap.set(lengths, self.tank.valid == 0);

        self.damping = one_pole(settings.damping_hz, self.rate_hz);
        // The gain over `frames` of a sound that falls by 60 dB in `seconds`.
        let gain =
            |frames: f32, seconds: f32| 10_f32.powf(-3.0 * frames / (seconds * self.rate_hz));
        self.low = lengths.map(|frames| gain(frames, settings.decay_s));
        self.high = lengths.map(|frames| gain(frames, HIGH_DECAY * settings.decay_s));
        let mean = lengths.iter().sum::<f32>() / LINES as f32;
        self.norm = (1.0 - gain(mean, settings.decay_s).powi(2)).sqrt();

        let cut = |shape, hz: f32| Band {
            shape,
            frequency: hz.into(),
            gain_db: 0.0,
            q: 1.0,
            sections: 1,
            placement: Placement::Stereo,
        };
        self.cuts
            .set_band(0, Some(cut(Shape::LowCut, settings.low_cut_hz)));
        self.cuts
            .set_band(1, Some(cut(Shape::HighCut, settings.high_cut_hz)));
    }

    pub fn process(&mut self, block: &mut [[f32; 2]]) {
        let ReverbSettings {
            width_percent,
            mix_percent,
            ..
        } = self.settings;
        let mut wet = [[0.0; 2]; CONTROL_FRAMES];
        for chunk in block.chunks_mut(CONTROL_FRAMES) {
            let wet = &mut wet[..chunk.len()];
            for (wet, &input) in wet.iter_mut().zip(chunk.iter()) {
                *wet = self.tick(input);
            }
            self.damped = self.damped.map(audible);
            self.cuts.process(wet);
            for (frame, &mut [left, right]) in chunk.iter_mut().zip(wet) {
                let mid = (left + right) / 2.0;
                let side = (left - right) / 2.0 * (width_percent / 100.0);
                *frame = [
                    mix(frame[0], mid + side, mix_percent),
                    mix(frame[1], mid - side, mix_percent),
                ];
            }
        }
    }

    #[inline]
    fn tick(&mut self, input: [f32; 2]) -> [f32; 2] {
        self.pre_delay.push(input);
        self.pre_tap.advance();
        let diffused: [f32; 2] = std::array::from_fn(|side| {
            let line = &self.pre_delay;
            let delayed = self
                .pre_tap
                .read(0, |distance| line.read(distance as usize, side));
            self.diffusers[side]
                .iter_mut()
                .fold(delayed, |sample, diffuser| diffuser.tick(sample))
        });

        self.tank_tap.advance();
        let (sine, cosine) = self.phase;
        let mut lines: [f32; LINES] = std::array::from_fn(|lane| {
            let (sin, cos) = PHASES[lane];
            let offset = self.depth * (1.0 + (sine * cos + cosine * sin) as f32);
            let heard = self
                .tank_tap
                .read(lane, |length| interpolate(&self.tank, lane, length, offset));
            self.damped[lane] += self.damping * (heard - self.damped[lane]);
            self.high[lane] * heard + (self.low[lane] - self.high[lane]) * self.damped[lane]
        });
        let (sin, cos) = self.turn;
        self.phase = (sine * cos + cosine * sin, cosine * cos - sine * sin);

        let wet = std::array::from_fn(|side| {
            let tail: f32 = lines
                .iter()
                .zip(OUTPUT_SIGNS[side])
                .map(|(line, sign)| line * sign)
                .sum();
            OUTPUT_GAIN * (tail + self.norm * diffused[side])
        });
        hadamard(&mut lines);
        for (lane, line) in lines.iter_mut().enumerate() {
            *line += 0.5 * self.norm * diffused[lane % 2];
        }
        self.tank.push(lines);
        wet
    }

    pub fn reset(&mut self) {
        self.pre_delay.reset();
        self.pre_tap.set(self.pre_tap.wanted, true);
        for diffuser in self.diffusers.iter_mut().flatten() {
            diffuser.line.reset();
        }
        self.tank.reset();
        self.tank_tap.set(self.tank_tap.wanted, true);
        self.phase = (0.0, 1.0);
        self.damped = [0.0; LINES];
        self.cuts.reset();
    }
}

/// Reads `length + offset` frames before the next one to be pushed, with a Catmull–Rom curve:
/// a straight line would dull the highs and shorten their decay.
#[inline]
fn interpolate(line: &Line<LINES>, lane: usize, length: f32, offset: f32) -> f32 {
    // Added apart, the fraction keeps its precision however long the line is.
    let whole = length.floor();
    let offset = length - whole + offset;
    let f = offset.fract();
    let back = whole as usize + offset as usize;
    let [p0, p1, p2, p3] = std::array::from_fn(|i| line.read(back - 2 + i, lane));
    p1 + 0.5
        * f
        * (p2 - p0 + f * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3 + f * (3.0 * (p1 - p2) + p3 - p0)))
}

/// An orthogonal Walsh–Hadamard transform.
#[inline]
fn hadamard(lines: &mut [f32; LINES]) {
    for half in [1, 2, 4] {
        for start in (0..LINES).step_by(2 * half) {
            for i in start..start + half {
                let (a, b) = (lines[i], lines[i + half]);
                lines[i] = a + b;
                lines[i + half] = a - b;
            }
        }
    }
    let scale = (LINES as f32).sqrt().recip();
    for line in lines {
        *line *= scale;
    }
}
