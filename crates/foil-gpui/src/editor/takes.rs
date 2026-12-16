use std::{cell::Cell, collections::BTreeSet, ops::Range, rc::Rc, sync::Arc};

use foil_project::{
    session::{
        ChannelId, Clip, Command, CompSelection, EditError, Session, Take, TakeId, TakeKind,
    },
    time::{TempoMap, Time},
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
    import::{RequestFocus, import_backdrop, import_card},
    layout::{Dock, Layout},
    messages::{clip_edit as clip_copy, import::CANCEL, project::LOCATE, takes as m},
    theme::{MONO, Palette, palette, unit},
    timeline::{SNAP, TimeAxis, Viewport},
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
        KeyBinding::new("escape", CancelTake, Some("FoilTakes")),
    ]);
}

const HEADER: f32 = 152.;
const ROW: f32 = 48.;

type CompTarget = (ChannelId, TakeId, Range<Time>);

struct Preview {
    proposed: CompSelection,
    targets: Result<Vec<CompTarget>, EditError>,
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
        self.rows = Rc::from([]);
        self.selected = None;
        self.scroll = UniformListScrollHandle::new();
        self.visible = Rc::default();
        self.clear_selection();
        self.links.clear();
        self.link_draft = None;
        self.notice = None;
    }

    pub(crate) fn show(&mut self) {
        self.show = true;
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
        if self
            .selected
            .is_some_and(|take| session.take(take).is_none())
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
        self.links.contains(&self.track)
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

#[derive(Clone, Copy)]
struct TakeAxis {
    view: Viewport,
    width: f32,
    device_per_unit: f64,
    tempo: TempoMap,
}

impl TakeAxis {
    fn axis(self) -> TimeAxis {
        TimeAxis::new(self.view.first, self.view.span, self.width)
    }

    fn visible(self, beats: &Range<f64>) -> Range<f64> {
        beats.start.max(self.view.first)..beats.end.min(self.view.first + self.view.span)
    }

    fn width_of(self, beats: &Range<f64>) -> f64 {
        let axis = self.axis();
        f64::from(axis.x(beats.end) - axis.x(beats.start)) * self.device_per_unit
    }

    fn beats(self, time: Range<Time>) -> Range<f64> {
        self.tempo.beat_at(time.start)..self.tempo.beat_at(time.end)
    }

    fn clip_span(self, clip: &Clip) -> Option<(Range<f64>, WaveSpan)> {
        let beats = clip.beat_range(&self.tempo);
        let visible = self.visible(&beats);
        let span = WaveSpan::new(clip, &beats, visible.clone(), self.width_of(&visible))?;
        Some((visible, span))
    }

    fn take_span(self, take: &Take, session: &Session) -> Option<(Range<f64>, WaveSpan)> {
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

    fn block(self, beats: Range<f64>) -> Option<Div> {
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

    fn line(self, beat: f64) -> Option<Div> {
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
            self.takes.show();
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

    fn preview_take_range(&mut self) {
        self.takes.preview = self.takes.lane().and_then(|id| {
            let time = self.takes.selected_range().or_else(|| {
                self.takes
                    .linked()
                    .then(|| self.session.take(id).map(Take::time_range))
                    .flatten()
            })?;
            let proposed = self.comp_selection(id, time);
            let targets = self.session.preview_comp(&proposed);
            Some(Preview { proposed, targets })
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
        let proposed = if whole {
            self.takes.lane().and_then(|id| {
                self.session
                    .take(id)
                    .map(|take| self.comp_selection(id, take.time_range()))
            })
        } else if self.takes.selected_range().is_some() {
            self.takes.preview.take().map(|preview| preview.proposed)
        } else {
            None
        };
        if let Some(proposed) = proposed {
            self.takes.clear_selection();
            self.execute(Command::Comp(proposed), window, cx);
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
        let Some(time) = self
            .takes
            .lane()
            .and_then(|id| self.session.take(id))
            .map(Take::time_range)
        else {
            return;
        };
        let here = self.takes.caret.unwrap_or(time.start);
        let tempo = *self.session.tempo();
        let next = if self.time.viewport().snap_enabled {
            let steps = tempo.beat_at(here) / SNAP;
            // Tick rounding can place a grid point infinitesimally on the wrong side.
            let step = if right {
                (steps + 1e-6).floor() + 1.
            } else {
                (steps - 1e-6).ceil() - 1.
            };
            tempo.time_at((step * SNAP).max(0.)).ok()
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
        let take = self.session.take(id)?.time_range();
        let axis = TimeAxis::new(
            geometry.view.first,
            geometry.view.span,
            geometry.wave.size.width.into(),
        );
        let beat = axis.beat_at((position.x - geometry.wave.left()).into());
        let snapped = geometry.view.snap_beat(beat, bypass).max(0.);
        self.session
            .tempo()
            .time_at(snapped)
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
        if !self.take_input_allowed(window, cx) {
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
            .small()
            .flex_none()
            .selected_index(usize::from(self.showing_takes()))
            .child(Tab::new().label(m::CLIP.text(cx)))
            .child(Tab::new().label(m::TAKES.text(cx)))
            .on_click(cx.listener(|app, ix, w, cx| {
                app.takes.show = *ix == 1;
                app.takes.clear_selection();
                app.refresh_waveforms(w);
                cx.notify();
            }))
    }

    fn take_axis(&self, l: Layout, window: &Window) -> TakeAxis {
        TakeAxis {
            view: self.time.viewport(),
            width: l.work - HEADER,
            device_per_unit: f64::from(unit(1.).to_pixels(window.rem_size()))
                * f64::from(window.scale_factor()),
            tempo: *self.session.tempo(),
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
        let linked = !self.takes.links.is_empty();
        let lanes = uniform_list("takes-lanes", rows.len(), move |range, window, cx| {
            let Some(view) = render_view.upgrade() else {
                return Vec::new();
            };
            let app = view.read(cx);
            range
                .map(|ix| match rows[ix].and_then(|id| app.session.take(id)) {
                    Some(take) => app.take_lane(
                        take,
                        (take.kind() == TakeKind::Recorded).then_some(ix + 1),
                        axis,
                        &render_view,
                        window,
                        cx,
                    ),
                    None => row()
                        .h(unit(ROW))
                        .px_3()
                        .border_b_1()
                        .border_color(p.hairline)
                        .text_color(p.secondary)
                        .child(m::ORIGINALS.text(cx))
                        .into_any_element(),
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
                        r.child(
                            button("takes-snap", clip_copy::SNAP.text(cx))
                                .selected(view.snap_enabled)
                                .toggled(view.snap_enabled)
                                .on_click(cx.listener(|app, _, w, cx| {
                                    app.cancel_take_selection(cx);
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
                        button("use-whole-take", m::WHOLE.text(cx)).on_click(
                            cx.listener(|app, _, w, cx| app.apply_take_range(true, w, cx)),
                        ),
                    )
                    .child(
                        button("link-tracks", m::LINK.text(cx))
                            .on_click(cx.listener(|app, _, w, cx| app.open_link_tracks(w, cx))),
                    )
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
            .child(self.comp_lane(axis, p, &view, cx))
            .child(
                div()
                    .id("take-list")
                    .test_support()
                    .role(Role::ListBox)
                    .aria_label(m::TAKES.text(cx))
                    .track_focus(&self.takes.focus)
                    .key_context("FoilTakes")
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
        let grouped = !self.takes.links.is_empty();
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
            self.takes.notice.map(|notice| notice.text(cx).to_owned())
        };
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
        axis: TakeAxis,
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
                            .children(self.comp_clips().filter_map(|clip| {
                                let (visible, span) = axis.clip_span(clip)?;
                                let gain = self.session.value(clip.param())?;
                                Some(axis.block(visible)?.bg(bed).child(wave(
                                    span,
                                    gain,
                                    detail,
                                    p,
                                    view.clone(),
                                )))
                            }))
                            .children(axis.line(self.transport.beat).map(|line| line.bg(p.text))),
                    ),
            )
    }

    fn take_lane(
        &self,
        take: &Take,
        ordinal: Option<usize>,
        axis: TakeAxis,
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
