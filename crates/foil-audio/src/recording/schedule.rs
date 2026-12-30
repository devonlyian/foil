use std::ops::Range;

use foil_project::time::{TempoMap, Time};

use crate::{AudioError, device::RATES_HZ};

mod grid;

pub(crate) use grid::{BeatGrid, PulseCursor};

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
        if let Some(range) = &self.loop_range
            && range.end < tempo.minimum_loop_end(range.start)?
        {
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
        let grid = BeatGrid::new(rate_hz, tempo);
        let count_in_grid = grid.preroll(start_frame);
        let meter = count_in_grid.meter_at_frame(0);
        let count_in_beats = self.count_in_bars * meter.numerator();
        let count_in_frames = grid.count_in_frames(start_frame, self.count_in_bars);
        Ok(FrameSchedule {
            start_frame,
            loop_range,
            punch,
            count_in_bars: self.count_in_bars,
            count_in_beats,
            count_in_frames,
            grid,
            count_in_grid,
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
    count_in_bars: u8,
    count_in_beats: u8,
    count_in_frames: u64,
    pub(crate) grid: BeatGrid,
    /// The constant grid of the pre-roll, starting at frame zero.
    pub(crate) count_in_grid: BeatGrid,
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
    pub const fn count_in_bars(&self) -> u8 {
        self.count_in_bars
    }
    pub const fn count_in_beats(&self) -> u8 {
        self.count_in_beats
    }
    pub const fn count_in_frames(&self) -> u64 {
        self.count_in_frames
    }
    /// Count-in beats still to complete after `elapsed` pre-roll frames.
    pub(crate) fn count_in_remaining(&self, elapsed: u64) -> u8 {
        let beat = self.count_in_grid.tempo.meters()[0].beat_pulses();
        let done = (1..=self.count_in_beats)
            .take_while(|&index| {
                self.count_in_grid
                    .frame_at_pulse(u64::from(index) * beat)
                    .is_ok_and(|frame| frame <= elapsed)
            })
            .count();
        self.count_in_beats - done as u8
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

#[cfg(test)]
mod tests {
    use foil_project::time::{MeterChange, TICKS_PER_SECOND, TempoPoint, TempoRate, Transition};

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
    fn tempo_map_count_in_holds_the_tempo_and_meter_at_the_start() {
        let point = |pulse, bpm| {
            TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), Transition::Hold)
        };
        let map = TempoMap::new(
            vec![point(0, 120.), point(7680, 60.)],
            vec![
                MeterChange::new(1, 4, 4).unwrap(),
                MeterChange::new(3, 3, 4).unwrap(),
            ],
        )
        .unwrap();
        for rate in [44_100, 48_000] {
            let at = |seconds| Time::from_ticks(seconds * TICKS_PER_SECOND);
            let rate_frames = u64::from(rate);
            let schedule = RecordSchedule::new(at(4), None, None, 1, true)
                .compile(&map, rate)
                .unwrap();
            assert_eq!(schedule.start_frame(), 4 * rate_frames);
            assert_eq!(schedule.count_in_beats(), 3);
            assert_eq!(schedule.count_in_frames(), 3 * rate_frames);
            assert_eq!(schedule.count_in_remaining(rate_frames - 1), 3);
            assert_eq!(schedule.count_in_remaining(rate_frames), 2);
            // One beat lasts half a second before the change and a full second after it.
            let looped = |start, end| {
                RecordSchedule::new(at(0), Some(start..end), None, 0, false).compile(&map, rate)
            };
            let half = Time::from_ticks(TICKS_PER_SECOND / 2);
            assert!(looped(at(0), half).is_ok());
            assert!(looped(at(4), at(4).checked_add(half).unwrap()).is_err());
            assert!(looped(at(4), at(5)).is_ok());
        }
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
