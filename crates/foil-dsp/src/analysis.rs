//! Offline measurement of a stereo signal: loudness, peaks, stereo image and spectral balance.

use crate::{
    loudness::{LoudnessError, LoudnessMeter},
    spectrum::PowerSpectrum,
};

/// How often the short-term loudness is measured.
pub const STEPS_PER_SECOND: u32 = 10;
/// Three seconds, the window of the short-term loudness and of the lowest correlation.
pub const WINDOW_STEPS: usize = 30;
pub const OCTAVES_HZ: [f32; 10] = [
    31.25, 62.5, 125., 250., 500., 1_000., 2_000., 4_000., 8_000., 16_000.,
];

/// Third octaves, three for each of [`OCTAVES_HZ`].
pub const BANDS: usize = 3 * OCTAVES_HZ.len();
/// The power in each band of one window of the spectrum, left and right.
pub type BandPower = [[f32; BANDS]; 2];

/// A channel below this mean square has no correlation: -120 dBFS.
const SILENT_POWER: f64 = 1e-12;
/// A quieter window does not count for the lowest correlation: -60 dBFS.
const QUIET_POWER: f64 = 1e-6;
/// Overs this close to the previous one belong to the same place.
const SAME_PLACE_STEPS: usize = 10;

// The first place this close to the extreme is reported, so that rounding cannot move the
// position within a steady sound.
const LOUDNESS_MARGIN_LU: f64 = 0.01;
const PEAK_MARGIN_DB: f64 = 0.01;
const CORRELATION_MARGIN: f64 = 0.001;

/// A value and where it was found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub value: f64,
    /// Counted from the start of the measured signal.
    pub frame: u64,
}

/// What cannot be measured, such as the loudness of silence, is `None`.
#[derive(Clone, Debug, PartialEq)]
pub struct MixMeasurement {
    pub integrated_lufs: Option<f64>,
    /// One for each whole three-second window. Window `k` starts `k` steps after the start.
    /// Silence is negative infinity.
    pub short_term_lufs: Vec<f32>,
    /// The highest short-term loudness, at the start of its window.
    pub loudest: Option<Spot>,
    /// In dBTP.
    pub true_peak: Option<Spot>,
    /// A full-scale sine is -3.01 dBFS.
    pub rms_db: Option<f64>,
    /// From the RMS to the sample peak.
    pub crest_db: Option<f64>,
    pub correlation: Option<f64>,
    /// The lowest correlation of a three-second window, at the start of it.
    pub lowest_correlation: Option<Spot>,
    /// The side's share of the energy: 0 is mono, 50 unrelated channels, 100 opposite ones.
    pub width_percent: Option<f64>,
    /// Relative to the sum of all of [`OCTAVES_HZ`].
    pub octaves_db: Option<[f32; OCTAVES_HZ.len()]>,
    /// The start of the step of every place where a sample exceeds full scale.
    pub overs: Vec<u64>,
}

/// Sums over the frames of one step, or of several.
#[derive(Clone, Copy, Debug, Default)]
struct Step {
    /// K-weighted mean energy.
    energy: f64,
    left: f64,
    right: f64,
    cross: f64,
    /// Linear.
    true_peak: f64,
    sample_peak: f32,
}

impl Step {
    fn add_squares(&mut self, other: &Self) {
        self.left += other.left;
        self.right += other.right;
        self.cross += other.cross;
    }

    /// Over `frames` frames, if both channels have at least the mean square `floor`.
    fn correlation(&self, frames: f64, floor: f64) -> Option<f64> {
        (self.left.min(self.right) >= floor * frames)
            .then(|| (self.cross / (self.left * self.right).sqrt()).clamp(-1., 1.))
    }
}

/// Measures a signal block by block. The result does not depend on the size of the blocks.
/// Allocates; use outside the audio callback.
pub struct MixMeter {
    loudness: LoudnessMeter,
    step_frames: usize,
    /// Whole steps.
    steps: Vec<Step>,
    /// The step being filled and its frames so far.
    current: Step,
    filled: usize,
    spectrum: PowerSpectrum,
    /// Less than one window of the spectrum.
    window: Vec<[f32; 2]>,
    windows: u64,
    /// The first bin of each band, and the end of the last.
    band_edges: [usize; BANDS + 1],
    /// Of the windows since [`Self::take_bands`].
    bands: Vec<BandPower>,
    octave_power: [f64; OCTAVES_HZ.len()],
}

impl MixMeter {
    pub fn new(rate_hz: u32) -> Result<Self, LoudnessError> {
        let loudness = LoudnessMeter::new(rate_hz)?;
        let spectrum = PowerSpectrum::new(rate_hz);
        let len = spectrum.window_frames();
        Ok(Self {
            loudness,
            step_frames: (rate_hz / STEPS_PER_SECOND) as usize,
            steps: Vec::new(),
            current: Step::default(),
            filled: 0,
            window: Vec::with_capacity(len),
            spectrum,
            windows: 0,
            band_edges: std::array::from_fn(|edge| {
                let hz = f64::from(OCTAVES_HZ[0]) * (edge as f64 / 3. - 0.5).exp2();
                let bin = (hz * len as f64 / f64::from(rate_hz)).ceil() as usize;
                bin.min(len / 2 + 1)
            }),
            bands: Vec::new(),
            octave_power: [0.; OCTAVES_HZ.len()],
        })
    }

    pub fn add_frames(&mut self, mut block: &[[f32; 2]]) -> Result<(), LoudnessError> {
        while !block.is_empty() {
            let len = block.len().min(self.step_frames - self.filled);
            let (part, rest) = block.split_at(len);
            block = rest;
            self.loudness.add_frames(part.as_flattened())?;
            let step = &mut self.current;
            step.true_peak = step.true_peak.max(self.loudness.recent_true_peak()?);
            for &[left, right] in part {
                step.sample_peak = step.sample_peak.max(left.abs()).max(right.abs());
                let (left, right) = (f64::from(left), f64::from(right));
                step.left += left * left;
                step.right += right * right;
                step.cross += left * right;
            }
            self.filled += len;
            if self.filled == self.step_frames {
                step.energy = self.loudness.recent_energy()?;
                self.steps.push(std::mem::take(step));
                self.filled = 0;
            }
            self.add_to_spectrum(part);
        }
        Ok(())
    }

    fn add_to_spectrum(&mut self, mut block: &[[f32; 2]]) {
        let len = self.spectrum.window_frames();
        while !block.is_empty() {
            let (part, rest) = block.split_at(block.len().min(len - self.window.len()));
            block = rest;
            self.window.extend_from_slice(part);
            if self.window.len() == len {
                self.measure_octaves();
                self.window.copy_within(len / 2.., 0);
                self.window.truncate(len / 2);
            }
        }
    }

    fn measure_octaves(&mut self) {
        let mut bins = self
            .spectrum
            .measure_sides(&self.window)
            .skip(self.band_edges[0]);
        let mut bands: BandPower = [[0.; BANDS]; 2];
        for (band, edges) in self.band_edges.windows(2).enumerate() {
            let (mut left, mut right) = (0., 0.);
            for sides in bins.by_ref().take(edges[1] - edges[0]) {
                left += f64::from(sides[0]);
                right += f64::from(sides[1]);
            }
            self.octave_power[band / 3] += (left + right) / 2.;
            bands[0][band] = left as f32;
            bands[1][band] = right as f32;
        }
        self.bands.push(bands);
        self.windows += 1;
    }

    /// The windows that were completed since the last call. Meters that were given the same
    /// frames return equally many.
    pub fn take_bands(&mut self) -> Vec<BandPower> {
        std::mem::take(&mut self.bands)
    }

    pub fn finish(mut self) -> Result<MixMeasurement, LoudnessError> {
        if self.windows == 0 && !self.window.is_empty() {
            self.measure_octaves();
        }
        let whole = self.steps.len();
        let frames = (whole * self.step_frames + self.filled) as f64;
        if self.filled > 0 {
            self.steps.push(self.current);
        }
        let Self {
            loudness,
            step_frames,
            steps,
            octave_power,
            ..
        } = self;
        let loudness = loudness.finish()?;
        let frame_of = |step: usize| (step * step_frames) as u64;

        let mut total = Step::default();
        for step in &steps {
            total.add_squares(step);
            total.sample_peak = total.sample_peak.max(step.sample_peak);
        }
        let squares = total.left + total.right;
        let rms_db = (squares > 0.).then(|| 10. * (squares / (2. * frames)).log10());

        let windows = || steps[..whole].windows(WINDOW_STEPS);
        let short_term: Vec<f64> = windows()
            .map(|window| {
                let energy: f64 = window.iter().map(|step| step.energy).sum();
                10. * (energy / WINDOW_STEPS as f64).log10() - 0.691
            })
            .collect();
        let window_frames = (WINDOW_STEPS * step_frames) as f64;
        let correlations = windows().map(|window| {
            let mut sum = Step::default();
            window.iter().for_each(|step| sum.add_squares(step));
            sum.correlation(window_frames, QUIET_POWER)
        });
        let lowest = correlations
            .clone()
            .flatten()
            .min_by(f64::total_cmp)
            .and_then(|value| {
                let is_lowest = |found: f64| found <= value + CORRELATION_MARGIN;
                let step = correlations
                    .clone()
                    .position(|found| found.is_some_and(is_lowest))?;
                Some(Spot {
                    value,
                    frame: frame_of(step),
                })
            });

        let true_peak = loudness.true_peak_dbtp();
        let peak_step = steps
            .iter()
            .position(|step| 20. * step.true_peak.log10() >= true_peak - PEAK_MARGIN_DB)
            // The peak only shows after the last frame.
            .unwrap_or(steps.len().saturating_sub(1));

        let mut overs = Vec::new();
        let mut last = None;
        for (index, step) in steps.iter().enumerate() {
            if step.sample_peak > 1. {
                if last.is_none_or(|last| index - last > SAME_PLACE_STEPS) {
                    overs.push(frame_of(index));
                }
                last = Some(index);
            }
        }

        let octave_sum: f64 = octave_power.iter().sum();
        Ok(MixMeasurement {
            integrated_lufs: loudness.integrated_lufs(),
            loudest: first_highest(&short_term, LOUDNESS_MARGIN_LU).map(|(step, value)| Spot {
                value,
                frame: frame_of(step),
            }),
            short_term_lufs: short_term.into_iter().map(|lufs| lufs as f32).collect(),
            true_peak: true_peak.is_finite().then_some(Spot {
                value: true_peak,
                frame: frame_of(peak_step),
            }),
            rms_db,
            crest_db: rms_db.map(|rms| 20. * f64::from(total.sample_peak).log10() - rms),
            correlation: total
                .correlation(frames, SILENT_POWER)
                .filter(|_| frames > 0.),
            lowest_correlation: lowest,
            width_percent: (squares > 0.)
                .then(|| (100. * (squares - 2. * total.cross) / (2. * squares)).clamp(0., 100.)),
            octaves_db: (octave_sum > 0.)
                .then(|| octave_power.map(|power| (10. * (power / octave_sum).log10()) as f32)),
            overs,
        })
    }
}

/// The highest finite value, and the first index within `margin` of it.
fn first_highest(values: &[f64], margin: f64) -> Option<(usize, f64)> {
    let highest = values.iter().copied().max_by(f64::total_cmp)?;
    let first = values.iter().position(|&value| value >= highest - margin)?;
    highest.is_finite().then_some((first, highest))
}

#[cfg(test)]
pub(crate) mod tests;
