//! Note targeting and expression, advanced once per 2 ms analysis step.

use std::f64::consts::TAU;

use super::{Controls, Reading, VibratoShape};

/// Seconds between two `update` calls.
const STEP: f64 = 0.002;
const STEP_MS: f64 = STEP * 1000.0;
/// 400 ms of pitch history.
const HISTORY: usize = 200;
/// Vibrato candidates: 3.5 to 9 Hz in 0.25 Hz steps.
const RATES: usize = 23;
const LOWEST_RATE: f64 = 3.5;
const RATE_SPACING: f64 = 0.25;
/// A refit spans 20 ms so that no single call scans every candidate.
const FIT_STEPS: usize = 10;
const RATES_PER_STEP: usize = RATES.div_ceil(FIT_STEPS - 1);
const PRESENCE_STEP: f64 = STEP / 0.030;
/// A jump larger than this between two steps starts a new note.
const NEW_NOTE_CENTS: f64 = 150.0;
const HYSTERESIS_CENTS: f64 = 12.0;
const SEED: u32 = 0x9e37_79b9;

pub(super) struct Expression {
    /// `(cos, sin)` of every candidate rate at every history position.
    basis: Box<[(f64, f64)]>,
    pitch: [f64; HISTORY],
    correction: [f64; HISTORY],
    head: usize,
    len: usize,
    fit: Fit,
    vibrato: Vibration,
    presence: f64,
    applied: f64,
    target: Option<i32>,
    /// Steps the current note has been held, or `None` before it starts.
    held: Option<u32>,
    phase: f64,
    rate_offset: f64,
    depth_offset: f64,
    random: u32,
}

/// The periodic part of the sung pitch and of its correction, in cents.
#[derive(Clone, Copy, Default)]
struct Vibration {
    valid: bool,
    omega: f64,
    /// Seconds since the start of the fitted window.
    time: f64,
    pitch: (f64, f64),
    correction: (f64, f64),
}

/// A refit in progress over a snapshot of the history.
struct Fit {
    step: usize,
    len: usize,
    pitch: [f64; HISTORY],
    correction: [f64; HISTORY],
    energy: f64,
    best: Option<Candidate>,
}

#[derive(Clone, Copy)]
struct Candidate {
    rate: usize,
    cos: f64,
    sin: f64,
    explained: f64,
}

impl Expression {
    pub(super) fn new() -> Self {
        let basis = (0..RATES)
            .flat_map(|rate| {
                let omega = TAU * frequency(rate);
                (0..HISTORY).map(move |index| {
                    let (sin, cos) = (omega * index as f64 * STEP).sin_cos();
                    (cos, sin)
                })
            })
            .collect();
        Self {
            basis,
            pitch: [0.0; HISTORY],
            correction: [0.0; HISTORY],
            head: 0,
            len: 0,
            fit: Fit {
                step: 0,
                len: 0,
                pitch: [0.0; HISTORY],
                correction: [0.0; HISTORY],
                energy: 0.0,
                best: None,
            },
            vibrato: Vibration::default(),
            presence: 0.0,
            applied: 0.0,
            target: None,
            held: None,
            phase: 0.0,
            rate_offset: 0.0,
            depth_offset: 0.0,
            random: SEED,
        }
    }

    /// Forgets the voice; called when pitch lock is lost.
    pub(super) fn reset(&mut self) {
        self.cut_history();
        self.applied = 0.0;
        self.target = None;
        self.random = SEED;
    }

    /// Returns the reading, the amplitude factor and the resonance factor. The
    /// resonance factor only applies while formants are preserved.
    pub(super) fn update(&mut self, hz: f64, confidence: f64, c: &Controls) -> (Reading, f64, f64) {
        let midi = 69.0 + 12.0 * (hz / c.reference_hz).log2();
        let cents = 100.0 * midi;
        if self.len > 0 {
            let last = self.pitch[(self.head + HISTORY - 1) % HISTORY];
            if (cents - last).abs() > NEW_NOTE_CENTS {
                self.cut_history();
            }
        }
        self.pitch[self.head] = cents;

        self.vibrato.time += STEP;
        self.presence = if self.vibrato.valid {
            (self.presence + PRESENCE_STEP).min(1.0)
        } else {
            (self.presence - PRESENCE_STEP).max(0.0)
        };
        let (sin, cos) = (self.vibrato.omega * self.vibrato.time).sin_cos();
        let periodic = |(a, b): (f64, f64)| self.presence * (a * cos + b * sin);
        let sung = periodic(self.vibrato.pitch);
        let corrected = periodic(self.vibrato.correction);

        let base = if c.ignore_vibrato {
            midi - sung / 100.0
        } else {
            midi
        };
        let nearest = base.round() as i32;
        let chosen = if has_note(c.bypass, nearest) {
            None
        } else {
            self.choose(base, c.targets & !c.bypass)
        };
        let Some(target) = chosen else {
            self.applied = 0.0;
            self.held = None;
            self.advance(0.0);
            let reading = Reading {
                hz,
                target: nearest,
                cents: 0.0,
                confidence,
                bypassed: true,
            };
            return (reading, 1.0, 1.0);
        };

        let held = match self.held {
            Some(held) if self.target == Some(target) => held.saturating_add(1),
            _ => {
                self.phase = 0.0;
                self.rate_offset = self.draw();
                self.depth_offset = self.draw();
                0
            }
        };
        self.held = Some(held);
        self.target = Some(target);
        let held_ms = f64::from(held) * STEP_MS;

        let error = 100.0 * (f64::from(target) - midi);
        let goal = error * c.amount / 100.0 * flex_weight(error.abs(), c.flex);
        let sustained = ((held_ms - 150.0) / 200.0).clamp(0.0, 1.0);
        let tau = c.retune_ms + 150.0 * c.humanize / 100.0 * sustained;
        if tau > 0.0 {
            self.applied += (goal - self.applied) * -(-STEP_MS / tau).exp_m1();
        } else {
            self.applied = goal;
        }

        let natural = c.natural_vibrato / 100.0;
        let natural = if natural < 0.0 {
            natural * (sung + corrected)
        } else {
            natural * sung
        };
        let (pitch, amplitude, formant) = self.generate(held_ms, c);
        let shift = (self.applied + natural + pitch).clamp(-600.0, 600.0);
        self.advance(self.applied);

        let resonance = if c.preserve_formants {
            100.0 / c.throat_percent * (1.0 + formant)
        } else {
            1.0
        };
        let reading = Reading {
            hz,
            target,
            cents: shift,
            confidence,
            bypassed: false,
        };
        (reading, 1.0 + amplitude, resonance)
    }

    fn cut_history(&mut self) {
        self.head = 0;
        self.len = 0;
        self.fit.step = 0;
        self.vibrato = Vibration::default();
        self.presence = 0.0;
        self.held = None;
    }

    /// The nearest allowed note, keeping the previous one unless another is
    /// clearly closer.
    fn choose(&self, base: f64, allowed: u16) -> Option<i32> {
        let below = base.floor() as i32;
        let above = base.ceil() as i32;
        let low = (0..12)
            .map(|step| below - step)
            .find(|&note| has_note(allowed, note));
        let high = (0..12)
            .map(|step| above + step)
            .find(|&note| has_note(allowed, note));
        let distance = |note: i32| (base - f64::from(note)).abs();
        let (low, high) = (low?, high?);
        let nearest = if distance(high) < distance(low) {
            high
        } else {
            low
        };
        match self.target {
            Some(previous)
                if has_note(allowed, previous)
                    && distance(previous) - distance(nearest) < HYSTERESIS_CENTS / 100.0 =>
            {
                Some(previous)
            }
            _ => Some(nearest),
        }
    }

    /// Uniform in `-1.0..=1.0`.
    fn draw(&mut self) -> f64 {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 17;
        self.random ^= self.random << 5;
        f64::from(self.random) / f64::from(u32::MAX) * 2.0 - 1.0
    }

    /// Generated vibrato as pitch cents, amplitude ratio and resonance ratio.
    fn generate(&mut self, held_ms: f64, c: &Controls) -> (f64, f64, f64) {
        let v = &c.vibrato;
        let spread = v.variation / 100.0 * 0.1;
        let rate = (v.rate_hz * (1.0 + self.rate_offset * spread)).clamp(1.0, 12.0);
        let phase = self.phase;
        let width = rate * STEP;
        self.phase = (phase + width).fract();

        let wave = match v.shape {
            VibratoShape::Off => return (0.0, 0.0, 0.0),
            VibratoShape::Sine => (TAU * phase).sin(),
            VibratoShape::Saw if phase < width => 1.0 + (2.0 * width - 2.0) * phase / width,
            VibratoShape::Saw => 2.0 * phase - 1.0,
            VibratoShape::Square if phase < width => 2.0 * phase / width - 1.0,
            VibratoShape::Square if phase < 0.5 => 1.0,
            VibratoShape::Square if phase < 0.5 + width => 1.0 - 2.0 * (phase - 0.5) / width,
            VibratoShape::Square => -1.0,
        };
        let since = held_ms - v.delay_ms;
        let onset = if since < 0.0 {
            0.0
        } else if v.onset_ms > 0.0 {
            (since / v.onset_ms).min(1.0)
        } else {
            1.0
        };
        let level = wave * onset;
        let depth = 1.0 + self.depth_offset * spread;
        (
            level * (v.pitch_cents * depth).min(100.0),
            level * (v.amplitude_percent * depth).min(50.0) / 100.0,
            level * (v.formant_percent * depth).min(20.0) / 100.0,
        )
    }

    /// Records this step's correction and performs its share of the refit.
    fn advance(&mut self, correction: f64) {
        self.correction[self.head] = correction;
        self.head = (self.head + 1) % HISTORY;
        self.len = (self.len + 1).min(HISTORY);

        let fit = &mut self.fit;
        if fit.step == 0 {
            let len = self.len;
            let start = (self.head + HISTORY - len) % HISTORY;
            for index in 0..len {
                let at = (start + index) % HISTORY;
                fit.pitch[index] = self.pitch[at];
                fit.correction[index] = self.correction[at];
            }
            fit.len = len;
            fit.energy = detrend(&mut fit.pitch[..len]);
            detrend(&mut fit.correction[..len]);
            fit.best = None;
        }
        if fit.step < FIT_STEPS - 1 {
            let first = fit.step * RATES_PER_STEP;
            for rate in first..(first + RATES_PER_STEP).min(RATES) {
                // At least one and a half cycles must be in view.
                if fit.len as f64 * STEP * frequency(rate) < 1.5 {
                    continue;
                }
                let basis = &self.basis[rate * HISTORY..][..fit.len];
                let found = solve(rate, basis, &fit.pitch[..fit.len]);
                if fit.best.is_none_or(|best| found.explained > best.explained) {
                    fit.best = Some(found);
                }
            }
            fit.step += 1;
            return;
        }
        fit.step = 0;
        let accepted = fit.best.filter(|best| {
            let amplitude = best.cos.hypot(best.sin);
            fit.energy > 0.0
                && best.explained >= 0.6 * fit.energy
                && (5.0..=120.0).contains(&amplitude)
        });
        match accepted {
            Some(best) => {
                let basis = &self.basis[best.rate * HISTORY..][..fit.len];
                let correction = solve(best.rate, basis, &fit.correction[..fit.len]);
                self.vibrato = Vibration {
                    valid: true,
                    omega: TAU * frequency(best.rate),
                    time: (fit.len - 1 + FIT_STEPS - 1) as f64 * STEP,
                    pitch: (best.cos, best.sin),
                    correction: (correction.cos, correction.sin),
                };
            }
            // The last accepted wave keeps running while it fades out.
            None => self.vibrato.valid = false,
        }
    }
}

fn frequency(rate: usize) -> f64 {
    LOWEST_RATE + RATE_SPACING * rate as f64
}

fn has_note(mask: u16, note: i32) -> bool {
    mask & (1 << note.rem_euclid(12)) != 0
}

fn flex_weight(error: f64, flex: f64) -> f64 {
    if flex <= 0.0 {
        return 1.0;
    }
    let x = ((error - (100.0 - 0.8 * flex)) / 20.0).clamp(0.0, 1.0);
    1.0 - x * x * (3.0 - 2.0 * x)
}

/// Removes the least-squares line and returns the remaining energy.
fn detrend(values: &mut [f64]) -> f64 {
    let n = values.len() as f64;
    let middle = (n - 1.0) / 2.0;
    let (mut sum, mut moment) = (0.0, 0.0);
    for (index, value) in values.iter().enumerate() {
        sum += value;
        moment += (index as f64 - middle) * value;
    }
    let spread = n * (n * n - 1.0) / 12.0;
    let slope = if spread > 0.0 { moment / spread } else { 0.0 };
    let mean = sum / n;
    let mut energy = 0.0;
    for (index, value) in values.iter_mut().enumerate() {
        *value -= mean + slope * (index as f64 - middle);
        energy += *value * *value;
    }
    energy
}

/// Fits one sinusoid to a detrended signal. The basis is detrended alongside it,
/// so a partial cycle does not bias the amplitude or phase.
fn solve(rate: usize, basis: &[(f64, f64)], signal: &[f64]) -> Candidate {
    let n = signal.len() as f64;
    let middle = (n - 1.0) / 2.0;
    let spread = n * (n * n - 1.0) / 12.0;
    let [
        mut c,
        mut s,
        mut tc,
        mut ts,
        mut cc,
        mut ss,
        mut cs,
        mut cy,
        mut sy,
    ] = [0.0; 9];
    for (index, (&(cos, sin), &value)) in basis.iter().zip(signal).enumerate() {
        let t = index as f64 - middle;
        c += cos;
        s += sin;
        tc += t * cos;
        ts += t * sin;
        cc += cos * cos;
        ss += sin * sin;
        cs += cos * sin;
        cy += cos * value;
        sy += sin * value;
    }
    cc -= c * c / n + tc * tc / spread;
    ss -= s * s / n + ts * ts / spread;
    cs -= c * s / n + tc * ts / spread;
    let determinant = cc * ss - cs * cs;
    let (cos, sin) = if determinant > 1e-9 {
        (
            (cy * ss - sy * cs) / determinant,
            (sy * cc - cy * cs) / determinant,
        )
    } else {
        (0.0, 0.0)
    };
    Candidate {
        rate,
        cos,
        sin,
        explained: cos * cy + sin * sy,
    }
}

#[cfg(test)]
mod tests {
    use super::super::Vibrato;
    use super::*;

    fn hz(midi: f64) -> f64 {
        440.0 * ((midi - 69.0) / 12.0).exp2()
    }

    /// Sung MIDI pitch over `seconds` of a sine vibrato around `note`.
    fn wobble(note: f64, cents: f64, rate: f64, seconds: f64) -> impl Iterator<Item = f64> {
        (0..(seconds / STEP) as usize)
            .map(move |i| note + cents / 100.0 * (TAU * rate * i as f64 * STEP).sin())
    }

    /// Output cents relative to `note` after the first second.
    fn swing(note: f64, sung: impl Iterator<Item = f64>, c: &Controls) -> f64 {
        let mut expression = Expression::new();
        let (mut low, mut high) = (f64::MAX, f64::MIN);
        for (i, midi) in sung.enumerate() {
            let (reading, ..) = expression.update(hz(midi), 1.0, c);
            if i >= 500 {
                let out = 100.0 * (midi - note) + reading.cents;
                low = low.min(out);
                high = high.max(out);
            }
        }
        high - low
    }

    fn generated(shape: VibratoShape, variation: f64) -> Controls {
        Controls {
            vibrato: Vibrato {
                shape,
                rate_hz: 5.0,
                delay_ms: 300.0,
                onset_ms: 200.0,
                variation,
                pitch_cents: 30.0,
                amplitude_percent: 0.0,
                formant_percent: 0.0,
            },
            ..Controls::default()
        }
    }

    fn shifts(expression: &mut Expression, c: &Controls) -> Vec<f64> {
        (0..1000)
            .map(|_| expression.update(220.0, 1.0, c).0.cents)
            .collect()
    }

    #[test]
    fn targets_keep_hysteresis_and_respect_removed_and_bypassed_notes() {
        let mut expression = Expression::new();
        let mut c = Controls::default();
        let mut target = |midi: f64, c: &Controls| expression.update(hz(midi), 1.0, c).0.target;
        assert_eq!(target(69.0, &c), 69);
        assert_eq!(target(69.55, &c), 69);
        assert_eq!(target(69.57, &c), 70);
        c.targets = 0xfff & !(1 << 10);
        assert_eq!(target(69.57, &c), 69);

        c.bypass = 1 << 9;
        let reading = expression.update(hz(69.2), 1.0, &c).0;
        assert!(reading.bypassed);
        assert_eq!(reading.cents, 0.0);
    }

    #[test]
    fn flex_releases_distant_pitch_and_humanize_slows_only_long_notes() {
        let mut c = Controls {
            flex: 50.0,
            targets: 1 << 9,
            ..Controls::default()
        };
        let first = |midi: f64, c: &Controls| Expression::new().update(hz(midi), 1.0, c).0.cents;
        assert!((first(69.4, &c) + 40.0).abs() < 1e-6);
        assert!((first(69.7, &c) + 35.0).abs() < 1e-6);
        assert_eq!(first(70.0, &c), 0.0);

        c.flex = 0.0;
        c.humanize = 100.0;
        let mut expression = Expression::new();
        for _ in 0..50 {
            expression.update(hz(69.0), 1.0, &c);
        }
        assert!((expression.update(hz(69.2), 1.0, &c).0.cents + 20.0).abs() < 1e-6);
        for _ in 0..200 {
            expression.update(hz(69.0), 1.0, &c);
        }
        let step = expression.update(hz(69.2), 1.0, &c).0.cents;
        assert!(step < 0.0 && step > -1.0, "{step}");
    }

    #[test]
    fn natural_vibrato_scales_only_existing_movement() {
        let mut c = Controls {
            retune_ms: 35.0,
            amount: 85.0,
            ..Controls::default()
        };
        let mut widths = [0.0; 3];
        for (width, natural) in widths.iter_mut().zip([-100.0, 0.0, 100.0]) {
            c.natural_vibrato = natural;
            *width = swing(57.0, wobble(57.0, 35.0, 5.5, 2.0), &c);
            assert!(swing(57.0, wobble(57.2, 0.0, 5.5, 2.0), &c) < 0.01);
        }
        let [less, neutral, more] = widths;
        assert!(less < 0.5 * neutral && neutral + 30.0 < more, "{widths:?}");
    }

    #[test]
    fn ignoring_vibrato_stops_target_alternation() {
        let flips = |ignore_vibrato| {
            let c = Controls {
                ignore_vibrato,
                ..Controls::default()
            };
            let mut expression = Expression::new();
            let targets: Vec<_> = wobble(57.0, 70.0, 5.5, 2.0)
                .map(|midi| expression.update(hz(midi), 1.0, &c).0.target)
                .collect();
            targets[500..].windows(2).filter(|w| w[0] != w[1]).count()
        };
        assert!(flips(false) > 10);
        assert_eq!(flips(true), 0);
    }

    #[test]
    fn generated_vibrato_waits_rises_and_repeats_after_reset() {
        let c = generated(VibratoShape::Sine, 0.0);
        let mut expression = Expression::new();
        let out = shifts(&mut expression, &c);
        let base = out[0];
        assert!(out[..150].iter().all(|&v| (v - base).abs() < 1e-9));
        let peak = |range: std::ops::Range<usize>| {
            out[range]
                .iter()
                .fold(0.0_f64, |peak, v| peak.max((v - base).abs()))
        };
        assert!(peak(150..200) < 16.0);
        assert!((peak(300..1000) - 30.0).abs() < 0.1);
        for i in 300..900 {
            assert!((out[i] - out[i + 100]).abs() < 0.01);
        }

        for shape in [VibratoShape::Saw, VibratoShape::Square] {
            let c = generated(shape, 100.0);
            expression.reset();
            let first = shifts(&mut expression, &c);
            expression.reset();
            assert_eq!(first, shifts(&mut expression, &c));
            let top = first[300..]
                .iter()
                .fold(0.0_f64, |top, v| top.max((v - base).abs()));
            assert!((26.0..=33.01).contains(&top), "{top}");
        }
    }
}
