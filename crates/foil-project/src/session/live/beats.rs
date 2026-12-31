//! The beat grid of a backing track and the corrections a user makes to it.
//!
//! Every value is valid: an edit returns a new grid or leaves the old one.

use std::sync::Arc;

use super::LiveError;
use crate::time::{TICKS_PER_SECOND, Time};

/// Most beats a grid holds.
pub const MAX_BEATS: usize = 65_535;
const MIN_BPM: u64 = 20;
const MAX_BPM: u64 = 400;
/// One step of [`BeatMap::nudge`], 10 ms.
const NUDGE_TICKS: u64 = TICKS_PER_SECOND / 100;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Meter {
    TwoFour,
    ThreeFour,
    #[default]
    FourFour,
    SixEight,
}

impl Meter {
    pub const fn new(numerator: u8, denominator: u8) -> Option<Self> {
        Some(match (numerator, denominator) {
            (2, 4) => Self::TwoFour,
            (3, 4) => Self::ThreeFour,
            (4, 4) => Self::FourFour,
            (6, 8) => Self::SixEight,
            _ => return None,
        })
    }

    pub const fn numerator(self) -> u8 {
        match self {
            Self::TwoFour => 2,
            Self::ThreeFour => 3,
            Self::FourFour => 4,
            Self::SixEight => 6,
        }
    }

    pub const fn denominator(self) -> u8 {
        match self {
            Self::TwoFour | Self::ThreeFour | Self::FourFour => 4,
            Self::SixEight => 8,
        }
    }
}

/// Beats in the units of the meter's denominator, inside one track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeatMap {
    meter: Meter,
    duration: Time,
    beats: Arc<[Time]>,
    first_downbeat: usize,
    downbeat_certain: bool,
}

impl BeatMap {
    /// `beats` must increase strictly, end before `duration` and stay between 20 and 400 quarter
    /// notes per minute.
    pub fn new(
        meter: Meter,
        duration: Time,
        beats: impl Into<Arc<[Time]>>,
        first_downbeat: usize,
        downbeat_certain: bool,
    ) -> Result<Self, LiveError> {
        let beats = beats.into();
        // A quarter note lasts 60 s / BPM, a beat 4 / denominator of that.
        let beat_bpm = 240 * TICKS_PER_SECOND;
        let denominator = u64::from(meter.denominator());
        let valid = (2..=MAX_BEATS).contains(&beats.len())
            && first_downbeat < beats.len()
            && beats.last().is_some_and(|&last| last < duration)
            && beats.windows(2).all(|pair| {
                pair[1]
                    .ticks()
                    .checked_sub(pair[0].ticks())
                    .is_some_and(|ticks| {
                        let scaled = ticks.saturating_mul(denominator);
                        scaled.saturating_mul(MAX_BPM) >= beat_bpm
                            && scaled.saturating_mul(MIN_BPM) <= beat_bpm
                    })
            });
        if !valid {
            return Err(LiveError::InvalidBeatMap);
        }
        Ok(Self {
            meter,
            duration,
            beats,
            first_downbeat,
            downbeat_certain,
        })
    }

    /// A steady grid through `downbeat` across the whole track.
    pub fn regular(
        meter: Meter,
        duration: Time,
        bpm: f64,
        downbeat: Time,
    ) -> Result<Self, LiveError> {
        if !(MIN_BPM as f64..=MAX_BPM as f64).contains(&bpm) || downbeat >= duration {
            return Err(LiveError::InvalidBeatMap);
        }
        let interval = 240. * TICKS_PER_SECOND as f64 / (f64::from(meter.denominator()) * bpm);
        let offset = |index: usize| (index as f64 * interval).round() as u64;
        let mut beats: Vec<Time> = (1..=MAX_BEATS)
            .map_while(|index| downbeat.ticks().checked_sub(offset(index)))
            .map(Time::from_ticks)
            .collect();
        beats.reverse();
        let first_downbeat = beats.len();
        beats.extend(
            (0..=MAX_BEATS)
                .map(|index| Time::from_ticks(downbeat.ticks().saturating_add(offset(index))))
                .take_while(|&beat| beat < duration),
        );
        Self::new(meter, duration, beats, first_downbeat, true)
    }

    pub const fn meter(&self) -> Meter {
        self.meter
    }

    /// The length of the track the beats lie in.
    pub const fn duration(&self) -> Time {
        self.duration
    }

    pub fn beats(&self) -> &[Time] {
        &self.beats
    }

    /// Index of the beat that starts bar 1.
    pub const fn first_downbeat(&self) -> usize {
        self.first_downbeat
    }

    /// `false` while the user still has to confirm the first beat of the bar.
    pub const fn downbeat_certain(&self) -> bool {
        self.downbeat_certain
    }

    pub fn with_meter(&self, meter: Meter) -> Result<Self, LiveError> {
        Self::new(
            meter,
            self.duration,
            Arc::clone(&self.beats),
            self.first_downbeat,
            self.downbeat_certain,
        )
    }

    /// Also confirms the downbeat.
    pub fn with_first_downbeat(&self, index: usize) -> Result<Self, LiveError> {
        Self::new(
            self.meter,
            self.duration,
            Arc::clone(&self.beats),
            index,
            true,
        )
    }

    /// Puts one beat at `time`, between its neighbors.
    pub fn move_beat(&self, index: usize, time: Time) -> Result<Self, LiveError> {
        let mut beats = self.beats.to_vec();
        *beats.get_mut(index).ok_or(LiveError::InvalidBeatMap)? = time;
        self.with_beats(beats, self.first_downbeat)
    }

    /// Moves one beat by 10 ms.
    pub fn nudge(&self, index: usize, later: bool) -> Result<Self, LiveError> {
        let ticks = self
            .beats
            .get(index)
            .ok_or(LiveError::InvalidBeatMap)?
            .ticks();
        let ticks = if later {
            ticks.checked_add(NUDGE_TICKS)
        } else {
            ticks.checked_sub(NUDGE_TICKS)
        };
        self.move_beat(
            index,
            Time::from_ticks(ticks.ok_or(LiveError::InvalidBeatMap)?),
        )
    }

    /// Adds a beat. The same beat stays the downbeat.
    pub fn insert(&self, time: Time) -> Result<Self, LiveError> {
        let index = self.beats.partition_point(|&beat| beat < time);
        let mut beats = self.beats.to_vec();
        beats.insert(index, time);
        self.with_beats(
            beats,
            self.first_downbeat + usize::from(index <= self.first_downbeat),
        )
    }

    /// Removes a beat other than the downbeat.
    pub fn remove(&self, index: usize) -> Result<Self, LiveError> {
        if index == self.first_downbeat {
            return Err(LiveError::DownbeatRemoval);
        }
        if index >= self.beats.len() {
            return Err(LiveError::InvalidBeatMap);
        }
        let mut beats = self.beats.to_vec();
        beats.remove(index);
        self.with_beats(
            beats,
            self.first_downbeat - usize::from(index < self.first_downbeat),
        )
    }

    /// Every other beat, keeping the downbeat.
    pub fn half(&self) -> Result<Self, LiveError> {
        let beats: Vec<Time> = self
            .beats
            .iter()
            .copied()
            .skip(self.first_downbeat % 2)
            .step_by(2)
            .collect();
        self.with_beats(beats, self.first_downbeat / 2)
    }

    /// A further beat halfway between each two.
    pub fn double(&self) -> Result<Self, LiveError> {
        let mut beats = Vec::with_capacity(self.beats.len() * 2);
        for pair in self.beats.windows(2) {
            let middle = pair[0].ticks() + (pair[1].ticks() - pair[0].ticks()) / 2;
            beats.extend([pair[0], Time::from_ticks(middle)]);
        }
        beats.extend(self.beats.last());
        self.with_beats(beats, self.first_downbeat * 2)
    }

    fn with_beats(&self, beats: Vec<Time>, first_downbeat: usize) -> Result<Self, LiveError> {
        Self::new(
            self.meter,
            self.duration,
            beats,
            first_downbeat,
            self.downbeat_certain,
        )
    }
}
