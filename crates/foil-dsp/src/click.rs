//! Precomputed metronome sounds for device playback.

use std::f32::consts::TAU;

const DURATION_MS: u64 = 10;
const PEAK: f32 = 0.125;

/// Mono strong and weak beat clicks. Build once on the control thread for the output rate.
pub struct ClickSounds {
    samples: Box<[f32]>,
}

impl ClickSounds {
    pub fn new(rate_hz: u32) -> Self {
        let frames = ((u64::from(rate_hz) * DURATION_MS + 500) / 1_000) as usize;
        let mut samples = vec![0.0; 2 * frames].into_boxed_slice();
        let (accent, normal) = samples.split_at_mut(frames);
        generate(accent, rate_hz, 1_500.0);
        generate(normal, rate_hz, 1_000.0);
        Self { samples }
    }

    pub fn accent(&self) -> &[f32] {
        &self.samples[..self.samples.len() / 2]
    }

    pub fn normal(&self) -> &[f32] {
        &self.samples[self.samples.len() / 2..]
    }
}

fn generate(samples: &mut [f32], rate_hz: u32, frequency_hz: f32) {
    let frames = samples.len();
    if frames < 3 {
        return;
    }
    let phase_step = TAU * frequency_hz / rate_hz as f32;
    let decay = -5.0 / frames as f32;
    let mut peak = 0.0_f32;
    for (index, sample) in samples[1..frames - 1].iter_mut().enumerate() {
        let frame = (index + 1) as f32;
        *sample = (frame * phase_step).sin() * (frame * decay).exp();
        peak = peak.max(sample.abs());
    }
    for sample in &mut samples[1..frames - 1] {
        *sample = (*sample / peak) * PEAK;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_length_peak_and_pitch_at_device_rates() {
        for (rate_hz, expected_frames) in [(44_100, 441), (48_000, 480)] {
            let sounds = ClickSounds::new(rate_hz);
            for (click, frequency_hz) in [(sounds.accent(), 1_500.0), (sounds.normal(), 1_000.0)] {
                assert_eq!(click.len(), expected_frames);
                assert_eq!(click[0].to_bits(), 0);
                assert_eq!(click[expected_frames - 1].to_bits(), 0);
                assert_eq!(click.iter().map(|x| x.abs()).fold(0.0, f32::max), 0.125);

                // Interpolate between rising zero crossings to measure the pitch independently
                // of the changing amplitude and discrete sample grid.
                let crossings: Vec<_> = click[..expected_frames - 1]
                    .windows(2)
                    .enumerate()
                    .filter(|(_, pair)| pair[0] < 0.0 && pair[1] >= 0.0)
                    .map(|(frame, pair)| frame as f32 - pair[0] / (pair[1] - pair[0]))
                    .collect();
                assert!(crossings.len() >= 8);
                for pair in crossings.windows(2) {
                    let measured_hz = rate_hz as f32 / (pair[1] - pair[0]);
                    assert!((measured_hz - frequency_hz).abs() < 2.0);
                }
                assert!(click[expected_frames / 2..].iter().all(|x| x.abs() < 0.02));
            }
        }
    }

    #[test]
    fn click_duration_rounds_to_the_nearest_frame() {
        assert_eq!(ClickSounds::new(22_049).normal().len(), 220);
        assert_eq!(ClickSounds::new(22_050).normal().len(), 221);
    }
}
