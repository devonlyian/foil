//! A noise gate: it turns down what stays below a threshold.

use crate::equalizer::{Band, Equalizer, Placement, Shape};

/// The gate closes this far below the level that opens it, so a level near the threshold does not
/// make it chatter.
const HYSTERESIS_DB: f32 = 3.0;
/// The detector cuts are off at and beyond these frequencies.
const LOW_CUT_OFF_HZ: f32 = 20.0;
const HIGH_CUT_OFF_HZ: f32 = 20_000.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GateSettings {
    pub threshold_db: f32,
    /// The gain while closed; 0 leaves the signal alone.
    pub range_db: f32,
    pub attack_ms: f32,
    pub hold_ms: f32,
    pub release_ms: f32,
    /// Detector high-pass frequency; 20 Hz turns it off.
    pub low_cut_hz: f32,
    /// Detector low-pass frequency; 20 kHz turns it off.
    pub high_cut_hz: f32,
}

impl Default for GateSettings {
    fn default() -> Self {
        Self {
            threshold_db: -40.0,
            range_db: -40.0,
            attack_ms: 5.0,
            hold_ms: 50.0,
            release_ms: 80.0,
            low_cut_hz: LOW_CUT_OFF_HZ,
            high_cut_hz: HIGH_CUT_OFF_HZ,
        }
    }
}

impl GateSettings {
    /// Gain reduction in dB (zero or positive) of a closed gate once a steady level has settled.
    pub fn reduction_db(&self, input_db: f32) -> f32 {
        if input_db >= self.threshold_db {
            0.0
        } else {
            -self.range_db
        }
    }
}

/// The 2 ms by which a look-ahead delays the signal behind its detector.
pub fn look_ahead_frames(rate_hz: u32) -> usize {
    (rate_hz as usize + 250) / 500
}

/// Gate with a peak detector on a separate signal. Both channels get the same gain, and a look-ahead
/// is the caller's: it delays the signal and not the detector's.
pub struct Gate {
    rate_hz: u32,
    settings: GateSettings,
    /// The detector's low cut and high cut; a cut that is off has no band.
    filter: Equalizer,
    /// Linear levels that open the gate and that keep it open.
    open: f32,
    close: f32,
    /// The linear gain while closed.
    floor: f32,
    /// What an opening gate adds to its gain on each frame, and a closing one multiplies it by.
    rise: f32,
    fall: f32,
    hold: u32,
    gain: f32,
    /// Frames left before the gate starts to close.
    held: u32,
    /// Largest detector level since the last `take_level`.
    level: f32,
}

impl Gate {
    pub fn new(rate_hz: u32) -> Self {
        let mut gate = Self {
            rate_hz,
            settings: GateSettings::default(),
            filter: Equalizer::new(rate_hz),
            open: 0.0,
            close: 0.0,
            floor: 0.0,
            rise: 0.0,
            fall: 0.0,
            hold: 0,
            gain: 0.0,
            held: 0,
            level: 0.0,
        };
        gate.configure();
        gate
    }

    pub fn set(&mut self, settings: GateSettings) {
        if self.settings != settings {
            self.settings = settings;
            self.configure();
        }
    }

    fn configure(&mut self) {
        let settings = self.settings;
        let linear = |db: f32| 10f32.powf(db / 20.0);
        let frames = |ms: f32| (ms * self.rate_hz as f32 / 1000.0).max(1.0);
        self.open = linear(settings.threshold_db);
        self.close = linear(settings.threshold_db - HYSTERESIS_DB);
        self.floor = linear(settings.range_db);
        self.rise = (1.0 - self.floor) / frames(settings.attack_ms);
        self.fall = self.floor.powf(frames(settings.release_ms).recip());
        self.hold = frames(settings.hold_ms).round() as u32;
        let cut = |shape, frequency: f32| Band {
            shape,
            frequency: frequency.into(),
            gain_db: 0.0,
            q: 1.0,
            sections: 2,
            placement: Placement::Stereo,
        };
        let low = settings.low_cut_hz;
        let high = settings.high_cut_hz;
        self.filter
            .set_band(0, (low > LOW_CUT_OFF_HZ).then(|| cut(Shape::LowCut, low)));
        self.filter.set_band(
            1,
            (high < HIGH_CUT_OFF_HZ).then(|| cut(Shape::HighCut, high)),
        );
    }

    /// Gates `block` by the level of `key`, which becomes what the detector heard: itself after the
    /// detector's cuts.
    ///
    /// # Panics
    ///
    /// If `key` and `block` differ in length.
    pub fn process(&mut self, block: &mut [[f32; 2]], key: &mut [[f32; 2]]) {
        assert_eq!(block.len(), key.len());
        self.filter.process(key);
        for (frame, &[left, right]) in block.iter_mut().zip(key.iter()) {
            let level = left.abs().max(right.abs());
            self.level = self.level.max(level);
            if level >= self.open || (self.held > 0 && level >= self.close) {
                self.held = self.hold;
            }
            if self.held > 0 {
                self.held -= 1;
                // Ends on exactly 1, so an open gate changes no sample.
                self.gain = (self.gain.max(self.floor) + self.rise).min(1.0);
            } else {
                self.gain = (self.gain * self.fall).max(self.floor);
            }
            *frame = frame.map(|sample| sample * self.gain);
        }
    }

    /// The largest linear level the detector heard since the previous call.
    pub fn take_level(&mut self) -> f32 {
        std::mem::take(&mut self.level)
    }

    /// The gain reduction in dB (zero or positive) after the last frame.
    pub fn reduction_db(&self) -> f32 {
        20.0 * self.gain.max(self.floor).recip().log10()
    }

    pub fn reset(&mut self) {
        self.filter.reset();
        self.gain = 0.0;
        self.held = 0;
        self.level = 0.0;
    }
}

#[cfg(test)]
mod tests;
