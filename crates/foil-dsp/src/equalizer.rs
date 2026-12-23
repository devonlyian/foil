//! Stereo equalizer with per-band channel placement: serial and zero latency, or linear phase.

mod analog;
mod design;
mod dynamic;
mod linear;
#[cfg(test)]
mod tests;

pub use analog::analog_db;
use design::{Coefficients, design};
pub use design::{response, response_db};
pub use dynamic::{DynamicEqualizer, Dynamics};
pub use linear::{LinearPhase, linear_latency};
use rustfft::num_complex::Complex64;
use std::f64::consts::FRAC_1_SQRT_2;

pub const BANDS: usize = 24;
pub const CONTROL_FRAMES: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Bell,
    LowShelf,
    HighShelf,
    LowCut,
    HighCut,
    Notch,
    BandPass,
    Tilt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    Stereo,
    Left,
    Right,
    Mid,
    Side,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Band {
    pub shape: Shape,
    pub frequency: f64,
    pub gain_db: f64,
    pub q: f64,
    /// Number of second-order sections for low and high cuts (1–8).
    pub sections: u8,
    pub placement: Placement,
}

/// The stereo transfer matrix at one frequency of filters applied one after another. Filters at
/// different placements do not commute, so they are appended in the order the audio meets them.
#[derive(Clone, Copy, Debug)]
pub struct Transfer {
    /// The left and right output for a unit left input, then for a unit right input.
    columns: [[Complex64; 2]; 2],
}

impl Transfer {
    pub const IDENTITY: Self = Self {
        columns: [
            [Complex64::new(1.0, 0.0), Complex64::new(0.0, 0.0)],
            [Complex64::new(0.0, 0.0), Complex64::new(1.0, 0.0)],
        ],
    };

    /// Appends a filter with `response` on the channels `placement` names.
    pub fn then(&mut self, placement: Placement, response: Complex64) {
        for [left, right] in &mut self.columns {
            match placement {
                Placement::Stereo => {
                    *left *= response;
                    *right *= response;
                }
                Placement::Left => *left *= response,
                Placement::Right => *right *= response,
                Placement::Mid | Placement::Side => {
                    let sign = if placement == Placement::Mid {
                        1.0
                    } else {
                        -1.0
                    };
                    let delta = (response - 1.0) * 0.5 * (*left + *right * sign);
                    *left += delta;
                    *right += delta * sign;
                }
            }
        }
    }

    /// The gain in dB, over both outputs, of a signal that is only on `input`. `Stereo` answers
    /// for the left channel, which speaks for both when every filter is stereo.
    pub fn gain_db(&self, input: Placement) -> f64 {
        let [left, right] = self.columns;
        let mixed = |sign: f64| [0, 1].map(|out| (left[out] + right[out] * sign) * FRAC_1_SQRT_2);
        let output = match input {
            Placement::Stereo | Placement::Left => left,
            Placement::Right => right,
            Placement::Mid => mixed(1.0),
            Placement::Side => mixed(-1.0),
        };
        let power: f64 = output.iter().map(Complex64::norm_sqr).sum();
        10.0 * power.max(1e-30).log10()
    }
}

#[derive(Default, Clone, Copy)]
struct Section {
    a1: f64,
    a2: f64,
    a3: f64,
    direct: f64,
    band: f64,
    low: f64,
    s1: [f64; 2],
    s2: [f64; 2],
}

impl Section {
    fn configure(&mut self, c: Coefficients) {
        self.a1 = (1.0 + c.g * (c.g + c.k)).recip();
        self.a2 = c.g * self.a1;
        self.a3 = c.g * self.a2;
        // Substitute hp = input - k * bp - lp into the output mix.
        self.direct = c.m0;
        self.band = c.m1 - c.k * c.m0;
        self.low = c.m2 - c.m0;
    }

    #[inline(always)]
    fn sample(&mut self, lane: usize, input: f64) -> f64 {
        let v = input - self.s2[lane];
        let bp = self.a1 * self.s1[lane] + self.a2 * v;
        let lp = self.s2[lane] + self.a2 * self.s1[lane] + self.a3 * v;
        self.s1[lane] = 2.0 * bp - self.s1[lane];
        self.s2[lane] = 2.0 * lp - self.s2[lane];
        self.direct * input + self.band * bp + self.low * lp
    }

    fn process(&mut self, placement: Placement, block: &mut [[f32; 2]]) {
        match placement {
            Placement::Stereo => {
                for pair in block {
                    let [l, r] = *pair;
                    *pair = [
                        self.sample(0, l.into()) as f32,
                        self.sample(1, r.into()) as f32,
                    ];
                }
            }
            Placement::Left | Placement::Right => {
                let i = usize::from(placement == Placement::Right);
                for pair in block {
                    pair[i] = self.sample(0, pair[i].into()) as f32;
                }
            }
            Placement::Mid | Placement::Side => {
                let sign = if placement == Placement::Mid {
                    1.0
                } else {
                    -1.0
                };
                for pair in block {
                    let [l, r] = pair.map(f64::from);
                    let input = (l + sign * r) * 0.5;
                    let delta = self.sample(0, input) - input;
                    *pair = [(l + delta) as f32, (r + sign * delta) as f32];
                }
            }
        }
    }

    /// Clears states too small to hear before they turn denormal.
    fn flush(&mut self) {
        for state in self.s1.iter_mut().chain(&mut self.s2) {
            if state.abs() < 1e-20 {
                *state = 0.0;
            }
        }
    }

    fn reset(&mut self) {
        self.s1 = [0.0; 2];
        self.s2 = [0.0; 2];
    }
}

#[derive(Clone, Default)]
struct Slot {
    band: Option<Band>,
    sections: [Section; 8],
    count: usize,
}

pub struct Equalizer {
    rate_hz: u32,
    slots: Box<[Slot]>,
}

impl Equalizer {
    pub fn new(rate_hz: u32) -> Self {
        Self {
            rate_hz,
            slots: vec![Slot::default(); BANDS].into_boxed_slice(),
        }
    }

    pub fn set_band(&mut self, index: usize, band: Option<Band>) {
        let slot = &mut self.slots[index];
        if slot.band == band {
            return;
        }
        let topology = |b: Band| (b.shape, b.placement, b.sections);
        if slot.band.map(topology) != band.map(topology) {
            for section in &mut slot.sections[..slot.count] {
                section.reset();
            }
        }
        slot.band = band;
        slot.count = 0;
        if let Some(band) = band {
            let mut coefficients = [Coefficients::default(); 8];
            slot.count = design(&band, self.rate_hz, &mut coefficients);
            for (section, c) in slot.sections[..slot.count].iter_mut().zip(coefficients) {
                section.configure(c);
            }
        }
    }

    pub fn process(&mut self, block: &mut [[f32; 2]]) {
        self.process_chunk(block, true);
    }

    fn process_chunk(&mut self, block: &mut [[f32; 2]], flush: bool) {
        for slot in &mut self.slots {
            if let Some(band) = slot.band {
                for section in &mut slot.sections[..slot.count] {
                    section.process(band.placement, block);
                    if flush {
                        section.flush();
                    }
                }
            }
        }
    }

    pub fn reset(&mut self) {
        for slot in &mut self.slots {
            for section in &mut slot.sections[..slot.count] {
                section.reset();
            }
        }
    }
}
