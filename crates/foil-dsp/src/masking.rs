//! Estimates how much of each channel the others that play into the same output cover.
//!
//! The spread of masking along the basilar membrane, the threshold and the loudness weights follow
//! Painter & Spanias, "A Review of Algorithms for Perceptual Coding of Digital Audio Signals"
//! (1997), equations 3, 4, 6 and 12.

use std::ops::Range;

use crate::{
    analysis::{BANDS, BandPower, OCTAVES_HZ},
    spectrum::window_frames,
};

/// A band this far below the others cannot be heard: noise masking a tone.
const MASKED_BELOW_DB: f64 = 5.5;
/// Bands quieter than the loudest of the channel by this much do not count.
const HEARD_RANGE_DB: f64 = 40.;
/// Loudness grows with this power of the band power.
const LOUDNESS_EXPONENT: f32 = 0.23;
/// A quieter window does not count. A full-scale sine is about 1.
const QUIET_POWER: f32 = 1e-8;
/// Less than this of the other ear's power is rounding of the transform the ears share.
const LEAKED_POWER: f32 = 1e-6;
/// The masked share from which a window belongs to a passage.
const MASKED_SHARE: f64 = 0.5;
/// The share is averaged this far to each side.
const SMOOTH_SECONDS: f64 = 0.5;
/// Shorter passages are dropped and shorter gaps closed.
const PASSAGE_SECONDS: f64 = 1.;

const BANDS_PER_OCTAVE: usize = BANDS / OCTAVES_HZ.len();

#[derive(Clone, Debug, PartialEq)]
pub struct Masking<K> {
    /// The share of the channel that the others cover. `None` without a sound to measure.
    pub percent: Option<f64>,
    /// What each other channel adds to `percent`, the largest first and without zeros.
    pub maskers: Vec<(K, f64)>,
    pub octaves_percent: [Option<f32>; OCTAVES_HZ.len()],
    pub passages: Vec<MaskedPassage<K>>,
}

/// Where the channel is mostly covered.
#[derive(Clone, Debug, PartialEq)]
pub struct MaskedPassage<K> {
    /// Counted from the start of the measured signal.
    pub frames: Range<u64>,
    /// The channel that covers the most of it.
    pub masker: K,
}

#[derive(Clone, Copy, Debug, Default)]
struct Window {
    weight: f32,
    masked: f32,
    /// The channel that covers the most, and how much of `masked` is its.
    top: u32,
    top_share: f32,
}

/// What is known about one channel so far.
struct Tally {
    octaves: [(f64, f64); OCTAVES_HZ.len()],
    /// The masked weight by the channel that covers it.
    shares: Vec<f64>,
    windows: Vec<Window>,
}

/// Compares the channels that are mixed in one place, window by window.
/// Allocates; use outside the audio callback.
pub struct MaskingMeter<K> {
    channels: Vec<K>,
    rate_hz: u32,
    /// `[b][a]`: how much of the power in band `a` excites band `b`.
    spread: Box<[[f32; BANDS]; BANDS]>,
    tallies: Vec<Tally>,
    /// Of the current window, by channel.
    excitations: Vec<BandPower>,
    /// Of the current window and channel, by the channel that covers it.
    shares: Vec<f64>,
}

impl<K: Copy + Eq> MaskingMeter<K> {
    /// `channels` are mixed in one place.
    pub fn new(channels: Vec<K>, rate_hz: u32) -> Self {
        let count = channels.len();
        Self {
            channels,
            rate_hz,
            spread: spread(),
            tallies: (0..count)
                .map(|_| Tally {
                    octaves: Default::default(),
                    shares: vec![0.; count],
                    windows: Vec::new(),
                })
                .collect(),
            excitations: vec![[[0.; BANDS]; 2]; count],
            shares: vec![0.; count],
        }
    }

    /// The next windows of each channel, in the order of the channels and equally many.
    pub fn add(&mut self, bands: &[&[BandPower]]) {
        debug_assert_eq!(bands.len(), self.channels.len());
        let windows = bands.first().map_or(0, |windows| windows.len());
        debug_assert!(bands.iter().all(|channel| channel.len() == windows));
        for window in 0..windows {
            let mut total = [[0.; BANDS]; 2];
            for (excitation, channel) in self.excitations.iter_mut().zip(bands) {
                for ((excited, power), total) in
                    excitation.iter_mut().zip(&channel[window]).zip(&mut total)
                {
                    for ((excited, total), spread) in
                        excited.iter_mut().zip(total).zip(self.spread.iter())
                    {
                        *excited = power.iter().zip(spread).map(|(a, b)| a * b).sum();
                        *total += *excited;
                    }
                }
            }
            for (index, channel) in bands.iter().enumerate() {
                self.add_window(index, &channel[window], &total);
            }
        }
    }

    /// Adds one window of channel `index`. `total` is the excitation by all channels.
    fn add_window(&mut self, index: usize, power: &BandPower, total: &BandPower) {
        let tally = &mut self.tallies[index];
        let weights = weights(power);
        let threshold = from_db(-MASKED_BELOW_DB) as f32;
        let excitation = &self.excitations[index];
        self.shares.fill(0.);
        let (mut weight, mut masked) = (0., 0.);
        for (band, band_weight) in weights.into_iter().enumerate() {
            if band_weight == 0. {
                continue;
            }
            weight += band_weight;
            let octave = &mut tally.octaves[band / BANDS_PER_OCTAVE];
            octave.0 += band_weight;
            let heard = (0..2).any(|ear| {
                let excited = excitation[ear][band];
                power[ear][band] > power[1 - ear][band] * LEAKED_POWER
                    && excited > (total[ear][band] - excited) * threshold
            });
            if heard {
                continue;
            }
            masked += band_weight;
            octave.1 += band_weight;
            let both_ears =
                |excitation: &BandPower| f64::from(excitation[0][band] + excitation[1][band]);
            let others = || {
                let channels = self.excitations.iter().enumerate();
                channels.filter(|&(other, _)| other != index)
            };
            let sum: f64 = others().map(|(_, other)| both_ears(other)).sum();
            for (other, excitation) in others() {
                self.shares[other] += band_weight * both_ears(excitation) / sum;
            }
        }
        let mut window = Window {
            weight: weight as f32,
            masked: masked as f32,
            ..Window::default()
        };
        for (other, (sum, &share)) in tally.shares.iter_mut().zip(&self.shares).enumerate() {
            *sum += share;
            if share as f32 > window.top_share {
                window.top = other as u32;
                window.top_share = share as f32;
            }
        }
        tally.windows.push(window);
    }

    /// In the order of the channels.
    pub fn finish(self) -> Vec<Masking<K>> {
        let percent =
            |(weight, masked): (f64, f64)| (weight > 0.).then_some(100. * masked / weight);
        self.tallies
            .iter()
            .map(|tally| {
                let sum = tally
                    .octaves
                    .iter()
                    .fold((0., 0.), |sum, octave| (sum.0 + octave.0, sum.1 + octave.1));
                let mut maskers: Vec<_> = self
                    .channels
                    .iter()
                    .zip(&tally.shares)
                    .filter(|&(_, &share)| share > 0.)
                    .map(|(&channel, share)| (channel, 100. * share / sum.0))
                    .collect();
                maskers.sort_by(|a, b| b.1.total_cmp(&a.1));
                Masking {
                    percent: percent(sum),
                    maskers,
                    octaves_percent: tally
                        .octaves
                        .map(|octave| percent(octave).map(|percent| percent as f32)),
                    passages: self.passages(&tally.windows),
                }
            })
            .collect()
    }

    fn passages(&self, windows: &[Window]) -> Vec<MaskedPassage<K>> {
        let hop = window_frames(self.rate_hz) as u64 / 2;
        // A window stands for the frames that are nearer to its middle than to that of the next.
        let frames = |windows: &Range<usize>| {
            let start = match windows.start as u64 {
                0 => 0,
                first => first * hop + hop / 2,
            };
            start..windows.end as u64 * hop + hop / 2
        };
        let rate = f64::from(self.rate_hz);
        let smooth = (SMOOTH_SECONDS * rate / hop as f64).round() as usize;
        let shortest = (PASSAGE_SECONDS * rate) as u64;

        let mut runs: Vec<Range<usize>> = Vec::new();
        for (index, window) in windows.iter().enumerate() {
            let near =
                &windows[index.saturating_sub(smooth)..windows.len().min(index + smooth + 1)];
            let (weight, masked) = near.iter().fold((0., 0.), |sum, window| {
                (
                    sum.0 + f64::from(window.weight),
                    sum.1 + f64::from(window.masked),
                )
            });
            if window.weight == 0. || masked < MASKED_SHARE * weight {
                continue;
            }
            let run = index..index + 1;
            match runs.last_mut() {
                Some(last) if frames(&run).start - frames(last).end < shortest => {
                    last.end = run.end;
                }
                _ => runs.push(run),
            }
        }
        runs.into_iter()
            .filter_map(|run| {
                let frames = frames(&run);
                if frames.end - frames.start < shortest {
                    return None;
                }
                let mut shares = vec![0.; self.channels.len()];
                for window in &windows[run] {
                    shares[window.top as usize] += f64::from(window.top_share);
                }
                let (masker, _) = self
                    .channels
                    .iter()
                    .zip(shares)
                    .filter(|&(_, share)| share > 0.)
                    .max_by(|a, b| a.1.total_cmp(&b.1))?;
                Some(MaskedPassage {
                    frames,
                    masker: *masker,
                })
            })
            .collect()
    }
}

fn from_db(db: f64) -> f64 {
    10_f64.powf(db / 10.)
}

/// How much each band adds to the loudness of the window.
fn weights(power: &BandPower) -> [f64; BANDS] {
    let mean: [f32; BANDS] = std::array::from_fn(|band| (power[0][band] + power[1][band]) / 2.);
    if mean.iter().sum::<f32>() <= QUIET_POWER {
        return [0.; BANDS];
    }
    let loudest = mean.iter().copied().fold(0., f32::max);
    let floor = loudest * from_db(-HEARD_RANGE_DB) as f32;
    mean.map(|power| {
        if power > floor {
            f64::from(power.powf(LOUDNESS_EXPONENT))
        } else {
            0.
        }
    })
}

/// The Schroeder spreading function between the middles of the bands.
fn spread() -> Box<[[f32; BANDS]; BANDS]> {
    let bark: [f64; BANDS] = std::array::from_fn(|band| {
        let octaves = (band as f64 - 1.) / BANDS_PER_OCTAVE as f64;
        let hz = f64::from(OCTAVES_HZ[0]) * octaves.exp2();
        13. * (0.00076 * hz).atan() + 3.5 * (hz / 7_500.).powi(2).atan()
    });
    Box::new(bark.map(|to| {
        bark.map(|from| {
            let distance = to - from + 0.474;
            from_db(15.81 + 7.5 * distance - 17.5 * distance.hypot(1.)) as f32
        })
    }))
}

#[cfg(test)]
mod tests;
