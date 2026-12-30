use std::sync::Arc;

use foil_project::time::{
    MIDI_PPQ, MeterChange, TempoMap, TempoPoint, TempoRate, TimeError, Transition,
};

use crate::frame_at;

/// A tempo map on one output-frame grid. `new` allocates; clones and queries do not.
#[derive(Clone, Debug)]
pub(crate) struct BeatGrid {
    pub(crate) rate_hz: u32,
    pub(crate) tempo: TempoMap,
    table: Arc<Table>,
}

#[derive(Debug)]
struct Table {
    segments: Box<[Segment]>,
    meters: Box<[Meter]>,
    /// Sorted, distinct frames of the tempo points and meter changes.
    boundaries: Box<[u64]>,
}

/// One linear-in-quarters tempo piece and its per-frame coefficients.
#[derive(Debug)]
struct Segment {
    frame: u64,
    quarter: f64,
    seconds: f64,
    bpm: f64,
    slope: f64,
    /// Quarters advanced by the next frame, per BPM at the current one.
    step: f64,
    /// BPM ratio between consecutive frames.
    growth: f64,
}

#[derive(Debug)]
struct Meter {
    frame: u64,
    pulse: u64,
    change: MeterChange,
}

impl PartialEq for BeatGrid {
    fn eq(&self, other: &Self) -> bool {
        self.rate_hz == other.rate_hz && self.tempo == other.tempo
    }
}

impl Eq for BeatGrid {}

impl BeatGrid {
    /// `rate_hz` must be a supported output rate.
    pub(crate) fn new(rate_hz: u32, tempo: &TempoMap) -> Self {
        let per_minute = 60. * f64::from(rate_hz);
        let segments: Box<[Segment]> = tempo
            .linear_segments()
            .map(|(quarter, time, bpm, slope)| {
                let (step, growth) = if slope == 0. {
                    (per_minute.recip(), 1.)
                } else {
                    let grown = (slope / per_minute).exp_m1();
                    (grown / slope, 1. + grown)
                };
                Segment {
                    frame: frame_at(time.ticks(), rate_hz),
                    quarter,
                    seconds: time.seconds(),
                    bpm,
                    slope,
                    step,
                    growth,
                }
            })
            .collect();
        // A position past the representable range is never reached by a stream.
        let frame_of = |pulse| {
            tempo
                .time_at_pulse(pulse)
                .map_or(u64::MAX, |time| frame_at(time.ticks(), rate_hz))
        };
        let meters: Box<[Meter]> = tempo
            .meters()
            .iter()
            .map(|&change| {
                let pulse = tempo.bar_start(change.bar()).unwrap_or(u64::MAX);
                Meter {
                    frame: frame_of(pulse),
                    pulse,
                    change,
                }
            })
            .collect();
        let mut boundaries: Vec<u64> = tempo
            .points()
            .iter()
            .map(|point| frame_of(point.pulse()))
            .chain(meters.iter().map(|meter| meter.frame))
            .collect();
        boundaries.sort_unstable();
        boundaries.dedup();
        Self {
            rate_hz,
            tempo: tempo.clone(),
            table: Arc::new(Table {
                segments,
                meters,
                boundaries: boundaries.into_boxed_slice(),
            }),
        }
    }

    pub(crate) fn frame_at_pulse(&self, pulse: u64) -> Result<u64, TimeError> {
        self.tempo.time_at_pulse(pulse)?.frame_at(self.rate_hz)
    }

    /// The constant pre-roll grid holding the tempo and meter at `start_frame`. Allocates.
    pub(crate) fn preroll(&self, start_frame: u64) -> Self {
        let meter = self.meter_at_frame(start_frame);
        // Interpolation may leave the accepted range by a rounding error.
        let rate = TempoRate::from_bpm(self.bpm_at_frame(start_frame).clamp(1., 65535.))
            .expect("tempo within range");
        let meter =
            MeterChange::new(1, meter.numerator(), meter.denominator()).expect("validated meter");
        let map = TempoMap::new(
            vec![TempoPoint::new(0, rate, Transition::Hold)],
            vec![meter],
        )
        .expect("single constant tempo");
        Self::new(self.rate_hz, &map)
    }

    /// Length of a `bars` count-in before `start_frame` (the loop-in when looping). Allocates.
    pub(crate) fn count_in_frames(&self, start_frame: u64, bars: u8) -> u64 {
        let preroll = self.preroll(start_frame);
        let pulses = u64::from(bars) * preroll.tempo.meters()[0].bar_pulses();
        preroll.frame_at_pulse(pulses).unwrap_or(u64::MAX)
    }

    /// The segment owning `frame`; of several starting on one frame, the last.
    fn segment(&self, frame: u64) -> usize {
        // The first segment starts at frame zero.
        self.table
            .segments
            .partition_point(|segment| segment.frame <= frame)
            - 1
    }

    /// Quarter position and BPM of `frame` inside the segment `index`.
    fn sample(&self, index: usize, frame: u64) -> (f64, f64) {
        let segment = &self.table.segments[index];
        // The frame a segment rounds to is exactly its start.
        if frame == segment.frame {
            return (segment.quarter, segment.bpm);
        }
        let seconds = frame as f64 / f64::from(self.rate_hz) - segment.seconds;
        let elapsed = if segment.slope == 0. {
            seconds * segment.bpm / 60.
        } else {
            segment.bpm * (segment.slope * seconds / 60.).exp_m1() / segment.slope
        };
        (
            segment.quarter + elapsed,
            segment.bpm + segment.slope * elapsed,
        )
    }

    /// The unrounded pulse position at `frame`.
    pub(crate) fn pulse_at_frame(&self, frame: u64) -> f64 {
        self.sample(self.segment(frame), frame).0 * MIDI_PPQ as f64
    }

    pub(crate) fn bpm_at_frame(&self, frame: u64) -> f64 {
        self.sample(self.segment(frame), frame).1
    }

    pub(crate) fn is_ramp(&self, frame: u64) -> bool {
        self.table.segments[self.segment(frame)].slope != 0.
    }

    /// The meter in effect at `frame`, switching on the rounded frame of each change.
    pub(crate) fn meter_at_frame(&self, frame: u64) -> MeterChange {
        let meters = &self.table.meters;
        meters[meters.partition_point(|meter| meter.frame <= frame) - 1].change
    }

    /// The first tempo point or meter change strictly after `frame`.
    pub(crate) fn next_boundary(&self, frame: u64) -> Option<u64> {
        let boundaries = &self.table.boundaries;
        boundaries
            .get(boundaries.partition_point(|&boundary| boundary <= frame))
            .copied()
    }

    fn meter(&self, pulse: u64) -> &Meter {
        let meters = &self.table.meters;
        &meters[meters.partition_point(|meter| meter.pulse <= pulse) - 1]
    }

    /// The beat after the one at `pulse`. Meter changes lie on the preceding beat grid.
    fn next_beat(&self, pulse: u64) -> Option<u64> {
        pulse.checked_add(self.meter(pulse).change.beat_pulses())
    }

    fn is_downbeat(&self, pulse: u64) -> bool {
        let meter = self.meter(pulse);
        (pulse - meter.pulse).is_multiple_of(meter.change.bar_pulses())
    }

    /// The first click at or after `frame`, and whether it is accented. Beats that round to
    /// one frame click once, so continue from the returned frame plus one.
    pub(crate) fn next_click(&self, frame: u64) -> Option<(u64, bool)> {
        let at = self.pulse_at_frame(frame) as u64;
        let meter = self.meter(at);
        let mut pulse = at - (at - meter.pulse) % meter.change.beat_pulses();
        while pulse > 0 {
            let previous = pulse - self.meter(pulse - 1).change.beat_pulses();
            if self.frame_at_pulse(previous).ok()? < frame {
                break;
            }
            pulse = previous;
        }
        let mut click = self.frame_at_pulse(pulse).ok()?;
        while click < frame {
            pulse = self.next_beat(pulse)?;
            click = self.frame_at_pulse(pulse).ok()?;
        }
        let mut accent = self.is_downbeat(pulse);
        while let Some(next) = self.next_beat(pulse)
            && self.frame_at_pulse(next) == Ok(click)
        {
            pulse = next;
            accent |= self.is_downbeat(pulse);
        }
        Some((click, accent))
    }

    pub(crate) fn cursor(&self, frame: u64) -> PulseCursor<'_> {
        let mut cursor = PulseCursor {
            grid: self,
            frame,
            index: 0,
            next: 0,
            quarter: 0.,
            bpm: 0.,
        };
        cursor.sync();
        cursor
    }
}

/// Walks consecutive frames, using logarithms only next to segment boundaries.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PulseCursor<'a> {
    grid: &'a BeatGrid,
    frame: u64,
    index: usize,
    /// First frame of the following segment.
    next: u64,
    quarter: f64,
    bpm: f64,
}

impl PulseCursor<'_> {
    fn sync(&mut self) {
        self.index = self.grid.segment(self.frame);
        self.next = self
            .grid
            .table
            .segments
            .get(self.index + 1)
            .map_or(u64::MAX, |segment| segment.frame);
        (self.quarter, self.bpm) = self.grid.sample(self.index, self.frame);
    }

    pub(crate) fn pulse(&self) -> f64 {
        self.quarter * MIDI_PPQ as f64
    }

    pub(crate) fn advance(&mut self) {
        let segment = &self.grid.table.segments[self.index];
        // A segment's first frame is pinned to its start, up to half a frame off the clock.
        let pinned = self.frame == segment.frame;
        self.frame = self.frame.saturating_add(1);
        if pinned || self.frame >= self.next {
            self.sync();
        } else {
            self.quarter += self.bpm * segment.step;
            self.bpm *= segment.growth;
        }
    }
}

#[cfg(test)]
mod tests {
    use foil_project::time::{TempoPoint, TempoRate, Transition};

    use super::*;

    fn map(points: &[(u64, f64, Transition)], meters: &[(u64, u8, u8)]) -> TempoMap {
        TempoMap::new(
            points
                .iter()
                .map(|&(pulse, bpm, transition)| {
                    TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), transition)
                })
                .collect(),
            meters
                .iter()
                .map(|&(bar, numerator, denominator)| {
                    MeterChange::new(bar, numerator, denominator).unwrap()
                })
                .collect(),
        )
        .unwrap()
    }

    #[test]
    fn tempo_map_clicks_follow_tempo_and_meter_changes() {
        let map = map(
            &[(0, 120., Transition::Hold), (7680, 60., Transition::Hold)],
            &[(1, 4, 4), (3, 3, 4), (5, 6, 8)],
        );
        for rate in [44_100, 48_000] {
            let grid = BeatGrid::new(rate, &map);
            let rate = u64::from(rate);
            // Half seconds and whether the click opens a bar.
            let mut frame = rate * 7 / 2;
            for (halves, accent) in [
                (7, false),
                (8, true),
                (10, false),
                (12, false),
                (14, true),
                (16, false),
                (18, false),
                (20, true),
                (21, false),
            ] {
                assert_eq!(grid.next_click(frame), Some((halves * rate / 2, accent)));
                frame = halves * rate / 2 + 1;
            }
            assert_eq!(grid.next_boundary(0), Some(4 * rate));
            assert_eq!(grid.next_boundary(4 * rate), Some(10 * rate));
            assert_eq!(grid.next_boundary(10 * rate), None);
            assert_eq!(grid.bpm_at_frame(4 * rate - 1), 120.);
            assert_eq!(grid.bpm_at_frame(4 * rate), 60.);
            assert_eq!(grid.pulse_at_frame(4 * rate), 7680.);
        }
    }

    #[test]
    fn tempo_map_coincident_clicks_keep_the_downbeat() {
        // A 1/64 beat at 65,535 BPM is shorter than a frame at 8 kHz.
        let grid = BeatGrid::new(8000, &map(&[(0, 65535., Transition::Hold)], &[(1, 3, 64)]));
        let mut frame = 0;
        for bar in 0..40_u64 {
            let start = grid.frame_at_pulse(bar * 180).unwrap();
            let (click, accent) = loop {
                let (click, accent) = grid.next_click(frame).unwrap();
                assert!(click >= frame);
                frame = click + 1;
                if click >= start {
                    break (click, accent);
                }
            };
            assert_eq!((click, accent), (start, true));
        }
    }

    #[test]
    fn tempo_map_cursor_matches_absolute_positions_across_ramp_and_step() {
        let map = map(
            &[
                (
                    0,
                    60.,
                    Transition::Ramp {
                        bend: 40,
                        end: Some(TempoRate::from_bpm(240.).unwrap()),
                    },
                ),
                (1920, 90., Transition::Hold),
            ],
            &[(1, 4, 4)],
        );
        let grid = BeatGrid::new(48_000, &map);
        let step = grid.frame_at_pulse(1920).unwrap();
        assert!(grid.is_ramp(0));
        assert!(!grid.is_ramp(step));
        let mut cursor = grid.cursor(0);
        for frame in 0..step + 100 {
            assert!((cursor.pulse() - grid.pulse_at_frame(frame)).abs() < 1e-6);
            cursor.advance();
        }
    }
}
