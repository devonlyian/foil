//! Pitch-preserving time stretching. Channels share one processor, so their phase stays linked.

use audio_stretch::Stretch;

use crate::wav::SAMPLE_RATES_HZ;

/// Highest supported input-to-output length ratio; the lowest is its reciprocal.
const MAX_RATIO: usize = 8;
const SEED: u64 = 0;

#[derive(Debug, thiserror::Error, Clone, Copy, PartialEq, Eq)]
pub enum StretchError {
    #[error("Unsupported channel count for time stretching: {0}")]
    ChannelCount(u16),
    #[error("Unsupported sample rate for time stretching: {0} Hz")]
    SampleRate(u32),
    #[error("Unsupported time stretch: {input} input frames to {output} output frames")]
    Ratio { input: usize, output: usize },
    #[error("Time stretching received or produced a non-finite sample")]
    NonFinite,
}

/// A streaming time stretcher. The ratio of each call's input and output lengths sets the speed.
///
/// Output is deterministic for the same sequence of calls from a new instance, and lags the input
/// by [`Self::input_latency`] input frames plus [`Self::output_latency`] output frames.
pub struct TimeStretch {
    processor: Stretch,
    input: Vec<Vec<f32>>,
    output: Vec<Vec<f32>>,
}

impl TimeStretch {
    /// `channels` is 1 or 2. Mono reads the left sample and duplicates the result.
    pub fn new(channels: u16, rate_hz: u32) -> Result<Self, StretchError> {
        if !matches!(channels, 1 | 2) {
            return Err(StretchError::ChannelCount(channels));
        }
        if !SAMPLE_RATES_HZ.contains(&rate_hz) {
            return Err(StretchError::SampleRate(rate_hz));
        }
        let channels = usize::from(channels);
        let mut processor = Stretch::with_seed(SEED);
        processor.preset_default(channels, rate_hz as f32, false);
        Ok(Self {
            processor,
            input: vec![Vec::new(); channels],
            output: vec![Vec::new(); channels],
        })
    }

    pub fn block_samples(&self) -> usize {
        self.processor.block_samples()
    }

    pub fn input_latency(&self) -> usize {
        self.processor.input_latency()
    }

    pub fn output_latency(&self) -> usize {
        self.processor.output_latency()
    }

    /// Consumes all of `input` and fills all of `output`.
    ///
    /// The length ratio must be within 1/8..=8, allowing the input length one frame of rounding
    /// so that short pieces of a longer stretch are accepted.
    pub fn push(
        &mut self,
        input: &[[f32; 2]],
        output: &mut [[f32; 2]],
    ) -> Result<(), StretchError> {
        if input.len() > output.len().saturating_mul(MAX_RATIO).saturating_add(1)
            || output.len() > input.len().saturating_add(1).saturating_mul(MAX_RATIO)
        {
            return Err(StretchError::Ratio {
                input: input.len(),
                output: output.len(),
            });
        }
        if !input.as_flattened().iter().all(|sample| sample.is_finite()) {
            return Err(StretchError::NonFinite);
        }
        for (channel, planar) in self.input.iter_mut().enumerate() {
            planar.clear();
            planar.extend(input.iter().map(|frame| frame[channel]));
        }
        for planar in &mut self.output {
            planar.resize(output.len(), 0.0);
        }
        self.processor.process(
            self.input.as_slice(),
            input.len(),
            self.output.as_mut_slice(),
            output.len(),
        );
        let left = &self.output[0];
        let right = self.output.last().unwrap_or(left);
        for (frame, (&left, &right)) in output.iter_mut().zip(left.iter().zip(right)) {
            if !left.is_finite() || !right.is_finite() {
                return Err(StretchError::NonFinite);
            }
            *frame = [left, right];
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::{FRAC_PI_2, TAU};

    use super::*;

    const RATE: u32 = 48_000;
    const TONE_HZ: f64 = 440.0;

    /// Streams a quadrature stereo tone at `speed` input frames per output frame.
    fn stretch_tone(channels: u16, speed: f64, frames: usize) -> Vec<[f32; 2]> {
        let mut stretch = TimeStretch::new(channels, RATE).expect("supported format");
        let mut output = vec![[0.0; 2]; frames];
        let mut input = Vec::new();
        let mut first = 0;
        for (block, out) in output.chunks_mut(128).enumerate() {
            let end = ((block * 128 + out.len()) as f64 * speed).round() as usize;
            input.clear();
            input.extend((first..end).map(|frame| {
                let phase = TAU * TONE_HZ * frame as f64 / f64::from(RATE);
                [
                    (0.5 * phase.sin()) as f32,
                    (0.5 * (phase + FRAC_PI_2).sin()) as f32,
                ]
            }));
            first = end;
            stretch.push(&input, out).expect("supported ratio");
        }
        output
    }

    /// Frequency from the first and last interpolated rising zero crossings.
    fn frequency(samples: &[[f32; 2]], channel: usize) -> f64 {
        let crossings: Vec<f64> = samples
            .windows(2)
            .enumerate()
            .filter(|(_, pair)| pair[0][channel] < 0.0 && pair[1][channel] >= 0.0)
            .map(|(index, pair)| {
                let (low, high) = (f64::from(pair[0][channel]), f64::from(pair[1][channel]));
                index as f64 - low / (high - low)
            })
            .collect();
        assert!(crossings.len() > 1, "no tone");
        (crossings.len() - 1) as f64 * f64::from(RATE)
            / (crossings[crossings.len() - 1] - crossings[0])
    }

    fn phase(samples: &[[f32; 2]], channel: usize) -> f64 {
        let (sin, cos) =
            samples
                .iter()
                .enumerate()
                .fold((0.0, 0.0), |(sin, cos), (frame, sample)| {
                    let angle = TAU * TONE_HZ * frame as f64 / f64::from(RATE);
                    let value = f64::from(sample[channel]);
                    (sin + value * angle.sin(), cos + value * angle.cos())
                });
        cos.atan2(sin)
    }

    #[test]
    fn tempo_map_stretch_keeps_pitch_and_channel_phase() {
        for speed in [0.5, 1.25] {
            let output = stretch_tone(2, speed, 3 * RATE as usize);
            let steady = &output[RATE as usize..2 * RATE as usize];
            for channel in 0..2 {
                let hz = frequency(steady, channel);
                assert!((hz - TONE_HZ).abs() < 2.0, "speed {speed}: {hz} Hz");
                let rms = (steady
                    .iter()
                    .map(|frame| f64::from(frame[channel]).powi(2))
                    .sum::<f64>()
                    / steady.len() as f64)
                    .sqrt();
                assert!(rms > 0.25, "speed {speed}: level dropped to {rms}");
            }
            let shift = (phase(steady, 1) - phase(steady, 0)).rem_euclid(TAU);
            assert!(
                (shift - FRAC_PI_2).abs() < 0.1,
                "speed {speed}: channel phase {shift}"
            );
        }
    }

    #[test]
    fn tempo_map_stretch_is_deterministic_and_duplicates_mono() {
        let first = stretch_tone(1, 0.4, RATE as usize);
        assert_eq!(first, stretch_tone(1, 0.4, RATE as usize));
        assert!(first.iter().all(|frame| frame[0] == frame[1]));
    }

    #[test]
    fn tempo_map_stretch_accepts_rounded_short_calls_and_rejects_invalid_input() {
        let mut stretch = TimeStretch::new(2, RATE).expect("supported format");
        for (input, output) in [(0, 0), (1, 0), (0, 5), (1, 16), (9, 1), (17, 2)] {
            let result = stretch.push(&vec![[0.1; 2]; input], &mut vec![[0.0; 2]; output]);
            assert_eq!(result, Ok(()), "{input} -> {output}");
        }
        for (input, output) in [(2, 0), (10, 1), (0, 9), (1, 17)] {
            assert_eq!(
                stretch.push(&vec![[0.1; 2]; input], &mut vec![[0.0; 2]; output]),
                Err(StretchError::Ratio { input, output })
            );
        }
        assert_eq!(
            stretch.push(&[[0.0, f32::NAN]], &mut [[0.0; 2]]),
            Err(StretchError::NonFinite)
        );
        assert_eq!(
            TimeStretch::new(3, RATE).err(),
            Some(StretchError::ChannelCount(3))
        );
        assert_eq!(
            TimeStretch::new(2, 0).err(),
            Some(StretchError::SampleRate(0))
        );
    }
}
