use std::{collections::BTreeSet, ops::Range};

use foil_ai::{
    coordinator::{Limits, MusicScope, Targets},
    tools::{PermissionMode, ToolId},
};
use foil_audio::ExportRange;
use foil_project::{
    review::proposal::{EditScope, ProposalOperation, RequestScope, last_onset_notes},
    session::{ChannelId, Clip, ClipId, Session, editing::Selection, midi::EventId},
    time::{MIDI_PPQ, Time},
};
use gpui_kit::{
    component::input::{InputEvent, InputState},
    *,
};

use crate::{
    arrange::FoilApp,
    messages::{Notice, assistant as m},
};

const BAR: u64 = 4 * MIDI_PPQ;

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
        MusicScope {
            tempo_bpm: session.tempo().bpm(),
            cursor_pulse: session.tempo().pulse_at(cursor).unwrap_or(0),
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
        let tempo = input(session.tempo().bpm().to_string(), window, cx);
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
            let start = start
                .checked_sub(1)
                .and_then(|bar| bar.checked_mul(BAR))
                .ok_or_else(invalid)?;
            let length = end.checked_mul(BAR).ok_or_else(invalid)?;
            start..start.checked_add(length).ok_or_else(invalid)?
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
        let mut locked_events = self.locked_events.clone();
        if self.protect_last {
            locked_events.extend(
                last_onset_notes(session, &clips, pulses.clone())
                    .into_iter()
                    .map(|(_, note, _)| note.id),
            );
        }
        let tempo = if self.tempo_explicit
            && matches!(self.target, Target::New)
            && empty_project(session)
        {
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
            (bpm != session.tempo().bpm()).then_some(bpm)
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
            range.unwrap_or(cursor..cursor.saturating_add(BAR)),
            window,
            cx,
        );
        self.assistant.notice = None;
        cx.notify();
    }
}
