//! Where each position of an audio source is heard in the song.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
    sync::Arc,
};

use crate::time::{MIDI_PPQ, TICKS_PER_SECOND, TempoMap, TempoRate, Time, TimeError};

mod curve;
use curve::Curve;

const UNIT_SPEED: u32 = 1_000_000;
/// Scale of the combined speed applied outside a stretch.
const UNIT_RATE: u64 = 1_000_000_000_000;
const MIN_RATE: u64 = UNIT_RATE / 8;
const MAX_RATE: u64 = UNIT_RATE * 8;
const Q32: f64 = 4_294_967_296.;

/// How a track's audio follows the song tempo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AudioTempo {
    /// Start and length stay in seconds.
    #[default]
    Fixed,
    /// The start keeps its quarter position, the length stays in seconds.
    Follow,
    /// Start and length keep their quarter positions.
    Stretch,
}

/// A detected beat: the source position and its pulse counted from the first downbeat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BeatAnchor {
    source: Time,
    pulse: u64,
}

impl BeatAnchor {
    pub fn new(source: Time, pulse: u64) -> Self {
        Self { source, pulse }
    }
    pub fn source(self) -> Time {
        self.source
    }
    pub fn pulse(self) -> u64 {
        self.pulse
    }
}

/// The musical clock of the audio itself.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FileTiming {
    Constant(TempoRate),
    /// Beats in source order, the first at pulse 0. Checked by [`FileTiming::validate`].
    Grid(Arc<[BeatAnchor]>),
    /// Recorded or printed against `map`: `source_start` sounded at `song_start`.
    Recorded {
        map: TempoMap,
        song_start: Time,
        source_start: Time,
    },
}

impl FileTiming {
    pub fn validate(&self) -> Result<(), TimeError> {
        let Self::Grid(anchors) = self else {
            return Ok(());
        };
        if anchors.len() > 65_536 {
            return Err(TimeError::MapLimit);
        }
        if anchors.len() < 2 || anchors[0].pulse != 0 {
            return Err(TimeError::InvalidTempo);
        }
        for pair in anchors.windows(2) {
            if pair[1].source <= pair[0].source || pair[1].pulse <= pair[0].pulse {
                return Err(TimeError::InvalidTempo);
            }
            let quarters = (pair[1].pulse - pair[0].pulse) as f64 / MIDI_PPQ as f64;
            let seconds = pair[1].source.seconds() - pair[0].source.seconds();
            TempoRate::from_bpm(60. * quarters / seconds)?;
        }
        Ok(())
    }
}

/// The mapping a passage had in the song it was copied from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PinnedWarp {
    map: TempoMap,
    original_start: Time,
    file: Option<FileTiming>,
    speed_ppm: u32,
}

impl PinnedWarp {
    /// The placement's source start sounded at `original_start` under `map`. With `file` the
    /// audio was stretched to that map, without it only `speed_ppm` applied.
    pub fn new(
        map: TempoMap,
        original_start: Time,
        file: Option<FileTiming>,
        speed_ppm: u32,
    ) -> Result<Self, TimeError> {
        check_speed(speed_ppm)?;
        if let Some(file) = &file {
            file.validate()?;
        }
        Ok(Self {
            map,
            original_start,
            file,
            speed_ppm,
        })
    }

    pub fn map(&self) -> &TempoMap {
        &self.map
    }
    pub fn original_start(&self) -> Time {
        self.original_start
    }
    pub fn file(&self) -> Option<&FileTiming> {
        self.file.as_ref()
    }
    pub fn speed_ppm(&self) -> u32 {
        self.speed_ppm
    }
}

/// The song position of a placement's source start.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AudioAnchor {
    Time(Time),
    /// Quarter notes in Q32.32.
    Quarter(u64),
    /// Keeps another song's mapping, moved to `start`.
    Pinned {
        start: Time,
        warp: Arc<PinnedWarp>,
    },
}

impl AudioAnchor {
    pub fn quarter_at(map: &TempoMap, time: Time) -> Result<Self, TimeError> {
        quarter_q32(map.beat_at(time)).map(Self::Quarter)
    }
}

/// Which part of a source is placed, where, and at which manual speed.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AudioPlacement {
    source: Range<Time>,
    anchor: AudioAnchor,
    take_timing: Option<FileTiming>,
    speed_ppm: u32,
}

impl AudioPlacement {
    /// `take_timing` is the clock a recording or a passage gave this audio; the media's file
    /// timing overrides it. On a pinned anchor `speed_ppm` multiplies the pinned speed, so a fresh
    /// paste passes 1,000,000.
    pub fn new(
        source: Range<Time>,
        anchor: AudioAnchor,
        take_timing: Option<FileTiming>,
        speed_ppm: u32,
    ) -> Result<Self, TimeError> {
        if source.start >= source.end {
            return Err(TimeError::Overflow);
        }
        check_speed(speed_ppm)?;
        if let Some(timing) = &take_timing {
            timing.validate()?;
        }
        Ok(Self {
            source,
            anchor,
            take_timing,
            speed_ppm,
        })
    }

    pub fn source(&self) -> Range<Time> {
        self.source.clone()
    }
    pub fn anchor(&self) -> &AudioAnchor {
        &self.anchor
    }
    pub fn take_timing(&self) -> Option<&FileTiming> {
        self.take_timing.as_ref()
    }
    pub fn speed_ppm(&self) -> u32 {
        self.speed_ppm
    }
}

/// An immutable, shared source-to-song mapping. Equal warps map every source position alike,
/// independent of the placement's source range, so split pieces share one.
#[derive(Clone, Debug)]
pub struct AudioWarp(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    /// `song = offset + core(source) / rate`, the core being the source itself without a stretch.
    offset: i128,
    rate: u64,
    core: Option<Core>,
    hash: u64,
}

impl PartialEq for AudioWarp {
    fn eq(&self, other: &Self) -> bool {
        let (a, b) = (&*self.0, &*other.0);
        Arc::ptr_eq(&self.0, &other.0)
            || (a.hash == b.hash && a.offset == b.offset && a.rate == b.rate && a.core == b.core)
    }
}

impl Eq for AudioWarp {}

impl Hash for AudioWarp {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.0.hash);
    }
}

/// `seconds = map.seconds(shift + file.quarter(source) / speed)`.
#[derive(Debug)]
struct Core {
    map: TempoMap,
    timing: FileTiming,
    /// Quarters in Q32.32.
    shift: i128,
    speed: u32,
    /// Added to source seconds to read `file`.
    file_seconds: f64,
    /// Subtracted from `file` quarters.
    file_quarter: f64,
}

impl PartialEq for Core {
    fn eq(&self, other: &Self) -> bool {
        self.shift == other.shift
            && self.speed == other.speed
            && self.timing == other.timing
            && self.map == other.map
    }
}

/// What a tempo map does to a source: a plain translation in ticks, or a real stretch.
enum Stretched {
    Translate(i128),
    Stretch(Core),
}

impl Core {
    /// Places `source_start` at the quarter `anchor(song)` of `map`.
    fn place(
        map: &TempoMap,
        timing: &FileTiming,
        source_start: Time,
        anchor: impl FnOnce(Curve<'_>) -> f64,
        speed: u32,
    ) -> Result<Stretched, TimeError> {
        let song = Curve::of_map(map);
        let file = Curve::of_file(timing);
        let (file_seconds, file_quarter) = match timing {
            FileTiming::Constant(_) | FileTiming::Grid(_) => (0., 0.),
            FileTiming::Recorded {
                song_start,
                source_start,
                ..
            } => (
                song_start.seconds() - source_start.seconds(),
                file.quarter(song_start.seconds()),
            ),
        };
        let v = ratio_of(speed);
        let file_start = file.quarter(source_start.seconds() + file_seconds) - file_quarter;
        let shift = ((anchor(song) - file_start / v) * Q32).round();
        if !shift.is_finite() {
            return Err(TimeError::Overflow);
        }
        let shift = shift as i128;
        let c = shift as f64 / Q32;

        if speed == UNIT_SPEED {
            let tempo = map.initial_rate().bpm();
            // Matching constant tempos leave only a translation.
            if map.is_constant()
                && file
                    .pieces()
                    .all(|p| (p.bpm - tempo).abs() < 1e-9 && p.bpm_at(p.q + 1.) == p.bpm)
            {
                let at_zero = file.quarter(file_seconds) - file_quarter;
                return Ok(Stretched::Translate(signed_ticks(
                    (c + at_zero) * 60. / tempo,
                )?));
            }
            // Audio back where it was recorded on an unchanged map plays as it was made.
            if let FileTiming::Recorded {
                map: recorded,
                song_start,
                source_start,
            } = timing
                && recorded == map
                && (c - file_quarter).abs() < 1e-7
            {
                return Ok(Stretched::Translate(
                    i128::from(song_start.ticks()) - i128::from(source_start.ticks()),
                ));
            }
        }
        Ok(Stretched::Stretch(Self {
            map: map.clone(),
            timing: timing.clone(),
            shift,
            speed,
            file_seconds,
            file_quarter,
        }))
    }

    fn song(&self) -> Curve<'_> {
        Curve::of_map(&self.map)
    }

    fn file(&self) -> Curve<'_> {
        Curve::of_file(&self.timing)
    }

    fn shift_quarters(&self) -> f64 {
        self.shift as f64 / Q32
    }

    /// Song quarter at which `source` seconds sound.
    fn quarter(&self, source: f64) -> f64 {
        let file = self.file().quarter(source + self.file_seconds) - self.file_quarter;
        self.shift_quarters() + file / ratio_of(self.speed)
    }

    /// Song quarter at which the file curve reaches `quarter` of its own.
    fn quarter_of_file(&self, quarter: f64) -> f64 {
        self.shift_quarters() + (quarter - self.file_quarter) / ratio_of(self.speed)
    }

    fn file_quarter_at(&self, song_quarter: f64) -> f64 {
        (song_quarter - self.shift_quarters()) * ratio_of(self.speed) + self.file_quarter
    }

    fn seconds(&self, source: f64) -> f64 {
        self.song().seconds(self.quarter(source))
    }

    fn source(&self, seconds: f64) -> f64 {
        let file = self.file_quarter_at(self.song().quarter(seconds));
        self.file().seconds(file) - self.file_seconds
    }

    /// Output over input length is monotonic between the boundaries of either clock, so checking
    /// both ends of every such stretch of `source` bounds it everywhere.
    fn check_ratio(&self, source: Range<f64>, outer: f64) -> Result<(), TimeError> {
        let (song, file) = (self.song(), self.file());
        let speed = ratio_of(self.speed) * outer;
        let mut low = self.quarter(source.start);
        let high = self.quarter(source.end);
        let mut i = file.index_at_quarter(self.file_quarter_at(low));
        let mut j = song.index_at_quarter(low);
        let (mut file_piece, mut song_piece) = (file.get(i), song.get(j));
        while let (Some(file_at), Some(song_at)) = (file_piece, song_piece) {
            let file_next = file
                .get(i + 1)
                .map_or(f64::INFINITY, |p| self.quarter_of_file(p.q));
            let song_next = song.get(j + 1).map_or(f64::INFINITY, |p| p.q);
            let next = high.min(file_next).min(song_next);
            for quarter in [low, next] {
                let ratio = file_at.bpm_at(self.file_quarter_at(quarter))
                    / (speed * song_at.bpm_at(quarter));
                if !(0.125 - 1e-9..=8. + 1e-9).contains(&ratio) {
                    return Err(TimeError::InvalidTempo);
                }
            }
            if next >= high {
                break;
            }
            if file_next <= next {
                i += 1;
                file_piece = file.get(i);
            }
            if song_next <= next {
                j += 1;
                song_piece = song.get(j);
            }
            low = next;
        }
        Ok(())
    }
}

impl AudioWarp {
    /// Fails with [`TimeError::InvalidTempo`] when the placed range would need a length ratio
    /// outside 1/8..=8, and with [`TimeError::Overflow`] when it cannot be represented.
    pub fn new(
        placement: &AudioPlacement,
        mode: AudioTempo,
        file: Option<&FileTiming>,
        map: &TempoMap,
    ) -> Result<Self, TimeError> {
        let start = placement.source.start;
        let speed = placement.speed_ppm;
        let (offset, rate, core) = match &placement.anchor {
            AudioAnchor::Pinned { start: at, warp } => {
                let outer = u64::from(speed) * u64::from(UNIT_SPEED);
                let original = warp.original_start;
                let stretched = warp
                    .file
                    .as_ref()
                    .map(|timing| {
                        Core::place(
                            &warp.map,
                            timing,
                            start,
                            |song| song.quarter(original.seconds()),
                            warp.speed_ppm,
                        )
                    })
                    .transpose()?;
                match stretched {
                    None => {
                        let rate = u64::from(speed) * u64::from(warp.speed_ppm);
                        (translation(*at, start, rate), rate, None)
                    }
                    Some(Stretched::Translate(shift)) => {
                        let original = i128::from(original.ticks()) - shift;
                        let offset = i128::from(at.ticks()) - divide(original, outer);
                        (offset, outer, None)
                    }
                    Some(Stretched::Stretch(core)) => {
                        let offset =
                            i128::from(at.ticks()) - divide(i128::from(original.ticks()), outer);
                        (offset, outer, Some(core))
                    }
                }
            }
            anchor => {
                let timing = match mode {
                    AudioTempo::Stretch => placement.effective_timing(file),
                    AudioTempo::Fixed | AudioTempo::Follow => None,
                };
                match timing {
                    Some(timing) => {
                        timing.validate()?;
                        let quarters = |song: Curve<'_>| match anchor {
                            AudioAnchor::Quarter(quarter) => *quarter as f64 / Q32,
                            AudioAnchor::Time(time) => song.quarter(time.seconds()),
                            AudioAnchor::Pinned { .. } => unreachable!("matched above"),
                        };
                        match Core::place(map, timing, start, quarters, speed)? {
                            Stretched::Translate(offset) => (offset, UNIT_RATE, None),
                            Stretched::Stretch(core) => (0, UNIT_RATE, Some(core)),
                        }
                    }
                    None => {
                        let at = match anchor {
                            AudioAnchor::Time(time) => *time,
                            AudioAnchor::Quarter(quarter) => map.time_at(*quarter as f64 / Q32)?,
                            AudioAnchor::Pinned { .. } => unreachable!("matched above"),
                        };
                        let rate = u64::from(speed) * u64::from(UNIT_SPEED);
                        (translation(at, start, rate), rate, None)
                    }
                }
            }
        };
        let mut hasher = DefaultHasher::new();
        (offset, rate).hash(&mut hasher);
        if let Some(core) = &core {
            (&core.map, &core.timing, core.shift, core.speed).hash(&mut hasher);
        }
        let warp = Self(Arc::new(Inner {
            offset,
            rate,
            core,
            hash: hasher.finish(),
        }));
        warp.validate_range(placement.source())?;
        if warp.song_at(placement.source.end)? <= warp.song_at(start)? {
            return Err(TimeError::Overflow);
        }
        Ok(warp)
    }

    /// The source plays at its own speed: the warp only moves it, so no conversion is needed.
    pub fn is_identity(&self) -> bool {
        self.0.core.is_none() && self.0.rate == UNIT_RATE
    }

    /// Absolute song seconds of absolute source seconds, extrapolating on both sides.
    pub fn song_seconds(&self, source: f64) -> f64 {
        let inner = &*self.0;
        let core = inner
            .core
            .as_ref()
            .map_or(source, |core| core.seconds(source));
        inner.offset as f64 / TICKS_PER_SECOND as f64 + core / self.outer_speed()
    }

    /// Inverse of [`Self::song_seconds`].
    pub fn source_seconds(&self, song: f64) -> f64 {
        let inner = &*self.0;
        let core = (song - inner.offset as f64 / TICKS_PER_SECOND as f64) * self.outer_speed();
        inner.core.as_ref().map_or(core, |map| map.source(core))
    }

    /// Fails with [`TimeError::Overflow`] before the song start or past the time range.
    pub fn song_at(&self, source: Time) -> Result<Time, TimeError> {
        time(self.song_ticks(source)?)
    }

    /// Signed for the part of a trimmed source before the song's origin.
    pub fn song_ticks(&self, source: Time) -> Result<i128, TimeError> {
        let inner = &*self.0;
        if inner.core.is_some() {
            return signed_ticks(self.song_seconds(source.seconds()));
        }
        let ticks = inner.offset + divide(i128::from(source.ticks()), inner.rate);
        if ticks.abs() > i128::from(u64::MAX) {
            return Err(TimeError::Overflow);
        }
        Ok(ticks)
    }

    /// Fails with [`TimeError::Overflow`] before the source start or past the time range.
    pub fn source_at(&self, song: Time) -> Result<Time, TimeError> {
        let inner = &*self.0;
        match inner.core {
            None => {
                let unit = i128::from(UNIT_RATE);
                let scaled = (i128::from(song.ticks()) - inner.offset) * i128::from(inner.rate);
                time((scaled + unit / 2).div_euclid(unit))
            }
            Some(_) => time(signed_ticks(self.source_seconds(song.seconds()))?),
        }
    }

    /// The anchor that places `source` where this warp plays it. Exact for a stretch on `map`.
    pub fn anchor_at(&self, source: Time, map: &TempoMap) -> Result<AudioAnchor, TimeError> {
        match &self.0.core {
            Some(core) if self.0.rate == UNIT_RATE && self.0.offset == 0 && core.map == *map => {
                quarter_q32(core.quarter(source.seconds())).map(AudioAnchor::Quarter)
            }
            _ => AudioAnchor::quarter_at(map, self.song_at(source)?),
        }
    }

    /// The first song position strictly after `song` where the stretch ratio may change its law.
    pub fn next_boundary(&self, song: f64) -> Option<f64> {
        let core = self.0.core.as_ref()?;
        let offset = self.0.offset as f64 / TICKS_PER_SECOND as f64;
        let speed = self.outer_speed();
        let outer = |quarter: f64| offset + core.song().seconds(quarter) / speed;
        let next = |curve: Curve<'_>, map: &dyn Fn(f64) -> f64| {
            // The first piece also covers everything before it unless its tempo ramps.
            let first = curve.get(0).is_some_and(|p| p.bpm_at(p.q + 1.) == p.bpm);
            let index = curve.partition_point(usize::from(first), |p| outer(map(p.q)) <= song);
            curve.get(index).map(|p| outer(map(p.q)))
        };
        let tempo = next(core.song(), &|quarter| quarter);
        let file = next(core.file(), &|quarter| core.quarter_of_file(quarter));
        match (tempo, file) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Checks that `source` can be played: non-empty, within the time range and, everywhere
    /// inside it, a length ratio of 1/8..=8. Its song position may be negative.
    pub fn validate_range(&self, source: Range<Time>) -> Result<(), TimeError> {
        if source.start >= source.end {
            return Err(TimeError::Overflow);
        }
        self.song_ticks(source.start)?;
        self.song_ticks(source.end)?;
        match &self.0.core {
            Some(core) => core.check_ratio(
                source.start.seconds()..source.end.seconds(),
                self.outer_speed(),
            ),
            None if (MIN_RATE..=MAX_RATE).contains(&self.0.rate) => Ok(()),
            None => Err(TimeError::InvalidTempo),
        }
    }

    fn outer_speed(&self) -> f64 {
        self.0.rate as f64 / UNIT_RATE as f64
    }
}

fn check_speed(speed_ppm: u32) -> Result<(), TimeError> {
    if (UNIT_SPEED / 8..=UNIT_SPEED * 8).contains(&speed_ppm) {
        Ok(())
    } else {
        Err(TimeError::InvalidTempo)
    }
}

fn ratio_of(speed_ppm: u32) -> f64 {
    f64::from(speed_ppm) / f64::from(UNIT_SPEED)
}

/// `ticks / (rate / UNIT_RATE)`, half up.
fn divide(ticks: i128, rate: u64) -> i128 {
    let rate = i128::from(rate);
    (ticks * i128::from(UNIT_RATE) + rate / 2).div_euclid(rate)
}

/// Offset that puts `source` at `song`.
fn translation(song: Time, source: Time, rate: u64) -> i128 {
    i128::from(song.ticks()) - divide(i128::from(source.ticks()), rate)
}

fn signed_ticks(seconds: f64) -> Result<i128, TimeError> {
    let ticks = (seconds * TICKS_PER_SECOND as f64).round();
    if ticks.abs() < u64::MAX as f64 {
        Ok(ticks as i128)
    } else {
        Err(TimeError::Overflow)
    }
}

fn time(ticks: i128) -> Result<Time, TimeError> {
    u64::try_from(ticks)
        .map(Time::from_ticks)
        .map_err(|_| TimeError::Overflow)
}

fn quarter_q32(quarter: f64) -> Result<u64, TimeError> {
    let value = (quarter * Q32).round();
    if (0.0..u64::MAX as f64).contains(&value) {
        Ok(value as u64)
    } else {
        Err(TimeError::Overflow)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::{TempoPoint, Transition};

    fn seconds(value: f64) -> Time {
        Time::from_ticks((value * TICKS_PER_SECOND as f64).round() as u64)
    }

    fn rate(bpm: f64) -> TempoRate {
        TempoRate::from_bpm(bpm).unwrap()
    }

    fn map(points: &[(u64, f64, Transition)]) -> TempoMap {
        TempoMap::new(
            points
                .iter()
                .map(|&(pulse, bpm, transition)| TempoPoint::new(pulse, rate(bpm), transition))
                .collect(),
            TempoMap::audio().meters().to_vec(),
        )
        .unwrap()
    }

    fn constant(bpm: f64) -> TempoMap {
        map(&[(0, bpm, Transition::Hold)])
    }

    fn placement(source: Range<f64>, anchor: AudioAnchor) -> AudioPlacement {
        AudioPlacement::new(
            seconds(source.start)..seconds(source.end),
            anchor,
            None,
            UNIT_SPEED,
        )
        .unwrap()
    }

    /// Source seconds 0..2 anchored at song quarter 4, as placed at 2 s under 120 BPM.
    fn at_bar_two() -> AudioPlacement {
        placement(0.0..2.0, AudioAnchor::Quarter(4 << 32))
    }

    #[test]
    fn tempo_map_warp_modes_from_120_to_150() {
        let song = constant(150.);
        let file = FileTiming::Constant(rate(120.));
        let span = |mode, anchor: AudioAnchor| {
            let warp =
                AudioWarp::new(&placement(0.0..2.0, anchor), mode, Some(&file), &song).unwrap();
            let start = warp.song_at(Time::ZERO).unwrap();
            let end = warp.song_at(seconds(2.)).unwrap();
            assert_eq!(warp.source_at(end), Ok(seconds(2.)));
            (start, end, warp.is_identity())
        };
        assert_eq!(
            span(AudioTempo::Fixed, AudioAnchor::Time(seconds(2.))),
            (seconds(2.), seconds(4.), true)
        );
        assert_eq!(
            span(AudioTempo::Follow, AudioAnchor::Quarter(4 << 32)),
            (seconds(1.6), seconds(3.6), true)
        );
        assert_eq!(
            span(AudioTempo::Stretch, AudioAnchor::Quarter(4 << 32)),
            (seconds(1.6), seconds(3.2), false)
        );
    }

    #[test]
    fn tempo_map_warp_unknown_file_only_moves_and_matching_tempo_is_identity() {
        let unknown =
            AudioWarp::new(&at_bar_two(), AudioTempo::Stretch, None, &constant(60.)).unwrap();
        assert!(unknown.is_identity());
        assert_eq!(unknown.song_at(seconds(2.)), Ok(seconds(6.)));
        assert_eq!(unknown.next_boundary(0.), None);
        let file = FileTiming::Constant(rate(60.));
        let matching = AudioWarp::new(
            &at_bar_two(),
            AudioTempo::Stretch,
            Some(&file),
            &constant(60.),
        )
        .unwrap();
        assert!(matching.is_identity());
        assert_eq!(matching, unknown);
    }

    #[test]
    fn tempo_map_warp_recorded_clock_plays_back_unchanged_and_follows_edits() {
        let made = map(&[
            (
                0,
                120.,
                Transition::Ramp {
                    bend: 40,
                    end: None,
                },
            ),
            (7680, 60., Transition::Hold),
        ]);
        let timing = FileTiming::Recorded {
            map: made.clone(),
            song_start: seconds(1.),
            source_start: Time::ZERO,
        };
        let take = AudioPlacement::new(
            Time::ZERO..seconds(6.),
            AudioAnchor::quarter_at(&made, seconds(1.)).unwrap(),
            Some(timing),
            UNIT_SPEED,
        )
        .unwrap();
        let same = AudioWarp::new(&take, AudioTempo::Stretch, None, &made).unwrap();
        assert!(same.is_identity());
        assert_eq!(same.song_at(seconds(6.)), Ok(seconds(7.)));

        let doubled = map(&[
            (
                0,
                240.,
                Transition::Ramp {
                    bend: 40,
                    end: None,
                },
            ),
            (7680, 120., Transition::Hold),
        ]);
        let warp = AudioWarp::new(&take, AudioTempo::Stretch, None, &doubled).unwrap();
        // Every quarter keeps its place, so twice the tempo halves every distance.
        let start = warp.song_seconds(0.);
        for source in [0.5, 3., 6.] {
            let elapsed = warp.song_seconds(source) - start;
            assert!((elapsed - source / 2.).abs() < 1e-6, "{source}: {elapsed}");
        }
    }

    #[test]
    fn tempo_map_warp_grid_inverts_and_extrapolates() {
        let grid = FileTiming::Grid(
            [(1., 0), (1.5, 960), (2.5, 1920)]
                .map(|(at, pulse)| BeatAnchor::new(seconds(at), pulse))
                .into(),
        );
        let warp = AudioWarp::new(
            &placement(1.0..2.5, AudioAnchor::Quarter(8 << 32)),
            AudioTempo::Stretch,
            Some(&grid),
            &constant(60.),
        )
        .unwrap();
        for (source, song) in [(0.5, 7.), (1., 8.), (1.5, 9.), (2.5, 10.), (3.5, 11.)] {
            assert!((warp.song_seconds(source) - song).abs() < 1e-9);
            assert!((warp.source_seconds(song) - source).abs() < 1e-9);
        }
        // Only the interior beat changes the ratio.
        assert_eq!(warp.next_boundary(0.), Some(9.));
        assert_eq!(warp.next_boundary(9.), None);
    }

    #[test]
    fn tempo_map_warp_split_pieces_share_one_mapping() {
        let song = map(&[
            (
                0,
                137.,
                Transition::Ramp {
                    bend: -60,
                    end: None,
                },
            ),
            (9600, 91., Transition::Hold),
        ]);
        let file = FileTiming::Constant(rate(120.));
        let whole = AudioWarp::new(&at_bar_two(), AudioTempo::Stretch, Some(&file), &song).unwrap();
        let cut = seconds(0.7321);
        let right = AudioPlacement::new(
            cut..seconds(2.),
            whole.anchor_at(cut, &song).unwrap(),
            None,
            UNIT_SPEED,
        )
        .unwrap();
        let right = AudioWarp::new(&right, AudioTempo::Stretch, Some(&file), &song).unwrap();
        assert_eq!(right, whole);
    }

    #[test]
    fn tempo_map_warp_rejects_extreme_slopes_anywhere_inside_the_range() {
        let file = FileTiming::Constant(rate(120.));
        let attempt =
            |song: &TempoMap| AudioWarp::new(&at_bar_two(), AudioTempo::Stretch, Some(&file), song);
        assert!(attempt(&constant(960.)).is_ok());
        assert!(attempt(&constant(15.)).is_ok());
        for bpm in [961., 14.9] {
            assert_eq!(attempt(&constant(bpm)), Err(TimeError::InvalidTempo));
        }
        // Both ends are in bounds, only a spike between them is not.
        let spike = map(&[
            (0, 120., Transition::Hold),
            (
                4800,
                120.,
                Transition::Ramp {
                    bend: 0,
                    end: Some(rate(2000.)),
                },
            ),
            (5760, 120., Transition::Hold),
        ]);
        assert_eq!(attempt(&spike), Err(TimeError::InvalidTempo));
        let short = attempt(&constant(120.)).unwrap();
        assert_eq!(short.validate_range(seconds(0.)..seconds(100.)), Ok(()));
    }

    #[test]
    fn tempo_map_warp_pinned_keeps_the_copied_sound() {
        let original = constant(60.);
        let file = FileTiming::Constant(rate(120.));
        let pinned = PinnedWarp::new(original, seconds(4.), Some(file), UNIT_SPEED).unwrap();
        let paste = placement(
            1.0..2.0,
            AudioAnchor::Pinned {
                start: seconds(10.),
                warp: Arc::new(pinned),
            },
        );
        let warp = AudioWarp::new(&paste, AudioTempo::Fixed, None, &constant(150.)).unwrap();
        // 120 BPM audio at 60 BPM lasts twice as long, wherever it is pasted.
        assert_eq!(warp.song_at(seconds(1.)), Ok(seconds(10.)));
        assert_eq!(warp.song_at(seconds(2.)), Ok(seconds(12.)));
        assert_eq!(warp.source_at(seconds(11.)), Ok(seconds(1.5)));
    }
}
