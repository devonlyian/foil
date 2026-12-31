//! Estimates the musical key of stereo audio from the pitch classes of its spectral peaks.

use std::{f64::consts::TAU, sync::Arc};

use rustfft::{Fft, FftPlanner, num_complex::Complex32};

const WINDOW_FRAMES: usize = 8192;
const HOP_FRAMES: usize = 2048;
const LOW_HZ: f64 = 55.0;
const HIGH_HZ: f64 = 2093.0;
/// Mean square of -60 dBFS RMS.
const SILENT_POWER: f64 = 1e-6;
const SIGNIFICANT_SHARE: f64 = 0.05;
const MIN_PITCH_CLASSES: usize = 3;
const MIN_CORRELATION: f64 = 0.6;
const MIN_LEAD: f64 = 0.05;
/// Krumhansl-Schmuckler profiles, starting at the tonic.
const MAJOR: [f64; 12] = [
    6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88,
];
const MINOR: [f64; 12] = [
    6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17,
];

#[derive(Debug, thiserror::Error, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeyError {
    #[error("Unsupported sample rate for key detection: {0} Hz")]
    SampleRate(u32),
    #[error("Key detection received a non-finite sample")]
    NonFinite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyMode {
    Major,
    Minor,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeyEstimate {
    /// Pitch class of the tonic, from C = 0 to B = 11.
    pub root: u8,
    pub mode: KeyMode,
    /// How well the pitch classes match the key, at most 1.
    pub correlation: f32,
}

pub struct KeyDetector {
    rate_hz: u32,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    frames: Vec<[f32; 2]>,
    buffer: Vec<Complex32>,
    scratch: Vec<Complex32>,
    power: Vec<f32>,
    chroma: [f64; 12],
    heard_windows: u64,
}

impl KeyDetector {
    /// `rate_hz` is 44100 or 48000.
    pub fn new(rate_hz: u32) -> Result<Self, KeyError> {
        if !matches!(rate_hz, 44_100 | 48_000) {
            return Err(KeyError::SampleRate(rate_hz));
        }
        let fft = FftPlanner::new().plan_fft_forward(WINDOW_FRAMES);
        Ok(Self {
            rate_hz,
            window: (0..WINDOW_FRAMES)
                .map(|at| (0.5 - 0.5 * (TAU * at as f64 / WINDOW_FRAMES as f64).cos()) as f32)
                .collect(),
            frames: Vec::with_capacity(WINDOW_FRAMES),
            buffer: vec![Complex32::default(); WINDOW_FRAMES],
            scratch: vec![Complex32::default(); fft.get_inplace_scratch_len()],
            power: vec![0.0; WINDOW_FRAMES / 2],
            fft,
            chroma: [0.0; 12],
            heard_windows: 0,
        })
    }

    pub fn push(&mut self, mut block: &[[f32; 2]]) -> Result<(), KeyError> {
        if !block.as_flattened().iter().all(|sample| sample.is_finite()) {
            return Err(KeyError::NonFinite);
        }
        while !block.is_empty() {
            let take = block.len().min(WINDOW_FRAMES - self.frames.len());
            let (head, tail) = block.split_at(take);
            self.frames.extend_from_slice(head);
            block = tail;
            if self.frames.len() == WINDOW_FRAMES {
                self.analyze();
                self.frames.drain(..HOP_FRAMES);
            }
        }
        Ok(())
    }

    /// `None` when there is under a second of sound, too few pitch classes, or no clear key.
    pub fn finish(self) -> Option<KeyEstimate> {
        if self.heard_windows * (HOP_FRAMES as u64) < u64::from(self.rate_hz) {
            return None;
        }
        let total: f64 = self.chroma.iter().sum();
        let classes = self
            .chroma
            .iter()
            .filter(|&&value| value >= total * SIGNIFICANT_SHARE)
            .count();
        if classes < MIN_PITCH_CLASSES {
            return None;
        }
        let mut best: Option<KeyEstimate> = None;
        let mut second = f64::NEG_INFINITY;
        let mut highest = f64::NEG_INFINITY;
        for (mode, profile) in [(KeyMode::Major, MAJOR), (KeyMode::Minor, MINOR)] {
            for root in 0..12 {
                let mut rotated = profile;
                rotated.rotate_right(root);
                let correlation = correlation(&self.chroma, &rotated)?;
                if correlation > highest {
                    second = highest;
                    highest = correlation;
                    best = Some(KeyEstimate {
                        root: root as u8,
                        mode,
                        correlation: correlation as f32,
                    });
                } else {
                    second = second.max(correlation);
                }
            }
        }
        best.filter(|_| highest >= MIN_CORRELATION && highest - second >= MIN_LEAD)
    }

    fn analyze(&mut self) {
        let power: f64 = self
            .frames
            .as_flattened()
            .iter()
            .map(|&sample| f64::from(sample).powi(2))
            .sum::<f64>()
            / (2 * WINDOW_FRAMES) as f64;
        if power < SILENT_POWER {
            return;
        }
        // One complex transform carries both channels: the powers of bins `k` and `n - k` add up
        // to twice the sum of the channel powers, so opposite phases cannot cancel.
        for ((value, frame), &gain) in self.buffer.iter_mut().zip(&self.frames).zip(&self.window) {
            *value = Complex32::new(frame[0] * gain, frame[1] * gain);
        }
        self.fft
            .process_with_scratch(&mut self.buffer, &mut self.scratch);
        for (bin, power) in self.power.iter_mut().enumerate().skip(1) {
            *power = self.buffer[bin].norm_sqr() + self.buffer[WINDOW_FRAMES - bin].norm_sqr();
        }

        let bin_hz = f64::from(self.rate_hz) / WINDOW_FRAMES as f64;
        let first = (LOW_HZ / bin_hz).floor() as usize;
        let last = (HIGH_HZ / bin_hz).ceil() as usize;
        let mut chroma = [0.0; 12];
        for bin in first..=last {
            let [low, peak, high] = [bin - 1, bin, bin + 1].map(|bin| self.power[bin]);
            if peak <= low || peak < high {
                continue;
            }
            // A parabola through the log powers places the peak between bins.
            let [low, mid, high] = [low, peak, high].map(|power| f64::from(power.max(1e-20)).ln());
            let curve = low - 2.0 * mid + high;
            let offset = if curve < 0.0 {
                0.5 * (low - high) / curve
            } else {
                0.0
            };
            let hz = (bin as f64 + offset) * bin_hz;
            if !(LOW_HZ..=HIGH_HZ).contains(&hz) {
                continue;
            }
            let note = (69.0 + 12.0 * (hz / 440.0).log2()).round() as usize;
            chroma[note % 12] += f64::from(peak).sqrt();
        }
        let total: f64 = chroma.iter().sum();
        if total > 0.0 {
            for (sum, value) in self.chroma.iter_mut().zip(chroma) {
                *sum += value / total;
            }
            self.heard_windows += 1;
        }
    }
}

/// Pearson correlation; `None` when either side does not vary.
fn correlation(a: &[f64; 12], b: &[f64; 12]) -> Option<f64> {
    let mean = |values: &[f64; 12]| values.iter().sum::<f64>() / 12.0;
    let (mean_a, mean_b) = (mean(a), mean(b));
    let (mut product, mut square_a, mut square_b) = (0.0, 0.0, 0.0);
    for (a, b) in a.iter().zip(b) {
        product += (a - mean_a) * (b - mean_b);
        square_a += (a - mean_a).powi(2);
        square_b += (b - mean_b).powi(2);
    }
    let scale = (square_a * square_b).sqrt();
    (scale > 1e-12).then_some(product / scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    /// Half-second chords of sine tones given as MIDI notes; the right channel is scaled.
    fn chords(chords: &[&[u8]], right: f32) -> Vec<[f32; 2]> {
        let frames = RATE as usize / 2;
        chords
            .iter()
            .flat_map(|chord| {
                (0..frames).map(move |frame| {
                    let value: f64 = chord
                        .iter()
                        .map(|&note| {
                            let hz = 440.0 * ((f64::from(note) - 69.0) / 12.0).exp2();
                            0.1 * (TAU * hz * frame as f64 / f64::from(RATE)).sin()
                        })
                        .sum();
                    [value as f32, value as f32 * right]
                })
            })
            .collect()
    }

    fn detect(frames: &[[f32; 2]]) -> Option<(u8, KeyMode)> {
        let mut detector = KeyDetector::new(RATE).unwrap();
        for block in frames.chunks(777) {
            detector.push(block).unwrap();
        }
        detector.finish().map(|key| (key.root, key.mode))
    }

    // I-IV-V-I in C major and i-iv-V-i in A minor.
    const C_MAJOR: [&[u8]; 4] = [
        &[48, 60, 64, 67],
        &[53, 60, 65, 69],
        &[55, 59, 62, 67],
        &[48, 60, 64, 67],
    ];
    const A_MINOR: [&[u8]; 4] = [
        &[57, 60, 64, 69],
        &[50, 62, 65, 69],
        &[52, 59, 64, 68],
        &[57, 60, 64, 69],
    ];

    #[test]
    fn major_and_minor_keys_are_told_apart() {
        assert_eq!(detect(&chords(&C_MAJOR, 1.0)), Some((0, KeyMode::Major)));
        assert_eq!(detect(&chords(&A_MINOR, 1.0)), Some((9, KeyMode::Minor)));
    }

    #[test]
    fn opposite_channel_phases_do_not_cancel() {
        assert_eq!(detect(&chords(&C_MAJOR, -1.0)), Some((0, KeyMode::Major)));
    }

    #[test]
    fn silence_a_single_note_and_short_audio_have_no_key() {
        assert_eq!(detect(&vec![[0.0; 2]; 4 * RATE as usize]), None);
        assert_eq!(detect(&chords(&[&[69], &[69], &[69], &[69]], 1.0)), None);
        assert_eq!(detect(&chords(&C_MAJOR[..1], 1.0)), None);
        assert_eq!(
            KeyDetector::new(96_000).err(),
            Some(KeyError::SampleRate(96_000))
        );
        assert_eq!(
            KeyDetector::new(RATE)
                .unwrap()
                .push(&[[f32::INFINITY, 0.0]]),
            Err(KeyError::NonFinite)
        );
    }
}
