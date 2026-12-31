use std::{collections::BTreeSet, ops::Range};

use foil_ai::{
    coordinator::{Limits, MusicScope, Targets, TimingSummary},
    tools::{PermissionMode, ToolId},
};
use foil_audio::ExportRange;
use foil_project::{
    review::proposal::{EditScope, ProposalOperation, RequestScope, last_onset_notes},
    session::{ChannelId, Clip, ClipId, Session, editing::Selection, midi::EventId},
    time::{TempoMap, Time},
};
use gpui_kit::{
    component::input::{InputEvent, InputState},
    *,
};

use crate::{
    arrange::FoilApp,
    messages::{Notice, assistant as m},
};

/// The meter in effect at `pulse`, as numerator and denominator.
fn meter_at(map: &TempoMap, pulse: u64) -> [u8; 2] {
    let meter = map.meter_at(pulse);
    [meter.numerator(), meter.denominator()]
}

/// The pulse, tempo and meter at the cursor.
pub(super) fn music_at(map: &TempoMap, cursor: Time) -> (u64, f64, [u8; 2]) {
    let pulse = map.pulse_at(cursor).unwrap_or(0);
    (pulse, map.bpm_at(cursor), meter_at(map, pulse))
}

/// The pulses of `count` whole bars starting at bar `first`, which counts from 1.
fn bar_range(map: &TempoMap, first: u64, count: u64) -> Option<Range<u64>> {
    let end = first.checked_add(count)?;
    Some(map.bar_start(first).ok()?..map.bar_start(end).ok()?)
}

/// The tempo that a proposal may replace: only that of an empty song with a single whole-number
/// tempo, so that no tempo change or fraction is lost.
pub(super) fn replaceable_tempo(session: &Session) -> Option<u16> {
    let map = session.tempo();
    (empty_project(session) && session.has_empty_timing()).then(|| map.initial_rate().bpm() as u16)
}

#[derive(Clone, Default)]
pub(super) enum Target {
    #[default]
    Unset,
    New,
    Tracks(BTreeSet<ChannelId>),
    /// Every channel, over the song or the loop.
    Mix,
}

pub(super) struct ScopeForm {
    pub(super) target: Target,
    pub(super) start: Entity<InputState>,
    pub(super) end: Entity<InputState>,
    /// For the mix, whose range is not typed.
    pub(super) loop_only: bool,
    pub(super) tempo: Entity<InputState>,
    tempo_explicit: bool,
    _tempo_events: Subscription,
    pub(super) key: Entity<InputState>,
    pub(super) budget: Entity<InputState>,
    pub(super) branch: Entity<InputState>,
    pub(super) locks_open: bool,
    pub(super) protect_last: bool,
    pub(super) locked_tracks: BTreeSet<ChannelId>,
    pub(super) locked_clips: BTreeSet<ClipId>,
    pub(super) locked_events: BTreeSet<EventId>,
    clips: BTreeSet<ClipId>,
    notes: BTreeSet<EventId>,
}

pub(super) struct Resolved {
    pub(super) target: Target,
    pub(super) pulses: Range<u64>,
    pub(super) tempo: Option<u16>,
    pub(super) key: Option<String>,
    pub(super) limits: Limits,
    pub(super) tracks: BTreeSet<ChannelId>,
    pub(super) clips: BTreeSet<ClipId>,
    pub(super) notes: BTreeSet<EventId>,
    pub(super) locked_tracks: BTreeSet<ChannelId>,
    pub(super) locked_clips: BTreeSet<ClipId>,
    pub(super) locked_events: BTreeSet<EventId>,
}

impl Resolved {
    pub(super) fn music(&self, session: &Session, cursor: Time) -> MusicScope {
        let to_track = |id: &ChannelId| match id {
            ChannelId::Track(id) => Some(ToolId(*id)),
            _ => None,
        };
        let to_clip = |id: &ClipId| match id {
            ClipId::Project(id) => Some(ToolId(*id)),
            _ => None,
        };
        let map = session.tempo();
        let (cursor_pulse, tempo_bpm, meter) = music_at(map, cursor);
        MusicScope {
            tempo_bpm,
            meter,
            timing: TimingSummary::new(map, self.pulses.start, self.pulses.end),
            cursor_pulse,
            range: self.pulses.clone(),
            targets: match self.target {
                Target::New => Targets::NewInstrument {
                    tempo_bpm: self.tempo,
                },
                Target::Mix => Targets::Mix,
                _ => Targets::Tracks(self.tracks.iter().filter_map(to_track).collect()),
            },
            clips: self.clips.iter().filter_map(to_clip).collect(),
            notes: self.notes.iter().map(|id| ToolId(id.0)).collect(),
            locked_tracks: self.locked_tracks.iter().filter_map(to_track).collect(),
            locked_clips: self.locked_clips.iter().filter_map(to_clip).collect(),
            locked_events: self.locked_events.iter().map(|id| ToolId(id.0)).collect(),
        }
    }

    pub(super) fn edit_scope(&self, request: RequestScope, mode: PermissionMode) -> EditScope {
        let allowed: &[ProposalOperation] = match (&self.target, mode) {
            (_, PermissionMode::Ask | PermissionMode::Review | PermissionMode::Plan) => &[],
            (Target::New, PermissionMode::Agent) => &[ProposalOperation::CreateInstrument],
            (Target::Tracks(_), PermissionMode::Agent) if !self.notes.is_empty() => {
                &[ProposalOperation::EditEvents]
            }
            (Target::Tracks(_), PermissionMode::Agent) => {
                &[ProposalOperation::AddClip, ProposalOperation::EditEvents]
            }
            (Target::Mix, PermissionMode::Agent) => &[
                ProposalOperation::SetLevel,
                ProposalOperation::EditEqualizer,
            ],
            (Target::Unset, PermissionMode::Agent) => &[],
        };
        let mut scope = EditScope::new(request, allowed.iter().copied()).with_locks(
            self.locked_tracks.iter().copied(),
            self.locked_clips.iter().copied(),
            self.locked_events.iter().copied(),
        );
        if let Some(tempo) = self.tempo {
            scope = scope.with_empty_tempo(tempo);
        }
        scope
    }
}

impl ScopeForm {
    pub(super) fn new(session: &Session, window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        let input = |value: String, window: &mut Window, cx: &mut Context<FoilApp>| {
            cx.new(|cx| InputState::new(window, cx).default_value(value))
        };
        let tempo = input(
            (session.tempo().initial_rate().bpm().round() as u16).to_string(),
            window,
            cx,
        );
        let tempo_events = cx.subscribe(&tempo, |app, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                app.assistant.scope.tempo_explicit = true;
                cx.notify();
            }
        });
        Self {
            target: if empty_project(session) {
                Target::New
            } else {
                Target::Unset
            },
            start: input("1".into(), window, cx),
            end: input("8".into(), window, cx),
            loop_only: false,
            tempo,
            tempo_explicit: false,
            _tempo_events: tempo_events,
            key: input(String::new(), window, cx),
            budget: input(String::new(), window, cx),
            branch: input(String::new(), window, cx),
            locks_open: false,
            protect_last: false,
            locked_tracks: BTreeSet::new(),
            locked_clips: BTreeSet::new(),
            locked_events: BTreeSet::new(),
            clips: BTreeSet::new(),
            notes: BTreeSet::new(),
        }
    }

    pub(super) fn inputs(&self) -> impl Iterator<Item = &Entity<InputState>> {
        [
            &self.start,
            &self.end,
            &self.tempo,
            &self.key,
            &self.budget,
            &self.branch,
        ]
        .into_iter()
    }

    pub(super) fn sync_default_tempo(
        &self,
        bpm: u16,
        window: &mut Window,
        cx: &mut Context<FoilApp>,
    ) {
        if !self.tempo_explicit {
            let value = bpm.to_string();
            if self.tempo.read(cx).value().as_ref() != value {
                // A project-driven value update does not emit InputEvent::Change.
                self.tempo
                    .update(cx, |input, cx| input.set_value(value, window, cx));
            }
        }
    }

    fn set(
        &mut self,
        target: Target,
        range: Range<u64>,
        window: &mut Window,
        cx: &mut Context<FoilApp>,
    ) {
        self.target = target;
        self.clips.clear();
        self.notes.clear();
        self.locked_tracks.clear();
        self.locked_clips.clear();
        self.locked_events.clear();
        self.protect_last = false;
        self.loop_only = false;
        let (start_value, end_value) = if matches!(self.target, Target::New) {
            (1, 8)
        } else {
            (range.start, range.end)
        };
        for (input, value) in [(&self.start, start_value), (&self.end, end_value)] {
            input.update(cx, |input, cx| {
                input.set_value(value.to_string(), window, cx)
            });
        }
    }

    /// What to measure if the target is the mix. A loop range that has disappeared falls back to
    /// the song.
    pub(super) fn mix_range(&self, loop_range: Option<Range<Time>>) -> Option<ExportRange> {
        matches!(self.target, Target::Mix).then(|| {
            loop_range
                .filter(|_| self.loop_only)
                .map_or(ExportRange::SONG, ExportRange::Span)
        })
    }

    pub(super) fn resolve(
        &self,
        session: &Session,
        loop_range: Option<Range<Time>>,
        mode: PermissionMode,
        cx: &App,
    ) -> Result<Resolved, Notice> {
        let invalid = || Notice::from(m::INVALID_SCOPE);
        if let Some(range) = self.mix_range(loop_range) {
            let at = |time| session.tempo().pulse_at(time).map_err(|_| invalid());
            let pulses = match &range {
                ExportRange::Song { .. } => 0..at(session.end_time())?,
                ExportRange::Span(time) => at(time.start)?..at(time.end)?,
            };
            if pulses.is_empty() {
                return Err(invalid());
            }
            return Ok(Resolved {
                target: Target::Mix,
                pulses,
                tempo: None,
                key: None,
                limits: self.limits(cx)?,
                tracks: BTreeSet::new(),
                clips: BTreeSet::new(),
                notes: BTreeSet::new(),
                locked_tracks: BTreeSet::new(),
                locked_clips: BTreeSet::new(),
                locked_events: BTreeSet::new(),
            });
        }
        let start: u64 = self
            .start
            .read(cx)
            .value()
            .trim()
            .parse()
            .map_err(|_| invalid())?;
        let end: u64 = self
            .end
            .read(cx)
            .value()
            .trim()
            .parse()
            .map_err(|_| invalid())?;
        let pulses = if matches!(self.target, Target::New) {
            bar_range(session.tempo(), start, end).ok_or_else(invalid)?
        } else {
            start..end
        };
        if pulses.is_empty() || session.tempo().time_at_pulse(pulses.end).is_err() {
            return Err(invalid());
        }
        let tracks = match &self.target {
            Target::Unset | Target::Mix => return Err(invalid()),
            Target::New => BTreeSet::new(),
            Target::Tracks(tracks)
                if tracks
                    .iter()
                    .all(|&track| target_allowed(session, track, mode)) =>
            {
                tracks.clone()
            }
            Target::Tracks(_) => return Err(invalid()),
        };
        let clips = session
            .clips()
            .iter()
            .filter(|clip| {
                tracks.contains(&clip.channel())
                    && (self.clips.is_empty() || self.clips.contains(&clip.id()))
                    && clip_pulses(session, clip)
                        .is_some_and(|range| pulses.start < range.end && range.start < pulses.end)
            })
            .map(|clip| clip.id())
            .collect::<BTreeSet<_>>();
        let locked_events = self.locked_events_in(session, &clips, pulses.clone());
        let current = replaceable_tempo(session)
            .filter(|_| self.tempo_explicit && matches!(self.target, Target::New));
        let tempo = if let Some(current) = current {
            let bpm: u16 = self
                .tempo
                .read(cx)
                .value()
                .trim()
                .parse()
                .map_err(|_| invalid())?;
            if bpm == 0 {
                return Err(invalid());
            }
            (bpm != current).then_some(bpm)
        } else {
            None
        };
        let key = self.key.read(cx).value();
        let key = key.trim();
        Ok(Resolved {
            target: self.target.clone(),
            pulses,
            tempo,
            key: (!key.is_empty()).then(|| key.into()),
            limits: self.limits(cx)?,
            tracks,
            clips,
            notes: self.notes.clone(),
            locked_tracks: self.locked_tracks.clone(),
            locked_clips: self.locked_clips.clone(),
            locked_events,
        })
    }

    /// The locked events of a target, including its last notes if they are protected.
    fn locked_events_in(
        &self,
        session: &Session,
        clips: &BTreeSet<ClipId>,
        pulses: Range<u64>,
    ) -> BTreeSet<EventId> {
        let mut locked = self.locked_events.clone();
        if self.protect_last {
            locked.extend(
                last_onset_notes(session, clips, pulses)
                    .into_iter()
                    .map(|(_, note, _)| note.id),
            );
        }
        locked
    }

    pub(super) fn limits(&self, cx: &App) -> Result<Limits, Notice> {
        let budget = self.budget.read(cx).value();
        let mut limits = Limits::default();
        if !budget.trim().is_empty() {
            let invalid = || Notice::from(m::INVALID_SCOPE);
            let value: f64 = budget.trim().parse().map_err(|_| invalid())?;
            if !value.is_finite() || value < 0. {
                return Err(invalid());
            }
            limits.usd = Some(value);
        }
        Ok(limits)
    }
}

pub(super) fn target_allowed(session: &Session, track: ChannelId, mode: PermissionMode) -> bool {
    track.is_source()
        && session
            .channel(track)
            .is_some_and(|channel| mode != PermissionMode::Agent || channel.is_instrument())
}

fn clip_pulses(session: &Session, clip: &Clip) -> Option<Range<u64>> {
    clip.pulse_range().or_else(|| {
        let time = clip.time_range()?;
        let tempo = session.tempo();
        Some(tempo.pulse_at(time.start).ok()?..tempo.pulse_at(time.end).ok()?)
    })
}

pub(super) fn empty_project(session: &Session) -> bool {
    !session
        .channels()
        .iter()
        .any(|channel| channel.id().is_source())
}

impl FoilApp {
    /// An extension's scope over `request`, holding the same locks as the Assistant's.
    pub(crate) fn extension_scope(&self, request: RequestScope, may_propose: bool) -> EditScope {
        let form = &self.assistant.scope;
        let events = form.locked_events_in(&self.session, request.clips(), request.pulses());
        EditScope::new(
            request,
            may_propose.then_some(ProposalOperation::EditEvents),
        )
        .with_locks(
            form.locked_tracks.iter().copied(),
            form.locked_clips.iter().copied(),
            events,
        )
    }

    pub(super) fn assistant_scope_selection(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self
            .clip_edit
            .as_ref()
            .and_then(|edit| edit.selection.as_ref());
        let track_ok = |track| target_allowed(&self.session, track, self.assistant.mode);
        let mut clips = BTreeSet::new();
        let mut notes = BTreeSet::new();
        let mut tracks = BTreeSet::new();
        let mut range = None;
        match selected {
            Some(Selection::Range { tracks: rows, time }) => {
                tracks.extend(rows.iter().copied().filter(|&track| track_ok(track)));
                let tempo = self.session.tempo();
                range = tempo
                    .pulse_at(time.start)
                    .ok()
                    .zip(tempo.pulse_at(time.end).ok())
                    .map(|(start, end)| start..end);
            }
            _ => {
                let (piano_clip, piano_notes) = self.piano.assistant_selection();
                if !piano_notes.is_empty()
                    && piano_clip == self.clip_id()
                    && let Some(id) = piano_clip
                {
                    clips.insert(id);
                    notes.extend(piano_notes);
                } else if let Some(Selection::Clips(ids)) = selected {
                    clips.extend(ids.iter().copied());
                } else if let Some(id) = self.clip_id() {
                    clips.insert(id);
                }
                clips.retain(|id| {
                    self.session
                        .clip(*id)
                        .is_some_and(|clip| track_ok(clip.channel()))
                });
                for clip in clips.iter().filter_map(|id| self.session.clip(*id)) {
                    if let Some(pulses) = clip_pulses(&self.session, clip) {
                        tracks.insert(clip.channel());
                        let range = range.get_or_insert_with(|| pulses.clone());
                        range.start = range.start.min(pulses.start);
                        range.end = range.end.max(pulses.end);
                    }
                }
            }
        }
        if tracks.is_empty() || range.as_ref().is_none_or(Range::is_empty) {
            self.assistant.notice = Some(m::NO_SELECTION.into());
        } else if let Some(range) = range {
            self.assistant
                .scope
                .set(Target::Tracks(tracks), range, window, cx);
            self.assistant.scope.clips = clips;
            self.assistant.scope.notes = notes;
            self.assistant.notice = None;
        }
        cx.notify();
    }

    pub(super) fn assistant_target(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tempo = self.session.tempo();
        let cursor = tempo
            .time_at(self.transport.beat)
            .and_then(|time| tempo.pulse_at(time))
            .unwrap_or(0);
        let bar = tempo.meter_at(cursor).bar_pulses();
        let range = if let Target::Tracks(tracks) = &target {
            self.session
                .clips()
                .iter()
                .filter(|clip| tracks.contains(&clip.channel()))
                .filter_map(|clip| clip_pulses(&self.session, clip))
                .reduce(|left, right| left.start.min(right.start)..left.end.max(right.end))
        } else {
            None
        };
        self.assistant.scope.set(
            target,
            range.unwrap_or(cursor..cursor.saturating_add(bar)),
            window,
            cx,
        );
        self.assistant.notice = None;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use foil_project::{
        session::{
            Command, Session,
            timing::{TimingChange, TimingEdit},
        },
        time::{MeterChange, TempoPoint, TempoRate, Transition},
    };

    use super::{TempoMap, bar_range, music_at, replaceable_tempo};

    #[test]
    fn tempo_map_review_only_a_blank_whole_tempo_is_replaceable() {
        let mut session = Session::empty();
        let set = |session: &mut Session, bpm| {
            let rate = TempoRate::from_bpm(bpm).unwrap();
            let map = TempoMap::new(
                vec![TempoPoint::new(0, rate, Transition::Hold)],
                vec![MeterChange::new(1, 4, 4).unwrap()],
            )
            .unwrap();
            let edit = TimingEdit::new(session, TimingChange::Map(map)).unwrap();
            session.execute(Command::Timing(Box::new(edit))).unwrap();
        };
        set(&mut session, 92.5);
        assert_eq!(replaceable_tempo(&session), None);
        set(&mut session, 93.);
        assert_eq!(replaceable_tempo(&session), Some(93));
    }

    #[test]
    fn tempo_map_bar_scopes_and_cursor_follow_meter_and_tempo_changes() {
        let rate = |bpm| TempoRate::from_bpm(bpm).unwrap();
        let map = TempoMap::new(
            vec![
                TempoPoint::new(0, rate(120.), Transition::Hold),
                TempoPoint::new(7_680, rate(60.), Transition::Hold),
            ],
            vec![
                MeterChange::new(1, 4, 4).unwrap(),
                MeterChange::new(3, 3, 4).unwrap(),
                MeterChange::new(5, 6, 8).unwrap(),
            ],
        )
        .unwrap();
        assert_eq!(bar_range(&map, 3, 3), Some(7_680..16_320));
        assert_eq!(bar_range(&map, 0, 1), None);
        assert_eq!(bar_range(&map, 1, u64::MAX), None);
        let cursor = map.time_at_pulse(13_440).unwrap();
        assert_eq!(music_at(&map, cursor), (13_440, 60., [6, 8]));
    }
}
