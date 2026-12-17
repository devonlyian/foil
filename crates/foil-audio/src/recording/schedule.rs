use std::ops::Range;

use foil_project::time::{TICKS_PER_SECOND, TempoMap, Time};

use crate::{AudioError, device::RATES_HZ, frame_at};

/// Musical recording settings. Compile again at the actual device rate before starting.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordSchedule {
    start: Time,
    loop_range: Option<Range<Time>>,
    punch: Option<Range<Time>>,
    count_in_bars: u8,
    click: bool,
}

impl RecordSchedule {
    pub fn new(
        start: Time,
        loop_range: Option<Range<Time>>,
        punch: Option<Range<Time>>,
        count_in_bars: u8,
        click: bool,
    ) -> Self {
        Self {
            start,
            loop_range,
            punch,
            count_in_bars,
            click,
        }
    }

    pub(crate) fn validate(&self, tempo: &TempoMap) -> Result<(), AudioError> {
        if self.count_in_bars > 2 {
            return Err(AudioError::Plan(
                "Choose no count-in, one bar, or two bars.",
            ));
        }
        if self.loop_range.as_ref().is_some_and(|range| {
            range.end.ticks().saturating_sub(range.start.ticks())
                < beat_ticks(1, tempo.bpm()) as u64
        }) {
            return Err(AudioError::Plan(
                "Loop takes require a loop of at least one beat.",
            ));
        }
        if let Some(punch) = &self.punch {
            if punch.start >= punch.end {
                return Err(AudioError::Plan("Punch-out must be after punch-in."));
            }
            if let Some(range) = &self.loop_range {
                if punch.start < range.start || punch.end > range.end {
                    return Err(AudioError::Plan(
                        "Keep punch-in and punch-out inside the recording loop.",
                    ));
                }
            } else if self.start > punch.start {
                return Err(AudioError::Plan("Move the playhead to or before punch-in."));
            }
        }
        Ok(())
    }

    pub fn compile(&self, tempo: &TempoMap, rate_hz: u32) -> Result<FrameSchedule, AudioError> {
        if !RATES_HZ.contains(&rate_hz) {
            return Err(crate::InputSelectionError::OutputRate.into());
        }
        self.validate(tempo)?;
        let at = |time: Time| {
            let frame = time.frame_at(rate_hz)?;
            Time::from_frames(frame, rate_hz)?;
            Ok::<_, AudioError>(frame)
        };
        let area = |range: &Range<Time>| Ok::<_, AudioError>(at(range.start)?..at(range.end)?);
        let loop_range = self.loop_range.as_ref().map(area).transpose()?;
        let punch = self.punch.as_ref().map(area).transpose()?;
        if punch.as_ref().is_some_and(Range::is_empty) {
            return Err(AudioError::Plan(
                "Punch must cover at least one output frame.",
            ));
        }
        let start_frame = if let Some(range) = &loop_range {
            range.start
        } else {
            at(self.start)?
        };
        if loop_range.is_none() && punch.is_none() {
            Time::from_frames(start_frame + 1, rate_hz)?;
        }
        let count_in_beats = self.count_in_bars * TempoMap::BEATS_PER_BAR;
        let grid = BeatGrid {
            rate_hz,
            bpm: tempo.bpm(),
        };
        Ok(FrameSchedule {
            start_frame,
            loop_range,
            punch,
            count_in_beats,
            count_in_frames: grid.frame(u64::from(count_in_beats)),
            grid,
            click: self.click,
        })
    }
}

/// The half-open recording boundaries, all on one output-frame grid.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrameSchedule {
    start_frame: u64,
    loop_range: Option<Range<u64>>,
    punch: Option<Range<u64>>,
    count_in_beats: u8,
    count_in_frames: u64,
    pub(crate) grid: BeatGrid,
    pub(crate) click: bool,
}

impl FrameSchedule {
    pub const fn start_frame(&self) -> u64 {
        self.start_frame
    }
    pub fn loop_range(&self) -> Option<Range<u64>> {
        self.loop_range.clone()
    }
    pub fn punch(&self) -> Option<Range<u64>> {
        self.punch.clone()
    }
    pub const fn count_in_beats(&self) -> u8 {
        self.count_in_beats
    }
    pub const fn count_in_frames(&self) -> u64 {
        self.count_in_frames
    }
    pub fn first_record_frame(&self) -> u64 {
        self.area().map_or(self.start_frame, |range| range.start)
    }
    pub fn pass_frames(&self) -> Option<u64> {
        self.area().map(|range| range.end - range.start)
    }
    pub fn stop_frame(&self) -> Option<u64> {
        self.loop_range
            .is_none()
            .then_some(self.punch.as_ref())
            .flatten()
            .map(|range| range.end)
    }

    fn area(&self) -> Option<&Range<u64>> {
        self.punch.as_ref().or(self.loop_range.as_ref())
    }

    /// The largest sub-block that does not cross a record gate boundary.
    pub(crate) fn gate(&self, position: u64, limit: usize) -> (bool, usize) {
        let Some(area) = self.area() else {
            return (true, limit);
        };
        let (open, boundary) = if position < area.start {
            (false, area.start)
        } else if position < area.end {
            (true, area.end)
        } else {
            (
                false,
                self.loop_range.as_ref().map_or(u64::MAX, |range| range.end),
            )
        };
        (open, limit.min(boundary.saturating_sub(position) as usize))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BeatGrid {
    pub(crate) rate_hz: u32,
    pub(crate) bpm: u16,
}

fn beat_ticks(beat: u64, bpm: u16) -> u128 {
    (u128::from(beat) * 60 * u128::from(TICKS_PER_SECOND) + u128::from(bpm / 2)) / u128::from(bpm)
}

impl BeatGrid {
    pub(crate) fn frame(self, beat: u64) -> u64 {
        frame_at(
            beat_ticks(beat, self.bpm).min(u128::from(u64::MAX)) as u64,
            self.rate_hz,
        )
    }

    pub(crate) fn at_or_after(self, frame: u64) -> u64 {
        let beat =
            (u128::from(frame) * u128::from(self.bpm) / (60 * u128::from(self.rate_hz))) as u64;
        beat + u64::from(self.frame(beat) < frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loop_punch_and_count_in_use_one_grid() {
        let at = |frames| Time::from_frames(frames, 48_000).unwrap();
        let schedule = RecordSchedule::new(
            at(12),
            Some(at(0)..at(96_000)),
            Some(at(24_000)..at(72_000)),
            1,
            false,
        )
        .compile(&TempoMap::audio(), 48_000)
        .unwrap();
        assert_eq!(schedule.count_in_frames(), 96_000);
        assert_eq!(schedule.start_frame(), 0);
        assert_eq!(schedule.first_record_frame(), 24_000);
        assert_eq!(schedule.pass_frames(), Some(48_000));
        assert_eq!(schedule.stop_frame(), None);
        assert_eq!(schedule.gate(23_999, 257), (false, 1));
        assert_eq!(schedule.gate(24_000, 257), (true, 257));
        assert_eq!(schedule.gate(71_999, 257), (true, 1));
        assert_eq!(schedule.gate(72_000, 257), (false, 257));
    }

    #[test]
    fn rejects_punch_behind_cursor_outside_loop_and_rounded_empty() {
        let map = TempoMap::audio();
        let tick = Time::from_ticks;
        let check =
            |schedule: RecordSchedule| schedule.compile(&map, 44_100).unwrap_err().to_string();
        assert_eq!(
            check(RecordSchedule::new(
                tick(20_000),
                None,
                Some(tick(10_000)..tick(30_000)),
                0,
                false
            )),
            "Move the playhead to or before punch-in."
        );
        assert!(
            check(RecordSchedule::new(
                tick(0),
                Some(tick(0)..tick(TICKS_PER_SECOND)),
                Some(tick(0)..tick(TICKS_PER_SECOND + 1)),
                0,
                false
            ))
            .contains("inside")
        );
        assert!(
            check(RecordSchedule::new(
                tick(0),
                None,
                Some(tick(1)..tick(2)),
                0,
                false
            ))
            .contains("one output frame")
        );
    }
}
