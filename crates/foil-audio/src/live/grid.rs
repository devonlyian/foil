//! The beat grid of one backing track at the output rate, and its monitor click.
//!
//! A tempo map starts at pulse zero on a bar line, but a backing track may begin anywhere in a
//! bar. The first beat interval is extended to the left to a virtual bar line at or before the
//! file start; the map's timeline is therefore `offset_frames` ahead of the backing frames.

use foil_project::session::live::{BeatMap, LiveSong};
use foil_project::time::{
    MeterChange, TICKS_PER_SECOND, TempoMap, TempoPoint, TempoRate, Time, TimeError, Transition,
};

use super::LiveAudioError;
use crate::recording::BeatGrid;
use crate::render::Click;

/// A position in bars of the backing track. The bar of the chosen first beat is 1, so an intro
/// before it counts 0 and below.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BarPosition {
    pub bar: i64,
    pub beat: u8,
}

/// Built on a preparing thread; queries and `click` do not allocate.
pub struct LiveGrid {
    pub(crate) grid: BeatGrid,
    /// Timeline frame of the first backing frame.
    pub(crate) offset_frames: u64,
    /// Whole bars between the virtual bar line and the chosen first beat, when the beat is known.
    lead_bars: Option<i64>,
    click: Click,
}

impl LiveGrid {
    /// A song without a confirmed beat gets an unsynced grid: no click and no bar display.
    pub fn new(song: &LiveSong, rate_hz: u32) -> Result<Self, LiveAudioError> {
        Time::from_ticks(0)
            .frame_at(rate_hz)
            .map_err(|_| LiveAudioError::Invalid)?;
        let beats = song
            .media()
            .analysis()
            .beats
            .as_ref()
            .filter(|beats| beats.downbeat_certain());
        let (tempo, offset, lead_bars) = match beats {
            Some(beats) => {
                let (tempo, offset, lead_bars) = tempo_map(beats).map_err(time_error)?;
                (tempo, offset, Some(lead_bars))
            }
            None => (TempoMap::audio(), Time::from_ticks(0), None),
        };
        Ok(Self {
            grid: BeatGrid::new(rate_hz, &tempo),
            offset_frames: offset.frame_at(rate_hz).map_err(time_error)?,
            lead_bars,
            click: Click::new(rate_hz),
        })
    }

    /// Whether beats may drive the click and tempo-synced effects.
    pub fn is_synced(&self) -> bool {
        self.lead_bars.is_some()
    }

    /// The timeline frame of a backing frame.
    pub(crate) fn timeline(&self, backing_frame: u64) -> u64 {
        self.offset_frames.saturating_add(backing_frame)
    }

    pub fn bar_at(&self, backing_frame: u64) -> Option<BarPosition> {
        let lead_bars = self.lead_bars?;
        let frame = self.timeline(backing_frame);
        let meter = self.grid.meter_at_frame(frame);
        let mut beat = self.grid.pulse_at_frame(frame) as u64 / meter.beat_pulses();
        // A beat begins on its rounded frame, the one the click sounds on.
        if self
            .grid
            .frame_at_pulse((beat + 1) * meter.beat_pulses())
            .is_ok_and(|next| next <= frame)
        {
            beat += 1;
        }
        let beats_per_bar = u64::from(meter.numerator());
        Some(BarPosition {
            bar: (beat / beats_per_bar) as i64 - lead_bars + 1,
            beat: (beat % beats_per_bar) as u8 + 1,
        })
    }

    /// The mono click for the next `frames` of the backing track, at most one render block.
    /// Consecutive calls continue a click's tail; a jump or `enabled == false` drops it.
    pub(crate) fn click(
        &mut self,
        backing_frame: u64,
        frames: usize,
        enabled: bool,
    ) -> Option<&[f32]> {
        let first = self.timeline(backing_frame);
        let enabled = enabled && self.lead_bars.is_some();
        self.click.block(&self.grid, first, frames, false, enabled)
    }
}

fn time_error(error: TimeError) -> LiveAudioError {
    LiveAudioError::Message(error.to_string())
}

/// The tempo map, the time of the file start on it, and the bars before the first downbeat.
fn tempo_map(map: &BeatMap) -> Result<(TempoMap, Time, i64), TimeError> {
    let beats = map.beats();
    let meter = map.meter();
    let meter = MeterChange::new(1, meter.numerator(), meter.denominator())?;
    let beats_per_bar = u64::from(meter.numerator());
    let downbeat = map.first_downbeat() as u64;
    // `BeatMap` holds at least two strictly increasing beats.
    let first = beats[0].ticks();
    let interval = beats[1].ticks() - first;
    // Virtual beats before the first one: enough to reach the file start, ending on a bar line.
    let reach = first.div_ceil(interval);
    let lead = reach + (beats_per_bar - (downbeat + reach) % beats_per_bar) % beats_per_bar;
    let offset = lead.checked_mul(interval).ok_or(TimeError::Overflow)? - first;

    let quarter_seconds = |interval: u64| {
        interval as f64 * f64::from(meter.denominator()) / (4. * TICKS_PER_SECOND as f64)
    };
    let mut points: Vec<TempoPoint> = Vec::new();
    let mut previous = None;
    for (index, pair) in beats.windows(2).enumerate() {
        let interval = pair[1].ticks() - pair[0].ticks();
        if previous == Some(interval) {
            continue;
        }
        previous = Some(interval);
        // The first point also covers the virtual beats.
        let pulse = if index == 0 {
            0
        } else {
            (lead + index as u64) * meter.beat_pulses()
        };
        let rate = TempoRate::from_bpm(60. / quarter_seconds(interval))?;
        points.push(TempoPoint::new(pulse, rate, Transition::Hold));
    }
    Ok((
        TempoMap::new(points, vec![meter])?,
        Time::from_ticks(offset),
        ((downbeat + lead) / beats_per_bar) as i64,
    ))
}

#[cfg(test)]
mod tests {
    use foil_dsp::click::ClickSounds;
    use foil_project::session::live::{Analysis, LiveMedia, MediaDigest, MediaKind, Meter};

    use super::*;

    const RATE: u32 = 48_000;

    /// Beats given in milliseconds, in a six-second track.
    fn grid(meter: Meter, beats_ms: &[u64], downbeat: usize, certain: bool) -> LiveGrid {
        let duration = Time::from_frames(6 * u64::from(RATE), RATE).unwrap();
        let beats: Vec<Time> = beats_ms
            .iter()
            .map(|ms| Time::from_ticks(ms * TICKS_PER_SECOND / 1_000))
            .collect();
        let beats = BeatMap::new(meter, duration, beats, downbeat, certain).unwrap();
        let media = LiveMedia::new(
            MediaDigest([1; 32]),
            MediaKind::Wav,
            RATE,
            6 * u64::from(RATE),
            Analysis {
                key: None,
                beats: Some(beats),
            },
        )
        .unwrap();
        LiveGrid::new(&LiveSong::new("a", media).unwrap(), RATE).unwrap()
    }

    fn clicks(grid: &LiveGrid, count: usize) -> Vec<(u64, bool)> {
        let mut from = grid.offset_frames;
        (0..count)
            .map(|_| {
                let (frame, accent) = grid.grid.next_click(from).unwrap();
                from = frame + 1;
                (frame - grid.offset_frames, accent)
            })
            .collect()
    }

    fn at(bar: i64, beat: u8) -> Option<BarPosition> {
        Some(BarPosition { bar, beat })
    }

    #[test]
    fn pickup_before_the_downbeat_counts_bar_zero() {
        let grid = grid(Meter::FourFour, &[250, 750, 1_250, 1_750], 1, true);
        assert_eq!(grid.bar_at(0), at(0, 3));
        assert_eq!(grid.bar_at(11_999), at(0, 3));
        assert_eq!(grid.bar_at(12_000), at(0, 4));
        assert_eq!(grid.bar_at(35_999), at(0, 4));
        assert_eq!(grid.bar_at(36_000), at(1, 1));
        assert_eq!(
            clicks(&grid, 3),
            [(12_000, false), (36_000, true), (60_000, false)]
        );
    }

    #[test]
    fn late_first_downbeat_after_a_long_intro_is_bar_one() {
        let grid = grid(Meter::ThreeFour, &[4_000, 4_500, 5_000], 0, true);
        assert_eq!(grid.bar_at(4 * u64::from(RATE)), at(1, 1));
        assert_eq!(grid.bar_at(0), at(-2, 2));
    }

    #[test]
    fn clicks_follow_changing_beat_intervals() {
        let grid = grid(Meter::SixEight, &[0, 500, 1_100, 1_500, 1_900], 0, true);
        // The last interval continues past the final beat.
        assert_eq!(
            clicks(&grid, 7).iter().map(|c| c.0).collect::<Vec<_>>(),
            [0, 24_000, 52_800, 72_000, 91_200, 110_400, 129_600]
        );
        assert_eq!(grid.bar_at(129_600), at(2, 1));
    }

    #[test]
    fn click_sounds_on_the_beat_and_restarts_after_a_jump() {
        let mut grid = grid(Meter::FourFour, &[250, 750], 0, true);
        let sounds = ClickSounds::new(RATE);
        let block = grid.click(12_000, 32, true).unwrap();
        assert_eq!(block, &sounds.accent()[..32]);
        assert_eq!(
            grid.click(12_032, 32, true).unwrap(),
            &sounds.accent()[32..64]
        );
        assert!(grid.click(20_000, 32, true).is_none());
        assert!(grid.click(12_000, 32, false).is_none());
    }

    #[test]
    fn an_unconfirmed_downbeat_has_no_click_or_bars() {
        let mut grid = grid(Meter::FourFour, &[250, 750], 0, false);
        assert!(!grid.is_synced());
        assert_eq!(grid.offset_frames, 0);
        assert_eq!(grid.bar_at(12_000), None);
        assert!(grid.click(0, 32, true).is_none());
    }
}
