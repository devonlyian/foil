//! Offline stereo loudness measurement and attenuation for A/B listening.

use ebur128::{EbuR128, Mode};
use thiserror::Error;

const PEAK_CEILING_DBTP: f64 = -1.0;
const MATCH_TOLERANCE_LU: f64 = 0.5;
// Enough zero frames to drain the longest true-peak FIR in ebur128 0.1.11.
const TRUE_PEAK_TAIL_FRAMES: usize = 24;

#[derive(Debug, Error)]
pub enum LoudnessError {
    #[error("loudness measurement requires complete stereo frames")]
    PartialFrame,
    #[error("non-finite PCM in loudness measurement")]
    NonFinitePcm,
    #[error("non-finite true peak in loudness measurement")]
    NonFinitePeak,
    #[error("EBU R128 measurement failed: {0}")]
    Meter(#[from] ebur128::Error),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoudnessMeasurement {
    integrated_lufs: Option<f64>,
    true_peak_dbtp: f64,
}

impl LoudnessMeasurement {
    /// Integrated loudness, if the signal was long and loud enough to measure.
    pub fn integrated_lufs(self) -> Option<f64> {
        self.integrated_lufs
    }

    /// The maximum true peak across both channels. Silence is negative infinity.
    pub fn true_peak_dbtp(self) -> f64 {
        self.true_peak_dbtp
    }
}

/// Incremental meter for interleaved stereo PCM. Use outside the audio callback.
#[derive(Debug)]
pub struct LoudnessMeter {
    meter: EbuR128,
    remaining_gate_frames: usize,
}

impl LoudnessMeter {
    pub fn new(rate_hz: u32) -> Result<Self, LoudnessError> {
        let meter = EbuR128::new(2, rate_hz, Mode::I | Mode::TRUE_PEAK)?;
        Ok(Self {
            meter,
            remaining_gate_frames: (rate_hz as usize * 2).div_ceil(5),
        })
    }

    pub fn add_frames(&mut self, samples: &[f32]) -> Result<(), LoudnessError> {
        if !samples.len().is_multiple_of(2) {
            return Err(LoudnessError::PartialFrame);
        }
        if samples.iter().any(|sample| !sample.is_finite()) {
            return Err(LoudnessError::NonFinitePcm);
        }

        self.meter.add_frames_f32(samples)?;
        self.remaining_gate_frames = self.remaining_gate_frames.saturating_sub(samples.len() / 2);
        Ok(())
    }

    /// K-weighted mean energy of the last 100 ms. Silence is zero.
    pub(crate) fn recent_energy(&self) -> Result<f64, LoudnessError> {
        let lufs = self.meter.loudness_window(100)?;
        Ok(10.0f64.powf((lufs + 0.691) / 10.0))
    }

    /// The higher true peak of the two channels within the last `add_frames`, linear.
    pub(crate) fn recent_true_peak(&self) -> Result<f64, LoudnessError> {
        Ok(self
            .meter
            .prev_true_peak(0)?
            .max(self.meter.prev_true_peak(1)?))
    }

    pub fn finish(mut self) -> Result<LoudnessMeasurement, LoudnessError> {
        let integrated_lufs = if self.remaining_gate_frames == 0 {
            let lufs = self.meter.loudness_global()?;
            lufs.is_finite().then_some(lufs)
        } else {
            None
        };

        // Measure loudness before padding, so draining intersample peaks at the
        // end of the range doesn't add a loudness gating block.
        self.meter
            .add_frames_f32(&[0.0; 2 * TRUE_PEAK_TAIL_FRAMES])?;
        let left = self.meter.true_peak(0)?;
        let right = self.meter.true_peak(1)?;
        if !left.is_finite() || !right.is_finite() {
            return Err(LoudnessError::NonFinitePeak);
        }

        Ok(LoudnessMeasurement {
            integrated_lufs,
            true_peak_dbtp: 20.0 * left.max(right).log10(),
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ListeningGains {
    linear: [f32; 2],
    matchable: bool,
}

impl ListeningGains {
    /// A and B sample multipliers, respectively. Apply to listening only.
    pub fn linear(self) -> [f32; 2] {
        self.linear
    }

    /// Whether the same signals, re-measured with these gains applied, match.
    pub fn verify(self, after: [LoudnessMeasurement; 2]) -> bool {
        self.matchable
            && matches!(
                after.map(|side| side.integrated_lufs),
                [Some(a), Some(b)] if (a - b).abs() <= MATCH_TOLERANCE_LU
            )
    }
}

/// Match down to the quieter side when possible, then apply any extra peak
/// protection to both sides. Re-measure with the gains before reporting a match.
pub fn listening_gains(before: [LoudnessMeasurement; 2]) -> ListeningGains {
    let (mut gain_db, matchable) = match before.map(|side| side.integrated_lufs) {
        [Some(a), Some(b)] => {
            let target = a.min(b);
            ([target - a, target - b], true)
        }
        _ => ([0.0; 2], false),
    };

    let peak_a = before[0].true_peak_dbtp + gain_db[0];
    let peak_b = before[1].true_peak_dbtp + gain_db[1];
    let excess = (peak_a.max(peak_b) - PEAK_CEILING_DBTP).max(0.0);
    gain_db[0] -= excess;
    gain_db[1] -= excess;

    ListeningGains {
        linear: gain_db.map(|db| 10.0f64.powf(db / 20.0) as f32),
        matchable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    const RATE_HZ: u32 = 48_000;
    const TWO_SECONDS: usize = 2 * RATE_HZ as usize;
    const GATE_FRAMES: usize = 2 * RATE_HZ as usize / 5;

    fn measure(
        frames: usize,
        signal: impl Fn(usize) -> [f32; 2],
        gain: f32,
    ) -> LoudnessMeasurement {
        let mut meter = LoudnessMeter::new(RATE_HZ).unwrap();
        const CHUNK: usize = 257;
        let mut samples = [0.0; 2 * CHUNK];
        for start in (0..frames).step_by(CHUNK) {
            let count = CHUNK.min(frames - start);
            let chunk = &mut samples[..count * 2];
            for (index, frame) in chunk.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                *frame = signal(start + index).map(|sample| sample * gain);
            }
            meter.add_frames(chunk).unwrap();
        }
        meter.finish().unwrap()
    }

    fn chord(frame: usize) -> [f32; 2] {
        let t = frame as f32 / RATE_HZ as f32;
        let root = if frame < RATE_HZ as usize {
            262.0
        } else {
            220.0
        };
        let low = (TAU * t * root).sin() * 0.14;
        let mid = (TAU * t * root * 1.25).sin() * 0.065;
        let high = (TAU * t * root * 1.5).sin() * 0.04;
        [low + mid, low + high]
    }

    #[test]
    fn loudness_matches_two_seconds_of_music_six_db_apart() {
        let six_db_down = 10.0f32.powf(-6.0 / 20.0);
        let before = [1.0, six_db_down].map(|gain| measure(TWO_SECONDS, chord, gain));
        let [a, b] = before.map(|side| side.integrated_lufs().unwrap());
        assert!((a - b - 6.0).abs() < 0.001);

        let gains = listening_gains(before);
        assert!(!gains.verify(before));
        let [a_gain, b_gain] = gains.linear();
        assert!((a_gain - six_db_down).abs() < 0.001);
        assert_eq!(b_gain, 1.0);
        let after = [a_gain, six_db_down * b_gain].map(|gain| measure(TWO_SECONDS, chord, gain));
        assert!(gains.verify(after));
    }

    #[test]
    fn loudness_protects_the_post_match_intersample_peak_of_either_channel() {
        let signal = |frame| [0.0, [-0.85, -0.85, 0.85, 0.85][frame % 4]];
        let before = [2.0, 1.0].map(|gain| measure(TWO_SECONDS, signal, gain));
        let quiet_peak = before[1].true_peak_dbtp();
        assert!(quiet_peak > -1.0); // The right channel exceeds the ceiling between samples only.

        let gains = listening_gains(before);
        let [a_gain, b_gain] = gains.linear();
        assert!((b_gain - 10.0f64.powf((-1.0 - quiet_peak) / 20.0) as f32).abs() < 0.001);
        let after = [a_gain * 2.0, b_gain].map(|gain| measure(TWO_SECONDS, signal, gain));
        for side in after {
            assert!((side.true_peak_dbtp() + 1.0).abs() < 0.001);
        }
        assert!(gains.verify(after));
    }

    #[test]
    fn loudness_with_silence_or_short_audio_only_gets_shared_peak_protection() {
        let silence = measure(GATE_FRAMES, |_| [0.0; 2], 1.0);
        assert_eq!(silence.integrated_lufs(), None);
        assert_eq!(silence.true_peak_dbtp(), f64::NEG_INFINITY);

        let loud = measure(GATE_FRAMES, chord, 6.0);
        assert!(loud.integrated_lufs().is_some());
        let short = [6.0, 1.0].map(|gain| measure(GATE_FRAMES - 1, chord, gain));
        assert!(short.iter().all(|side| side.integrated_lufs().is_none()));

        for before in [[loud, silence], short] {
            let gains = listening_gains(before);
            let [a_gain, b_gain] = gains.linear();
            assert!(a_gain < 1.0);
            assert_eq!(a_gain, b_gain);
            assert!(
                (measure(GATE_FRAMES, chord, 6.0 * a_gain).true_peak_dbtp() + 1.0).abs() < 0.001
            );
            assert!(!gains.verify(before));
        }
    }

    #[test]
    fn loudness_includes_late_intersample_peaks_without_padding_integrated_loudness() {
        let peak = |start| {
            measure(
                GATE_FRAMES - 1,
                |frame| {
                    [
                        0.0,
                        if (start..start + 2).contains(&frame) {
                            0.85
                        } else {
                            0.0
                        },
                    ]
                },
                1.0,
            )
        };
        let early = peak(10);
        let late = peak(GATE_FRAMES - 3);
        assert!(early.true_peak_dbtp() > -1.0);
        assert_eq!(late.true_peak_dbtp(), early.true_peak_dbtp());
        assert_eq!(late.integrated_lufs(), None);
    }

    #[test]
    fn loudness_rejects_non_finite_pcm() {
        let mut meter = LoudnessMeter::new(RATE_HZ).unwrap();
        for sample in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(matches!(
                meter.add_frames(&[0.1, 0.1, 0.0, sample]),
                Err(LoudnessError::NonFinitePcm)
            ));
        }
    }
}
