use thiserror::Error;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct TempoMap {
    bpm: u16,
}

impl TempoMap {
    pub const BEATS_PER_BAR: u8 = 4;

    pub const fn audio() -> Self {
        Self::with_bpm(120)
    }

    pub const fn demo() -> Self {
        Self::with_bpm(92)
    }

    pub(crate) const fn with_bpm(bpm: u16) -> Self {
        Self { bpm }
    }

    pub const fn bpm(&self) -> u16 {
        self.bpm
    }

    pub fn time_at_pulse(&self, pulse: u64) -> Result<Time, TimeError> {
        let numerator = u128::from(pulse) * 60 * u128::from(TICKS_PER_SECOND);
        let denominator = u128::from(MIDI_PPQ) * u128::from(self.bpm);
        round_ratio(numerator, denominator).map(Time::from_ticks)
    }

    pub fn pulse_at(&self, time: Time) -> Result<u64, TimeError> {
        let numerator = u128::from(time.ticks()) * u128::from(MIDI_PPQ) * u128::from(self.bpm);
        round_ratio(numerator, 60 * u128::from(TICKS_PER_SECOND))
    }

    pub fn time_at(&self, beat: f64) -> Result<Time, TimeError> {
        if !beat.is_finite() || beat < 0. {
            return Err(TimeError::InvalidBeat);
        }
        let ticks = (beat * (60. * TICKS_PER_SECOND as f64 / f64::from(self.bpm))).round();
        // u64::MAX is itself rounded to 2^64 as an f64.
        if ticks >= u64::MAX as f64 {
            return Err(TimeError::Overflow);
        }
        Ok(Time::from_ticks(ticks as u64))
    }

    pub fn beat_at(&self, time: Time) -> f64 {
        time.seconds() * f64::from(self.bpm) / 60.
    }
}

fn round_ratio(numerator: u128, denominator: u128) -> Result<u64, TimeError> {
    u64::try_from((numerator + denominator / 2) / denominator).map_err(|_| TimeError::Overflow)
}

#[cfg(test)]
mod tests {
    use super::*;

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
