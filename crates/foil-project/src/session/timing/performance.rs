//! Fitting events and the song to each other: clip fitting, tempo detection and extraction.

use std::{collections::HashSet, ops::Range, sync::Arc};

use super::{
    AudioAnchor, AudioPlacement, AudioTempo, BeatAnchor, FileTiming, PinnedWarp, TimingAction,
    TimingEdit, warp_error,
};
use crate::{
    session::{Base, ClipId, ClipSpan, EditError, Material, MediaId, MediaSource, Session},
    time::{MIDI_PPQ, TempoMap, TempoRate, Time},
};

const UNIT_SPEED: f64 = 1_000_000.;
const Q32: f64 = 4_294_967_296.;
/// Rounding a quarter anchor or a combined speed can move a start by this many ticks.
const START_SLACK: u64 = 4;

/// The WAV event a command acts on, as it plays now.
struct Event {
    index: usize,
    media: MediaId,
    mode: AudioTempo,
    time: Range<Time>,
    placement: AudioPlacement,
}

impl Event {
    /// The manual speed in effect, including the one a pasted passage carries.
    fn speed(&self) -> f64 {
        let own = f64::from(self.placement.speed_ppm()) / UNIT_SPEED;
        match self.placement.anchor() {
            AudioAnchor::Pinned { warp, .. } => own * f64::from(warp.speed_ppm()) / UNIT_SPEED,
            _ => own,
        }
    }

    fn pinned(&self) -> bool {
        matches!(self.placement.anchor(), AudioAnchor::Pinned { .. })
    }
}

/// Speed in ppm, saturating so that [`AudioPlacement::new`] rejects what is out of range.
fn ppm(speed: f64) -> u32 {
    (speed * UNIT_SPEED).round() as u32
}

fn quarter_anchor(quarter: f64) -> Result<AudioAnchor, EditError> {
    let value = (quarter * Q32).round();
    if !(0.0..u64::MAX as f64).contains(&value) {
        return Err(EditError::ClipBounds);
    }
    Ok(AudioAnchor::Quarter(value as u64))
}

/// The grid's quarter position at `source`, counted from its first beat. The outer
/// intervals continue beyond the detected beats.
fn grid_quarters(beats: &[BeatAnchor], source: Time) -> f64 {
    let next = beats
        .partition_point(|beat| beat.source() <= source)
        .clamp(1, beats.len() - 1);
    let (a, b) = (beats[next - 1], beats[next]);
    let part =
        (source.seconds() - a.source().seconds()) / (b.source().seconds() - a.source().seconds());
    (a.pulse() as f64 + part * (b.pulse() - a.pulse()) as f64) / MIDI_PPQ as f64
}

/// The song bar line nearest to `pulse`. Before the song the first signature continues.
fn nearest_bar_line(map: &TempoMap, pulse: f64) -> i64 {
    if pulse < 0. {
        let bar = map.meters()[0].bar_pulses() as f64;
        return ((pulse / bar).round() * bar) as i64;
    }
    let floor = pulse as u64;
    let meter = map.meter_at(floor);
    let position = map.position(floor);
    let start =
        floor - u64::from(position.beat() - 1) * meter.beat_pulses() - u64::from(position.offset());
    let next = start + meter.bar_pulses();
    if next as f64 - pulse < pulse - start as f64 {
        next as i64
    } else {
        start as i64
    }
}

/// Whether a bar starts at `pulse`, which may lie before the song.
fn is_bar_line(map: &TempoMap, pulse: i64) -> bool {
    match u64::try_from(pulse) {
        Ok(pulse) => {
            let position = map.position(pulse);
            position.beat() == 1 && position.offset() == 0
        }
        Err(_) => pulse
            .unsigned_abs()
            .is_multiple_of(map.meters()[0].bar_pulses()),
    }
}

impl Session {
    /// Where the first detected downbeat inside an audio clip sounds.
    ///
    /// A file stores no signature: its bars are those of the song, laid from the bar line
    /// nearest to where the file's first detected downbeat sounds, through later meter changes.
    pub fn downbeat_sync(&self, id: ClipId) -> Option<Time> {
        let event = self.event(id).ok()?;
        let file = self
            .media
            .binary_search_by_key(&event.media, MediaSource::id)
            .ok()
            .and_then(|index| self.media[index].file_timing());
        let FileTiming::Grid(beats) = event.placement.effective_timing(file)? else {
            return None;
        };
        let source = event.placement.source();
        let origin = nearest_bar_line(
            &self.tempo,
            (self.tempo.beat_at(event.time.start)
                - grid_quarters(beats, source.start) / event.speed())
                * MIDI_PPQ as f64,
        );
        let first = beats.partition_point(|beat| beat.source() < source.start);
        let downbeat = beats[first..]
            .iter()
            .take_while(|beat| beat.source() < source.end)
            .find(|beat| is_bar_line(&self.tempo, origin + beat.pulse() as i64))?;
        self.clips[event.index]
            .audio_warp()?
            .song_at(downbeat.source())
            .ok()
    }

    fn event(&self, id: ClipId) -> Result<Event, EditError> {
        let index = self
            .clips
            .binary_search_by_key(&id, |clip| clip.id())
            .map_err(|_| EditError::ClipBounds)?;
        let clip = &self.clips[index];
        let &Material::Wav(media) = clip.material() else {
            return Err(EditError::ClipBounds);
        };
        Ok(Event {
            index,
            media,
            mode: self
                .channel(clip.channel())
                .ok_or(EditError::InvalidTarget(clip.channel()))?
                .tempo_mode(),
            time: clip.time_range().ok_or(EditError::ClipBounds)?,
            placement: clip.placement().ok_or(EditError::ClipBounds)?.clone(),
        })
    }

    fn set_placement(&mut self, index: usize, next: AudioPlacement) {
        let clip = Arc::make_mut(&mut Arc::make_mut(&mut self.clips)[index]);
        if let ClipSpan::Wav { placement, .. } = &mut clip.span {
            *placement = next;
        }
    }

    /// The error for a clip whose start a crossfade holds in place.
    fn held_by_fade(&self, id: ClipId) -> EditError {
        match self.crossfades.iter().find(|fade| fade.right == id) {
            Some(fade) => EditError::TimingFade(fade.left, fade.right),
            None => EditError::ClipBounds,
        }
    }

    /// Makes the event sound over `range`, by its own speed or by redefining the file tempo.
    pub(super) fn fit_clip(
        &mut self,
        id: ClipId,
        range: Range<Time>,
        define_file: bool,
    ) -> Result<(), EditError> {
        if range.is_empty() {
            return Err(EditError::ClipBounds);
        }
        let event = self.event(id)?;
        let media = self.media(event.media).ok_or(EditError::ClipBounds)?;
        let rate_hz = media.fingerprint().rate_hz();
        let file = media.file_timing();
        // The musical clock that currently decides the event's length, if any.
        let clock = (event.mode == AudioTempo::Stretch && !event.pinned())
            .then(|| event.placement.effective_timing(file))
            .flatten();
        if define_file && event.mode != AudioTempo::Stretch {
            return Err(EditError::Invalid);
        }
        // A take's or a pasted passage's own clock does not define the file.
        let defined = !event.pinned() && matches!(file, Some(FileTiming::Constant(_)));
        if range == event.time && (!define_file || defined) {
            return Ok(());
        }
        let source = event.placement.source();
        let quarters =
            |time: &Range<Time>| self.tempo.beat_at(time.end) - self.tempo.beat_at(time.start);
        if define_file {
            // The rate is derived from the speed as stored, so the length stays exact.
            let speed = ppm(event.speed());
            let seconds = source.end.seconds() - source.start.seconds();
            let rate = TempoRate::from_bpm(
                60. * quarters(&range) * (f64::from(speed) / UNIT_SPEED) / seconds,
            )
            .map_err(|_| EditError::StretchRange(id))?;
            let anchor = if range.start == event.time.start && !event.pinned() {
                event.placement.anchor().clone()
            } else {
                AudioAnchor::quarter_at(&self.tempo, range.start)
                    .map_err(EditError::InvalidTiming)?
            };
            let take = event.placement.take_timing().cloned();
            let next = AudioPlacement::new(source, anchor, take, speed)
                .map_err(|error| warp_error(id, error))?;
            self.set_placement(event.index, next);
            self.set_file_timing(event.media, Some(FileTiming::Constant(rate)))?;
        } else {
            let extent = if clock.is_some() {
                quarters(&event.time) / quarters(&range)
            } else {
                (event.time.end.ticks() - event.time.start.ticks()) as f64
                    / (range.end.ticks() - range.start.ticks()) as f64
            };
            // Keeping the anchor leaves an unmoved start exactly where it was.
            let placed = if range.start == event.time.start {
                event.placement.clone()
            } else {
                event
                    .placement
                    .reanchor(range.start, event.mode, &self.tempo)
                    .map_err(|error| warp_error(id, error))?
            };
            let speed = ppm(f64::from(placed.speed_ppm()) / UNIT_SPEED * extent);
            let next = AudioPlacement::new(
                placed.source(),
                placed.anchor().clone(),
                placed.take_timing().cloned(),
                speed,
            )
            .map_err(|error| warp_error(id, error))?;
            if next != event.placement {
                self.set_placement(event.index, next);
                self.reproject_audio()?;
            }
        }
        let actual = self.clips[event.index]
            .time_range()
            .ok_or(EditError::ClipBounds)?;
        if actual.start.ticks().abs_diff(range.start.ticks()) > START_SLACK {
            return Err(self.held_by_fade(id));
        }
        // Rounding a long event's speed to whole ppm can miss the target by many frames.
        if actual.end.ticks().abs_diff(range.end.ticks())
            > crate::time::TICKS_PER_SECOND / u64::from(rate_hz)
        {
            return Err(EditError::FitPrecision);
        }
        Ok(())
    }

    /// Stores a detected beat grid on the event's file. A stretched event also moves so that
    /// the first downbeat it contains lands on the nearest bar.
    pub(super) fn detect(&mut self, id: ClipId, timing: FileTiming) -> Result<(), EditError> {
        if !matches!(timing, FileTiming::Grid(_)) {
            return Err(EditError::Invalid);
        }
        let media = self.event(id)?.media;
        self.set_file_timing(media, Some(timing))?;
        let event = self.event(id)?;
        if event.mode != AudioTempo::Stretch {
            return Ok(());
        }
        let map = self.tempo.clone();
        // A pasted passage follows its own clock; fitting the file releases it.
        if event.pinned() {
            let released = AudioPlacement::new(
                event.placement.source(),
                AudioAnchor::quarter_at(&map, event.time.start)
                    .map_err(EditError::InvalidTiming)?,
                event.placement.take_timing().cloned(),
                ppm(event.speed()),
            )
            .map_err(|error| warp_error(id, error))?;
            self.set_placement(event.index, released);
            self.reproject_audio()?;
        }
        let Some(sync_time) = self.downbeat_sync(id) else {
            return Ok(());
        };
        let event = self.event(id)?;
        let placement = &event.placement;
        let sync_quarter = map.beat_at(sync_time);
        let start_quarter = map.beat_at(event.time.start);
        let pulse = map.pulse_at(sync_time).map_err(EditError::InvalidTiming)?;
        let mut bar = map.position(pulse).bar();
        let bar_quarter = |bar| {
            map.bar_start(bar)
                .map(|pulse| pulse as f64 / MIDI_PPQ as f64)
                .map_err(EditError::InvalidTiming)
        };
        if bar_quarter(bar + 1)? - sync_quarter < sync_quarter - bar_quarter(bar)? {
            bar += 1;
        }
        // The event cannot start before the song does.
        while start_quarter + bar_quarter(bar)? - sync_quarter < -1e-7 {
            bar += 1;
        }
        let shift = bar_quarter(bar)? - sync_quarter;
        if shift.abs() < 1e-7 {
            return Ok(());
        }
        let quarter = (start_quarter + shift).max(0.);
        let next = AudioPlacement::new(
            placement.source(),
            quarter_anchor(quarter)?,
            placement.take_timing().cloned(),
            placement.speed_ppm(),
        )
        .map_err(|error| warp_error(id, error))?;
        self.set_placement(event.index, next);
        self.reproject_audio()?;
        let wanted = map.time_at(quarter).map_err(EditError::InvalidTiming)?;
        if self.event(id)?.time.start.ticks().abs_diff(wanted.ticks()) > START_SLACK {
            return Err(self.held_by_fade(id));
        }
        Ok(())
    }

    /// Re-expresses the event, and every piece crossfaded with it, so that `map` leaves what
    /// is heard where it is. File data and takes stay as they are.
    fn hold_under(&mut self, id: ClipId, map: &TempoMap) -> Result<(), EditError> {
        let mut links: Vec<(ClipId, ClipId)> = self
            .crossfades
            .iter()
            .flat_map(|fade| [(fade.left, fade.right), (fade.right, fade.left)])
            .collect();
        links.sort_unstable();
        let mut held = HashSet::from([id]);
        let mut pending = vec![id];
        while let Some(id) = pending.pop() {
            let first = links.partition_point(|&(near, _)| near < id);
            for &(_, far) in links[first..].iter().take_while(|&&(near, _)| near == id) {
                if held.insert(far) {
                    pending.push(far);
                }
            }
        }
        for id in held {
            let event = self.event(id)?;
            // Fixed starts and pinned passages do not read the song map.
            if event.mode == AudioTempo::Fixed || event.pinned() {
                continue;
            }
            let start = event.time.start;
            let file = self
                .media
                .binary_search_by_key(&event.media, MediaSource::id)
                .ok()
                .and_then(|index| self.media[index].file_timing());
            let clock = (event.mode == AudioTempo::Stretch)
                .then(|| event.placement.effective_timing(file))
                .flatten()
                .cloned();
            let next = match clock {
                Some(clock) => {
                    let pinned = PinnedWarp::new(
                        self.tempo.clone(),
                        start,
                        Some(clock),
                        event.placement.speed_ppm(),
                    )
                    .map_err(|error| warp_error(id, error))?;
                    AudioPlacement::new(
                        event.placement.source(),
                        AudioAnchor::Pinned {
                            start,
                            warp: Arc::new(pinned),
                        },
                        event.placement.take_timing().cloned(),
                        UNIT_SPEED as u32,
                    )
                }
                None => event.placement.reanchor(start, event.mode, map),
            }
            .map_err(|error| warp_error(id, error))?;
            self.set_placement(event.index, next);
        }
        Ok(())
    }
}

impl TimingEdit {
    /// Fits the song map to `beats`, absolute song times heard in `clip`, the first of them
    /// becoming the downbeat of `first_bar`. The event keeps its sound and position.
    pub fn extract(
        session: &Session,
        clip: ClipId,
        first_bar: u64,
        beats: &[Time],
    ) -> Result<Self, EditError> {
        if session.is_demo() {
            return Err(EditError::Unavailable);
        }
        let event = session.event(clip)?;
        if beats.first().is_some_and(|first| *first < event.time.start)
            || beats.last().is_some_and(|last| *last >= event.time.end)
        {
            return Err(EditError::ClipBounds);
        }
        let map = session
            .tempo()
            .extracted(first_bar, beats)
            .map_err(EditError::InvalidTiming)?;
        let base = Base::read(session);
        let mut draft = base.song.open();
        if map != draft.tempo {
            draft.hold_under(clip, &map)?;
            draft.retime(&map)?;
        }
        Ok(Self {
            base,
            after: draft.song_snapshot(),
            action: TimingAction::Extract,
            added: Box::default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{BeatAnchor, TimingChange};
    use super::*;
    use crate::{
        session::{
            Command,
            fixtures::{NEW_TRACK, add, at, source},
        },
        time::{TICKS_PER_SECOND, TimeError},
    };

    fn seconds(value: f64) -> Time {
        Time::from_ticks((value * TICKS_PER_SECOND as f64).round() as u64)
    }

    fn near(actual: Time, expected: f64) {
        assert!(
            (actual.seconds() - expected).abs() < 1e-5,
            "{} != {expected}",
            actual.seconds()
        );
    }

    fn apply(session: &mut Session, change: TimingChange) -> Result<(), EditError> {
        let edit = TimingEdit::new(session, change)?;
        session.execute(Command::Timing(Box::new(edit)))
    }

    /// Two-second 48 kHz events of one file on a new track, in `mode`.
    fn song(count: usize, start: u64, mode: AudioTempo) -> (Session, Vec<ClipId>) {
        let mut session = Session::empty();
        let wav = source("loop.wav", 48_000, 96_000);
        add(&mut session, vec![wav; count], at(start), NEW_TRACK);
        let track = session.clips()[0].channel();
        apply(&mut session, TimingChange::TrackMode(track, mode)).unwrap();
        let clips = session.clips().iter().map(|clip| clip.id()).collect();
        (session, clips)
    }

    fn range(session: &Session, index: usize, start: f64, end: f64) {
        let time = session.clips()[index].time_range().unwrap();
        near(time.start, start);
        near(time.end, end);
    }

    fn fit(clip: ClipId, start: f64, end: f64, define_file: bool) -> TimingChange {
        TimingChange::FitClip {
            clip,
            range: seconds(start)..seconds(end),
            define_file,
        }
    }

    fn grid(beats: &[(f64, u64)]) -> FileTiming {
        FileTiming::Grid(
            beats
                .iter()
                .map(|&(at, pulse)| BeatAnchor::new(seconds(at), pulse))
                .collect(),
        )
    }

    #[test]
    fn tempo_map_review_long_clip_fit_rejects_unrepresentable_end_times() {
        let mut session = Session::empty();
        add(
            &mut session,
            vec![source("long.wav", 48_000, 3600 * 48_000)],
            at(0),
            NEW_TRACK,
        );
        let id = session.clips()[0].id();
        let before = session.song_snapshot();
        for end in [3600.001, 3600.005] {
            assert_eq!(
                apply(&mut session, fit(id, 0., end, false)),
                Err(EditError::FitPrecision)
            );
            assert!(before.matches(&session));
        }
        apply(&mut session, fit(id, 0., 3600.0036, false)).unwrap();
        range(&session, 0, 0., 3600.0036);
    }

    #[test]
    fn tempo_map_fit_changes_only_the_event_speed() {
        let (mut session, clips) = song(2, 0, AudioTempo::Fixed);
        let old = session.song_snapshot();
        let past = session.history().past().len();
        apply(&mut session, fit(clips[0], 0., 2., false)).unwrap();
        assert_eq!(session.history().past().len(), past);

        apply(&mut session, fit(clips[0], 0., 4., false)).unwrap();
        range(&session, 0, 0., 4.);
        range(&session, 1, 2., 4.);
        assert_eq!(session.clips()[0].placement().unwrap().speed_ppm(), 500_000);
        assert_eq!(session.clips()[0].source_time_range(), Some(at(0)..at(2)));
        // Fitting again composes with the speed already in effect.
        apply(&mut session, fit(clips[0], 3., 4., false)).unwrap();
        range(&session, 0, 3., 4.);
        assert_eq!(
            session.clips()[0].placement().unwrap().speed_ppm(),
            2_000_000
        );
        session.execute(Command::Undo).unwrap();
        session.execute(Command::Undo).unwrap();
        assert!(old.matches(&session));

        assert_eq!(
            apply(&mut session, fit(clips[0], 0., 0.2, false)),
            Err(EditError::StretchRange(clips[0]))
        );
        assert_eq!(
            apply(&mut session, fit(clips[0], 1., 1., false)),
            Err(EditError::ClipBounds)
        );
        assert_eq!(
            apply(&mut session, fit(clips[0], 0., 4., true)),
            Err(EditError::Invalid)
        );
        assert!(old.matches(&session));
    }

    #[test]
    fn tempo_map_fit_defines_the_shared_file_tempo_and_then_the_event_speed() {
        let (mut session, clips) = song(2, 0, AudioTempo::Stretch);
        apply(&mut session, fit(clips[0], 0., 1., true)).unwrap();
        assert_eq!(
            session.media_sources()[0].file_timing(),
            Some(&FileTiming::Constant(TempoRate::from_bpm(60.).unwrap()))
        );
        range(&session, 0, 0., 1.);
        range(&session, 1, 2., 3.);
        let past = session.history().past().len();
        apply(&mut session, fit(clips[0], 0., 1., true)).unwrap();
        assert_eq!(session.history().past().len(), past);

        apply(&mut session, fit(clips[0], 0., 4., false)).unwrap();
        range(&session, 0, 0., 4.);
        range(&session, 1, 2., 3.);
        assert_eq!(session.clips()[0].placement().unwrap().speed_ppm(), 250_000);
    }

    fn place(
        session: &mut Session,
        clip: ClipId,
        source: Range<Time>,
        anchor: AudioAnchor,
        take_timing: Option<FileTiming>,
    ) {
        let index = session.event(clip).unwrap().index;
        let placement = AudioPlacement::new(source, anchor, take_timing, 1_000_000).unwrap();
        session.set_placement(index, placement);
        session.reproject_audio().unwrap();
    }

    #[test]
    fn tempo_map_review_downbeats_follow_song_meter_changes_from_the_file_start() {
        let mut session = Session::empty();
        add(
            &mut session,
            vec![source("long.wav", 48_000, 480_000)],
            at(0),
            NEW_TRACK,
        );
        let track = session.clips()[0].channel();
        let clip = session.clips()[0].id();
        apply(
            &mut session,
            TimingChange::TrackMode(track, AudioTempo::Stretch),
        )
        .unwrap();
        // 4/4 in bar 1, then 3/4: bar lines at pulses 0, 3840, 6720, 9600.
        let meter = crate::time::MeterChange::new(2, 3, 4).unwrap();
        let map = session.tempo().with_meter(None, meter).unwrap();
        apply(&mut session, TimingChange::Map(map)).unwrap();
        // Trimmed 4800 pulses into the file, which still starts with the song.
        place(
            &mut session,
            clip,
            seconds(2.5)..seconds(10.),
            quarter_anchor(5.).unwrap(),
            None,
        );
        let beats: Vec<_> = (0..20_u64)
            .map(|beat| (beat as f64 * 0.5, beat * 960))
            .collect();
        let change = TimingChange::Detect {
            clip,
            timing: grid(&beats),
        };
        apply(&mut session, change).unwrap();
        range(&session, 0, 2.5, 10.);
        near(session.downbeat_sync(clip).unwrap(), 3.5);

        // A file starting in the 3/4 part counts in threes from its own first beat.
        place(
            &mut session,
            clip,
            seconds(1.)..seconds(10.),
            quarter_anchor(9.).unwrap(),
            None,
        );
        near(session.downbeat_sync(clip).unwrap(), 5.);
    }

    #[test]
    fn tempo_map_review_detect_releases_a_pasted_passage_without_a_downbeat() {
        let (mut session, clips) = song(1, 0, AudioTempo::Stretch);
        let pinned = PinnedWarp::new(TempoMap::audio(), at(0), None, 1_000_000).unwrap();
        place(
            &mut session,
            clips[0],
            at(1)..at(2),
            AudioAnchor::Pinned {
                start: at(1),
                warp: Arc::new(pinned),
            },
            None,
        );
        apply(
            &mut session,
            TimingChange::Detect {
                clip: clips[0],
                timing: grid(&[(0., 0), (0.6, 960)]),
            },
        )
        .unwrap();
        assert!(matches!(
            session.clips()[0].placement().unwrap().anchor(),
            AudioAnchor::Quarter(_)
        ));
        // One second of a 100 BPM file in a 120 BPM song.
        range(&session, 0, 1., 1. + 5. / 6.);
    }

    #[test]
    fn tempo_map_review_fit_defines_the_file_over_a_take_clock_of_the_same_length() {
        let (mut session, clips) = song(2, 0, AudioTempo::Stretch);
        let rate = TempoRate::from_bpm(90.).unwrap();
        place(
            &mut session,
            clips[0],
            at(0)..at(2),
            quarter_anchor(0.).unwrap(),
            Some(FileTiming::Constant(rate)),
        );
        range(&session, 0, 0., 1.5);
        range(&session, 1, 2., 4.);

        apply(&mut session, fit(clips[0], 0., 1.5, true)).unwrap();
        assert_eq!(
            session.media_sources()[0].file_timing(),
            Some(&FileTiming::Constant(rate))
        );
        range(&session, 0, 0., 1.5);
        range(&session, 1, 2., 3.5);
    }

    #[test]
    fn tempo_map_detect_aligns_only_stretched_events_and_rejects_bad_grids() {
        let beats = [(0.25, 0), (0.75, 960), (1.25, 1920)];
        for (mode, start, expected) in [
            // The nearest bar would put the left edge before the song, so the next one is used.
            (AudioTempo::Stretch, 0, 1.75),
            (AudioTempo::Stretch, 2, 1.75),
            (AudioTempo::Follow, 2, 2.),
            (AudioTempo::Fixed, 2, 2.),
        ] {
            let (mut session, clips) = song(1, start, mode);
            let old = session.song_snapshot();
            let change = TimingChange::Detect {
                clip: clips[0],
                timing: grid(&beats),
            };
            apply(&mut session, change.clone()).unwrap();
            range(&session, 0, expected, expected + 2.);
            assert_eq!(
                session.media_sources()[0].file_timing(),
                Some(&grid(&beats))
            );
            assert_eq!(session.tempo(), &TempoMap::audio());
            let past = session.history().past().len();
            apply(&mut session, change).unwrap();
            assert_eq!(session.history().past().len(), past);
            session.execute(Command::Undo).unwrap();
            assert!(old.matches(&session));
        }

        let (mut session, clips) = song(1, 0, AudioTempo::Stretch);
        let old = session.song_snapshot();
        let detect = |timing| TimingChange::Detect {
            clip: clips[0],
            timing,
        };
        assert_eq!(
            apply(
                &mut session,
                detect(FileTiming::Constant(TempoRate::from_bpm(90.).unwrap()))
            ),
            Err(EditError::Invalid)
        );
        assert_eq!(
            apply(&mut session, detect(grid(&[(0.5, 0), (2.5, 3840)]))),
            Err(EditError::InvalidTiming(TimeError::Overflow))
        );
        assert!(apply(&mut session, detect(grid(&[(0.5, 0)]))).is_err());
        assert!(old.matches(&session));
    }

    #[test]
    fn tempo_map_revocation_invalidates_pending_detect_and_extract_without_a_song_edit() {
        let (mut session, clips) = song(1, 0, AudioTempo::Follow);
        let detect = TimingEdit::new(
            &session,
            TimingChange::Detect {
                clip: clips[0],
                timing: grid(&[(0., 0), (0.6, 960)]),
            },
        )
        .unwrap();
        let extract = TimingEdit::extract(&session, clips[0], 1, &[at(0), seconds(0.6)]).unwrap();
        let before = session.song_snapshot();
        let revision = session.revision();
        session.revoke_approvals().unwrap();
        for edit in [detect, extract] {
            assert_eq!(
                session.execute(Command::Timing(Box::new(edit))),
                Err(EditError::StaleTiming)
            );
        }
        assert_eq!(revision, session.revision());
        assert!(before.matches(&session));
    }

    #[test]
    fn tempo_map_matching_performance_does_not_add_points_or_undo() {
        let (mut session, clips) = song(1, 0, AudioTempo::Follow);
        let before = session.revision();
        let edit =
            TimingEdit::extract(&session, clips[0], 1, &[0., 0.5, 1., 1.5].map(seconds)).unwrap();
        session.execute(Command::Timing(Box::new(edit))).unwrap();
        assert_eq!(session.revision(), before);
        assert!(session.tempo().is_constant());
    }

    #[test]
    fn tempo_map_extract_keeps_the_reference_audio_where_it_is_heard() {
        let (mut session, clips) = song(1, 0, AudioTempo::Stretch);
        let media = session.media_sources()[0].id();
        let file = FileTiming::Constant(TempoRate::from_bpm(120.).unwrap());
        apply(&mut session, TimingChange::File(media, Some(file.clone()))).unwrap();
        add(
            &mut session,
            vec![source("other.wav", 48_000, 96_000)],
            at(2),
            NEW_TRACK,
        );
        let other = session.clips()[1].channel();
        apply(
            &mut session,
            TimingChange::TrackMode(other, AudioTempo::Follow),
        )
        .unwrap();
        let old = session.song_snapshot();
        let beats = [0., 0.6, 1.2, 1.8].map(seconds);

        let edit = TimingEdit::extract(&session, clips[0], 1, &beats).unwrap();
        session.execute(Command::SetTempo(121)).unwrap();
        assert_eq!(
            session.execute(Command::Timing(Box::new(edit))),
            Err(EditError::StaleTiming)
        );
        session.execute(Command::Undo).unwrap();

        let edit = TimingEdit::extract(&session, clips[0], 1, &beats).unwrap();
        let past = session.history().past().len();
        session.execute(Command::Timing(Box::new(edit))).unwrap();
        assert_eq!(session.history().past().len(), past + 1);
        assert!((session.tempo().bpm_at(seconds(0.3)) - 100.).abs() < 1e-6);
        assert!((session.tempo().bpm_at(seconds(2.)) - 120.).abs() < 1e-6);
        range(&session, 0, 0., 2.);
        let warp = session.clips()[0].audio_warp().unwrap();
        near(warp.source_at(seconds(1.2)).unwrap(), 1.2);
        assert_eq!(session.media_sources()[0].file_timing(), Some(&file));
        // Quarter 4 of the followed event is now 0.5 s after the last beat at 1.8 s.
        range(&session, 1, 2.3, 4.3);
        session.execute(Command::Undo).unwrap();
        assert!(old.matches(&session));

        assert!(matches!(
            TimingEdit::extract(&session, clips[0], 1, &[]),
            Err(EditError::InvalidTiming(_))
        ));
        assert!(matches!(
            TimingEdit::extract(&session, clips[0], 0, &beats),
            Err(EditError::InvalidTiming(_))
        ));
    }
}
