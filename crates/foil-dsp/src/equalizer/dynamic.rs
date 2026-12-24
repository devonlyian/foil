//! Level-dependent gain for bell and shelf bands.
//!
//! Each dynamic band listens to the equalizer's input, or a separate detector signal,
//! at its own placement and through a filter covering the range it changes. Every [`CONTROL_FRAMES`] frames the peak envelope of what has
//! been heard so far moves the band's gain, so the result does not depend on how the audio is
//! split into blocks.

use super::{BANDS, Band, CONTROL_FRAMES, Equalizer, Placement, Section, Shape, design};

/// How a bell or shelf band follows the level of the signal. Other shapes ignore it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dynamics {
    /// Largest gain change, added to the band's gain; 0 keeps the band static.
    pub range_db: f32,
    /// Detector peak level above which the gain moves.
    pub threshold_db: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    /// How many dB the gain moves for each dB over the threshold.
    pub slope: f32,
}

impl Default for Dynamics {
    fn default() -> Self {
        Self {
            range_db: 0.0,
            threshold_db: -30.0,
            attack_ms: 10.0,
            release_ms: 100.0,
            slope: 0.5,
        }
    }
}

impl Dynamics {
    /// Whether a band of `shape` moves with the signal.
    pub fn is_active(&self, shape: Shape) -> bool {
        self.range_db != 0.0 && matches!(shape, Shape::Bell | Shape::LowShelf | Shape::HighShelf)
    }

    /// Signed gain change for a linear detector level.
    fn movement_db(&self, level: f64) -> f32 {
        let over = 20.0 * level.log10() as f32 - self.threshold_db;
        (self.slope * over)
            .clamp(0.0, self.range_db.abs())
            .copysign(self.range_db)
    }
}

/// Sidechain filter and decoupled peak envelope of one band.
#[derive(Clone, Copy, Default)]
struct Detector {
    filter: Section,
    attack: f64,
    release: f64,
    held: f64,
    envelope: f64,
}

impl Detector {
    fn configure(&mut self, band: &Band, dynamics: &Dynamics, rate_hz: u32) {
        let (shape, q) = match band.shape {
            Shape::LowShelf => (Shape::HighCut, 1.0),
            Shape::HighShelf => (Shape::LowCut, 1.0),
            _ => (Shape::BandPass, band.q),
        };
        let mut coefficients = Default::default();
        design::design(
            &Band {
                shape,
                q,
                sections: 1,
                ..*band
            },
            rate_hz,
            &mut coefficients,
        );
        self.filter.configure(coefficients[0]);
        // One-pole coefficient reaching 63 % of a step after `ms`.
        let pole = |ms: f32| (-1000.0 / (f64::from(ms) * f64::from(rate_hz))).exp();
        self.attack = pole(dynamics.attack_ms);
        self.release = pole(dynamics.release_ms);
    }

    fn listen(&mut self, placement: Placement, block: &[[f32; 2]]) {
        for pair in block {
            let [l, r] = pair.map(f64::from);
            let level = match placement {
                Placement::Stereo => self
                    .filter
                    .sample(0, l)
                    .abs()
                    .max(self.filter.sample(1, r).abs()),
                Placement::Left => self.filter.sample(0, l).abs(),
                Placement::Right => self.filter.sample(0, r).abs(),
                Placement::Mid => self.filter.sample(0, (l + r) * 0.5).abs(),
                Placement::Side => self.filter.sample(0, (l - r) * 0.5).abs(),
            };
            self.held = level.max(level + self.release * (self.held - level));
            self.envelope = self.held + self.attack * (self.envelope - self.held);
        }
    }

    fn flush(&mut self) {
        self.filter.flush();
        for state in [&mut self.held, &mut self.envelope] {
            if *state < 1e-20 {
                *state = 0.0;
            }
        }
    }

    fn reset(&mut self) {
        self.filter.reset();
        self.held = 0.0;
        self.envelope = 0.0;
    }
}

#[derive(Clone, Copy, Default)]
struct State {
    band: Option<Band>,
    dynamics: Dynamics,
    detector: Detector,
}

/// `band` with its gain moved by `movement_db`.
fn moved(band: Band, movement_db: f32) -> Band {
    Band {
        gain_db: band.gain_db + f64::from(movement_db),
        ..band
    }
}

/// An [`Equalizer`] whose bell and shelf gains can follow the input level. It adds no latency.
pub struct DynamicEqualizer {
    equalizer: Equalizer,
    states: Box<[State]>,
    movements: [f32; BANDS],
    /// One bit per band that moves.
    active: u32,
    /// Frames processed since the last control point.
    phase: usize,
}

impl DynamicEqualizer {
    pub fn new(rate_hz: u32) -> Self {
        Self {
            equalizer: Equalizer::new(rate_hz),
            states: vec![State::default(); BANDS].into_boxed_slice(),
            movements: [0.0; BANDS],
            active: 0,
            phase: 0,
        }
    }

    pub fn set_band(&mut self, index: usize, band: Option<Band>, dynamics: Dynamics) {
        let state = &mut self.states[index];
        if state.band == band && state.dynamics == dynamics {
            return;
        }
        let dynamic = band.filter(|band| dynamics.is_active(band.shape));
        let topology = |band: Band| (band.shape, band.placement);
        if dynamic.is_none() || state.band.map(topology) != band.map(topology) {
            state.detector.reset();
            self.movements[index] = 0.0;
        }
        state.band = band;
        state.dynamics = dynamics;
        if let Some(band) = dynamic {
            state
                .detector
                .configure(&band, &dynamics, self.equalizer.rate_hz);
            self.active |= 1 << index;
        } else {
            self.active &= !(1 << index);
        }
        let movement = &mut self.movements[index];
        *movement = movement.clamp(dynamics.range_db.min(0.0), dynamics.range_db.max(0.0));
        self.equalizer
            .set_band(index, band.map(|band| moved(band, *movement)));
    }

    /// Takes over everything `other` has heard and is set to, without allocating. Both must run
    /// at the same rate.
    pub(super) fn copy_from(&mut self, other: &Self) {
        self.equalizer
            .slots
            .clone_from_slice(&other.equalizer.slots);
        self.states.copy_from_slice(&other.states);
        self.movements = other.movements;
        self.active = other.active;
        self.phase = other.phase;
    }

    pub fn reset(&mut self) {
        for (index, state) in self.states.iter_mut().enumerate() {
            state.detector.reset();
            if self.movements[index] != 0.0 {
                self.equalizer.set_band(index, state.band);
            }
        }
        self.movements = [0.0; BANDS];
        self.phase = 0;
        self.equalizer.reset();
    }

    pub fn process(&mut self, block: &mut [[f32; 2]]) {
        self.run(block, None);
    }

    /// [`Self::process`], with the detectors hearing `detector` in place of `block`. For a chain
    /// whose earlier stages have already changed `block`: `detector` is their input, delayed to
    /// line up with it.
    ///
    /// # Panics
    ///
    /// If `detector` and `block` differ in length.
    pub fn process_with_detector(&mut self, block: &mut [[f32; 2]], detector: &[[f32; 2]]) {
        assert_eq!(block.len(), detector.len());
        self.run(block, Some(detector));
    }

    fn run(&mut self, block: &mut [[f32; 2]], mut detector: Option<&[[f32; 2]]>) {
        if self.active == 0 {
            self.equalizer.process(block);
            self.phase = (self.phase + block.len()) % CONTROL_FRAMES;
            return;
        }
        let mut rest = block;
        while !rest.is_empty() {
            if self.phase == 0 {
                self.follow();
            }
            let frames = rest.len().min(CONTROL_FRAMES - self.phase);
            let (chunk, tail) = rest.split_at_mut(frames);
            // Flush at control boundaries, not at arbitrary callback splits mid-tail.
            let flush = self.phase + frames == CONTROL_FRAMES;
            // Without a separate signal, the detectors hear the input before the equalizer
            // replaces it.
            let heard = match &mut detector {
                Some(detector) => detector.split_off(..frames).expect("lengths match"),
                None => &*chunk,
            };
            for (index, state) in self.states.iter_mut().enumerate() {
                if self.active & (1 << index) != 0
                    && let Some(band) = state.band
                {
                    state.detector.listen(band.placement, heard);
                    if flush {
                        state.detector.flush();
                    }
                }
            }
            self.equalizer.process_chunk(chunk, flush);
            self.phase = (self.phase + frames) % CONTROL_FRAMES;
            rest = tail;
        }
    }

    /// The gain in dB that each band's dynamics currently add.
    pub fn movements(&self) -> &[f32; BANDS] {
        &self.movements
    }

    /// Moves every dynamic band to the level its detector has reached.
    fn follow(&mut self) {
        for (index, state) in self.states.iter().enumerate() {
            if self.active & (1 << index) != 0
                && let Some(band) = state.band
            {
                let movement = state.dynamics.movement_db(state.detector.envelope);
                self.movements[index] = movement;
                self.equalizer.set_band(index, Some(moved(band, movement)));
            }
        }
    }
}

#[cfg(test)]
mod tests;
