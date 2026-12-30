use std::{cell::Cell, collections::BTreeSet, ops::Range, rc::Rc, sync::Arc};

use foil_project::{
    session::{
        ChannelId, Clip, Command, CompSelection, EditError, Material, Session, Take, TakeId,
        TakeKind,
        midi::{MidiEdit, MidiOp, MidiPhrase, MidiTake},
    },
    time::{MIDI_PPQ, TempoMap, Time},
};
use gpui_kit::{
    base::FocusTrapElement,
    component::{
        Disableable, Selectable, Sizable,
        checkbox::Checkbox,
        scroll::Scrollbar,
        tab::{Tab, TabBar},
    },
    prelude::*,
    *,
};

use crate::{
    arrange::{FoilApp, button, column, row},
    clip_edit::{SetGrid, menu::grid_button},
    import::{RequestFocus, import_backdrop, import_card},
    layout::{Dock, Layout},
    messages::{clip_edit as clip_copy, import::CANCEL, project::LOCATE, takes as m},
    theme::{MONO, Palette, palette, unit},
    timeline::{TimeAxis, Viewport},
    waveforms::WaveSpan,
};

actions!(
    foil_takes,
    [
        ShowTakes,
        TakeUp,
        TakeDown,
        TakeLeft,
        TakeRight,
        ExtendTakeLeft,
        ExtendTakeRight,
        ApplyTake,
        ApplyWholeTake,
        CancelTake
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", TakeUp, Some("FoilTakes")),
        KeyBinding::new("down", TakeDown, Some("FoilTakes")),
        KeyBinding::new("left", TakeLeft, Some("FoilTakes")),
        KeyBinding::new("right", TakeRight, Some("FoilTakes")),
        KeyBinding::new("shift-left", ExtendTakeLeft, Some("FoilTakes")),
        KeyBinding::new("shift-right", ExtendTakeRight, Some("FoilTakes")),
        KeyBinding::new("enter", ApplyTake, Some("FoilTakes")),
        KeyBinding::new("shift-enter", ApplyWholeTake, Some("FoilTakes")),
        KeyBinding::new("escape", CancelTake, Some("FoilTakes")),
    ]);
}

const HEADER: f32 = 152.;
const ROW: f32 = 48.;

type CompTarget = (ChannelId, TakeId, Range<Time>);

struct Preview {
    proposed: CompSelection,
    targets: Result<Vec<CompTarget>, EditError>,
    fade_impact: (usize, usize),
}

#[derive(Clone, Copy, PartialEq)]
struct SwipeGeometry {
    view: Viewport,
    wave: Bounds<Pixels>,
}

struct Swipe {
    take: TakeId,
    row: usize,
    revision: u64,
    geometry: SwipeGeometry,
    press: Point<Pixels>,
    start: Time,
    moved: bool,
}

struct LinkDraft {
    track: ChannelId,
    checked: BTreeSet<ChannelId>,
    restore: Option<FocusHandle>,
}

pub(crate) struct TakesState {
    show: bool,
    track: ChannelId,
    revision: u64,
    midi_pitches: Option<(u8, u8)>,
    // None is the section heading before preserved originals.
    rows: Rc<[Option<TakeId>]>,
    selected: Option<TakeId>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    visible: Rc<Cell<(usize, usize)>>,
    swipe: Option<Swipe>,
    caret: Option<Time>,
    anchor: Option<Time>,
    preview: Option<Preview>,
    links: Vec<ChannelId>,
    link_draft: Option<LinkDraft>,
    link_trap: FocusHandle,
    notice: Option<crate::messages::Message>,
    _blur: Subscription,
}

impl TakesState {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let blur = cx.on_focus_out(&focus, window, |app, _, _, cx| {
            app.cancel_take_selection(cx);
        });
        Self {
            show: false,
            track: ChannelId::Master,
            revision: 0,
            midi_pitches: None,
            rows: Rc::from([]),
            selected: None,
            focus,
            scroll: UniformListScrollHandle::new(),
            visible: Rc::default(),
            swipe: None,
            caret: None,
            anchor: None,
            preview: None,
            links: Vec::new(),
            link_draft: None,
            link_trap: cx.focus_handle(),
            notice: None,
            _blur: blur,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.show = false;
        self.track = ChannelId::Master;
        self.revision = 0;
        self.midi_pitches = None;
        self.rows = Rc::from([]);
        self.selected = None;
        self.scroll = UniformListScrollHandle::new();
        self.visible = Rc::default();
        self.clear_selection();
        self.links.clear();
        self.link_draft = None;
        self.notice = None;
    }

    pub(crate) fn set_shown(&mut self, show: bool) {
        if self.show != show {
            self.show = show;
            self.clear_selection();
        }
    }

    pub(crate) fn set_track(&mut self, session: &Session, track: ChannelId) {
        if self.track == track && self.revision == session.structure_revision() {
            return;
        }
        if self.track != track {
            self.selected = None;
            self.scroll = UniformListScrollHandle::new();
            self.visible = Rc::default();
            self.clear_selection();
        }
        self.track = track;
        self.revision = session.structure_revision();
        let mut rows: Vec<_> = session
            .recorded_takes(track)
            .map(|take| Some(take.id()))
            .collect();
        for (ix, take) in session
            .takes()
            .iter()
            .filter(|take| take.track() == track && take.kind() == TakeKind::Original)
            .enumerate()
        {
            if ix == 0 {
                rows.push(None);
            }
            rows.push(Some(take.id()));
        }
        self.midi_pitches = None;
        if session
            .channel(track)
            .is_some_and(|channel| channel.is_instrument())
        {
            let lanes = || {
                session
                    .midi_takes()
                    .iter()
                    .filter(move |take| take.track() == track)
            };
            rows.extend(
                lanes()
                    .filter(|take| take.kind() == TakeKind::Recorded)
                    .map(|take| Some(take.id())),
            );
            let mut originals = lanes()
                .filter(|take| take.kind() == TakeKind::Original)
                .peekable();
            if originals.peek().is_some() {
                rows.push(None);
                rows.extend(originals.map(|take| Some(take.id())));
            }
            let mut pitches = lanes()
                .flat_map(|take| take.clips())
                .map(|clip| clip.phrase())
                .chain(
                    session
                        .clips()
                        .iter()
                        .filter_map(|clip| match clip.material() {
                            Material::Midi(phrase) if clip.channel() == track => {
                                Some(phrase.as_ref())
                            }
                            _ => None,
                        }),
                )
                .flat_map(|phrase| phrase.notes().iter().map(|note| note.pitch));
            let (low, high) = pitches.next().map_or((54, 66), |first| {
                pitches.fold((first, first), |(low, high), pitch| {
                    (low.min(pitch), high.max(pitch))
                })
            });
            let middle = u16::midpoint(u16::from(low), u16::from(high)) as u8;
            self.midi_pitches = Some((
                low.min(middle.saturating_sub(6)),
                high.max((middle + 6).min(127)),
            ));
        }
        if self
            .selected
            .is_some_and(|take| !rows.contains(&Some(take)))
        {
            self.selected = None;
        }
        self.rows = rows.into();
    }

    fn lane(&self) -> Option<TakeId> {
        self.selected
            .or_else(|| self.rows.iter().copied().flatten().next())
    }

    fn linked(&self) -> bool {
        self.midi_pitches.is_none() && self.links.contains(&self.track)
    }

    pub(crate) fn link_open(&self) -> bool {
        self.link_draft.is_some()
    }

    pub(crate) fn swiping(&self) -> bool {
        self.swipe.is_some()
    }

    pub(crate) fn clear_selection(&mut self) {
        self.swipe = None;
        self.anchor = None;
        self.caret = None;
        self.preview = None;
    }

    fn selected_range(&self) -> Option<Range<Time>> {
        let anchor = self.anchor?;
        let caret = self.caret?;
        (anchor != caret).then(|| anchor.min(caret)..anchor.max(caret))
    }
}

#[derive(Clone)]
struct TakeAxis {
    view: Viewport,
    width: f32,
    device_per_unit: f64,
    tempo: TempoMap,
}

impl TakeAxis {
    fn axis(&self) -> TimeAxis {
        TimeAxis::new(self.view.first, self.view.span, self.width)
    }

    fn visible(&self, beats: &Range<f64>) -> Range<f64> {
        beats.start.max(self.view.first)..beats.end.min(self.view.first + self.view.span)
    }

    fn width_of(&self, beats: &Range<f64>) -> f64 {
        let axis = self.axis();
        f64::from(axis.x(beats.end) - axis.x(beats.start)) * self.device_per_unit
    }

    fn beats(&self, time: Range<Time>) -> Range<f64> {
        self.tempo.beat_at(time.start)..self.tempo.beat_at(time.end)
    }

    fn clip_span(&self, clip: &Clip) -> Option<(Range<f64>, WaveSpan)> {
        let beats = clip.beat_range(&self.tempo);
        let visible = self.visible(&beats);
        let span = WaveSpan::new(clip, &beats, visible.clone(), self.width_of(&visible))?;
        Some((visible, span))
    }

    fn take_span(&self, take: &Take, session: &Session) -> Option<(Range<f64>, WaveSpan)> {
        let beats = self.beats(take.time_range());
        let visible = self.visible(&beats);
        let rate = session.media(take.media())?.fingerprint().rate_hz();
        let ticks_per_frame = Time::from_frames(1, rate).ok()?.ticks();
        let source = take.source_time_range();
        let start = source.start.ticks();
        let end = source.end.ticks();
        let span = WaveSpan::from_frames(
            take.media(),
            start as f64 / ticks_per_frame as f64..end as f64 / ticks_per_frame as f64,
            start / ticks_per_frame..end.div_ceil(ticks_per_frame),
            &beats,
            visible.clone(),
            self.width_of(&visible),
        )?;
        Some((visible, span))
    }

    fn block(&self, beats: Range<f64>) -> Option<Div> {
        let visible = self.visible(&beats);
        let axis = self.axis();
        (!visible.is_empty()).then(|| {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(axis.x(visible.start) / self.width))
                .w(relative(
                    (axis.x(visible.end) - axis.x(visible.start)) / self.width,
                ))
        })
    }

    fn line(&self, beat: f64) -> Option<Div> {
        (self.view.first..self.view.first + self.view.span)
            .contains(&beat)
            .then(|| {
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .w_px()
                    .left(relative(self.axis().x(beat) / self.width))
            })
    }
}

/// Record the actual virtual range, not the list's row-measurement callback.
struct TakeVisibility {
    range: Rc<Cell<(usize, usize)>>,
    view: WeakEntity<FoilApp>,
}

impl UniformListDecoration for TakeVisibility {
    fn compute(
        &self,
        visible: Range<usize>,
        _: Bounds<Pixels>,
        _: Point<Pixels>,
        _: Pixels,
        _: usize,
        window: &mut Window,
        _: &mut App,
    ) -> AnyElement {
        let range = (visible.start, visible.end);
        if self.range.replace(range) != range {
            let view = self.view.clone();
            window.on_next_frame(move |window, cx| {
                view.update(cx, |app, _| app.refresh_waveforms(window)).ok();
            });
        }
        Empty.into_any_element()
    }
}

impl FoilApp {
    pub(crate) fn has_selected_takes(&self) -> bool {
        !self.takes.rows.is_empty()
    }

    pub(crate) fn edit_available(&self) -> bool {
        self.clip_id().is_some() || self.has_selected_takes()
    }

    pub(crate) fn showing_takes(&self) -> bool {
        self.takes.show && self.has_selected_takes()
    }

    pub(crate) fn sync_take_track(&mut self) {
        self.takes.set_track(&self.session, self.selected);
    }

    pub(crate) fn reconcile_takes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_take_track();
        if self
            .takes
            .links
            .iter()
            .any(|&id| self.session.channel(id).is_none())
        {
            self.takes.links.clear();
            self.takes.notice = Some(m::UNLINKED);
            self.close_link_tracks(window, cx);
        }
    }

    pub(crate) fn show_takes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_selected_takes() && (self.recording_busy() || self.music_pointer_allowed(cx)) {
            self.takes.set_shown(true);
            self.show_edit(window, cx);
            self.takes.focus.focus(window, cx);
        }
    }

    fn take_input_allowed(&self, window: &Window, cx: &App) -> bool {
        self.showing_takes()
            && self.panels.dock == Some(Dock::Edit)
            && self.layout(window).show_dock
            && self.music_pointer_allowed(cx)
    }

    pub(crate) fn cancel_take_selection(&mut self, cx: &mut Context<Self>) -> bool {
        if self.takes.swipe.is_none() && self.takes.anchor.is_none() {
            return false;
        }
        self.takes.clear_selection();
        self.preview_take_range();
        cx.notify();
        true
    }

    fn comp_selection(&self, id: TakeId, time: Range<Time>) -> CompSelection {
        let selection = CompSelection::new(&self.session, id, time);
        if self.takes.linked() {
            selection.with_linked_tracks(self.takes.links.clone())
        } else {
            selection
        }
    }

    fn take_time_range(&self, id: TakeId) -> Option<Range<Time>> {
        if let Some(take) = self.session.midi_take(id) {
            let tempo = self.session.tempo();
            let pulses = take.pulse_range();
            Some(tempo.time_at_pulse(pulses.start).ok()?..tempo.time_at_pulse(pulses.end).ok()?)
        } else {
            self.session.take(id).map(Take::time_range)
        }
    }

    fn preview_take_range(&mut self) {
        self.takes.preview = self.takes.lane().and_then(|id| {
            self.session.take(id)?;
            let time = self.takes.selected_range().or_else(|| {
                self.takes
                    .linked()
                    .then(|| self.session.take(id).map(Take::time_range))
                    .flatten()
            })?;
            let proposed = self.comp_selection(id, time);
            let mut fade_impact = (0, 0);
            let targets = self.session.preview_comp(&proposed).and_then(|targets| {
                fade_impact = self.session.preview_comp_fades(&proposed)?;
                Ok(targets)
            });
            Some(Preview {
                proposed,
                targets,
                fade_impact,
            })
        });
    }

    fn select_take(&mut self, id: TakeId, window: &mut Window, cx: &mut Context<Self>) {
        self.takes.clear_selection();
        self.takes.selected = Some(id);
        self.takes.focus.focus(window, cx);
        self.preview_take_range();
        cx.notify();
    }

    fn apply_take_range(&mut self, whole: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.take_input_allowed(window, cx) || self.takes.swipe.is_some() {
            return;
        }
        let Some(id) = self.takes.lane() else { return };
        let command = if let Some(take) = self.session.midi_take(id) {
            let pulses = if whole {
                Some(take.pulse_range())
            } else {
                self.takes.selected_range().and_then(|time| {
                    let tempo = self.session.tempo();
                    let pulses = tempo.pulse_at(time.start).ok()?..tempo.pulse_at(time.end).ok()?;
                    (!pulses.is_empty()).then_some(pulses)
                })
            };
            pulses.map(|pulses| {
                Command::Midi(MidiEdit::new(
                    &self.session,
                    vec![MidiOp::UseTake { take: id, pulses }],
                ))
            })
        } else if whole {
            self.session
                .take(id)
                .map(|take| Command::Comp(self.comp_selection(id, take.time_range())))
        } else if self.takes.selected_range().is_some() {
            self.takes
                .preview
                .take()
                .map(|preview| Command::Comp(preview.proposed))
        } else {
            None
        };
        if let Some(command) = command {
            self.takes.clear_selection();
            self.execute(command, window, cx);
            if whole {
                self.takes.focus.focus(window, cx);
            }
            self.preview_take_range();
            cx.notify();
        }
    }

    fn navigate_takes(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.take_input_allowed(window, cx) {
            return;
        }
        let rows = &self.takes.rows;
        let Some(current) = self
            .takes
            .lane()
            .and_then(|id| rows.iter().position(|&row| row == Some(id)))
        else {
            return;
        };
        let next = if down {
            rows.iter()
                .enumerate()
                .skip(current + 1)
                .find_map(|(ix, row)| row.map(|id| (ix, id)))
        } else {
            rows[..current]
                .iter()
                .enumerate()
                .rev()
                .find_map(|(ix, row)| row.map(|id| (ix, id)))
        };
        if let Some((ix, id)) = next {
            self.takes
                .scroll
                .scroll_to_item(ix, ScrollStrategy::Nearest);
            self.select_take(id, window, cx);
        }
    }

    fn move_take_caret(
        &mut self,
        right: bool,
        extend: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.take_input_allowed(window, cx) || self.takes.swipe.is_some() {
            return;
        }
        let Some(time) = self.takes.lane().and_then(|id| self.take_time_range(id)) else {
            return;
        };
        let here = self.takes.caret.unwrap_or(time.start);
        let tempo = self.session.tempo().clone();
        let next = if self.time.viewport().snap_enabled {
            let beat = self
                .time
                .viewport()
                .grid
                .next_beat(tempo.beat_at(here), right);
            tempo.time_at(beat.max(0.)).ok()
        } else if self.takes.midi_pitches.is_some() {
            tempo.pulse_at(here).ok().and_then(|pulse| {
                let pulse = if right {
                    pulse.checked_add(1)?
                } else {
                    pulse.saturating_sub(1)
                };
                tempo.time_at_pulse(pulse).ok()
            })
        } else {
            let rate = self
                .audio
                .as_ref()
                .and_then(|audio| {
                    audio
                        .status
                        .actual
                        .as_ref()
                        .map(|config| &config.choice)
                        .or(audio.status.selected.as_ref())
                })
                .map_or(48_000, |choice| choice.rate_hz);
            here.frame_at(rate).ok().and_then(|frame| {
                let at = Time::from_frames(frame, rate).ok()?;
                let frame = if right && at <= here {
                    frame.checked_add(1)?
                } else if !right && at >= here {
                    frame.saturating_sub(1)
                } else {
                    frame
                };
                Time::from_frames(frame, rate).ok()
            })
        };
        if let Some(next) = next {
            let next = next.clamp(time.start, time.end);
            self.takes.anchor = extend.then(|| self.takes.anchor.unwrap_or(here));
            self.takes.caret = Some(next);
            self.preview_take_range();
            self.reveal_beat(tempo.beat_at(next));
            self.refresh_waveforms(window);
            cx.notify();
        }
    }

    fn swipe_geometry(&self, row: usize, window: &Window) -> SwipeGeometry {
        let scroll = &self.takes.scroll.0.borrow().base_handle;
        let bounds = scroll.bounds();
        let rem = window.rem_size();
        let header = unit(HEADER).to_pixels(rem);
        let height = unit(ROW).to_pixels(rem);
        SwipeGeometry {
            view: self.time.viewport(),
            wave: Bounds::new(
                bounds.origin + point(header, scroll.offset().y + height * row),
                size(bounds.size.width - header, height),
            ),
        }
    }

    fn swipe_time(
        &self,
        id: TakeId,
        geometry: SwipeGeometry,
        position: Point<Pixels>,
        bypass: bool,
    ) -> Option<Time> {
        let take = self.take_time_range(id)?;
        let axis = TimeAxis::new(
            geometry.view.first,
            geometry.view.span,
            geometry.wave.size.width.into(),
        );
        let beat = axis.beat_at((position.x - geometry.wave.left()).into());
        let view = geometry.view;
        let snapped = if view.snap_enabled && !bypass {
            view.grid.snap_beat(beat)
        } else {
            beat
        };
        self.session
            .tempo()
            .time_at(snapped.max(0.))
            .ok()
            .map(|time| time.clamp(take.start, take.end))
    }

    fn begin_swipe(
        &mut self,
        id: TakeId,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.take_input_allowed(window, cx) {
            return;
        }
        self.select_take(id, window, cx);
        let Some(row) = self.takes.rows.iter().position(|&row| row == Some(id)) else {
            return;
        };
        let geometry = self.swipe_geometry(row, window);
        let Some(start) = self.swipe_time(id, geometry, event.position, event.modifiers.shift)
        else {
            return;
        };
        self.takes.caret = Some(start);
        self.takes.swipe = Some(Swipe {
            take: id,
            row,
            revision: self.session.revision(),
            geometry,
            press: event.position,
            start,
            moved: false,
        });
    }

    fn continue_swipe(
        &mut self,
        position: Point<Pixels>,
        modifiers: Modifiers,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(swipe) = &self.takes.swipe else {
            return false;
        };
        if self.session.revision() != swipe.revision
            || self.takes.lane() != Some(swipe.take)
            || !self.takes.focus.is_focused(window)
            || !self.take_input_allowed(window, cx)
            || self.swipe_geometry(swipe.row, window) != swipe.geometry
            || position.y < swipe.geometry.wave.top()
            || position.y >= swipe.geometry.wave.bottom()
        {
            self.cancel_take_selection(cx);
            return false;
        }
        if !swipe.moved
            && (position.x - swipe.press.x).abs() < unit(3.).to_pixels(window.rem_size())
        {
            return true;
        }
        let Some(end) = self.swipe_time(swipe.take, swipe.geometry, position, modifiers.shift)
        else {
            return false;
        };
        let start = swipe.start;
        if let Some(swipe) = &mut self.takes.swipe {
            swipe.moved = true;
        }
        if self.takes.caret != Some(end) || self.takes.anchor.is_none() {
            self.takes.anchor = Some(start);
            self.takes.caret = Some(end);
            self.preview_take_range();
            cx.notify();
        }
        true
    }

    fn monitor_swipe(window: &mut Window, view: WeakEntity<Self>) {
        let moving = view.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture {
                moving
                    .update(cx, |app, cx| {
                        if event.pressed_button == Some(MouseButton::Left) {
                            app.continue_swipe(event.position, event.modifiers, window, cx);
                        } else if app.takes.swipe.is_some() {
                            app.cancel_take_selection(cx);
                        }
                    })
                    .ok();
            }
        });
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                view.update(cx, |app, cx| {
                    if app.continue_swipe(event.position, event.modifiers, window, cx) {
                        app.takes.swipe = None;
                        if app.takes.selected_range().is_some() {
                            app.apply_take_range(false, window, cx);
                        } else {
                            app.takes.anchor = None;
                        }
                    }
                })
                .ok();
            }
        });
    }

    fn open_link_tracks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.takes.midi_pitches.is_some() || !self.take_input_allowed(window, cx) {
            return;
        }
        self.takes.clear_selection();
        let mut checked = BTreeSet::from([self.selected]);
        if self.takes.linked() {
            checked.extend(self.takes.links.iter().copied());
        }
        self.takes.link_draft = Some(LinkDraft {
            track: self.selected,
            checked,
            restore: window.focused(cx),
        });
        self.takes.link_trap.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn close_link_tracks(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(draft) = self.takes.link_draft.take() else {
            return false;
        };
        RequestFocus(draft.restore).restore(&self.focus, window, cx);
        cx.notify();
        true
    }

    fn apply_links(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &self.takes.link_draft else {
            return;
        };
        if draft.checked.len() < 2
            || draft.track != self.selected
            || draft.checked.iter().any(|&id| {
                !self
                    .session
                    .channel(id)
                    .is_some_and(|channel| channel.is_audio_track())
            })
        {
            return;
        }
        self.takes.links = self
            .session
            .channels()
            .iter()
            .map(|channel| channel.id())
            .filter(|id| draft.checked.contains(id))
            .collect();
        self.takes.notice = None;
        self.takes.clear_selection();
        self.preview_take_range();
        self.close_link_tracks(window, cx);
    }

    pub(crate) fn link_tracks_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let draft = self.takes.link_draft.as_ref()?;
        let p = palette(cx);
        let tracks = self
            .session
            .channels()
            .iter()
            .filter(|channel| channel.is_audio_track());
        Some(
            import_backdrop(p)
                .child(
                    import_card(p)
                        .id("link-tracks-dialog")
                        .test_support()
                        .role(Role::Dialog)
                        .aria_label(m::LINK_TITLE.text(cx))
                        .focus_trap("link-tracks-dialog", &self.takes.link_trap)
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(m::LINK_TITLE.text(cx)),
                        )
                        .child(div().text_color(p.secondary).child(m::LINK_SCOPE.text(cx)))
                        .child(
                            column()
                                .id("link-track-checklist")
                                .max_h_48()
                                .overflow_y_scroll()
                                .children(tracks.map(|channel| {
                                    let id = channel.id();
                                    Checkbox::new(format!("link-track-{id:?}"))
                                        .checked(draft.checked.contains(&id))
                                        .disabled(id == draft.track)
                                        .label(SharedString::from(channel.shared_name()))
                                        .on_click(cx.listener(move |app, checked, _, cx| {
                                            if let Some(draft) = &mut app.takes.link_draft {
                                                if *checked {
                                                    draft.checked.insert(id);
                                                } else {
                                                    draft.checked.remove(&id);
                                                }
                                                cx.notify();
                                            }
                                        }))
                                })),
                        )
                        .child(
                            row()
                                .justify_end()
                                .gap_2()
                                .child(button("link-tracks-cancel", CANCEL.text(cx)).on_click(
                                    cx.listener(|app, _, w, cx| {
                                        app.close_link_tracks(w, cx);
                                    }),
                                ))
                                .child(
                                    button("link-tracks-apply", m::LINK_TITLE.text(cx))
                                        .disabled(draft.checked.len() < 2)
                                        .on_click(
                                            cx.listener(|app, _, w, cx| app.apply_links(w, cx)),
                                        ),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    pub(super) fn editor_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        TabBar::new("editor-tabs")
            .segmented()
            .xsmall()
            .flex_none()
            .selected_index(usize::from(self.showing_takes()))
            .child(Tab::new().label(m::CLIP.text(cx)))
            .child(Tab::new().label(m::TAKES.text(cx)))
            .on_click(cx.listener(|app, ix, w, cx| {
                app.takes.set_shown(*ix == 1);
                app.refresh_waveforms(w);
                cx.notify();
            }))
    }

    fn take_axis(&self, l: Layout, window: &Window) -> TakeAxis {
        TakeAxis {
            view: self.time.viewport(),
            width: l.dock_width - HEADER,
            device_per_unit: f64::from(unit(1.).to_pixels(window.rem_size()))
                * f64::from(window.scale_factor()),
            tempo: self.session.tempo().clone(),
        }
    }

    fn comp_clips(&self) -> impl Iterator<Item = &Arc<Clip>> {
        self.session
            .clips()
            .iter()
            .filter(|clip| clip.channel() == self.selected)
    }

    pub(crate) fn demand_take_waveforms(
        &self,
        l: Layout,
        window: &Window,
        views: &mut Vec<WaveSpan>,
    ) {
        let axis = self.take_axis(l, window);
        views.extend(
            self.comp_clips()
                .filter_map(|clip| axis.clip_span(clip).map(|(_, span)| span)),
        );
        let (start, end) = self.takes.visible.get();
        views.extend(
            self.takes.rows[start.min(self.takes.rows.len())..end.min(self.takes.rows.len())]
                .iter()
                .flatten()
                .filter_map(|&id| {
                    axis.take_span(self.session.take(id)?, &self.session)
                        .map(|(_, span)| span)
                }),
        );
    }

    pub(super) fn takes_editor(
        &self,
        l: Layout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = palette(cx);
        let axis = self.take_axis(l, window);
        let view = cx.weak_entity();
        let render_view = view.clone();
        let rows = self.takes.rows.clone();
        let scroll = &self.takes.scroll;
        let midi = self.takes.midi_pitches;
        let linked = midi.is_none() && !self.takes.links.is_empty();
        let lane_axis = axis.clone();
        let lanes = uniform_list("takes-lanes", rows.len(), move |range, window, cx| {
            let Some(view) = render_view.upgrade() else {
                return Vec::new();
            };
            let app = view.read(cx);
            range
                .map(|ix| {
                    if let Some(id) = rows[ix] {
                        if let Some(take) = app.session.take(id) {
                            return app.take_lane(
                                take,
                                (take.kind() == TakeKind::Recorded).then_some(ix + 1),
                                &lane_axis,
                                &render_view,
                                window,
                                cx,
                            );
                        }
                        if let Some(take) = app.session.midi_take(id) {
                            return app.midi_take_lane(
                                take,
                                (take.kind() == TakeKind::Recorded).then_some(ix + 1),
                                &lane_axis,
                                &render_view,
                                window,
                                cx,
                            );
                        }
                    }
                    row()
                        .h(unit(ROW))
                        .px_3()
                        .border_b_1()
                        .border_color(p.hairline)
                        .text_color(p.secondary)
                        .child(m::ORIGINALS.text(cx))
                        .into_any_element()
                })
                .collect()
        })
        .track_scroll(scroll)
        .with_decoration(TakeVisibility {
            range: self.takes.visible.clone(),
            view: view.clone(),
        })
        .size_full();
        column()
            .id("takes-editor")
            .test_support()
            .min_h_0()
            .flex_1()
            .child(
                row()
                    .h_6()
                    .px_2()
                    .gap_2()
                    .flex_none()
                    .child(
                        div().flex_1().min_w_0().truncate().child(
                            self.session
                                .channel(self.selected)
                                .map_or_else(SharedString::default, |c| {
                                    SharedString::from(c.shared_name())
                                }),
                        ),
                    )
                    .when(!l.show_arrange, |r| {
                        let view = axis.view;
                        let focus = self.takes.focus.clone();
                        r.child(grid_button(
                            "takes-grid-size",
                            view.grid,
                            false,
                            move |_, _| Some(focus.clone()),
                            cx,
                        ))
                        .child(
                            button("takes-snap", clip_copy::SNAP.text(cx))
                                .selected(view.snap_enabled)
                                .toggled(view.snap_enabled)
                                .on_click(cx.listener(|app, _, w, cx| {
                                    app.toggle_snap(cx);
                                    app.takes.focus.focus(w, cx);
                                })),
                        )
                        .children(
                            [
                                ("takes-zoom-out", "−", clip_copy::ZOOM_OUT.text(cx), -1),
                                ("takes-zoom-in", "+", clip_copy::ZOOM_IN.text(cx), 1),
                            ]
                            .map(|(id, glyph, label, direction)| {
                                button(id, glyph)
                                    .tooltip(label)
                                    .accessibility_label(label)
                                    .disabled(!view.zoom_available(direction))
                                    .on_click(cx.listener(move |app, _, w, cx| {
                                        app.cancel_take_selection(cx);
                                        app.zoom_timeline(direction, w, cx);
                                        app.takes.focus.focus(w, cx);
                                    }))
                            }),
                        )
                    })
                    .child(
                        button("use-whole-take", m::WHOLE.text(cx))
                            .tab_stop(true)
                            .on_click(
                                cx.listener(|app, _, w, cx| app.apply_take_range(true, w, cx)),
                            ),
                    )
                    .when(midi.is_none(), |r| {
                        r.child(
                            button("link-tracks", m::LINK.text(cx))
                                .on_click(cx.listener(|app, _, w, cx| app.open_link_tracks(w, cx))),
                        )
                    })
                    .when(linked, |r| {
                        r.child(
                            button("unlink-tracks", m::UNLINK.text(cx)).on_click(cx.listener(
                                |app, _, w, cx| {
                                    app.takes.links.clear();
                                    app.takes.clear_selection();
                                    app.takes.focus.focus(w, cx);
                                    cx.notify();
                                },
                            )),
                        )
                    }),
            )
            .child(self.take_status(p, cx))
            .child(self.comp_lane(&axis, p, &view, cx))
            .child(
                div()
                    .id("take-list")
                    .test_support()
                    .role(Role::ListBox)
                    .aria_label(m::TAKES.text(cx))
                    .track_focus(&self.takes.focus)
                    .key_context("FoilTakes")
                    .on_action(cx.listener(|app, grid: &SetGrid, window, cx| {
                        if app.music_pointer_allowed(cx) {
                            app.set_grid(grid.grid, window, cx);
                            app.takes.focus.focus(window, cx);
                        }
                        cx.stop_propagation();
                    }))
                    .relative()
                    .min_h_0()
                    .flex_1()
                    .overflow_hidden()
                    .on_action(
                        cx.listener(|app, _: &TakeUp, w, cx| app.navigate_takes(false, w, cx)),
                    )
                    .on_action(
                        cx.listener(|app, _: &TakeDown, w, cx| app.navigate_takes(true, w, cx)),
                    )
                    .on_action(cx.listener(|app, _: &TakeLeft, w, cx| {
                        app.move_take_caret(false, false, w, cx)
                    }))
                    .on_action(cx.listener(|app, _: &TakeRight, w, cx| {
                        app.move_take_caret(true, false, w, cx)
                    }))
                    .on_action(cx.listener(|app, _: &ExtendTakeLeft, w, cx| {
                        app.move_take_caret(false, true, w, cx)
                    }))
                    .on_action(cx.listener(|app, _: &ExtendTakeRight, w, cx| {
                        app.move_take_caret(true, true, w, cx)
                    }))
                    .on_action(
                        cx.listener(|app, _: &ApplyTake, w, cx| app.apply_take_range(false, w, cx)),
                    )
                    .on_action(cx.listener(|app, _: &ApplyWholeTake, w, cx| {
                        app.apply_take_range(true, w, cx)
                    }))
                    .on_action(cx.listener(|app, _: &CancelTake, _, cx| {
                        app.cancel_take_selection(cx);
                    }))
                    .on_scroll(cx.listener(move |app, event: &ScrollEvent, w, cx| {
                        let delta = event.delta.pixel_delta(unit(ROW).to_pixels(w.rem_size()));
                        let horizontal = if event.modifiers.shift && delta.x == Pixels::ZERO {
                            delta.y
                        } else if delta.x.abs() > delta.y.abs() {
                            delta.x
                        } else {
                            return;
                        };
                        if app.take_input_allowed(w, cx) {
                            app.cancel_take_selection(cx);
                            app.pan_timeline(
                                -f64::from(horizontal / unit(axis.width).to_pixels(w.rem_size()))
                                    * axis.view.span,
                                w,
                                cx,
                            );
                            cx.stop_propagation();
                        }
                    }))
                    .child(lanes)
                    .child(Scrollbar::vertical(scroll)),
            )
    }

    fn take_status(&self, p: Palette, cx: &App) -> impl IntoElement {
        let grouped = self.takes.midi_pitches.is_none() && !self.takes.links.is_empty();
        let status = column()
            .id("take-status")
            .test_support()
            .h(unit(if grouped { 64. } else { 48. }))
            .flex_none()
            .px_2()
            .text_color(p.secondary)
            .overflow_y_scroll();
        let heading = if grouped {
            let names = self
                .takes
                .links
                .iter()
                .filter_map(|&id| self.session.channel(id))
                .map(|channel| channel.name())
                .collect::<Vec<_>>()
                .join(", ");
            Some(m::linked_tracks(
                crate::messages::Locale::get(cx),
                self.takes.links.len(),
                &names,
            ))
        } else {
            self.takes
                .notice
                .filter(|_| self.takes.midi_pitches.is_none())
                .map(|notice| notice.text(cx).to_owned())
        };
        let (hard_cuts, shortened) = self.takes.preview.as_ref().map_or_else(
            || {
                if let Some(foil_project::history::Edit::Comp(delta)) =
                    self.session.history().past().last()
                    && delta.tracks().contains(&self.selected)
                    && let Some(clips) = delta.clips()
                {
                    (clips.hard_cut_count(), 0)
                } else {
                    (0, 0)
                }
            },
            |preview| preview.fade_impact,
        );
        let status = status
            .when(hard_cuts != 0, |status| {
                status.child(
                    div()
                        .id("comp-hard-cut-status")
                        .role(Role::Status)
                        .aria_label(crate::messages::adjustment::HARD_CUT.text(cx))
                        .child(crate::messages::adjustment::HARD_CUT.text(cx)),
                )
            })
            .when(shortened != 0, |status| {
                status.child(
                    div()
                        .id("comp-fade-impact")
                        .role(Role::Status)
                        .aria_label(crate::messages::adjustment::FADE_REMOVAL.text(cx))
                        .child(crate::messages::adjustment::FADE_REMOVAL.text(cx)),
                )
            });
        let status = status.children(heading.map(|label| {
            div()
                .id("linked-takes-status")
                .test_support()
                .role(Role::Status)
                .aria_label(label.clone())
                .child(label)
        }));
        match self.takes.preview.as_ref().map(|preview| &preview.targets) {
            Some(Ok(targets)) if self.takes.linked() => status
                .child(m::LINK_HELP.text(cx))
                .children(targets.iter().filter_map(|(track, take, time)| {
                    let label = m::target(
                        self.session.channel(*track)?.name(),
                        &m::name(
                            crate::messages::Locale::get(cx),
                            self.session.take_ordinal(*take),
                        ),
                        time.clone(),
                    );
                    Some(
                        div()
                            .id(format!("take-target-{}", take.get()))
                            .test_support()
                            .role(Role::Label)
                            .aria_label(label.clone())
                            .child(label),
                    )
                })),
            Some(Err(error)) => {
                let label = error.to_string();
                status.child(
                    div()
                        .id("take-preview-error")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(label.clone())
                        .child(label),
                )
            }
            _ => status.child(if grouped {
                m::LINK_HELP.text(cx)
            } else {
                m::SWIPE.text(cx)
            }),
        }
    }

    fn comp_lane(
        &self,
        axis: &TakeAxis,
        p: Palette,
        view: &WeakEntity<Self>,
        cx: &App,
    ) -> impl IntoElement {
        let (detail, bed) = p.track(self.selected);
        let empty = self.comp_clips().next().is_none();
        let swipe = view.clone();
        let time = axis.axis();
        let step = time.bar_step(false);
        let bar_beats = f64::from(TempoMap::BEATS_PER_BAR);
        row()
            .id("active-comp")
            .test_support()
            .role(Role::Label)
            .aria_label(m::COMP.text(cx))
            .h(unit(ROW))
            .flex_none()
            .border_b_1()
            .border_color(p.hairline)
            .child(
                column()
                    .w(unit(HEADER))
                    .flex_none()
                    .px_2()
                    .child(m::COMP.text(cx))
                    .when(empty, |d| {
                        d.child(div().text_color(p.secondary).child(m::EMPTY_COMP.text(cx)))
                    }),
            )
            .child(
                column()
                    .size_full()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .relative()
                            .h_5()
                            .flex_none()
                            .overflow_hidden()
                            .text_color(p.secondary)
                            .font_family(MONO)
                            .children(time.grid_ticks(step).map(|beat| {
                                div()
                                    .absolute()
                                    .left(relative(time.x(beat) / axis.width))
                                    .h_full()
                                    .pl_1()
                                    .border_l_1()
                                    .border_color(p.hairline)
                                    .child(((beat / bar_beats) as u64 + 1).to_string())
                            })),
                    )
                    .child(
                        div()
                            .id("active-comp-wave")
                            .test_support()
                            .flex_1()
                            .min_h_0()
                            .relative()
                            .overflow_hidden()
                            .bg(p.well)
                            .child(
                                canvas(
                                    |_, _, _| (),
                                    move |_, _, w, _| Self::monitor_swipe(w, swipe.clone()),
                                )
                                .absolute()
                                .size_full(),
                            )
                            .children(self.takes.midi_pitches.into_iter().flat_map(|pitches| {
                                self.comp_clips().filter_map(move |clip| {
                                    let Material::Midi(phrase) = clip.material() else {
                                        return None;
                                    };
                                    midi_take_preview(
                                        axis,
                                        clip.pulse_range()?,
                                        phrase,
                                        pitches,
                                        detail,
                                        bed,
                                    )
                                })
                            }))
                            .children(self.comp_clips().filter_map(|clip| {
                                let (visible, span) = axis.clip_span(clip)?;
                                let gain = self.session.value(clip.param())?;
                                let width = time.x(visible.end) - time.x(visible.start);
                                Some(
                                    axis.block(visible.clone())?
                                        .bg(bed)
                                        .child(wave(span, gain, detail, p, view.clone()))
                                        .child(self.fade_plot(clip, visible.clone(), view, p))
                                        .children(
                                            self.fade_handles(
                                                clip, visible, width, [0.; 2], view, cx,
                                            ),
                                        ),
                                )
                            }))
                            .children(axis.line(self.transport.beat).map(|line| line.bg(p.text))),
                    ),
            )
    }

    fn midi_take_lane(
        &self,
        take: &MidiTake,
        ordinal: Option<usize>,
        axis: &TakeAxis,
        view: &WeakEntity<Self>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let p = palette(cx);
        let id = take.id();
        let name = m::name(crate::messages::Locale::get(cx), ordinal);
        let selected = self.takes.lane() == Some(id);
        let focused = selected && self.takes.focus.is_focused(window);
        let bounds = take.pulse_range();
        let duration = self.take_time_range(id).map_or_else(String::new, |time| {
            m::duration(Time::from_ticks(time.end.ticks() - time.start.ticks()))
        });
        let (detail, bed) = p.track(take.track());
        let heading_view = view.clone();
        let swipe_view = view.clone();
        row()
            .id(format!("take-lane-{}", id.get()))
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(format!("{name} · {duration}"))
            .aria_selected(selected)
            .when(selected, |row| row.aria_active_descendant())
            .w(unit(axis.width + HEADER))
            .h(unit(ROW))
            .relative()
            .border_b_1()
            .border_color(p.hairline)
            .bg(if selected { p.selected } else { p.panel })
            .when(!selected, |row| row.hover(|style| style.bg(p.hover)))
            .child(
                column()
                    .w(unit(HEADER))
                    .h_full()
                    .flex_none()
                    .px_2()
                    .justify_center()
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        heading_view
                            .update(cx, |app, cx| {
                                if app.take_input_allowed(window, cx) {
                                    app.select_take(id, window, cx);
                                }
                            })
                            .ok();
                    })
                    .child(name)
                    .child(
                        div()
                            .font_family(MONO)
                            .text_color(p.secondary)
                            .child(duration),
                    ),
            )
            .child(
                div()
                    .id(format!("take-notes-{}", id.get()))
                    .test_support()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .relative()
                    .overflow_hidden()
                    .bg(p.well)
                    .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                        swipe_view
                            .update(cx, |app, cx| app.begin_swipe(id, event, window, cx))
                            .ok();
                    })
                    .children(axis.block(pulse_beats(bounds)).map(|block| block.bg(bed)))
                    .children(self.takes.midi_pitches.into_iter().flat_map(|pitches| {
                        take.clips().iter().filter_map(move |clip| {
                            midi_take_preview(
                                axis,
                                clip.pulse_range(),
                                clip.phrase(),
                                pitches,
                                detail,
                                bed,
                            )
                        })
                    }))
                    .when(selected, |lane| {
                        lane.children(
                            self.takes
                                .selected_range()
                                .and_then(|time| axis.block(axis.beats(time)))
                                .map(|block| block.border_1().border_dashed().border_color(p.ink)),
                        )
                        .children(
                            self.takes
                                .caret
                                .and_then(|time| axis.line(axis.tempo.beat_at(time)))
                                .map(|line| line.bg(p.accent)),
                        )
                    })
                    .children(axis.line(self.transport.beat).map(|line| line.bg(p.text))),
            )
            .when(selected, |row| {
                row.child(
                    div()
                        .absolute()
                        .inset_0()
                        .border_1()
                        .border_color(if focused { p.accent } else { p.secondary }),
                )
            })
            .into_any_element()
    }

    fn take_lane(
        &self,
        take: &Take,
        ordinal: Option<usize>,
        axis: &TakeAxis,
        view: &WeakEntity<Self>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let p = palette(cx);
        let id = take.id();
        let name = m::name(crate::messages::Locale::get(cx), ordinal);
        let selected = self.takes.lane() == Some(id);
        let focused = selected && self.takes.focus.is_focused(window);
        let active = self
            .comp_clips()
            .any(|clip| take.active_range(clip).is_some());
        let offline = self
            .session
            .media(take.media())
            .is_some_and(|media| media.is_offline());
        let time = take.time_range();
        let duration = m::duration(Time::from_ticks(time.end.ticks() - time.start.ticks()));
        let label = [&name[..], &duration[..]]
            .into_iter()
            .chain(active.then_some(m::ACTIVE.text(cx)))
            .chain(offline.then_some(m::MISSING.text(cx)))
            .collect::<Vec<_>>()
            .join(" · ");
        let (detail, bed) = p.track(take.track());
        let span = axis.take_span(take, &self.session);
        let heading_view = view.clone();
        let swipe_view = view.clone();
        let locate_view = view.clone();
        let media = take.media();
        row()
            .id(format!("take-lane-{}", id.get()))
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(label)
            .aria_selected(selected)
            .when(selected, |r| r.aria_active_descendant())
            .w(unit(axis.width + HEADER))
            .h(unit(ROW))
            .relative()
            .border_b_1()
            .border_color(p.hairline)
            .bg(if selected { p.selected } else { p.panel })
            .when(!selected, |d| d.hover(|s| s.bg(p.hover)))
            .child(
                row()
                    .w(unit(HEADER))
                    .h_full()
                    .flex_none()
                    .px_2()
                    .gap_1()
                    .child(
                        column()
                            .id(format!("take-heading-{}", id.get()))
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .justify_center()
                            .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                                heading_view
                                    .update(cx, |app, cx| {
                                        if app.take_input_allowed(w, cx) {
                                            app.select_take(id, w, cx);
                                        }
                                    })
                                    .ok();
                            })
                            .child(name)
                            .child(
                                div()
                                    .font_family(MONO)
                                    .text_color(p.secondary)
                                    .child(duration),
                            ),
                    )
                    .when(offline, |r| {
                        r.child(
                            column()
                                .items_end()
                                .text_color(p.secondary)
                                .child(m::MISSING.text(cx))
                                .child(
                                    button(format!("locate-take-{}", id.get()), LOCATE.text(cx))
                                        .disabled(!self.allows_locate_media())
                                        .on_click(move |_, w, cx| {
                                            locate_view
                                                .update(cx, |app, cx| {
                                                    app.locate_media(media, w, cx)
                                                })
                                                .ok();
                                        }),
                                ),
                        )
                    })
                    .when(active && !offline, |r| {
                        r.child(div().text_color(p.secondary).child(m::ACTIVE.text(cx)))
                    }),
            )
            .child(
                div()
                    .id(format!("take-wave-{}", id.get()))
                    .test_support()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .relative()
                    .overflow_hidden()
                    .bg(p.well)
                    .on_mouse_down(MouseButton::Left, move |event, w, cx| {
                        swipe_view
                            .update(cx, |app, cx| app.begin_swipe(id, event, w, cx))
                            .ok();
                    })
                    .children(axis.block(axis.beats(time)).map(|block| block.bg(bed)))
                    .children(span.and_then(|(visible, span)| {
                        Some(axis.block(visible)?.child(wave(
                            span,
                            take.gain_db(),
                            detail,
                            p,
                            view.clone(),
                        )))
                    }))
                    .children(self.comp_clips().filter_map(|clip| {
                        Some(
                            axis.block(axis.beats(take.active_range(clip)?))?
                                .border_1()
                                .border_color(p.secondary),
                        )
                    }))
                    .when(selected, |d| {
                        d.children(
                            self.takes
                                .selected_range()
                                .and_then(|time| axis.block(axis.beats(time)))
                                .map(|block| block.border_1().border_dashed().border_color(p.ink)),
                        )
                        .children(
                            self.takes
                                .caret
                                .and_then(|time| axis.line(axis.tempo.beat_at(time)))
                                .map(|line| line.bg(p.accent)),
                        )
                    })
                    .children(axis.line(self.transport.beat).map(|line| line.bg(p.text))),
            )
            .when(selected, |r| {
                r.child(
                    div()
                        .absolute()
                        .inset_0()
                        .border_1()
                        .border_color(if focused { p.accent } else { p.secondary }),
                )
            })
            .into_any_element()
    }
}

fn pulse_beats(pulses: Range<u64>) -> Range<f64> {
    pulses.start as f64 / MIDI_PPQ as f64..pulses.end as f64 / MIDI_PPQ as f64
}

fn midi_take_preview(
    axis: &TakeAxis,
    pulses: Range<u64>,
    phrase: &MidiPhrase,
    (low, high): (u8, u8),
    detail: Hsla,
    bed: Hsla,
) -> Option<Div> {
    let origin = pulses.start;
    let clip = axis.block(pulse_beats(pulses))?.bg(bed);
    let end = ((axis.view.first + axis.view.span) * MIDI_PPQ as f64).ceil() as u64;
    let notes = phrase.notes();
    let before_end = notes.partition_point(|note| origin + note.start_pulse < end);
    Some(
        div()
            .absolute()
            .inset_0()
            .child(clip)
            .children(notes[..before_end].iter().filter_map(|note| {
                let start = origin + note.start_pulse;
                let beats = pulse_beats(start..start + note.duration_pulses);
                let y = f32::from(high - note.pitch) / f32::from(high - low);
                Some(
                    axis.block(beats)?
                        .top(relative(0.08 + 0.84 * y))
                        .bottom_auto()
                        .h(unit(2.))
                        .bg(detail),
                )
            })),
    )
}

fn wave(
    span: WaveSpan,
    gain: f32,
    detail: Hsla,
    p: Palette,
    view: WeakEntity<FoilApp>,
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            if bounds.size.width > Pixels::ZERO
                && let Some(view) = view.upgrade()
                && let Some(waves) = &view.read(cx).waveforms
            {
                let pixel = px(1. / window.scale_factor());
                super::paint_wav(
                    window,
                    bounds,
                    pixel,
                    p.secondary,
                    detail,
                    gain,
                    |ix, count| span.peak(ix, count, waves).map(|peak| (peak.min, peak.max)),
                );
            }
        },
    )
    .size_full()
}
