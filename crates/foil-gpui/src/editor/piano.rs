use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

use foil_project::{
    history::Edit,
    session::{
        Channel, ChannelId, Clip, ClipId, Command, EditError, Material,
        editing::Selection,
        midi::{
            CcInput, EventId, MidiCc, MidiChange, MidiClipInput, MidiDelta, MidiEdit, MidiNote,
            MidiOp, MidiPhrase, NoteInput, PIANO_NAME,
        },
    },
    time::{MIDI_PPQ, TempoMap},
};
use gpui_kit::*;

use crate::{
    arrange::FoilApp,
    messages::{self, Locale, editor as m},
    timeline::Grid,
};

mod form;
mod performance;
mod surface;

actions!(foil_piano, [ToggleKeyboardPerformance]);

const BAR: u64 = MIDI_PPQ * TempoMap::BEATS_PER_BAR as u64;
const DEFAULT_BARS: u64 = 8;
const MIDDLE_C: u8 = 60;
const DEFAULT_VELOCITY: u8 = 96;
const MODULATION_CC: u8 = 1;

// Pulses originate at the clip except at the shared display axis and at numeric entry.
#[derive(Clone, Copy)]
struct Cursor {
    pulse: u64,
    pitch: u8,
}

impl Default for Cursor {
    fn default() -> Self {
        Self {
            pulse: 0,
            pitch: MIDDLE_C,
        }
    }
}

#[derive(Clone, Copy)]
enum Event {
    Note(MidiNote),
    Cc(MidiCc),
}

impl Event {
    fn id(self) -> EventId {
        match self {
            Self::Note(n) => n.id,
            Self::Cc(c) => c.id,
        }
    }

    fn pulse(self) -> u64 {
        match self {
            Self::Note(n) => n.start_pulse,
            Self::Cc(c) => c.pulse,
        }
    }

    fn label(self, start: u64, locale: Locale) -> String {
        match self {
            Self::Note(note) => m::piano_note(
                locale,
                &pitch_name(note.pitch),
                start + note.start_pulse,
                note.duration_pulses,
                note.velocity,
            ),
            Self::Cc(cc) => m::piano_cc(locale, cc.controller, start + cc.pulse, cc.value),
        }
    }

    fn shifted(self, anchor: u64, target: u64) -> Result<MidiChange, EditError> {
        let pulse = target
            .checked_add(self.pulse() - anchor)
            .ok_or(EditError::ClipBounds)?;
        Ok(match self {
            Self::Note(note) => MidiChange::InsertNote(NoteInput::new(
                note.channel,
                note.pitch,
                pulse,
                note.duration_pulses,
                note.velocity,
            )),
            Self::Cc(cc) => {
                MidiChange::InsertCc(CcInput::new(cc.channel, cc.controller, pulse, cc.value))
            }
        })
    }
}

pub(crate) fn pitch_name(pitch: u8) -> String {
    const PITCHES: [&str; 12] = [
        "C", "C♯", "D", "D♯", "E", "F", "F♯", "G", "G♯", "A", "A♯", "B",
    ];
    format!(
        "{}{}",
        PITCHES[usize::from(pitch % 12)],
        i16::from(pitch / 12) - 1
    )
}

fn phrase(clip: &Clip) -> Option<&MidiPhrase> {
    match clip.material() {
        Material::Midi(phrase) => Some(phrase),
        _ => None,
    }
}

fn events(phrase: &MidiPhrase) -> impl Iterator<Item = Event> + '_ {
    phrase
        .notes()
        .iter()
        .copied()
        .map(Event::Note)
        .chain(phrase.cc().iter().copied().map(Event::Cc))
}

fn note_input(n: MidiNote) -> NoteInput {
    NoteInput::new(
        n.channel,
        n.pitch,
        n.start_pulse,
        n.duration_pulses,
        n.velocity,
    )
}

fn cc_input(c: MidiCc) -> CcInput {
    CcInput::new(c.channel, c.controller, c.pulse, c.value)
}

fn changes_notes(changes: &[MidiChange]) -> bool {
    changes.iter().any(|change| {
        matches!(
            change,
            MidiChange::InsertNote(_) | MidiChange::UpdateNote(..)
        )
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lane {
    Velocity,
    Cc,
    Modulation,
}

impl Lane {
    const CHOICES: [Self; 3] = [Self::Velocity, Self::Cc, Self::Modulation];

    fn label(self) -> messages::Message {
        match self {
            Self::Velocity => m::VELOCITY,
            Self::Cc => m::NOTE_CONTROLLERS,
            Self::Modulation => m::MODULATION,
        }
    }

    fn accepts(self, event: Event) -> bool {
        match (self, event) {
            (Self::Velocity, Event::Note(_)) | (Self::Cc, Event::Cc(_)) => true,
            (Self::Modulation, Event::Cc(cc)) => cc.controller == MODULATION_CC,
            _ => false,
        }
    }

    fn reveal_cc(&mut self, cc: MidiCc) {
        if !self.accepts(Event::Cc(cc)) {
            *self = Self::Cc;
        }
    }
}

#[derive(Clone)]
enum PianoEditError {
    Project(EditError),
    Overlap,
}

impl From<EditError> for PianoEditError {
    fn from(error: EditError) -> Self {
        Self::Project(error)
    }
}

fn note_geometry(note: &MidiNote) -> (u8, u8, u64, u64) {
    (
        note.channel,
        note.pitch,
        note.start_pulse,
        note.duration_pulses,
    )
}

fn overlaps_after_edit(before: &MidiPhrase, after: &MidiPhrase) -> bool {
    let before: HashMap<_, _> = before.notes().iter().map(|note| (note.id, note)).collect();
    let mut ends = HashMap::<(u8, u8), (u64, u64)>::new();
    for note in after.notes() {
        let start = note.start_pulse;
        let end = start + note.duration_pulses;
        let changed = before
            .get(&note.id)
            .is_none_or(|old| note_geometry(old) != note_geometry(note));
        // Compare each interval with the furthest previous end, distinguishing
        // legacy overlaps from pairs involving a newly placed or changed note.
        let (any_end, changed_end) = ends.entry((note.channel, note.pitch)).or_default();
        if start < *changed_end || changed && start < *any_end {
            return true;
        }
        *any_end = (*any_end).max(end);
        if changed {
            *changed_end = (*changed_end).max(end);
        }
    }
    false
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PianoTool {
    #[default]
    Pointer,
    Paint,
    Eraser,
}

impl PianoTool {
    fn label(self, cx: &App) -> &'static str {
        let message = match self {
            Self::Pointer => messages::clip_edit::POINTER,
            Self::Paint => messages::clip_edit::PAINT,
            Self::Eraser => messages::clip_edit::ERASER,
        };
        message.text(cx)
    }
}

struct Draft {
    edit: MidiEdit,
    inserted: bool,
    clip: Arc<Clip>,
    index: surface::NoteIndex,
}

pub(crate) struct PianoState {
    clip: Option<ClipId>,
    source: Option<Arc<MidiPhrase>>,
    index: surface::NoteIndex,
    selected: Arc<BTreeSet<EventId>>,
    active: Option<EventId>,
    cursor: Cursor,
    lane: Lane,
    tool: PianoTool,
    strength: u8,
    default_velocity: u8,
    draw_grid: Option<Grid>,
    prevent_overlap: bool,
    clipboard: Vec<Event>,
    view: surface::Viewport,
    gesture: Option<surface::Gesture>,
    draft: Option<Draft>,
    focus: FocusHandle,
    list_focus: FocusHandle,
    form: form::PianoForm,
    performance: performance::Performance,
    _blur: Subscription,
}

pub(crate) struct PianoLocation {
    clip: Option<ClipId>,
    source: Option<Arc<MidiPhrase>>,
    selected: Arc<BTreeSet<EventId>>,
    active: Option<EventId>,
    cursor: Cursor,
    view: surface::Viewport,
    lane: Lane,
}

impl PianoState {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let blur = cx.on_focus_out(&focus, window, |app, _, _, cx| {
            app.cancel_piano_gesture(cx);
            app.release_performance_notes(cx);
        });
        Self {
            clip: None,
            source: None,
            index: surface::NoteIndex::default(),
            selected: Arc::default(),
            active: None,
            cursor: Cursor::default(),
            lane: Lane::Velocity,
            tool: PianoTool::default(),
            strength: 100,
            default_velocity: DEFAULT_VELOCITY,
            draw_grid: None,
            prevent_overlap: false,
            clipboard: Vec::new(),
            view: surface::Viewport::new(),
            gesture: None,
            draft: None,
            focus,
            list_focus: cx.focus_handle().tab_stop(true),
            form: form::PianoForm::new(window, cx),
            performance: performance::Performance::new(window, cx),
            _blur: blur,
        }
    }

    pub(crate) fn assistant_selection(&self) -> (Option<ClipId>, &BTreeSet<EventId>) {
        (self.clip, &self.selected)
    }

    pub(crate) fn location(&self) -> PianoLocation {
        PianoLocation {
            clip: self.clip,
            source: self.source.clone(),
            selected: self.selected.clone(),
            active: self.active,
            cursor: self.cursor,
            view: self.view.clone(),
            lane: self.lane,
        }
    }

    pub(crate) fn restore_location(&mut self, location: PianoLocation) {
        if self.clip == location.clip {
            self.selected = location.selected;
            self.active = location.active;
            if let Some(source) = &self.source
                && location
                    .source
                    .as_ref()
                    .is_none_or(|old| !Arc::ptr_eq(old, source))
            {
                self.selected = Arc::new(
                    events(source)
                        .map(Event::id)
                        .filter(|id| self.selected.contains(id))
                        .collect(),
                );
                self.active = self.active.filter(|id| self.selected.contains(id));
            }
            self.cursor = location.cursor;
            self.view = location.view;
            self.lane = location.lane;
        }
    }

    fn draw_pulses(&self, grid: Grid) -> u64 {
        self.draw_grid.unwrap_or(grid).pulses()
    }

    fn locate(&mut self, event: Event) {
        self.cursor.pulse = event.pulse();
        match event {
            Event::Note(note) => self.cursor.pitch = note.pitch,
            Event::Cc(cc) => self.lane.reveal_cc(cc),
        }
    }

    fn select(&mut self, event: Event, extend: bool) {
        let selected = Arc::make_mut(&mut self.selected);
        if !extend {
            selected.clear();
            selected.insert(event.id());
        } else if !selected.insert(event.id()) {
            selected.remove(&event.id());
            self.active = selected.last().copied();
            return;
        }
        self.active = Some(event.id());
        self.locate(event);
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut App) {
        if self.clip.is_some() {
            self.focus.focus(window, cx);
        }
    }

    pub(crate) fn form_open(&self) -> bool {
        self.form.is_open()
    }

    pub(crate) fn composing(&self, cx: &App) -> bool {
        self.form.composing(cx)
    }
}

impl FoilApp {
    pub(crate) fn reconcile_piano(&mut self) {
        let clip = self
            .clip_id()
            .and_then(|id| self.session.clip(id))
            .filter(|clip| phrase(clip).is_some());
        let id = clip.map(|clip| clip.id());
        let piano = &mut self.piano;
        if piano.clip != id {
            piano.clip = id;
            piano.selected = Arc::default();
            piano.active = None;
            piano.cursor = Cursor::default();
            piano.view.reset();
            piano.gesture = None;
            piano.draft = None;
        }
        let Some(clip) = clip else {
            piano.source = None;
            piano.index = surface::NoteIndex::default();
            return;
        };
        if let Material::Midi(phrase) = clip.material()
            && piano
                .source
                .as_ref()
                .is_none_or(|source| !Arc::ptr_eq(source, phrase))
        {
            piano.index = surface::NoteIndex::new(phrase);
            piano.source = Some(Arc::clone(phrase));
            if !piano.selected.is_empty() || piano.active.is_some() {
                let previous_active = piano.active;
                piano.active = None;
                let mut surviving = BTreeSet::new();
                for event in events(phrase) {
                    let id = event.id();
                    if piano.selected.contains(&id) {
                        surviving.insert(id);
                    }
                    if Some(id) == previous_active {
                        piano.active = Some(id);
                    }
                }
                if surviving.len() != piano.selected.len() {
                    piano.selected = Arc::new(surviving);
                }
            }
        }
        if let Some(pulses) = clip.pulse_range() {
            piano.cursor.pulse = piano.cursor.pulse.min(pulses.end - pulses.start - 1);
        }
    }

    pub(crate) fn piano_projection<'a>(&'a self, clip: &'a Arc<Clip>) -> &'a Arc<Clip> {
        self.piano
            .draft
            .as_ref()
            .map(|draft| &draft.clip)
            .filter(|draft| draft.id() == clip.id())
            .unwrap_or(clip)
    }

    pub(crate) fn piano_event_summary(&self, clip: &Arc<Clip>, cx: &App) -> Option<String> {
        let id = self
            .piano
            .active
            .filter(|id| self.piano.selected.contains(id))?;
        let clip = self.piano_projection(clip);
        let event = events(phrase(clip)?).find(|event| event.id() == id)?;
        Some(event.label(clip.pulse_range()?.start, Locale::get(cx)))
    }

    pub(crate) fn cancel_piano_gesture(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(gesture) = self.piano.gesture.take() else {
            return false;
        };
        gesture.restore_selection(&mut self.piano);
        self.piano.draft = None;
        cx.notify();
        true
    }

    pub(crate) fn allows_midi_creation(&self) -> bool {
        self.allows_document()
            && !self.piano.form_open()
            && !self.takes.link_open()
            && !self.settings.is_open()
    }

    fn cursor_pulse(&self, beat: f64) -> u64 {
        beat_to_pulse(self.time.viewport().snap_beat(beat, false))
    }

    pub(crate) fn add_instrument_track(
        &mut self,
        at: Option<f64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.allows_midi_creation() || self.composing(cx) {
            return;
        }
        let (start, length) = match (
            at,
            self.clip_edit
                .as_ref()
                .and_then(|edit| edit.selection.as_ref()),
        ) {
            (None, Some(Selection::Range { time, .. })) => {
                let tempo = self.session.tempo();
                let (Ok(start), Ok(end)) = (tempo.pulse_at(time.start), tempo.pulse_at(time.end))
                else {
                    self.piano_error(EditError::ClipBounds, cx);
                    return;
                };
                (start, end - start)
            }
            (at, _) => (
                self.cursor_pulse(at.unwrap_or(self.transport.beat)),
                DEFAULT_BARS * BAR,
            ),
        };
        let clip = MidiClipInput::new(m::MIDI_CLIP.text(cx), start, length, vec![], vec![]);
        self.create_midi_clip(
            MidiOp::AddTrack {
                name: PIANO_NAME.into(),
                clips: vec![clip],
            },
            window,
            cx,
        );
    }

    pub(crate) fn midi_paint_op(track: ChannelId, start: u64, end: u64, cx: &App) -> MidiOp {
        MidiOp::AddClip {
            track,
            clip: MidiClipInput::new(m::MIDI_CLIP.text(cx), start, end - start, vec![], vec![]),
        }
    }

    pub(crate) fn create_midi_clip(
        &mut self,
        operation: MidiOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let revision = self.session.revision();
        self.execute(
            Command::Midi(MidiEdit::new(&self.session, vec![operation])),
            window,
            cx,
        );
        if self.session.revision() == revision {
            return false;
        }
        let Some(Edit::Midi(delta)) = self.session.history().past().last() else {
            return false;
        };
        let Some(clip) = delta.after().first() else {
            return false;
        };
        let (id, track, beat) = (
            clip.id(),
            clip.channel(),
            clip.beat_range(self.session.tempo()).start,
        );
        self.select_clip(id, window, cx);
        if !self.transport.playing {
            self.panels.arrange();
            self.resize_timeline(window);
            self.reveal_beat(beat);
            self.reveal_timeline_channel(track, window);
            self.focus_timeline_clip(id, window, cx);
        }
        self.sync_adjustments(window, cx);
        cx.notify();
        true
    }

    fn piano_error(&mut self, error: EditError, cx: &mut Context<Self>) {
        self.error =
            Some(messages::notice!(messages::clip_edit::edit_error, captured_error = error => ref));
        cx.notify();
    }

    fn report_piano_edit_error(&mut self, error: PianoEditError, cx: &mut Context<Self>) {
        match error {
            PianoEditError::Project(error) => self.piano_error(error, cx),
            PianoEditError::Overlap => {
                self.error = Some(m::NOTE_OVERLAP.into());
                cx.notify();
            }
        }
    }

    fn validate_piano_overlap(delta: &MidiDelta) -> Result<(), PianoEditError> {
        if let (Some(before), Some(after)) = (
            delta.before().first().and_then(|clip| phrase(clip)),
            delta.after().first().and_then(|clip| phrase(clip)),
        ) && overlaps_after_edit(before, after)
        {
            return Err(PianoEditError::Overlap);
        }
        Ok(())
    }

    fn piano_clip(&self) -> Option<&Arc<Clip>> {
        self.session
            .clip(self.piano.clip?)
            .filter(|clip| phrase(clip).is_some())
    }

    fn piano_edit(&self, changes: Vec<MidiChange>) -> Option<MidiEdit> {
        (!changes.is_empty()).then_some(())?;
        Some(MidiEdit::new(
            &self.session,
            vec![MidiOp::Patch {
                clip: self.piano.clip?,
                changes,
            }],
        ))
    }

    fn apply_piano_changes(
        &mut self,
        changes: Result<Vec<MidiChange>, EditError>,
        note_geometry_may_change: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let changes = match changes {
            Ok(changes) => changes,
            Err(error) => {
                self.piano_error(error, cx);
                return false;
            }
        };
        let inserted = changes
            .iter()
            .any(|change| matches!(change, MidiChange::InsertNote(_) | MidiChange::InsertCc(_)));
        let check_overlap =
            self.piano.prevent_overlap && note_geometry_may_change && changes_notes(&changes);
        let Some(edit) = self.piano_edit(changes) else {
            return true;
        };
        if check_overlap
            && let Err(error) = self
                .session
                .preview_midi(&edit)
                .map_err(PianoEditError::from)
                .and_then(|delta| Self::validate_piano_overlap(&delta))
        {
            self.report_piano_edit_error(error, cx);
            return false;
        }
        self.commit_piano_edit(edit, inserted, window, cx)
    }

    fn commit_piano_edit(
        &mut self,
        edit: MidiEdit,
        inserted: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let revision = self.session.revision();
        self.execute(Command::Midi(edit), window, cx);
        if self.session.revision() == revision {
            return self.error.is_none();
        }
        if inserted
            && let Some(Edit::Midi(delta)) = self.session.history().past().last()
            && let (Some(before), Some(after)) = (
                delta.before().first().and_then(|clip| phrase(clip)),
                delta.after().first().and_then(|clip| phrase(clip)),
            )
        {
            let previous = events(before).map(Event::id).max();
            let added: BTreeSet<_> = events(after)
                .map(Event::id)
                .filter(|id| previous.is_none_or(|previous| previous < *id))
                .collect();
            self.piano.active = added.last().copied();
            if let Some(event) = events(after).find(|event| Some(event.id()) == self.piano.active) {
                self.piano.locate(event);
            }
            self.piano.selected = Arc::new(added);
            cx.notify();
        }
        true
    }

    fn insert_piano_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cursor = self.piano.cursor;
        let view = self.time.viewport();
        let Some(clip_start) = self
            .piano_clip()
            .and_then(|clip| clip.pulse_range())
            .map(|range| range.start)
        else {
            return;
        };
        let start = if view.snap_enabled {
            let absolute = i128::from(clip_start + cursor.pulse);
            u64::try_from(view.grid.snap_pulse(absolute) - i128::from(clip_start))
                .map_err(|_| EditError::ClipBounds)
        } else {
            Ok(cursor.pulse)
        };
        self.apply_piano_changes(
            start.map(|start| {
                vec![MidiChange::InsertNote(NoteInput::new(
                    0,
                    cursor.pitch,
                    start,
                    self.piano.draw_pulses(view.grid),
                    self.piano.default_velocity,
                ))]
            }),
            true,
            window,
            cx,
        );
    }

    fn copy_piano_events(&mut self) {
        if let Some(phrase) = self.piano_clip().and_then(|clip| phrase(clip)) {
            let copied: Vec<_> = events(phrase)
                .filter(|event| self.piano.selected.contains(&event.id()))
                .collect();
            if !copied.is_empty() {
                self.piano.clipboard = copied;
            }
        }
    }

    fn paste_piano_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(anchor) = self.piano.clipboard.iter().copied().map(Event::pulse).min() else {
            return;
        };
        let changes = self
            .piano
            .clipboard
            .iter()
            .map(|event| event.shifted(anchor, self.piano.cursor.pulse))
            .collect();
        self.apply_piano_changes(changes, true, window, cx);
    }

    fn piano_event_changes(
        &self,
        change: impl FnMut(Event) -> Result<Option<MidiChange>, EditError>,
    ) -> Result<Vec<MidiChange>, EditError> {
        let Some(phrase) = self.piano_clip().and_then(|clip| phrase(clip)) else {
            return Ok(vec![]);
        };
        events(phrase)
            .filter(|event| self.piano.selected.contains(&event.id()))
            .map(change)
            .filter_map(Result::transpose)
            .collect()
    }

    fn quantize_piano(&mut self, strength: u8, window: &mut Window, cx: &mut Context<Self>) {
        if !self.music_pointer_allowed(cx) {
            return;
        }
        let Some(start) = self
            .piano_clip()
            .and_then(|clip| clip.pulse_range())
            .map(|pulses| pulses.start)
        else {
            return;
        };
        if strength == 0 {
            return;
        }
        let grid = self.time.viewport().grid;
        let changes = self.piano_event_changes(|event| {
            let Event::Note(note) = event else {
                return Ok(None);
            };
            let absolute = i128::from(start + note.start_pulse);
            let snapped = grid.snap_pulse(absolute);
            let position =
                absolute + ((snapped - absolute) * i128::from(strength) + 50).div_euclid(100);
            let mut input = note_input(note);
            input.start_pulse =
                u64::try_from(position - i128::from(start)).map_err(|_| EditError::ClipBounds)?;
            Ok((input.start_pulse != note.start_pulse)
                .then_some(MidiChange::UpdateNote(note.id, input)))
        });
        self.apply_piano_changes(changes, true, window, cx);
    }
}

fn beat_to_pulse(beat: f64) -> u64 {
    (beat * MIDI_PPQ as f64).round() as u64
}
fn pulse_to_beat(pulse: u64) -> f64 {
    pulse as f64 / MIDI_PPQ as f64
}

fn add_signed(value: u64, delta: i64) -> Result<u64, EditError> {
    value.checked_add_signed(delta).ok_or(EditError::ClipBounds)
}

fn midi_byte(value: u8, delta: i16, min: u8) -> Result<u8, EditError> {
    let value = i16::from(value) + delta;
    if (i16::from(min)..=127).contains(&value) {
        Ok(value as u8)
    } else {
        Err(EditError::InvalidMidi)
    }
}

#[derive(Clone, Copy)]
enum MoveEvent {
    Position { pulse: i64, pitch: i16 },
    TrimStart(i64),
    TrimEnd(i64),
    Value(i16),
}

impl MoveEvent {
    fn change(self, event: Event) -> Result<Option<MidiChange>, EditError> {
        Ok(match event {
            Event::Note(note) => {
                let mut input = note_input(note);
                match self {
                    Self::Position { pulse, pitch } => {
                        input.start_pulse = add_signed(input.start_pulse, pulse)?;
                        input.pitch = midi_byte(input.pitch, pitch, 0)?;
                    }
                    Self::TrimStart(pulse) => {
                        input.start_pulse = add_signed(input.start_pulse, pulse)?;
                        input.duration_pulses = add_signed(input.duration_pulses, -pulse)?;
                    }
                    Self::TrimEnd(pulse) => {
                        input.duration_pulses = add_signed(input.duration_pulses, pulse)?
                    }
                    Self::Value(value) => input.velocity = midi_byte(input.velocity, value, 1)?,
                }
                (input != note_input(note)).then_some(MidiChange::UpdateNote(note.id, input))
            }
            Event::Cc(cc) => {
                let mut input = cc_input(cc);
                match self {
                    Self::Position { pulse, pitch: 0 } => {
                        input.pulse = add_signed(input.pulse, pulse)?
                    }
                    Self::Value(value) => input.value = midi_byte(input.value, value, 0)?,
                    _ => return Ok(None),
                }
                (input != cc_input(cc)).then_some(MidiChange::UpdateCc(cc.id, input))
            }
        })
    }
}
