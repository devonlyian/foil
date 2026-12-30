use thiserror::Error;

mod meter;
mod scale;
mod tempo;

pub use meter::{MeterChange, MusicalPosition};
use std::{
    hash::{Hash, Hasher},
    sync::{Arc, OnceLock},
};
pub(crate) use tempo::Segment;
pub use tempo::{TempoPoint, TempoRate, Transition};

pub const TICKS_PER_SECOND: u64 = 28_224_000;
pub const MIDI_PPQ: u64 = 960;
pub const SUPPORTED_SAMPLE_RATES_HZ: [u32; 13] = [
    8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 88200, 96000, 176400, 192000,
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub struct Time(u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum TimeError {
    #[error("Unsupported sample rate: {0} Hz")]
    InvalidRate(u32),
    #[error("Beat must be finite and non-negative")]
    InvalidBeat,
    #[error("Invalid tempo point or transition")]
    InvalidTempo,
    #[error("Invalid time signature or musical position")]
    InvalidMeter,
    #[error("Too many timing events or ramp segments")]
    MapLimit,
    #[error("Position exceeds the supported time range")]
    Overflow,
}

impl Time {
    pub const ZERO: Self = Self(0);

    pub const fn from_ticks(ticks: u64) -> Self {
        Self(ticks)
    }

    pub const fn ticks(self) -> u64 {
        self.0
    }

    pub fn seconds(self) -> f64 {
        self.0 as f64 / TICKS_PER_SECOND as f64
    }

    pub fn from_frames(frames: u64, rate_hz: u32) -> Result<Self, TimeError> {
        validate_rate(rate_hz)?;
        let ticks = u128::from(frames) * u128::from(TICKS_PER_SECOND) / u128::from(rate_hz);
        u64::try_from(ticks)
            .map(Self)
            .map_err(|_| TimeError::Overflow)
    }

    pub fn frame_at(self, rate_hz: u32) -> Result<u64, TimeError> {
        validate_rate(rate_hz)?;
        let ticks_per_second = u128::from(TICKS_PER_SECOND);
        let frames =
            (u128::from(self.0) * u128::from(rate_hz) + ticks_per_second / 2) / ticks_per_second;
        u64::try_from(frames).map_err(|_| TimeError::Overflow)
    }

    pub fn checked_add(self, duration: Self) -> Result<Self, TimeError> {
        self.0
            .checked_add(duration.0)
            .map(Self)
            .ok_or(TimeError::Overflow)
    }
}

fn validate_rate(rate_hz: u32) -> Result<(), TimeError> {
    if SUPPORTED_SAMPLE_RATES_HZ.contains(&rate_hz) {
        Ok(())
    } else {
        Err(TimeError::InvalidRate(rate_hz))
    }
}

#[derive(Debug, Clone)]
pub struct TempoMap(Arc<Map>);

#[derive(Debug)]
struct Map {
    points: Vec<TempoPoint>,
    meters: Vec<MeterChange>,
    meter_index: meter::MeterIndex,
    segments: Vec<Segment>,
    integer_bpm: Option<u16>,
    digest: OnceLock<[u8; 32]>,
}

impl PartialEq for TempoMap {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
            || (self.points() == other.points() && self.meters() == other.meters())
    }
}

impl Eq for TempoMap {}

impl Hash for TempoMap {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.digest().hash(state);
    }
}

impl TempoMap {
    pub(crate) fn segments(&self) -> &[Segment] {
        &self.0.segments
    }

    /// Quarter position, rounded start, BPM and BPM per quarter of each linear piece.
    pub fn linear_segments(&self) -> impl Iterator<Item = (f64, Time, f64, f64)> + '_ {
        self.0
            .segments
            .iter()
            .map(|s| (s.beat, s.time, s.bpm, s.slope))
    }

    pub fn minimum_loop_end(&self, start: Time) -> Result<Time, TimeError> {
        let quarter = self.beat_at(start);
        let mut pulse = self.pulse_at(start)?;
        if pulse != 0 && self.time_at_pulse(pulse)? > start {
            pulse -= 1;
        }
        let meter = self.meter_at(pulse);
        self.time_at(quarter + 4. / f64::from(meter.denominator()))
    }

    /// Stable recovery identity independent of derived floating-point tables.
    pub fn digest(&self) -> [u8; 32] {
        *self.0.digest.get_or_init(|| self.compute_digest())
    }

    fn compute_digest(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update((self.points().len() as u32).to_le_bytes());
        for point in self.points() {
            hash.update(point.pulse().to_le_bytes());
            hash.update(point.rate().nano_bpm().to_le_bytes());
            match point.transition() {
                Transition::Hold => hash.update([0]),
                Transition::Ramp { bend, end } => {
                    hash.update([1, bend as u8, u8::from(end.is_some())]);
                    if let Some(end) = end {
                        hash.update(end.nano_bpm().to_le_bytes());
                    }
                }
                Transition::Section {
                    bend,
                    from_ppb,
                    to_ppb,
                    end,
                } => {
                    hash.update([2, bend as u8]);
                    hash.update(from_ppb.to_le_bytes());
                    hash.update(to_ppb.to_le_bytes());
                    hash.update(end.nano_bpm().to_le_bytes());
                }
            }
        }
        hash.update((self.meters().len() as u32).to_le_bytes());
        for meter in self.meters() {
            hash.update(meter.bar().to_le_bytes());
            hash.update([meter.numerator(), meter.denominator()]);
        }
        hash.finalize().into()
    }

    pub fn audio() -> Self {
        Self::with_bpm(120)
    }

    pub fn demo() -> Self {
        Self::with_bpm(92)
    }

    pub(crate) fn with_bpm(bpm: u16) -> Self {
        let rate = TempoRate::from_bpm(f64::from(bpm)).expect("validated integer tempo");
        Self::new(
            vec![TempoPoint::new(0, rate, Transition::Hold)],
            vec![MeterChange::new(1, 4, 4).expect("common time")],
        )
        .expect("single constant tempo")
    }

    pub fn new(points: Vec<TempoPoint>, meters: Vec<MeterChange>) -> Result<Self, TimeError> {
        if points.len() > 65_536 || meters.len() > 65_536 {
            return Err(TimeError::MapLimit);
        }
        let meter_index = meter::MeterIndex::new(&meters)?;
        let segments = tempo::compile(&points)?;
        let rate = points[0].rate().bpm();
        let integer_bpm = (points.len() == 1 && rate.fract() == 0.).then_some(rate as u16);
        Ok(Self(Arc::new(Map {
            points,
            meters,
            meter_index,
            segments,
            integer_bpm,
            digest: OnceLock::new(),
        })))
    }

    /// Inserts `point`, or with `old` replaces the point at that pulse, which may move it.
    /// The origin cannot move and no point can replace another.
    pub fn with_point(&self, old: Option<u64>, point: TempoPoint) -> Result<Self, TimeError> {
        if old == Some(0) && point.pulse() != 0 {
            return Err(TimeError::InvalidTempo);
        }
        let mut points = self.points().to_vec();
        if let Some(old) = old {
            points.remove(self.point_index(old)?);
        }
        let Err(index) = points.binary_search_by_key(&point.pulse(), |p| p.pulse()) else {
            return Err(TimeError::InvalidTempo);
        };
        points.insert(index, point);
        Self::new(points, self.meters().to_vec())
    }

    /// Removes a point other than the origin. The new last point holds its tempo.
    pub fn without_point(&self, pulse: u64) -> Result<Self, TimeError> {
        let index = self.point_index(pulse)?;
        if index == 0 {
            return Err(TimeError::InvalidTempo);
        }
        let mut points = self.points().to_vec();
        points.remove(index);
        if let Some(last) = points.last_mut() {
            *last = TempoPoint::new(last.pulse(), last.rate(), Transition::Hold);
        }
        Self::new(points, self.meters().to_vec())
    }

    /// Inserts `meter`, or with `old_bar` replaces the change at that bar, which may move it.
    /// The change at bar 1 cannot move and no change can replace another.
    pub fn with_meter(&self, old_bar: Option<u64>, meter: MeterChange) -> Result<Self, TimeError> {
        if old_bar == Some(1) && meter.bar() != 1 {
            return Err(TimeError::InvalidMeter);
        }
        let mut meters = self.meters().to_vec();
        if let Some(old) = old_bar {
            meters.remove(self.meter_change_index(old)?);
        }
        let Err(index) = meters.binary_search_by_key(&meter.bar(), |m| m.bar()) else {
            return Err(TimeError::InvalidMeter);
        };
        meters.insert(index, meter);
        Self::new(self.points().to_vec(), meters)
    }

    /// Removes a meter change other than the one at bar 1.
    pub fn without_meter(&self, bar: u64) -> Result<Self, TimeError> {
        let index = self.meter_change_index(bar)?;
        if index == 0 {
            return Err(TimeError::InvalidMeter);
        }
        let mut meters = self.meters().to_vec();
        meters.remove(index);
        Self::new(self.points().to_vec(), meters)
    }

    fn point_index(&self, pulse: u64) -> Result<usize, TimeError> {
        self.points()
            .binary_search_by_key(&pulse, |p| p.pulse())
            .map_err(|_| TimeError::InvalidTempo)
    }

    fn meter_change_index(&self, bar: u64) -> Result<usize, TimeError> {
        self.meters()
            .binary_search_by_key(&bar, |m| m.bar())
            .map_err(|_| TimeError::InvalidMeter)
    }

    pub fn points(&self) -> &[TempoPoint] {
        &self.0.points
    }
    pub fn meters(&self) -> &[MeterChange] {
        &self.0.meters
    }
    pub fn is_constant(&self) -> bool {
        self.points().len() == 1
    }
    pub fn initial_rate(&self) -> TempoRate {
        self.points()[0].rate()
    }

    pub fn time_at_pulse(&self, pulse: u64) -> Result<Time, TimeError> {
        if let Some(bpm) = self.0.integer_bpm {
            let numerator = u128::from(pulse) * 60 * u128::from(TICKS_PER_SECOND);
            let denominator = u128::from(MIDI_PPQ) * u128::from(bpm);
            return round_ratio(numerator, denominator).map(Time::from_ticks);
        }
        let beat = pulse as f64 / MIDI_PPQ as f64;
        if (beat * MIDI_PPQ as f64).round() as u64 != pulse {
            return Err(TimeError::Overflow);
        }
        self.time_at(beat)
    }

    pub fn pulse_at(&self, time: Time) -> Result<u64, TimeError> {
        if let Some(bpm) = self.0.integer_bpm {
            let numerator = u128::from(time.ticks()) * u128::from(MIDI_PPQ) * u128::from(bpm);
            return round_ratio(numerator, 60 * u128::from(TICKS_PER_SECOND));
        }
        Ok((self.beat_at(time) * MIDI_PPQ as f64).round() as u64)
    }

    pub fn time_at(&self, beat: f64) -> Result<Time, TimeError> {
        if !beat.is_finite() || beat < 0. {
            return Err(TimeError::InvalidBeat);
        }
        if let Some(bpm) = self.0.integer_bpm {
            return tempo::ticks(beat * (60. * TICKS_PER_SECOND as f64 / f64::from(bpm)));
        }
        self.by_beat(beat).time_at(beat)
    }

    fn by_beat(&self, beat: f64) -> &Segment {
        &self.0.segments[self.0.segments.partition_point(|s| s.beat <= beat) - 1]
    }

    fn by_time(&self, time: Time) -> &Segment {
        &self.0.segments[self.0.segments.partition_point(|s| s.time <= time) - 1]
    }

    pub fn beat_at(&self, time: Time) -> f64 {
        if let Some(bpm) = self.0.integer_bpm {
            return time.seconds() * f64::from(bpm) / 60.;
        }
        self.by_time(time).beat_at(time)
    }

    pub fn bpm_at(&self, time: Time) -> f64 {
        let segment = self.by_time(time);
        segment.bpm_at(segment.beat_at(time))
    }

    pub fn bpm_at_pulse(&self, pulse: u64) -> f64 {
        let beat = pulse as f64 / MIDI_PPQ as f64;
        self.by_beat(beat).bpm_at(beat)
    }
}

fn round_ratio(numerator: u128, denominator: u128) -> Result<u64, TimeError> {
    u64::try_from((numerator + denominator / 2) / denominator).map_err(|_| TimeError::Overflow)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(pulse: u64, bpm: f64, transition: Transition) -> TempoPoint {
        TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), transition)
    }

    #[test]
    fn tempo_map_changes_meter_without_retiming_pulses() {
        let map = TempoMap::new(
            vec![
                point(0, 120., Transition::Hold),
                point(7680, 60., Transition::Hold),
            ],
            vec![
                MeterChange::new(1, 4, 4).unwrap(),
                MeterChange::new(3, 3, 4).unwrap(),
                MeterChange::new(5, 6, 8).unwrap(),
            ],
        )
        .unwrap();
        for (bar, beat, pulse, seconds) in [
            (3, 1, 7680, 4.),
            (4, 1, 10560, 7.),
            (5, 1, 13440, 10.),
            (5, 2, 13920, 10.5),
        ] {
            assert_eq!(map.pulse_for(bar, beat, 0), Ok(pulse));
            let pos = map.position(pulse);
            assert_eq!((pos.bar(), pos.beat(), pos.offset()), (bar, beat, 0));
            let time = map.time_at_pulse(pulse).unwrap();
            assert_eq!(time.seconds(), seconds);
            assert_eq!(map.pulse_at(time), Ok(pulse));
        }
        assert_eq!(map.pulse_for(5, 7, 0), Err(TimeError::InvalidMeter));
        let boundary = 4 * TICKS_PER_SECOND;
        assert_eq!(map.bpm_at(Time(boundary - 1)), 120.);
        assert_eq!(map.bpm_at(Time(boundary)), 60.);
        assert_eq!(map.bpm_at(Time(boundary + 1)), 60.);
    }

    #[test]
    fn tempo_map_integrates_both_directions_and_inverts_boundaries() {
        for (a, b) in [(120., 60.), (60., 120.)] {
            for bend in [0, 100, -100] {
                let map = TempoMap::new(
                    vec![
                        point(0, a, Transition::Ramp { bend, end: None }),
                        point(3840, b, Transition::Hold),
                    ],
                    TempoMap::audio().meters().to_vec(),
                )
                .unwrap();
                let middle = map.bpm_at_pulse(1920);
                let end = map.time_at_pulse(3840).unwrap();
                if bend == 0 {
                    assert_eq!(middle, 90.);
                    assert!(
                        (end.seconds() - 4. * std::f64::consts::LN_2).abs()
                            <= 0.5 / TICKS_PER_SECOND as f64
                    );
                } else {
                    assert!((middle - 90.) * (b - a) * f64::from(bend) > 0.);
                }
                let mut previous = Time::ZERO;
                for pulse in (1..=3841).chain([9_000_000_000]) {
                    let time = map.time_at_pulse(pulse).unwrap();
                    assert!(time > previous);
                    assert_eq!(map.pulse_at(time), Ok(pulse));
                    previous = time;
                }
                for tick in end.ticks() - 1..=end.ticks() + 1 {
                    assert_eq!(map.time_at(map.beat_at(Time(tick))), Ok(Time(tick)));
                }
            }
        }
    }

    #[test]
    fn tempo_map_bounds_events_before_expanding_curves() {
        for rate in [0., -1., 65536., f64::NAN, f64::INFINITY] {
            assert_eq!(TempoRate::from_bpm(rate), Err(TimeError::InvalidTempo));
        }
        let make = |events| TempoMap::new(events, vec![MeterChange::new(1, 4, 4).unwrap()]);
        let a = point(0, 120., Transition::Hold);
        let b = point(1, 90., Transition::Hold);
        for events in [
            vec![],
            vec![b],
            vec![a, a],
            vec![a, b, a],
            vec![
                point(
                    0,
                    120.,
                    Transition::Ramp {
                        bend: 101,
                        end: None,
                    },
                ),
                b,
            ],
        ] {
            assert_eq!(make(events), Err(TimeError::InvalidTempo));
        }
        assert_eq!(make(vec![a; 65_537]), Err(TimeError::MapLimit));
        let mut curves: Vec<_> = (0..4096)
            .map(|i| point(i, 120., Transition::Ramp { bend: 1, end: None }))
            .collect();
        curves.push(point(4096, 90., Transition::Hold));
        assert_eq!(make(curves), Err(TimeError::MapLimit));
    }

    #[test]
    fn tempo_map_section_preserves_knots_and_detached_end() {
        let make = |transition| {
            TempoMap::new(
                vec![
                    point(0, 60., transition),
                    point(3840, 93., Transition::Hold),
                ],
                vec![MeterChange::new(1, 4, 4).unwrap()],
            )
        };
        let end = TempoRate::from_bpm(120.).unwrap();
        let section = make(Transition::Section {
            bend: -100,
            from_ppb: 0,
            to_ppb: 500_000_000,
            end,
        })
        .unwrap();
        assert_eq!(section.bpm_at_pulse(1920), 60. + 60. / 256.);
        let time = section.time_at_pulse(3840).unwrap();
        assert!((section.bpm_at(Time(time.ticks() - 1)) - 120.).abs() < 0.001);
        assert_eq!(section.bpm_at(time), 93.);
        for (from_ppb, to_ppb) in [(10, 10), (11, 10), (0, 1_000_000_001)] {
            assert_eq!(
                make(Transition::Section {
                    bend: 50,
                    from_ppb,
                    to_ppb,
                    end
                }),
                Err(TimeError::InvalidTempo)
            );
        }
        assert_eq!(
            TempoRate::from_bpm(60_000_000. / 650_000.)
                .unwrap()
                .nano_bpm(),
            92_307_692_308
        );
    }

    #[test]
    fn tempo_map_edits_only_exact_targets_and_keeps_the_origin() {
        let ramp = Transition::Ramp { bend: 0, end: None };
        assert_eq!(
            TempoMap::audio().with_point(Some(0), point(0, 120., ramp)),
            Err(TimeError::InvalidTempo),
            "a lone point must hold"
        );
        let map = TempoMap::audio()
            .with_point(None, point(3840, 90., Transition::Hold))
            .unwrap()
            .with_point(Some(0), point(0, 120., ramp))
            .unwrap();
        for (old, new) in [
            (None, point(3840, 80., Transition::Hold)),
            (Some(1), point(1, 80., Transition::Hold)),
            (Some(0), point(1, 120., Transition::Hold)),
            (Some(3840), point(0, 90., Transition::Hold)),
        ] {
            assert_eq!(map.with_point(old, new), Err(TimeError::InvalidTempo));
        }
        for pulse in [0, 1] {
            assert_eq!(map.without_point(pulse), Err(TimeError::InvalidTempo));
        }
        let removed = map.without_point(3840).unwrap();
        assert_eq!(removed.points(), [point(0, 120., Transition::Hold)]);

        let three = MeterChange::new(3, 3, 4).unwrap();
        let metered = map.with_meter(None, three).unwrap();
        for (old, new) in [
            (None, three),
            (Some(2), three),
            (Some(1), MeterChange::new(2, 4, 4).unwrap()),
            (Some(3), MeterChange::new(1, 3, 4).unwrap()),
        ] {
            assert_eq!(metered.with_meter(old, new), Err(TimeError::InvalidMeter));
        }
        for bar in [1, 2] {
            assert_eq!(metered.without_meter(bar), Err(TimeError::InvalidMeter));
        }
        assert_eq!(metered.without_meter(3), Ok(map));
    }

    #[test]
    fn midi_time_rounds_half_up_and_reports_overflow() {
        let tempo = TempoMap::with_bpm(128);
        assert_eq!(tempo.time_at_pulse(2).unwrap(), Time::from_ticks(27_563));
        assert_eq!(tempo.pulse_at(Time::from_ticks(27_563)).unwrap(), 2);
        assert_eq!(
            TempoMap::audio().pulse_at(Time::from_ticks(7350)).unwrap(),
            1
        );
        assert_eq!(tempo.time_at_pulse(u64::MAX), Err(TimeError::Overflow));
    }

    #[test]
    fn frame_rounding_is_half_up_and_preserves_native_boundaries() {
        for rate_hz in SUPPORTED_SAMPLE_RATES_HZ {
            assert_eq!(
                Time::from_frames(1, rate_hz).unwrap().ticks(),
                TICKS_PER_SECOND / u64::from(rate_hz)
            );
            let native_frame = 2_000_000_001;
            assert_eq!(
                Time::from_frames(native_frame, rate_hz)
                    .unwrap()
                    .frame_at(rate_hz),
                Ok(native_frame)
            );
        }
        let half = TICKS_PER_SECOND / 48_000 / 2;
        assert_eq!(Time::from_ticks(half - 1).frame_at(48_000), Ok(0));
        assert_eq!(Time::from_ticks(half).frame_at(48_000), Ok(1));
        assert_eq!(Time::from_ticks(half * 3).frame_at(48_000), Ok(2));
    }

    #[test]
    fn invalid_inputs_do_not_round_into_valid_positions() {
        assert_eq!(
            Time::from_frames(u64::MAX, 48_000),
            Err(TimeError::Overflow)
        );
        assert_eq!(Time::from_frames(0, 0), Err(TimeError::InvalidRate(0)));
        assert_eq!(
            Time::ZERO.frame_at(44_000),
            Err(TimeError::InvalidRate(44_000))
        );
        assert_eq!(
            Time::from_ticks(u64::MAX).checked_add(Time::from_ticks(1)),
            Err(TimeError::Overflow)
        );
        let tempo = TempoMap::audio();
        for beat in [f64::NAN, f64::INFINITY, -0.25] {
            assert_eq!(tempo.time_at(beat), Err(TimeError::InvalidBeat));
        }
        assert_eq!(tempo.time_at(f64::MAX), Err(TimeError::Overflow));
        assert_eq!(tempo.beat_at(tempo.time_at(16.).unwrap()), 16.);
    }
}
