use super::{MIDI_PPQ, TICKS_PER_SECOND, Time, TimeError};

const BILLION: u32 = 1_000_000_000;
const STEP: u32 = BILLION / 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct TempoRate(u64);

impl TempoRate {
    pub fn from_bpm(bpm: f64) -> Result<Self, TimeError> {
        if !(1.0..=65535.0).contains(&bpm) {
            return Err(TimeError::InvalidTempo);
        }
        Ok(Self((bpm * f64::from(BILLION)).round() as u64))
    }
    pub fn bpm(self) -> f64 {
        self.0 as f64 / f64::from(BILLION)
    }
    pub fn nano_bpm(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Transition {
    Hold,
    Ramp {
        bend: i8,
        end: Option<TempoRate>,
    },
    Section {
        bend: i8,
        from_ppb: u32,
        to_ppb: u32,
        end: TempoRate,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct TempoPoint {
    pulse: u64,
    rate: TempoRate,
    transition: Transition,
}

impl TempoPoint {
    pub fn new(pulse: u64, rate: TempoRate, transition: Transition) -> Self {
        Self {
            pulse,
            rate,
            transition,
        }
    }
    pub fn pulse(self) -> u64 {
        self.pulse
    }
    pub fn rate(self) -> TempoRate {
        self.rate
    }
    pub fn transition(self) -> Transition {
        self.transition
    }
    fn beat(self) -> f64 {
        self.pulse as f64 / MIDI_PPQ as f64
    }
}

#[derive(Debug)]
pub(crate) struct Segment {
    pub(crate) beat: f64,
    /// `seconds` rounded to a tick.
    pub(crate) time: Time,
    pub(crate) seconds: f64,
    pub(crate) bpm: f64,
    pub(crate) slope: f64,
}

pub(super) fn ticks(value: f64) -> Result<Time, TimeError> {
    let rounded = value.round();
    if !(0.0..u64::MAX as f64).contains(&rounded) {
        return Err(TimeError::Overflow);
    }
    Ok(Time::from_ticks(rounded as u64))
}

impl Segment {
    fn elapsed(&self, delta: f64) -> f64 {
        if self.slope == 0. {
            delta * 60. / self.bpm
        } else {
            60. * libm::log1p(self.slope * delta / self.bpm) / self.slope
        }
    }
    pub(super) fn time_at(&self, beat: f64) -> Result<Time, TimeError> {
        ticks((self.seconds + self.elapsed(beat - self.beat)) * TICKS_PER_SECOND as f64)
    }
    pub(super) fn beat_at(&self, time: Time) -> f64 {
        if time == self.time {
            return self.beat;
        }
        let dt = time.seconds() - self.seconds;
        self.beat
            + if self.slope == 0. {
                dt * self.bpm / 60.
            } else {
                self.bpm * libm::expm1(self.slope * dt / 60.) / self.slope
            }
    }
    pub(super) fn bpm_at(&self, beat: f64) -> f64 {
        self.bpm + self.slope * (beat - self.beat)
    }
}

// A section cuts the original polygon, not the continuous power function.
fn ordinate(ppb: u32, bend: i8) -> f64 {
    let x = if bend > 0 { BILLION - ppb } else { ppb };
    let knot = x / STEP;
    let fraction = f64::from(x % STEP) / f64::from(STEP);
    let k = 1. + 7. * f64::from(bend.unsigned_abs()) / 100.;
    let power = |i| libm::pow(f64::from(i) / 64., k);
    let y = power(knot);
    y + fraction * (power(knot + 1) - y)
}

impl Transition {
    fn interval(self) -> (i8, u32, u32) {
        match self {
            Self::Hold => (0, 0, BILLION),
            Self::Ramp { bend, .. } => (bend, 0, BILLION),
            Self::Section {
                bend,
                from_ppb,
                to_ppb,
                ..
            } => (bend, from_ppb, to_ppb),
        }
    }
    fn pieces(self) -> Result<u32, TimeError> {
        let (bend, lo, hi) = self.interval();
        if bend.unsigned_abs() > 100 || lo >= hi || hi > BILLION {
            return Err(TimeError::InvalidTempo);
        }
        Ok(if bend == 0 {
            1
        } else {
            hi.div_ceil(STEP) - lo / STEP
        })
    }
}

pub(super) fn compile(points: &[TempoPoint]) -> Result<Vec<Segment>, TimeError> {
    let Some(last) = points.last() else {
        return Err(TimeError::InvalidTempo);
    };
    if points[0].pulse != 0
        || last.transition != Transition::Hold
        || points.windows(2).any(|pair| pair[0].pulse >= pair[1].pulse)
    {
        return Err(TimeError::InvalidTempo);
    }
    let mut count = 0;
    for point in points {
        count += point.transition.pieces()?;
        if count > 262_144 {
            return Err(TimeError::MapLimit);
        }
        if (point.beat() * MIDI_PPQ as f64).round() as u64 != point.pulse {
            return Err(TimeError::Overflow);
        }
    }
    let mut result = Vec::with_capacity(count as usize);
    let mut seconds = 0.;
    let mut compensation = 0.;
    let mut time = Time::ZERO;
    for pair in points.windows(2) {
        let [start, next] = [pair[0], pair[1]];
        let end = match start.transition {
            Transition::Hold => start.rate,
            Transition::Ramp { end, .. } => end.unwrap_or(next.rate),
            Transition::Section { end, .. } => end,
        };
        let (bend, lo, hi) = start.transition.interval();
        let pieces = start.transition.pieces()?;
        let mut beat = start.beat();
        let mut bpm = start.rate.bpm();
        let curve = (pieces > 1).then(|| (ordinate(lo, bend), ordinate(hi, bend)));
        for i in 1..=pieces {
            let (q, b) = if i == pieces {
                (next.beat(), end.bpm())
            } else {
                let x = (lo / STEP + i) * STEP;
                let t = f64::from(x - lo) / f64::from(hi - lo);
                let (base, top) = curve.ok_or(TimeError::InvalidTempo)?;
                let weight = (ordinate(x, bend) - base) / (top - base);
                (
                    start.beat() + t * (next.beat() - start.beat()),
                    start.rate.bpm() + weight * (end.bpm() - start.rate.bpm()),
                )
            };
            if q <= beat {
                return Err(TimeError::Overflow);
            }
            let segment = Segment {
                beat,
                time,
                seconds,
                bpm,
                slope: (b - bpm) / (q - beat),
            };
            let increment = segment.elapsed(q - beat) - compensation;
            let total = seconds + increment;
            compensation = (total - seconds) - increment;
            seconds = total;
            time = ticks(seconds * TICKS_PER_SECOND as f64)?;
            if time <= segment.time {
                return Err(TimeError::Overflow);
            }
            result.push(segment);
            beat = q;
            bpm = b;
        }
    }
    result.push(Segment {
        beat: last.beat(),
        time,
        seconds,
        bpm: last.rate.bpm(),
        slope: 0.,
    });
    Ok(result)
}
