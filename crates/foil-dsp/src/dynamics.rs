//! Stereo-linked dynamics processing: a zero-latency compressor, a gate, a
//! de-esser and a look-ahead limiter.

mod de_esser;
mod gate;
mod limiter;
#[cfg(test)]
mod tests;

use std::f32::consts::LN_10;

use crate::equalizer::{Band, CONTROL_FRAMES, Equalizer, Placement, Shape};

pub use de_esser::{DeEsser, DeEsserSettings};
pub use gate::{Gate, GateSettings, look_ahead_frames};
pub use limiter::{Limiter, LimiterQuality, TruePeak};

/// The detector low cut is bypassed at and below this frequency.
const LOW_CUT_OFF_HZ: f32 = 20.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompressorSettings {
    pub threshold_db: f32,
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub knee_db: f32,
    pub makeup_db: f32,
    pub mix_percent: f32,
    /// Detector high-pass frequency; 20 Hz turns it off.
    pub low_cut_hz: f32,
}

impl Default for CompressorSettings {
    fn default() -> Self {
        Self {
            threshold_db: -18.0,
            ratio: 3.0,
            attack_ms: 10.0,
            release_ms: 120.0,
            knee_db: 6.0,
            makeup_db: 0.0,
            mix_percent: 100.0,
            low_cut_hz: LOW_CUT_OFF_HZ,
        }
    }
}

impl CompressorSettings {
    /// Gain reduction of the static soft-knee curve, in dB (zero or positive), before makeup
    /// and mix.
    pub fn reduction_db(&self, input_db: f32) -> f32 {
        let slope = 1.0 - self.ratio.recip();
        let over = input_db - self.threshold_db;
        let knee = self.knee_db;
        if 2.0 * over <= -knee {
            0.0
        } else if 2.0 * over < knee {
            slope * (over + 0.5 * knee).powi(2) / (2.0 * knee)
        } else {
            slope * over
        }
    }
}

/// Feed-forward compressor with a decoupled peak envelope. Both channels get the same gain.
pub struct Compressor {
    rate_hz: u32,
    settings: CompressorSettings,
    attack: f32,
    release: f32,
    /// The detector's low cut; it has no band while the cut is off.
    low_cut: Equalizer,
    /// Envelopes in dB of reduction: after the release stage, then after the attack stage.
    held: f64,
    envelope: f64,
    /// Largest reduction since the last `take_reduction_db`.
    meter: f32,
}

impl Compressor {
    pub fn new(rate_hz: u32) -> Self {
        let mut compressor = Self {
            rate_hz,
            settings: CompressorSettings::default(),
            attack: 0.0,
            release: 0.0,
            low_cut: Equalizer::new(rate_hz),
            held: 0.0,
            envelope: 0.0,
            meter: 0.0,
        };
        compressor.configure();
        compressor
    }

    pub fn set(&mut self, settings: CompressorSettings) {
        if self.settings != settings {
            self.settings = settings;
            self.configure();
        }
    }

    fn configure(&mut self) {
        let settings = self.settings;
        // One-pole coefficient reaching 63 % of a step after `ms`.
        let pole = |ms: f32| (-1000.0 / (ms * self.rate_hz as f32)).exp();
        self.attack = pole(settings.attack_ms);
        self.release = pole(settings.release_ms);
        let band = (settings.low_cut_hz > LOW_CUT_OFF_HZ).then(|| Band {
            shape: Shape::LowCut,
            frequency: settings.low_cut_hz.into(),
            gain_db: 0.0,
            q: 1.0,
            sections: 1,
            placement: Placement::Stereo,
        });
        self.low_cut.set_band(0, band);
    }

    pub fn process(&mut self, block: &mut [[f32; 2]]) {
        self.run(block, None);
    }

    /// [`Self::process`], with the detector hearing `detector` in place of `block`.
    ///
    /// # Panics
    ///
    /// If `detector` and `block` differ in length.
    pub fn process_with_detector(&mut self, block: &mut [[f32; 2]], detector: &[[f32; 2]]) {
        assert_eq!(block.len(), detector.len());
        self.run(block, Some(detector));
    }

    fn run(&mut self, block: &mut [[f32; 2]], mut side: Option<&[[f32; 2]]>) {
        let settings = self.settings;
        let (attack, release) = (f64::from(self.attack), f64::from(self.release));
        let mix = settings.mix_percent / 100.0;
        let mut detector = [[0.0; 2]; CONTROL_FRAMES];
        for chunk in block.chunks_mut(CONTROL_FRAMES) {
            let detector = &mut detector[..chunk.len()];
            detector.copy_from_slice(match &mut side {
                Some(side) => side.split_off(..chunk.len()).expect("lengths match"),
                None => chunk,
            });
            self.low_cut.process(detector);
            for (frame, &[left, right]) in chunk.iter_mut().zip(detector.iter()) {
                // The floor keeps silence finite; it is far below any threshold.
                let level = left.abs().max(right.abs()).max(1e-9);
                let target = f64::from(settings.reduction_db(20.0 * level.log10()));
                self.held = target.max(release * self.held + (1.0 - release) * target);
                self.envelope = attack * self.envelope + (1.0 - attack) * self.held;
                let reduction = self.envelope as f32;
                self.meter = self.meter.max(reduction);
                let gain = ((settings.makeup_db - reduction) * (LN_10 / 20.0)).exp();
                let gain = 1.0 - mix + mix * gain;
                *frame = frame.map(|sample| sample * gain);
            }
        }
        for state in [&mut self.held, &mut self.envelope] {
            if *state < 1e-20 {
                *state = 0.0;
            }
        }
    }

    pub fn reset(&mut self) {
        self.low_cut.reset();
        self.held = 0.0;
        self.envelope = 0.0;
        self.meter = 0.0;
    }

    /// The largest gain reduction in dB since the previous call.
    pub fn take_reduction_db(&mut self) -> f32 {
        std::mem::take(&mut self.meter)
    }
}
