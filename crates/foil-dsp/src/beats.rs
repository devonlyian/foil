//! Beat and downbeat detection in a stereo recording.
//!
//! Frames are streamed into [`BeatDetector`], which keeps one analysis window of audio and a few
//! numbers per 5 ms. Positions in a [`BeatEstimate`] count from the first pushed frame.

use std::sync::Arc;

use crate::wav::SAMPLE_RATES_HZ;

mod onsets;
mod track;

#[cfg(test)]
mod tests;

use onsets::{Onset, Onsets};

/// Most beats an estimate holds.
pub const MAX_BEATS: usize = 65_536;

const DEFAULT_REFERENCE_BPM: f64 = 120.0;
const MIN_BEATS: usize = 4;
const MIN_CORRELATION: f64 = 0.35;
const MIN_COVERAGE: f64 = 0.7;
/// Share by which the best downbeat phase must lead the second.
const DOWNBEAT_MARGIN: f64 = 0.15;

#[derive(Debug, thiserror::Error, Clone, Copy, PartialEq, Eq)]
pub enum BeatError {
    #[error("Unsupported input for beat detection")]
    InvalidInput,
    #[error("Beat detection received a non-finite sample")]
    NonFinite,
    #[error("The audio is too long for beat detection; choose a shorter excerpt")]
    Limit,
    #[error("No steady beat could be measured")]
    Unmeasurable,
}

/// Beats found in a recording, in frame order.
#[derive(Debug, Clone)]
pub struct BeatEstimate {
    frames: Arc<[u64]>,
    first_downbeat: usize,
    downbeat_certain: bool,
    bpm: f64,
    confidence: f64,
}

impl BeatEstimate {
    /// Source frame of each beat, strictly increasing, at least two.
    pub fn frames(&self) -> &[u64] {
        &self.frames
    }

    /// Index in [`Self::frames`] of the first beat that starts a bar.
    pub fn first_downbeat(&self) -> usize {
        self.first_downbeat
    }

    /// `false` when the user has to choose the first beat of the bar.
    pub fn downbeat_certain(&self) -> bool {
        self.downbeat_certain
    }

    /// Typical tempo in quarter notes per minute.
    pub fn bpm(&self) -> f64 {
        self.bpm
    }

    /// From 0 to 1.
    pub fn confidence(&self) -> f64 {
        self.confidence
    }

    /// The same beats in a recording that starts `offset` frames before the analyzed audio.
    pub fn shifted(self, offset: u64) -> Result<Self, BeatError> {
        let last = self.frames.last().copied().unwrap_or_default();
        last.checked_add(offset).ok_or(BeatError::Limit)?;
        Ok(Self {
            frames: self.frames.iter().map(|frame| frame + offset).collect(),
            ..self
        })
    }

    /// Every other beat, keeping the chosen downbeat.
    pub fn half(&self) -> Result<Self, BeatError> {
        let frames: Arc<[u64]> = self
            .frames
            .iter()
            .copied()
            .skip(self.first_downbeat % 2)
            .step_by(2)
            .collect();
        if frames.len() < 2 {
            return Err(BeatError::Unmeasurable);
        }
        Ok(Self {
            frames,
            first_downbeat: self.first_downbeat / 2,
            bpm: self.bpm / 2.0,
            downbeat_certain: self.downbeat_certain,
            confidence: self.confidence,
        })
    }

    /// A further beat halfway between each two.
    pub fn double(&self) -> Result<Self, BeatError> {
        let len = (self.frames.len() * 2).saturating_sub(1);
        if len > MAX_BEATS {
            return Err(BeatError::Limit);
        }
        let mut frames = Vec::with_capacity(len);
        for pair in self.frames.windows(2) {
            let middle = pair[0] + (pair[1] - pair[0]) / 2;
            if middle == pair[0] {
                return Err(BeatError::Limit);
            }
            frames.extend([pair[0], middle]);
        }
        frames.extend(self.frames.last());
        Ok(Self {
            frames: frames.into(),
            first_downbeat: self.first_downbeat * 2,
            bpm: self.bpm * 2.0,
            downbeat_certain: self.downbeat_certain,
            confidence: self.confidence,
        })
    }

    /// The user's choice of the beat that starts a bar.
    pub fn with_first_downbeat(&self, index: usize) -> Result<Self, BeatError> {
        if index >= self.frames.len() {
            return Err(BeatError::InvalidInput);
        }
        Ok(Self {
            first_downbeat: index,
            downbeat_certain: true,
            ..self.clone()
        })
    }
}

/// Streaming beat detector for one meter.
pub struct BeatDetector {
    rate_hz: u32,
    beats_per_bar: u8,
    denominator: u8,
    reference_bpm: f64,
    onsets: Onsets,
}

impl BeatDetector {
    /// Beats are the `denominator` notes of a bar of `beats_per_bar` of them.
    pub fn new(rate_hz: u32, beats_per_bar: u8, denominator: u8) -> Result<Self, BeatError> {
        if !SAMPLE_RATES_HZ.contains(&rate_hz)
            || !(1..=32).contains(&beats_per_bar)
            || !(denominator.is_power_of_two() && denominator <= 64)
        {
            return Err(BeatError::InvalidInput);
        }
        Ok(Self {
            rate_hz,
            beats_per_bar,
            denominator,
            reference_bpm: DEFAULT_REFERENCE_BPM,
            onsets: Onsets::new(rate_hz),
        })
    }

    /// The tempo in quarter notes per minute that decides between half and double readings.
    /// It is 120 unless set.
    pub fn with_reference_bpm(mut self, bpm: f64) -> Result<Self, BeatError> {
        if !(bpm.is_finite() && bpm > 0.0) {
            return Err(BeatError::InvalidInput);
        }
        self.reference_bpm = bpm;
        Ok(self)
    }

    /// Takes the next frames. A rejected call leaves the detector unchanged.
    pub fn push(&mut self, frames: &[[f32; 2]]) -> Result<(), BeatError> {
        self.onsets.push(frames)
    }

    pub fn finish(self) -> Result<BeatEstimate, BeatError> {
        let hop_frames = self.onsets.hop_frames;
        let (hops, onsets) = self.onsets.finish()?;
        if onsets.len() < MIN_BEATS {
            return Err(BeatError::Unmeasurable);
        }
        if onsets.len() > MAX_BEATS {
            return Err(BeatError::Limit);
        }

        let rate_hz = f64::from(self.rate_hz);
        // Frames per beat at one quarter note per minute.
        let beat_frames = rate_hz * 240.0 / f64::from(self.denominator);
        let windows = track::periods(&hops, hop_frames, beat_frames, self.reference_bpm);
        if windows.is_empty() {
            return Err(BeatError::Unmeasurable);
        }
        let correlation =
            windows.iter().map(|window| window.correlation).sum::<f64>() / windows.len() as f64;
        if correlation < MIN_CORRELATION {
            return Err(BeatError::Unmeasurable);
        }

        let path = track::path(&onsets, &windows);
        let (Some(&first), Some(&last)) = (path.first(), path.last()) else {
            return Err(BeatError::Unmeasurable);
        };
        let span = onsets[onsets.len() - 1].frame - onsets[0].frame;
        let coverage = (onsets[last].frame - onsets[first].frame) as f64 / span as f64;
        if path.len() < MIN_BEATS || coverage < MIN_COVERAGE {
            return Err(BeatError::Unmeasurable);
        }

        let beats: Vec<&Onset> = path.iter().map(|&index| &onsets[index]).collect();
        let mut intervals: Vec<u64> = beats
            .windows(2)
            .map(|pair| pair[1].frame - pair[0].frame)
            .collect();
        let middle = intervals.len() / 2;
        let (below, &mut upper, _) = intervals.select_nth_unstable(middle);
        // An odd number of beats has an even number of intervals.
        let median = if beats.len() % 2 == 1 {
            let lower = below.iter().copied().max().unwrap_or(upper);
            (lower as f64 + upper as f64) / 2.0
        } else {
            upper as f64
        };
        let (first_downbeat, downbeat_certain) = downbeat(&beats, usize::from(self.beats_per_bar));

        Ok(BeatEstimate {
            frames: beats.iter().map(|beat| beat.frame).collect(),
            first_downbeat,
            downbeat_certain,
            bpm: beat_frames / median,
            confidence: (correlation * coverage).clamp(0.0, 1.0),
        })
    }
}

/// The bar phase whose beats have the strongest mean attack and low end, and whether it leads
/// clearly over at least two bars.
fn downbeat(beats: &[&Onset], beats_per_bar: usize) -> (usize, bool) {
    let loudest = |value: fn(&Onset) -> f32| {
        beats
            .iter()
            .map(|beat| value(beat))
            .fold(f32::MIN_POSITIVE, f32::max)
    };
    let strength = loudest(|beat| beat.strength);
    let low = loudest(|beat| beat.low);
    let mut best = (0, 0.0_f64);
    let mut second = 0.0_f64;
    for phase in 0..beats_per_bar.min(beats.len()) {
        let (sum, count) = beats.iter().skip(phase).step_by(beats_per_bar).fold(
            (0.0, 0_u32),
            |(sum, count), beat| {
                let score = f64::from(beat.strength / strength) + f64::from(beat.low / low);
                (sum + score, count + 1)
            },
        );
        let mean = sum / f64::from(count);
        if mean > best.1 {
            second = best.1;
            best = (phase, mean);
        } else {
            second = second.max(mean);
        }
    }
    let certain = beats.len() >= beats_per_bar * 2
        && (beats_per_bar == 1 || best.1 - second >= best.1 * DOWNBEAT_MARGIN);
    (best.0, certain)
}
