//! Display spectrum of a stereo signal on a logarithmic frequency axis.

use std::{sync::Arc, time::Duration};

use rustfft::{Fft, FftPlanner, num_complex::Complex32};

/// Points returned by [`Spectrum::update`].
pub const POINTS: usize = 512;
/// Level of a silent point.
pub const FLOOR_DB: f32 = -120.0;

const LOW_HZ: f64 = 20.0;
const HIGH_HZ: f64 = 20_000.0;
const FALL_DB_PER_SECOND: f32 = 24.0;
const TILT_DB_PER_OCTAVE: f64 = 4.5;
const TILT_ANCHOR_HZ: f64 = 1_000.0;

/// Frequency of point `index` (below [`POINTS`]), from 20 Hz to 20 kHz.
pub fn frequency(index: usize) -> f64 {
    LOW_HZ * (HIGH_HZ / LOW_HZ).powf(index as f64 / (POINTS - 1) as f64)
}

/// One bit per nominal third octave, starting at 20 Hz. This is a display
/// hint based on similar peak levels, not a perceptual masking measurement.
pub fn possible_masking(a: &[f32], b: &[f32]) -> u32 {
    const BANDS: usize = 30;
    if a.len() != POINTS || b.len() != POINTS {
        return 0;
    }
    let mut peaks = [[FLOOR_DB; 2]; BANDS];
    let mut loudest = [FLOOR_DB; 2];
    for (index, (&left, &right)) in a.iter().zip(b).enumerate() {
        let band = (index * BANDS / (POINTS - 1)).min(BANDS - 1);
        for (side, level) in [left, right].into_iter().enumerate() {
            peaks[band][side] = peaks[band][side].max(level);
            loudest[side] = loudest[side].max(level);
        }
    }
    let mut overlap = 0;
    for (band, [left, right]) in peaks.into_iter().enumerate() {
        if left > FLOOR_DB
            && right > FLOOR_DB
            && left >= loudest[0] - 24.
            && right >= loudest[1] - 24.
            && (left - right).abs() <= 6.
        {
            overlap |= 1 << band;
        }
    }
    overlap
}

/// Where a point reads the FFT bins.
#[derive(Debug, Clone, Copy)]
enum Source {
    /// The loudest of the bins the point covers, so no peak is skipped.
    Loudest {
        first: usize,
        last: usize,
    },
    /// Points closer together than the bins read between two of them.
    Between {
        bin: usize,
        fraction: f32,
    },
    AboveNyquist,
}

#[derive(Debug, Clone, Copy)]
struct Point {
    source: Source,
    tilt_db: f32,
}

/// Frames in one analysis window.
pub(crate) const fn window_frames(rate_hz: u32) -> usize {
    if rate_hz >= 88_200 { 16_384 } else { 8_192 }
}

/// Hann-windowed power spectrum of a stereo signal. Everything is allocated by [`Self::new`].
pub(crate) struct PowerSpectrum {
    fft: Arc<dyn Fft<f32>>,
    window: Box<[f32]>,
    buffer: Box<[Complex32]>,
    scratch: Box<[Complex32]>,
    /// Mean of the two channels' squared peak amplitudes, bins `0..=len / 2`.
    power: Box<[f32]>,
}

impl PowerSpectrum {
    pub(crate) fn new(rate_hz: u32) -> Self {
        Self::with_len(window_frames(rate_hz))
    }

    /// A spectrum over windows of `len` frames; `len` is at least 2.
    pub(crate) fn with_len(len: usize) -> Self {
        let fft = FftPlanner::new().plan_fft_forward(len);
        let window = (0..len)
            .map(|index| {
                let phase = std::f64::consts::TAU * index as f64 / len as f64;
                (0.5 - 0.5 * phase.cos()) as f32
            })
            .collect();
        let scratch = vec![Complex32::default(); fft.get_inplace_scratch_len()].into_boxed_slice();
        Self {
            fft,
            window,
            buffer: vec![Complex32::default(); len].into_boxed_slice(),
            scratch,
            power: vec![0.0; len / 2 + 1].into_boxed_slice(),
        }
    }

    pub(crate) fn window_frames(&self) -> usize {
        self.window.len()
    }

    /// Transforms the last [`Self::window_frames`] frames of `samples`, treating missing earlier
    /// frames as silence.
    fn transform(&mut self, samples: &[[f32; 2]]) {
        let len = self.buffer.len();
        let samples = &samples[samples.len().saturating_sub(len)..];
        let (silent, filled) = self.buffer.split_at_mut(len - samples.len());
        silent.fill(Complex32::default());
        // Left and right share one complex transform as real and imaginary parts.
        for ((value, &[left, right]), &gain) in filled
            .iter_mut()
            .zip(samples)
            .zip(&self.window[silent.len()..])
        {
            *value = Complex32::new(left * gain, right * gain);
        }
        self.fft
            .process_with_scratch(&mut self.buffer, &mut self.scratch);
    }

    /// Bins `0..=window_frames() / 2` of the last [`Self::window_frames`] frames of `samples`,
    /// treating missing earlier frames as silence. A full-scale sine in both channels is 1.
    pub(crate) fn measure(&mut self, samples: &[[f32; 2]]) -> &[f32] {
        self.transform(samples);
        let len = self.buffer.len();
        // Bins k and len - k together hold both channels' power. The Hann
        // window sums to len / 2, so a sine of amplitude A peaks at A * len / 4.
        let scale = 4.0 / (len as f32 * len as f32);
        for (bin, power) in self.power.iter_mut().enumerate() {
            let mirror = (len - bin) % len;
            *power = (self.buffer[bin].norm_sqr() + self.buffer[mirror].norm_sqr()) * scale;
        }
        &self.power
    }

    /// The bins of [`Self::measure`], but the power of the left and of the right channel.
    pub(crate) fn measure_sides(
        &mut self,
        samples: &[[f32; 2]],
    ) -> impl Iterator<Item = [f32; 2]> + '_ {
        self.transform(samples);
        let len = self.buffer.len();
        let scale = 4.0 / (len as f32 * len as f32);
        (0..=len / 2).map(move |bin| {
            // The transform of a real channel mirrors into its conjugate, which separates the two.
            let value = self.buffer[bin];
            let mirror = self.buffer[(len - bin) % len].conj();
            [value + mirror, value - mirror].map(|side| side.norm_sqr() * scale)
        })
    }
}

/// Spectrum of the latest samples with a falling display.
///
/// A full-scale sine at 1 kHz in both channels reads 0 dB; the display rises by
/// 4.5 dB per octave around that frequency. Everything is allocated by [`Self::new`].
pub struct Spectrum {
    spectrum: PowerSpectrum,
    points: Box<[Point; POINTS]>,
    levels: Box<[f32; POINTS]>,
}

impl Spectrum {
    pub fn new(rate_hz: u32) -> Self {
        let spectrum = PowerSpectrum::new(rate_hz);
        let len = spectrum.window_frames();
        let nyquist = f64::from(rate_hz) / 2.0;
        let bin_hz = f64::from(rate_hz) / len as f64;
        let half_step = (HIGH_HZ / LOW_HZ).powf(0.5 / (POINTS - 1) as f64);
        let points = Box::new(std::array::from_fn(|index| {
            let hz = frequency(index);
            let first = (hz / half_step / bin_hz).ceil() as usize;
            let last = ((hz * half_step / bin_hz).floor() as usize).min(len / 2);
            let source = if hz > nyquist {
                Source::AboveNyquist
            } else if first <= last {
                Source::Loudest { first, last }
            } else {
                let position = hz / bin_hz;
                let bin = (position as usize).min(len / 2 - 1);
                Source::Between {
                    bin,
                    fraction: (position - bin as f64) as f32,
                }
            };
            Point {
                source,
                tilt_db: (TILT_DB_PER_OCTAVE * (hz / TILT_ANCHOR_HZ).log2()) as f32,
            }
        }));

        Self {
            spectrum,
            points,
            levels: Box::new([FLOOR_DB; POINTS]),
        }
    }

    /// Frames in one analysis window.
    pub fn window_frames(&self) -> usize {
        self.spectrum.window_frames()
    }

    /// Analyzes the last [`Self::window_frames`] frames of `samples`, treating
    /// missing earlier frames as silence, and returns [`POINTS`] levels in dB.
    /// A level rises immediately and falls by 24 dB per second of `elapsed`.
    pub fn update(&mut self, samples: &[[f32; 2]], elapsed: Duration) -> &[f32] {
        self.spectrum.measure(samples);
        self.sharpen_peaks();
        let power = &self.spectrum.power;

        let fall = FALL_DB_PER_SECOND * elapsed.as_secs_f32();
        for (level, point) in self.levels.iter_mut().zip(self.points.iter()) {
            let power = match point.source {
                Source::Loudest { first, last } => {
                    power[first..=last].iter().copied().fold(0.0, f32::max)
                }
                Source::Between { bin, fraction } => {
                    power[bin] + (power[bin + 1] - power[bin]) * fraction
                }
                Source::AboveNyquist => 0.0,
            };
            // Silence is -inf dB, which the floor replaces.
            let target = (10.0 * power.log10() + point.tilt_db).max(FLOOR_DB);
            *level = target.max(*level - fall);
        }
        self.levels.as_slice()
    }

    /// A tone between two bins reads up to 1.4 dB low with a Hann window. A
    /// parabola through the logarithm of each local maximum restores its height.
    fn sharpen_peaks(&mut self) {
        let power = &mut self.spectrum.power;
        let mut below = power[0];
        for bin in 1..power.len() - 1 {
            let (peak, above) = (power[bin], power[bin + 1]);
            if peak > below && peak >= above && below > 0.0 && above > 0.0 {
                let (a, b, c) = (below.ln(), peak.ln(), above.ln());
                let offset = 0.5 * (a - c) / (a - 2.0 * b + c);
                power[bin] = (b - 0.25 * (a - c) * offset).exp();
            }
            below = peak;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate_hz: u32, hz: f64, frames: usize, gains: [f32; 2]) -> Vec<[f32; 2]> {
        (0..frames)
            .map(|frame| {
                let phase = std::f64::consts::TAU * hz * frame as f64 / f64::from(rate_hz);
                let sample = phase.sin() as f32;
                [sample * gains[0], sample * gains[1]]
            })
            .collect()
    }

    fn peak(levels: &[f32]) -> (f64, f32) {
        let (index, level) = levels
            .iter()
            .copied()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        (frequency(index), level)
    }

    #[test]
    fn matching_tones_share_a_band_but_three_octaves_apart_do_not() {
        let levels = |hz| {
            let mut spectrum = Spectrum::new(48_000);
            let signal = sine(48_000, hz, spectrum.window_frames(), [0.5; 2]);
            spectrum.update(&signal, Duration::ZERO).to_vec()
        };
        let first = levels(440.);
        assert_ne!(possible_masking(&first, &levels(440.)) & (1 << 13), 0);
        assert_eq!(possible_masking(&first, &levels(3520.)), 0);
        assert_eq!(possible_masking(&first, &[]), 0);
    }

    #[test]
    fn overlap_requires_both_relative_levels_and_similar_absolute_peaks() {
        let mut a = [FLOOR_DB; POINTS];
        let mut b = a;
        assert_eq!(possible_masking(&a, &b), 0);
        a[0] = 0.;
        b[POINTS - 1] = -6.;
        a[256] = -24.;
        b[257] = -30.;
        assert_eq!(possible_masking(&a, &b), 1 << 15);
        a[256] = -24.1;
        assert_eq!(possible_masking(&a, &b), 0);
        a[256] = -23.9;
        assert_eq!(possible_masking(&a, &b), 0);
        a[256] = -24.;
        b[257] = -30.1;
        assert_eq!(possible_masking(&a, &b), 0);
    }

    #[test]
    fn sine_peaks_at_its_frequency_and_tilted_level() {
        for rate_hz in [44_100, 48_000, 96_000, 192_000] {
            // 1 kHz and tones falling between bins.
            for hz in [1_000.0_f64, 1_002.9, 3_517.0, 11_300.0] {
                let mut spectrum = Spectrum::new(rate_hz);
                let samples = sine(rate_hz, hz, spectrum.window_frames(), [0.5; 2]);
                let (found_hz, level) = peak(spectrum.update(&samples, Duration::ZERO));
                let bin_hz = f64::from(rate_hz) / spectrum.window_frames() as f64;
                assert!(
                    (found_hz - hz).abs() <= bin_hz + hz * 0.007,
                    "{hz} Hz at {rate_hz} read as {found_hz} Hz"
                );
                let expected = 20.0 * 0.5_f64.log10() + 4.5 * (found_hz / 1_000.0).log2();
                assert!(
                    (f64::from(level) - expected).abs() <= 0.5,
                    "{hz} Hz at {rate_hz}: {level} dB, expected {expected} dB"
                );
            }
        }
    }

    #[test]
    fn channels_average_in_power() {
        let mut spectrum = Spectrum::new(48_000);
        let samples = sine(48_000, 1_000.0, spectrum.window_frames(), [1.0, 0.0]);
        let (_, level) = peak(spectrum.update(&samples, Duration::ZERO));
        assert!((level + 3.01).abs() <= 0.5, "{level}");
    }

    #[test]
    fn the_sides_average_to_the_power_of_both() {
        let mut spectrum = PowerSpectrum::new(48_000);
        let frames = spectrum.window_frames();
        let mut samples = sine(48_000, 1_000.0, frames, [0.5, 0.1]);
        for (sample, other) in samples
            .iter_mut()
            .zip(sine(48_000, 5_003.0, frames, [0.2, -0.7]))
        {
            sample[0] += other[0];
            sample[1] += other[1];
        }
        let power = spectrum.measure(&samples).to_vec();
        let sides: Vec<_> = spectrum.measure_sides(&samples).collect();
        assert_eq!(sides.len(), power.len());
        for (bin, (&power, [left, right])) in power.iter().zip(sides).enumerate() {
            let mean = (left + right) / 2.0;
            assert!(
                (mean - power).abs() <= power * 1e-3,
                "{bin}: {mean}, {power}"
            );
        }
    }

    #[test]
    fn a_sound_in_one_ear_stays_out_of_the_other() {
        let mut spectrum = PowerSpectrum::new(48_000);
        let samples = sine(48_000, 1_000.0, spectrum.window_frames(), [1.0, 0.0]);
        let (left, right) = spectrum
            .measure_sides(&samples)
            .fold((0.0_f32, 0.0_f32), |(left, right), side| {
                (left.max(side[0]), right.max(side[1]))
            });
        assert!((10.0 * left.log10()).abs() < 1.5, "{left}");
        assert!(10.0 * right.log10() < -100.0, "{right}");
    }

    #[test]
    fn only_the_latest_window_counts() {
        let mut spectrum = Spectrum::new(48_000);
        let frames = spectrum.window_frames();
        let mut samples = sine(48_000, 5_000.0, frames, [1.0; 2]);
        samples.extend(sine(48_000, 200.0, frames, [1.0; 2]));
        let (hz, _) = peak(spectrum.update(&samples, Duration::ZERO));
        assert!((hz - 200.0).abs() < 8.0, "{hz}");
    }

    #[test]
    fn levels_fall_at_a_fixed_rate_down_to_the_floor() {
        let mut spectrum = Spectrum::new(48_000);
        let samples = sine(48_000, 1_000.0, spectrum.window_frames(), [1.0; 2]);
        let (_, loud) = peak(spectrum.update(&samples, Duration::ZERO));
        let (_, half_second) = peak(spectrum.update(&[], Duration::from_millis(500)));
        assert!((loud - half_second - 12.0).abs() < 1e-3);
        let levels = spectrum.update(&[], Duration::from_secs(10));
        assert!(levels.iter().all(|&level| level == FLOOR_DB));
    }

    #[test]
    fn points_above_nyquist_stay_silent() {
        let mut spectrum = Spectrum::new(32_000);
        let samples = sine(32_000, 15_900.0, spectrum.window_frames(), [1.0; 2]);
        let levels = spectrum.update(&samples, Duration::ZERO);
        assert!(
            levels
                .iter()
                .enumerate()
                .all(|(index, &level)| { frequency(index) <= 16_000.0 || level == FLOOR_DB })
        );
    }
}
