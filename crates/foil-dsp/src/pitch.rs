//! Causal pitch-synchronous overlap-add for a single singer. Both channels share one clock.
use control::Expression;
use std::f64::consts::PI;
use track::Tracker;
mod control;
#[cfg(test)]
mod modulation;
#[cfg(test)]
mod tests;
mod track;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PitchError {
    #[error("Pitch correction requires 44100 or 48000 Hz")]
    Rate,
    #[error("Invalid pitch controls or scale")]
    Controls,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VibratoShape {
    Off,
    Sine,
    Saw,
    Square,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vibrato {
    pub shape: VibratoShape,
    pub rate_hz: f64,
    pub delay_ms: f64,
    pub onset_ms: f64,
    pub variation: f64,
    pub pitch_cents: f64,
    pub amplitude_percent: f64,
    pub formant_percent: f64,
}
impl Default for Vibrato {
    fn default() -> Self {
        Self {
            shape: VibratoShape::Off,
            rate_hz: 5.5,
            delay_ms: 350.,
            onset_ms: 250.,
            variation: 0.,
            pitch_cents: 25.,
            amplitude_percent: 0.,
            formant_percent: 0.,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Controls {
    pub enabled: bool,
    pub targets: u16,
    pub bypass: u16,
    pub min_hz: f64,
    pub max_hz: f64,
    pub tracking: f64,
    pub reference_hz: f64,
    pub retune_ms: f64,
    pub amount: f64,
    pub flex: f64,
    pub humanize: f64,
    pub preserve_formants: bool,
    pub throat_percent: f64,
    pub natural_vibrato: f64,
    pub ignore_vibrato: bool,
    pub vibrato: Vibrato,
}
impl Default for Controls {
    fn default() -> Self {
        Self {
            enabled: true,
            targets: 4095,
            bypass: 0,
            min_hz: 65.,
            max_hz: 1100.,
            tracking: 50.,
            reference_hz: 440.,
            retune_ms: 0.,
            amount: 100.,
            flex: 0.,
            humanize: 0.,
            preserve_formants: true,
            throat_percent: 100.,
            natural_vibrato: 0.,
            ignore_vibrato: false,
            vibrato: Vibrato::default(),
        }
    }
}
impl Controls {
    fn valid(self) -> bool {
        let v = self.vibrato;
        self.targets != 0
            && self.targets & self.bypass == 0
            && (self.targets | self.bypass) <= 4095
            && self.min_hz >= 65.
            && self.min_hz < self.max_hz
            && self.max_hz <= 1100.
            && (400.0..=480.).contains(&self.reference_hz)
            && (0.0..=400.).contains(&self.retune_ms)
            && (80.0..=125.).contains(&self.throat_percent)
            && (1.0..=12.).contains(&v.rate_hz)
            && [v.delay_ms, v.onset_ms]
                .into_iter()
                .all(|x| (0.0..=2000.).contains(&x))
            && (0.0..=50.).contains(&v.amplitude_percent)
            && (0.0..=20.).contains(&v.formant_percent)
            && [
                self.tracking,
                self.amount,
                self.flex,
                self.humanize,
                self.natural_vibrato.abs(),
                v.variation,
                v.pitch_cents,
            ]
            .into_iter()
            .all(|x| (0.0..=100.).contains(&x))
    }
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    pub hz: f64,
    pub target: i32,
    pub cents: f64,
    pub confidence: f64,
    pub bypassed: bool,
}

const RING: usize = 4096;
const PHASES: usize = 256;
const TAPS: usize = 16;
type Frame = [f32; 2];
struct History {
    frames: Box<[Frame]>,
    n: usize,
    filters: Vec<[f32; TAPS]>,
}
impl History {
    fn new() -> Self {
        let mut frames = Vec::with_capacity(RING);
        frames.resize(RING, [0.; 2]);
        let mut filters = Vec::with_capacity(16 * PHASES);
        for band in 0..16 {
            let speed = 1. + band as f64 / 30.;
            for phase in 0..PHASES {
                let kernel: [f64; TAPS] = std::array::from_fn(|i| {
                    let x = i as f64 - 7. - phase as f64 / PHASES as f64;
                    let w = PI * x / speed;
                    (if w == 0. { 1. } else { w.sin() / w }) * (1. + (PI * x / 8.).cos())
                });
                let sum = kernel.iter().sum::<f64>();
                filters.push(kernel.map(|v| (v / sum) as f32));
            }
        }
        Self {
            frames: frames.into_boxed_slice(),
            n: 0,
            filters,
        }
    }
    fn read(&self, position: f64, band: usize) -> Option<Frame> {
        let base = position.floor();
        if base < 7.
            || base + 8. > self.n as f64
            || base - 7. < self.n.saturating_sub(RING - 1) as f64
        {
            return None;
        }
        let phase = ((position - base) * PHASES as f64) as usize;
        let mut out = [0.; 2];
        for (i, &weight) in self.filters[band * PHASES + phase].iter().enumerate() {
            let sample = self.frames[(base as usize - 7 + i) & (RING - 1)];
            out[0] += sample[0] * weight;
            out[1] += sample[1] * weight;
        }
        Some(out)
    }
}
#[derive(Default, Clone, Copy)]
struct Grain {
    index: Option<i64>,
    center: f64,
    span: f64,
    band: usize,
}
#[derive(Default)]
struct Voice {
    phi: f64,
    q: f64,
    grains: [Grain; 2],
    values: [f64; 4],
    delta: [f64; 4],
    remaining: usize,
}
impl Voice {
    fn point(&mut self, values: [f64; 4], samples: usize) {
        if self.values[0] == 0. {
            self.values = values;
        }
        self.delta = std::array::from_fn(|i| (values[i] - self.values[i]) / samples as f64);
        self.remaining = samples;
    }
    fn render(&mut self, history: &History, x: f64) -> Option<Frame> {
        if self.remaining > 0 {
            self.remaining -= 1;
            for (value, d) in self.values.iter_mut().zip(self.delta) {
                *value += d;
            }
        }
        let [period, ratio, speed, amp] = self.values;
        let k = self.q.floor() as i64;
        let t = self.q - k as f64;
        let right = 0.5 - 0.5 * (PI * t).cos();
        let mut out = [0.; 2];
        for (index, z, weight) in [(k, t, 1. - right), (k + 1, t - 1., right)] {
            let g = &mut self.grains[index as usize & 1];
            if g.index != Some(index) {
                let length = period / ratio;
                let mut center = x + ((self.phi - z / ratio).round() - self.phi) * period;
                // A stretched grain may overrun look-ahead even when its first tap is available.
                let furthest = if speed > 1. {
                    speed - (1. - z)
                } else {
                    z * speed
                };
                if center + length * furthest + 9. > history.n as f64 {
                    center -= period;
                }
                *g = Grain {
                    index: Some(index),
                    center,
                    span: length * speed,
                    band: ((speed - 1.) * 30.).ceil().clamp(0., 15.) as usize,
                };
            }
            let sample = history.read(g.center + z * g.span, g.band)?;
            for i in 0..2 {
                out[i] += sample[i] * (weight * amp) as f32;
            }
        }
        self.phi += 1. / period;
        self.q += ratio / period;
        Some(out)
    }
}

pub struct PitchCorrector {
    rate: f64,
    delay: usize,
    history: History,
    controls: Controls,
    tracker: Tracker,
    expression: Expression,
    reading: Option<Reading>,
    voice: Voice,
    wet: f32,
    active: bool,
    non_finite: u64,
}
impl PitchCorrector {
    pub fn new(rate_hz: u32) -> Result<Self, PitchError> {
        if !matches!(rate_hz, 44100 | 48000) {
            return Err(PitchError::Rate);
        }
        let rate = f64::from(rate_hz);
        Ok(Self {
            rate,
            delay: (rate * 0.016).round() as usize,
            history: History::new(),
            controls: Controls::default(),
            tracker: Tracker::new(rate_hz),
            expression: Expression::new(),
            reading: None,
            voice: Voice::default(),
            wet: 0.,
            active: false,
            non_finite: 0,
        })
    }
    pub fn set(&mut self, controls: Controls) -> Result<(), PitchError> {
        if !controls.valid() {
            return Err(PitchError::Controls);
        }
        if !controls.enabled
            || self.controls.min_hz != controls.min_hz
            || self.controls.max_hz != controls.max_hz
        {
            self.unlock();
            self.tracker.reset();
        }
        self.controls = controls;
        Ok(())
    }
    pub fn latency_frames(&self) -> usize {
        self.delay
    }
    pub fn reading(&self) -> Option<Reading> {
        self.reading
    }
    pub fn take_non_finite(&mut self) -> u64 {
        std::mem::take(&mut self.non_finite)
    }
    fn unlock(&mut self) {
        self.reading = None;
        self.active = false;
        self.expression.reset();
    }
    pub fn reset(&mut self) {
        self.unlock();
        self.tracker.reset();
        self.history.n = 0;
        self.voice = Voice::default();
        self.wet = 0.;
    }
    fn update(&mut self, frame: Frame) {
        let c = &self.controls;
        if !c.enabled {
            return;
        }
        let Some(candidate) = self.tracker.push(frame, c) else {
            return;
        };
        let Some((hz, confidence)) = candidate else {
            if self.reading.is_some() {
                self.unlock();
            }
            return;
        };
        let (reading, amp, resonance) = self.expression.update(hz, confidence, c);
        self.reading = Some(reading);
        self.active = !reading.bypassed
            && (reading.cents.abs() > 1e-7
                || amp != 1.
                || (c.preserve_formants && resonance != 1.));
        if self.active {
            let ratio = (reading.cents / 1200.).exp2();
            self.voice.point(
                [
                    self.rate / hz,
                    ratio,
                    if c.preserve_formants {
                        resonance
                    } else {
                        ratio
                    },
                    amp,
                ],
                (self.rate * 0.002).round() as usize,
            );
        }
    }
    pub fn process(&mut self, block: &mut [Frame]) {
        for frame in block {
            for sample in frame.iter_mut() {
                if !sample.is_finite() {
                    *sample = 0.;
                    self.non_finite += 1;
                    self.tracker.reset();
                    self.unlock();
                }
            }
            self.update(*frame);
            let h = &mut self.history;
            h.frames[h.n & (RING - 1)] = *frame;
            let dry = if h.n >= self.delay {
                h.frames[(h.n - self.delay) & (RING - 1)]
            } else {
                [0.; 2]
            };
            *frame = dry;
            if self.active || self.wet > 0. {
                let step = 1.
                    / (self.rate
                        * if self.controls.enabled && self.reading.is_none() {
                            0.003
                        } else {
                            0.010
                        }) as f32;
                self.wet = if self.active {
                    (self.wet + step).min(1.)
                } else {
                    (self.wet - step).max(0.)
                };
                if let Some(wet) = self.voice.render(h, h.n as f64 - self.delay as f64) {
                    for i in 0..2 {
                        frame[i] = dry[i] * (1. - self.wet) + wet[i] * self.wet;
                    }
                } else {
                    self.wet = 0.;
                }
                if self.wet == 0. {
                    self.voice = Voice::default();
                    self.active = false;
                }
            }
            h.n += 1;
            if !frame.iter().all(|x| x.is_finite()) {
                *frame = [0.; 2];
                self.non_finite += 1;
                self.reset();
            }
        }
    }
}
