//! A de-esser: it turns down the high frequencies while they are loud.

use crate::equalizer::{Band, DynamicEqualizer, Dynamics, Equalizer, Placement, Shape};

const Q: f64 = 1.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DeEsserSettings {
    pub frequency_hz: f32,
    /// The level around the frequency above which it is turned down.
    pub threshold_db: f32,
    /// The most reduction; 0 leaves the signal alone.
    pub range_db: f32,
    /// Changes only a band around the frequency, instead of everything from there up.
    pub narrow: bool,
}

impl Default for DeEsserSettings {
    fn default() -> Self {
        Self {
            frequency_hz: 6_800.0,
            threshold_db: -30.0,
            range_db: -12.0,
            narrow: true,
        }
    }
}

impl DeEsserSettings {
    /// Gain reduction in dB (zero or positive) once a steady level has settled in the detector.
    pub fn reduction_db(&self, level_db: f32) -> f32 {
        (level_db - self.threshold_db).clamp(0.0, -self.range_db)
    }
}

/// One dynamic band of the equalizer. It adds no latency.
pub struct DeEsser {
    settings: DeEsserSettings,
    band: DynamicEqualizer,
    /// The filter that the band's detector has, for a listener and a meter.
    filter: Equalizer,
    /// Largest detector level since the last `take_level`.
    level: f32,
}

impl DeEsser {
    pub fn new(rate_hz: u32) -> Self {
        let mut de_esser = Self {
            settings: DeEsserSettings::default(),
            band: DynamicEqualizer::new(rate_hz),
            filter: Equalizer::new(rate_hz),
            level: 0.0,
        };
        de_esser.configure();
        de_esser
    }

    pub fn set(&mut self, settings: DeEsserSettings) {
        if self.settings != settings {
            self.settings = settings;
            self.configure();
        }
    }

    fn configure(&mut self) {
        let settings = self.settings;
        let (shape, detector) = if settings.narrow {
            (Shape::Bell, Shape::BandPass)
        } else {
            (Shape::HighShelf, Shape::LowCut)
        };
        let band = |shape| Band {
            shape,
            frequency: settings.frequency_hz.into(),
            gain_db: 0.0,
            q: Q,
            sections: 1,
            placement: Placement::Stereo,
        };
        let dynamics = Dynamics {
            range_db: settings.range_db,
            threshold_db: settings.threshold_db,
            attack_ms: 1.0,
            release_ms: 60.0,
            slope: 1.0,
        };
        // Even a band that changes nothing rounds the samples.
        let active = settings.range_db != 0.0;
        self.band.set_band(0, active.then(|| band(shape)), dynamics);
        self.filter.set_band(0, Some(band(detector)));
    }

    /// Processes `block`. `key` holds the same audio and becomes what the detector heard of it.
    ///
    /// # Panics
    ///
    /// If `key` and `block` differ in length.
    pub fn process(&mut self, block: &mut [[f32; 2]], key: &mut [[f32; 2]]) {
        assert_eq!(block.len(), key.len());
        self.band.process(block);
        self.filter.process(key);
        self.level = key
            .iter()
            .flatten()
            .fold(self.level, |peak, sample| peak.max(sample.abs()));
    }

    /// The largest linear level the detector heard since the previous call.
    pub fn take_level(&mut self) -> f32 {
        std::mem::take(&mut self.level)
    }

    /// The gain reduction in dB (zero or positive) at the last frame.
    pub fn reduction_db(&self) -> f32 {
        self.band.movements()[0].abs()
    }

    pub fn reset(&mut self) {
        self.band.reset();
        self.filter.reset();
        self.level = 0.0;
    }
}

#[cfg(test)]
mod tests;
