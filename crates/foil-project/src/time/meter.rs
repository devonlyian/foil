use super::{MIDI_PPQ, TempoMap, TimeError};

const MAX_METERS: usize = 65_536;

/// A time signature that applies from the start of `bar` until the next change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MeterChange {
    bar: u64,
    numerator: u8,
    denominator: u8,
}

impl MeterChange {
    /// Bars count from 1. The numerator is 1..=32 and the denominator a power of two up to 64.
    pub fn new(bar: u64, numerator: u8, denominator: u8) -> Result<Self, TimeError> {
        if bar == 0
            || !(1..=32).contains(&numerator)
            || denominator > 64
            || !denominator.is_power_of_two()
        {
            return Err(TimeError::InvalidMeter);
        }
        Ok(Self {
            bar,
            numerator,
            denominator,
        })
    }

    pub const fn bar(self) -> u64 {
        self.bar
    }

    pub const fn numerator(self) -> u8 {
        self.numerator
    }

    pub const fn denominator(self) -> u8 {
        self.denominator
    }

    /// Length of one denominator beat.
    pub fn beat_pulses(self) -> u64 {
        4 * MIDI_PPQ / u64::from(self.denominator)
    }

    pub fn bar_pulses(self) -> u64 {
        u64::from(self.numerator) * self.beat_pulses()
    }
}

/// `bar` and `beat` count from 1; `offset` is in pulses from the start of the beat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MusicalPosition {
    bar: u64,
    beat: u8,
    offset: u16,
}

impl MusicalPosition {
    pub const fn bar(self) -> u64 {
        self.bar
    }

    pub const fn beat(self) -> u8 {
        self.beat
    }

    pub const fn offset(self) -> u16 {
        self.offset
    }
}

/// Start pulse of each meter change, in the order of the changes.
#[derive(Debug)]
pub(super) struct MeterIndex(Box<[u64]>);

impl MeterIndex {
    pub(super) fn new(meters: &[MeterChange]) -> Result<Self, TimeError> {
        if meters.len() > MAX_METERS {
            return Err(TimeError::MapLimit);
        }
        if meters.first().is_none_or(|first| first.bar != 1)
            || meters.windows(2).any(|pair| pair[0].bar >= pair[1].bar)
        {
            return Err(TimeError::InvalidMeter);
        }
        let mut starts = Vec::with_capacity(meters.len());
        let mut start = 0;
        starts.push(start);
        for pair in meters.windows(2) {
            start = bar_pulse(pair[0], start, pair[1].bar)?;
            starts.push(start);
        }
        Ok(Self(starts.into_boxed_slice()))
    }
}

/// Start of `bar`, which must not precede `meter`, itself starting at `start`.
fn bar_pulse(meter: MeterChange, start: u64, bar: u64) -> Result<u64, TimeError> {
    (bar - meter.bar)
        .checked_mul(meter.bar_pulses())
        .and_then(|length| start.checked_add(length))
        .ok_or(TimeError::Overflow)
}

impl TempoMap {
    /// The meter in effect during `bar`, and the pulse where that bar starts.
    fn bar_meter(&self, bar: u64) -> Result<(MeterChange, u64), TimeError> {
        let meters = self.meters();
        // The first change is at bar 1, so only bar 0 has no predecessor.
        let index = meters
            .partition_point(|meter| meter.bar <= bar)
            .checked_sub(1)
            .ok_or(TimeError::InvalidMeter)?;
        let meter = meters[index];
        let start = bar_pulse(meter, self.0.meter_index.0[index], bar)?;
        Ok((meter, start))
    }

    /// The last change at or before `pulse`, and its start pulse.
    fn meter_segment(&self, pulse: u64) -> (MeterChange, u64) {
        let starts = &self.0.meter_index.0;
        // The first start is pulse 0, so there is always a predecessor.
        let index = starts.partition_point(|&start| start <= pulse) - 1;
        (self.meters()[index], starts[index])
    }

    pub fn bar_start(&self, bar: u64) -> Result<u64, TimeError> {
        self.bar_meter(bar).map(|(_, start)| start)
    }

    pub fn meter_at(&self, pulse: u64) -> MeterChange {
        self.meter_segment(pulse).0
    }

    pub fn position(&self, pulse: u64) -> MusicalPosition {
        let (meter, start) = self.meter_segment(pulse);
        let elapsed = pulse - start;
        let in_bar = elapsed % meter.bar_pulses();
        MusicalPosition {
            bar: meter.bar + elapsed / meter.bar_pulses(),
            // Bounded by the numerator (32) and the longest beat (3840 pulses).
            beat: (in_bar / meter.beat_pulses()) as u8 + 1,
            offset: (in_bar % meter.beat_pulses()) as u16,
        }
    }

    /// Rejects beats and offsets outside the bar instead of carrying them over.
    pub fn pulse_for(&self, bar: u64, beat: u8, offset: u16) -> Result<u64, TimeError> {
        let (meter, start) = self.bar_meter(bar)?;
        if !(1..=meter.numerator).contains(&beat) || u64::from(offset) >= meter.beat_pulses() {
            return Err(TimeError::InvalidMeter);
        }
        start
            .checked_add(u64::from(beat - 1) * meter.beat_pulses() + u64::from(offset))
            .ok_or(TimeError::Overflow)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meter(bar: u64, numerator: u8, denominator: u8) -> MeterChange {
        MeterChange::new(bar, numerator, denominator).unwrap()
    }

    #[test]
    fn tempo_map_rejects_invalid_meters() {
        for (bar, numerator, denominator) in [
            (0, 4, 4),
            (1, 0, 4),
            (1, 33, 4),
            (1, 4, 0),
            (1, 4, 3),
            (1, 4, 128),
        ] {
            assert_eq!(
                MeterChange::new(bar, numerator, denominator),
                Err(TimeError::InvalidMeter),
                "{bar}: {numerator}/{denominator}"
            );
        }
    }

    #[test]
    fn tempo_map_rejects_invalid_meter_sequences() {
        let first = meter(1, 4, 4);
        let third = meter(3, 3, 4);
        for meters in [
            &[][..],
            &[third],
            &[first, first],
            &[first, third, meter(2, 4, 4)],
        ] {
            assert!(
                matches!(MeterIndex::new(meters), Err(TimeError::InvalidMeter)),
                "{meters:?}"
            );
        }
        assert!(matches!(
            MeterIndex::new(&vec![first; MAX_METERS + 1]),
            Err(TimeError::MapLimit)
        ));
        assert!(matches!(
            MeterIndex::new(&[first, meter(u64::MAX, 4, 4)]),
            Err(TimeError::Overflow)
        ));
    }

    #[test]
    fn tempo_map_does_not_carry_missing_positions_into_the_next_bar() {
        let map = TempoMap::audio();
        for (bar, beat, offset) in [(0, 1, 0), (1, 0, 0), (1, 5, 0), (1, 1, 960)] {
            assert_eq!(
                map.pulse_for(bar, beat, offset),
                Err(TimeError::InvalidMeter),
                "{bar}.{beat}.{offset}"
            );
        }
        assert_eq!(map.bar_start(u64::MAX), Err(TimeError::Overflow));
    }
}
