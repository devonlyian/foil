use std::{cell::Cell, collections::BTreeMap, rc::Rc};

use gpui_kit::{
    component::{Disableable, scroll::Scrollbar},
    prelude::*,
    *,
};

use crate::{
    arrange::{FoilApp, button, column, row},
    editor::material,
    layout::Layout,
    messages::timeline as m,
    review::{Row, Status},
    session::{BARS, ChannelId, Clip, ClipId, Material, Param, RANGE, Session},
    theme::{MONO, Palette, palette, unit},
};

const BEATS_PER_BAR: f64 = 4.;
const DETAIL_END: f64 = 16. * BEATS_PER_BAR;
const SONG_END: f64 = BARS as f64 * BEATS_PER_BAR;
const SNAP: f64 = 0.25;
const RULER_HEIGHT: f32 = 48.;

#[derive(Clone, Copy, Debug)]
pub(crate) struct TimeAxis {
    first: f64,
    span: f64,
    width: f32,
}

impl TimeAxis {
    pub(crate) fn new(first: f64, span: f64, width: f32) -> Self {
        Self { first, span, width }
    }

    pub(crate) fn x(&self, beat: f64) -> f32 {
        ((beat - self.first) * f64::from(self.width) / self.span) as f32
    }

    pub(crate) fn beat_at(&self, x: f32) -> f64 {
        self.first + f64::from(x) * self.span / f64::from(self.width)
    }

    fn last(self) -> f64 {
        self.first + self.span
    }

    fn contains(self, beat: f64) -> bool {
        (self.first..self.last()).contains(&beat)
    }

    fn intersects(self, start: f64, end: f64) -> bool {
        start < self.last() && end > self.first
    }

    fn interval(self, start: f64, end: f64) -> (DefiniteLength, DefiniteLength) {
        (
            relative(self.x(start) / self.width),
            relative((self.x(end) - self.x(start)) / self.width),
        )
    }

    fn for_bounds(self, bounds: Bounds<Pixels>) -> Self {
        Self::new(self.first, self.span, bounds.size.width.into())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Viewport {
    first: f64,
    span: f64,
    manual: bool,
}

impl Viewport {
    fn new(wide: bool) -> Self {
        let (first, span) = if wide { (0., DETAIL_END) } else { (8., 32.) };
        Self {
            first,
            span,
            manual: false,
        }
    }

    fn axis(self, width: f32) -> TimeAxis {
        TimeAxis::new(self.first, self.span, width)
    }

    fn resize(&mut self, wide: bool) {
        if !self.manual {
            *self = Self::new(wide);
        }
    }

    fn pan(&mut self, first: f64) -> bool {
        let first = first.clamp(0., DETAIL_END - self.span);
        if first == self.first {
            return false;
        }
        self.first = first;
        self.manual = true;
        true
    }

    fn locate(&mut self, start: f64, end: f64) {
        if start < self.first {
            self.pan(start);
        } else if end > self.first + self.span {
            self.pan(start.min(end - self.span));
        }
    }
}

fn snapped(beat: f64) -> f64 {
    ((beat / SNAP).round() * SNAP).clamp(0., DETAIL_END)
}

struct TrackView {
    row_focus: FocusHandle,
    name_focus: FocusHandle,
    overview_detail: Vec<(f64, f64)>,
}

pub(crate) struct Timeline {
    viewport: Viewport,
    ruler: FocusHandle,
    overview: FocusHandle,
    tracks: BTreeMap<ChannelId, TrackView>,
    clips: BTreeMap<ClipId, FocusHandle>,
    subscriptions: Vec<Subscription>,
    ruler_bounds: Rc<Cell<Bounds<Pixels>>>,
    overview_bounds: Rc<Cell<Bounds<Pixels>>>,
    grab: Option<f64>,
}

impl Timeline {
    pub(crate) fn new(wide: bool, cx: &mut App) -> Self {
        Self {
            viewport: Viewport::new(wide),
            ruler: cx.focus_handle().tab_stop(true),
            overview: cx.focus_handle().tab_stop(true),
            tracks: BTreeMap::new(),
            clips: BTreeMap::new(),
            subscriptions: Vec::new(),
            ruler_bounds: Rc::default(),
            overview_bounds: Rc::default(),
            grab: None,
        }
    }

    pub(crate) fn connect(
        &mut self,
        session: &Session,
        window: &mut Window,
        cx: &mut Context<FoilApp>,
    ) {
        for track in session.channels().iter().filter(|c| c.id.is_source()) {
            let id = track.id;
            let row = cx.focus_handle();
            self.subscriptions
                .push(cx.on_focus_in(&row, window, move |app, _, cx| {
                    app.reveal_timeline_channel(id);
                    cx.notify();
                }));
            self.tracks.insert(
                id,
                TrackView {
                    row_focus: row,
                    name_focus: cx.focus_handle().tab_stop(true),
                    overview_detail: overview_detail(session, id),
                },
            );
        }
        self.clips.extend(
            session
                .clips()
                .iter()
                .map(|clip| (clip.id, cx.focus_handle().tab_stop(true))),
        );
    }

    pub(crate) fn resize(&mut self, wide: bool) {
        self.viewport.resize(wide);
    }

    pub(crate) fn viewport(&self) -> Viewport {
        self.viewport
    }

    pub(crate) fn restore(&mut self, viewport: Viewport) {
        self.viewport = viewport;
        self.grab = None;
    }

    pub(crate) fn locate(&mut self, start: f64, end: f64) {
        self.viewport.locate(start, end);
    }

    pub(crate) fn focus_ruler(&self, window: &mut Window, cx: &mut App) {
        self.ruler.focus(window, cx);
    }

    fn pan_pointer(&mut self, position: Point<Pixels>) -> bool {
        let Some(grab) = self.grab else { return false };
        let bounds = self.overview_bounds.get();
        let axis = TimeAxis::new(0., SONG_END, bounds.size.width.into());
        self.viewport
            .pan(axis.beat_at((position.x - bounds.left()).into()) - grab)
    }
}

actions!(
    foil_timeline,
    [
        PanEarlier,
        PanLater,
        SeekEarlier,
        SeekLater,
        TrackUp,
        TrackDown,
        FirstTrack,
        LastTrack,
        ClipEarlier,
        ClipLater,
        EditClip
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("left", PanEarlier, Some("FoilOverview")),
        KeyBinding::new("right", PanLater, Some("FoilOverview")),
        KeyBinding::new("left", SeekEarlier, Some("FoilRuler")),
        KeyBinding::new("right", SeekLater, Some("FoilRuler")),
        KeyBinding::new("up", TrackUp, Some("FoilTracks")),
        KeyBinding::new("down", TrackDown, Some("FoilTracks")),
        KeyBinding::new("home", FirstTrack, Some("FoilTracks")),
        KeyBinding::new("end", LastTrack, Some("FoilTracks")),
        KeyBinding::new("left", ClipEarlier, Some("FoilClip")),
        KeyBinding::new("right", ClipLater, Some("FoilClip")),
        KeyBinding::new("enter", EditClip, Some("FoilClip")),
        KeyBinding::new("enter", EditClip, Some("FoilTracks")),
    ]);
}

enum TrackNav {
    Previous,
    Next,
    First,
    Last,
}

impl FoilApp {
    pub(crate) fn reveal_timeline_channel(&self, id: ChannelId) {
        if let Some(ix) = self
            .session
            .channels()
            .iter()
            .filter(|c| c.id.is_source())
            .position(|c| c.id == id)
        {
            self.lanes.scroll_to_item(ix);
        }
    }

    pub(crate) fn focus_timeline_channel(&self, id: ChannelId, window: &mut Window, cx: &mut App) {
        if let Some(track) = self.time.tracks.get(&id) {
            self.reveal_timeline_channel(id);
            track.name_focus.focus(window, cx);
        } else {
            self.time.focus_ruler(window, cx);
        }
    }

    fn move_track(
        &mut self,
        from: ChannelId,
        nav: TrackNav,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut tracks = self
            .session
            .channels()
            .iter()
            .filter(|channel| channel.id.is_source());
        let ix = tracks
            .clone()
            .position(|channel| channel.id == from)
            .expect("source track");
        let last = tracks.clone().count() - 1;
        let target = match nav {
            TrackNav::Previous => ix.saturating_sub(1),
            TrackNav::Next => (ix + 1).min(last),
            TrackNav::First => 0,
            TrackNav::Last => last,
        };
        let id = tracks.nth(target).expect("bounded source track").id;
        self.select_channel(id);
        self.focus_timeline_channel(id, window, cx);
        cx.notify();
    }

    fn move_clip(&mut self, id: ClipId, later: bool, window: &mut Window, cx: &mut Context<Self>) {
        let from = self.session.clip(id);
        let candidates = self
            .session
            .clips()
            .iter()
            .filter(|clip| clip.channel == from.channel);
        let next = if later {
            candidates
                .filter(|clip| clip.start > from.start)
                .min_by(|a, b| a.start.total_cmp(&b.start))
        } else {
            candidates
                .filter(|clip| clip.start < from.start)
                .max_by(|a, b| a.start.total_cmp(&b.start))
        };
        if let Some(clip) = next {
            let id = clip.id;
            let axis = self.time.viewport.axis(1.);
            if !axis.intersects(clip.start, clip.end) {
                self.time.locate(clip.start, clip.start + BEATS_PER_BAR);
            }
            self.select_clip(id);
            self.time.clips[&id].focus(window, cx);
            cx.notify();
        }
    }

    fn open_timeline_clip(&mut self, id: ClipId, cx: &mut Context<Self>) {
        self.select_clip(id);
        self.show_edit(cx);
    }

    pub(crate) fn timeline(
        &self,
        l: Layout,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let view = self.time.viewport;
        let axis = view.axis(l.timeline);
        let review = self.session.review(self.transport.beat);
        let playing_at = self.transport.beat;
        let looping = self.transport.looping;
        let time_header = row()
            .items_stretch()
            .flex_none()
            .h(unit(l.overview + RULER_HEIGHT))
            .child(
                row()
                    .flex_none()
                    .w(unit(l.header))
                    .px_2()
                    .bg(p.panel)
                    .border_r_1()
                    .border_b_1()
                    .border_color(p.hairline)
                    .text_xs()
                    .text_color(p.secondary)
                    .child(m::TRACKS),
            )
            .child(
                column()
                    .w(unit(l.timeline))
                    .flex_none()
                    .when(l.overview > 0., |d| {
                        d.child(self.timeline_overview(l.overview, cx))
                    })
                    .child(self.timeline_ruler(axis, cx)),
            );
        let rows =
            self.session
                .channels()
                .iter()
                .filter(|track| track.id.is_source())
                .map(|track| {
                    let id = track.id;
                    let mark = review.rows.into_iter().find(|mark| {
                        mark.proposed.channel == id && mark.status != Status::Discarded
                    });
                    row()
                        .items_stretch()
                        .w_full()
                        .h(unit(l.lane))
                        .flex_none()
                        .border_b_1()
                        .border_color(p.hairline)
                        .track_focus(&self.time.tracks[&id].row_focus)
                        .child(self.timeline_header(l.header, id, mark, cx))
                        .child(self.timeline_lane(id, axis, mark, cx))
                });
        let grid = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| paint_grid(bounds, axis, looping, false, p, window),
        );
        let head = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let axis = axis.for_bounds(bounds);
                if axis.contains(playing_at) {
                    rect(
                        window,
                        bounds,
                        axis.x(playing_at),
                        0.,
                        1.,
                        bounds.size.height.into(),
                        p.text,
                    );
                }
            },
        );

        column()
            .id("timeline")
            .test_support()
            .w(unit(l.header + l.timeline))
            .h(unit(l.upper))
            .flex_none()
            .overflow_hidden()
            .bg(p.bg)
            .child(time_header)
            .child(
                div()
                    .relative()
                    .min_h_0()
                    .flex_1()
                    .overflow_hidden()
                    .child(grid.absolute().inset_0().left(unit(l.header)))
                    .child(
                        column()
                            .id("timeline-scroll")
                            .test_support()
                            .size_full()
                            .overflow_x_hidden()
                            .overflow_y_scroll()
                            .track_scroll(&self.lanes)
                            .children(rows),
                    )
                    .child(head.absolute().inset_0().left(unit(l.header)))
                    .when(
                        self.time.tracks.len() as f32 * l.lane
                            > l.upper - l.overview - RULER_HEIGHT,
                        |d| d.child(Scrollbar::vertical(&self.lanes)),
                    ),
            )
            .into_any_element()
    }

    fn timeline_overview(&self, height: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let measured = self.time.overview_bounds.clone();
        let focus = self.time.overview.clone();
        let weak = cx.weak_entity();
        let move_grab = cx.listener(|app, event: &MouseMoveEvent, _, cx| {
            if !event.dragging() {
                app.time.grab = None;
            } else if app.time.pan_pointer(event.position) {
                cx.notify();
            }
        });
        div()
            .id("timeline-overview")
            .test_support()
            .relative()
            .h(unit(height))
            .w_full()
            .flex_none()
            .bg(p.well)
            .track_focus(&self.time.overview)
            .role(Role::Slider)
            .aria_label(m::OVERVIEW)
            .aria_description(m::OVERVIEW_PAN)
            .aria_value(format!(
                "{}–{}",
                (self.time.viewport.first / BEATS_PER_BAR).floor() as u32 + 1,
                ((self.time.viewport.first + self.time.viewport.span) / BEATS_PER_BAR).ceil()
                    as u32
            ))
            .key_context("FoilOverview")
            .on_action(cx.listener(|app, _: &PanEarlier, _, cx| {
                if app
                    .time
                    .viewport
                    .pan(app.time.viewport.first - BEATS_PER_BAR)
                {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|app, _: &PanLater, _, cx| {
                if app
                    .time
                    .viewport
                    .pan(app.time.viewport.first + BEATS_PER_BAR)
                {
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, event: &MouseDownEvent, window, cx| {
                    app.time.overview.focus(window, cx);
                    let bounds = app.time.overview_bounds.get();
                    let axis = TimeAxis::new(0., SONG_END, bounds.size.width.into());
                    let beat = axis.beat_at((event.position.x - bounds.left()).into());
                    let view = app.time.viewport;
                    let offset = beat - view.first;
                    if (0. ..=view.span).contains(&offset) {
                        app.time.grab = Some(offset);
                    } else {
                        app.time.grab = Some(view.span / 2.);
                        if app.time.pan_pointer(event.position) {
                            cx.notify();
                        }
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|app, _, _, _| app.time.grab = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|app, _, _, _| app.time.grab = None),
            )
            .child(
                canvas(
                    move |bounds, _, _| measured.set(bounds),
                    move |bounds, _, window, cx| {
                        if let Some(app) = weak.upgrade() {
                            paint_overview(app.read(cx), bounds, p, window);
                        }
                        paint_focus(bounds, &focus, p, window);
                        // Keep an active viewport grab synchronized even outside the overview hitbox.
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture {
                                move_grab(event, window, cx);
                            }
                        });
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }

    fn timeline_ruler(&self, axis: TimeAxis, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let markers = [
            (0., 16., m::INTRO),
            (16., 32., m::VERSE),
            (32., DETAIL_END, m::CHORUS),
        ];
        let marker_labels = markers
            .into_iter()
            .filter(|&(start, end, _)| axis.intersects(start, end))
            .map(|(start, end, title)| {
                let (left, width) = axis.interval(start.max(axis.first), end.min(axis.last()));
                div()
                    .absolute()
                    .left(left)
                    .w(width)
                    .h_full()
                    .overflow_hidden()
                    .px_2()
                    .flex()
                    .items_center()
                    .border_l_1()
                    .border_color(p.outline)
                    .child(title)
            });
        let first_bar = (axis.first / BEATS_PER_BAR).floor() as u32;
        let end_bar = (axis.last() / BEATS_PER_BAR).ceil() as u32;
        let numbers = (first_bar..end_bar).map(|bar| {
            let (left, width) = axis.interval(
                (f64::from(bar) * BEATS_PER_BAR).max(axis.first),
                ((f64::from(bar) + 1.) * BEATS_PER_BAR).min(axis.last()),
            );
            div()
                .absolute()
                .left(left)
                .w(width)
                .h_full()
                .pl_1()
                .overflow_hidden()
                .child((bar + 1).to_string())
        });
        let measured = self.time.ruler_bounds.clone();
        let focus = self.time.ruler.clone();
        let looping = self.transport.looping;
        let beat = self.transport.beat;
        column()
            .w_full()
            .h(unit(RULER_HEIGHT))
            .flex_none()
            .text_xs()
            .child(
                div()
                    .relative()
                    .w_full()
                    .h_6()
                    .flex_none()
                    .bg(p.panel)
                    .text_color(p.secondary)
                    .border_b_1()
                    .border_color(p.hairline)
                    .overflow_hidden()
                    .children(marker_labels),
            )
            .child(
                div()
                    .id("timeline-ruler")
                    .test_support()
                    .relative()
                    .w_full()
                    .h_6()
                    .flex_none()
                    .bg(p.bg)
                    .text_color(p.secondary)
                    .track_focus(&self.time.ruler)
                    .key_context("FoilRuler")
                    .role(Role::Slider)
                    .aria_label(m::RULER)
                    .aria_description(m::RULER_SEEK)
                    .aria_value(format!("{beat:.2}"))
                    .on_action(cx.listener(|app, _: &SeekEarlier, _, cx| {
                        app.seek(snapped(app.transport.beat - SNAP), cx)
                    }))
                    .on_action(cx.listener(|app, _: &SeekLater, _, cx| {
                        app.seek(snapped(app.transport.beat + SNAP), cx)
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |app, event: &MouseDownEvent, window, cx| {
                            app.time.focus_ruler(window, cx);
                            let bounds = app.time.ruler_bounds.get();
                            let beat = axis
                                .for_bounds(bounds)
                                .beat_at((event.position.x - bounds.left()).into());
                            app.seek(snapped(beat), cx);
                        }),
                    )
                    .child(
                        canvas(
                            move |bounds, _, _| measured.set(bounds),
                            move |bounds, _, window, _| {
                                paint_grid(bounds, axis, looping, true, p, window);
                                let axis = axis.for_bounds(bounds);
                                if axis.contains(beat) {
                                    let h = f32::from(bounds.size.height);
                                    rect(window, bounds, axis.x(beat) - 3., h - 8., 7., 4., p.text);
                                    rect(window, bounds, axis.x(beat), h - 4., 1., 4., p.text);
                                }
                            },
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .font_family(MONO)
                            .children(numbers),
                    )
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| paint_focus(bounds, &focus, p, window),
                        )
                        .absolute()
                        .inset_0(),
                    ),
            )
            .into_any_element()
    }

    fn timeline_header(
        &self,
        width: f32,
        id: ChannelId,
        mark: Option<Row>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let track = self.time.tracks.get(&id).expect("connected source track");
        let selected = self.selected == id;
        let (color, _) = p.track(id);
        let name = button(timeline_id("header-name", id), id.name())
            .track_focus(&track.name_focus)
            .w_full()
            .justify_start()
            .font_weight(if selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .tooltip(id.name())
            .on_click(cx.listener(move |app, _, _, cx| {
                app.select_channel(id);
                cx.notify();
            }));
        let name = div()
            .id(timeline_id("header-nav", id))
            .flex_1()
            .min_w_0()
            .key_context("FoilTracks")
            .on_action(cx.listener(move |app, _: &TrackUp, window, cx| {
                app.move_track(id, TrackNav::Previous, window, cx)
            }))
            .on_action(cx.listener(move |app, _: &TrackDown, window, cx| {
                app.move_track(id, TrackNav::Next, window, cx)
            }))
            .on_action(cx.listener(move |app, _: &FirstTrack, window, cx| {
                app.move_track(id, TrackNav::First, window, cx)
            }))
            .on_action(cx.listener(move |app, _: &LastTrack, window, cx| {
                app.move_track(id, TrackNav::Last, window, cx)
            }))
            .on_action(cx.listener(move |app, _: &EditClip, _, cx| {
                app.select_channel(id);
                app.show_edit(cx);
            }))
            .child(name);
        let controls = row()
            .h_6()
            .flex_none()
            .child(
                button(timeline_id("header-arm", id), "R")
                    .disabled(true)
                    .accessibility_label(format!("{} · {id_name}", m::ARM, id_name = id.name()))
                    .tooltip(m::RECORD_UNAVAILABLE),
            )
            .child(
                button(timeline_id("header-monitor", id), "I")
                    .disabled(true)
                    .accessibility_label(format!("{} · {id_name}", m::MONITOR, id_name = id.name()))
                    .tooltip(m::MONITOR_UNAVAILABLE),
            )
            .child(self.channel_toggle("header", id, false, cx))
            .child(self.channel_toggle("header", id, true, cx));
        let source = self.session.channel(id);
        let source_name = if source.instrument.is_some() && mark.is_some() {
            "MIDI"
        } else {
            source.input()
        };
        let gain = self.timeline_gain(id, cx);
        let (top, bottom) = if width >= 184. {
            (
                controls.into_any_element(),
                row()
                    .h_6()
                    .flex_none()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(p.secondary)
                            .child(source_name),
                    )
                    .child(gain),
            )
        } else {
            (gain, controls)
        };
        let bottom = bottom.when_some(mark, |r, mark| {
            let label = if width < 160. {
                if mark.status == Status::Applied {
                    "✓".into()
                } else {
                    "Δ".into()
                }
            } else {
                m::review_value(mark, true)
            };
            let color = if mark.active { p.ink } else { p.secondary };
            r.child(
                div()
                    .id(timeline_id("header-review", id))
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .rounded_sm()
                    .truncate()
                    .text_center()
                    .text_xs()
                    .role(Role::Note)
                    .aria_label(m::review_description(mark))
                    .font_family(MONO)
                    .text_color(color)
                    .bg(p.panel)
                    .border_1()
                    .border_color(p.outline)
                    .when(mark.status == Status::Pending, |d| d.border_dashed())
                    .child(label),
            )
        });
        column()
            .id(timeline_id("timeline-header", id))
            .test_support()
            .flex_none()
            .w(unit(width))
            .h_full()
            .px_1()
            .justify_center()
            .overflow_hidden()
            .bg(if selected { p.selected } else { p.panel })
            .border_r_1()
            .border_color(p.hairline)
            .child(
                row()
                    .h_6()
                    .flex_none()
                    .child(
                        div()
                            .w(unit(3.))
                            .h(unit(12.))
                            .flex_none()
                            .rounded_sm()
                            .bg(color),
                    )
                    .child(name)
                    .child(top),
            )
            .child(bottom)
            .into_any_element()
    }

    fn timeline_gain(&self, id: ChannelId, cx: &mut Context<Self>) -> AnyElement {
        let gain = m::db(self.value(Param::Gain(id)));
        div()
            .id(timeline_id("header-gain", id))
            .test_support()
            .w(unit(48.))
            .flex_none()
            .font_family(MONO)
            .text_xs()
            .text_right()
            .text_color(palette(cx).secondary)
            .role(Role::Label)
            .aria_label(m::GAIN)
            .aria_value(gain)
            .child(
                self.readout(crate::adjustment::Site::Header, Param::Gain(id), cx)
                    .px_0()
                    .w_full(),
            )
            .into_any_element()
    }

    fn timeline_lane(
        &self,
        id: ChannelId,
        axis: TimeAxis,
        mark: Option<Row>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        div()
            .id(timeline_id("timeline-lane", id))
            .test_support()
            .relative()
            .min_w_0()
            .flex_1()
            .h_full()
            .overflow_hidden()
            .when(self.selected == id, |d| d.bg(p.selected.opacity(0.18)))
            .children(
                self.session
                    .clips()
                    .iter()
                    .filter(|clip| clip.channel == id && axis.intersects(clip.start, clip.end))
                    .map(|clip| self.timeline_clip(clip, axis, cx)),
            )
            .when_some(mark, |d, mark| d.children(review_range(mark, axis, p)))
            .into_any_element()
    }

    fn timeline_clip(&self, clip: &Rc<Clip>, axis: TimeAxis, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let (_, bed) = p.track(clip.channel);
        let id = clip.id;
        let selected = self.clip_id() == Some(id);
        let visible_start = clip.start.max(axis.first);
        let visible_end = clip.end.min(axis.last());
        let visible_span = visible_end - visible_start;
        let (left, width) = axis.interval(visible_start, visible_end);
        let material_left = relative(((clip.start - visible_start) / visible_span) as f32);
        let material_width = relative(((clip.end - clip.start) / visible_span) as f32);
        let clip_element_id = timeline_id("timeline-clip", id);
        let focus = self.time.clips[&id].clone();
        div()
            .id(clip_element_id.clone())
            .test_support()
            .accessibility_id(clip_element_id.clone())
            .group(clip_element_id.clone())
            .absolute()
            .left(left)
            .w(width)
            .top_1()
            .bottom_1()
            .rounded_sm()
            .overflow_hidden()
            .bg(bed)
            .role(Role::Button)
            .aria_label(clip.name)
            .aria_description(m::CLIP_EDIT)
            .aria_selected(selected)
            .track_focus(&focus)
            .key_context("FoilClip")
            .on_click(cx.listener(move |app, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    app.open_timeline_clip(id, cx);
                } else {
                    app.select_clip(id);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(move |app, _: &EditClip, _, cx| app.open_timeline_clip(id, cx)))
            .on_action(cx.listener(move |app, _: &ClipEarlier, window, cx| {
                app.move_clip(id, false, window, cx)
            }))
            .on_action(cx.listener(move |app, _: &ClipLater, window, cx| {
                app.move_clip(id, true, window, cx)
            }))
            .child(
                div()
                    .absolute()
                    .left(material_left)
                    .w(material_width)
                    .top_0()
                    .bottom_0()
                    .child(material(clip.clone(), self.value(clip.param()), false, cx))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded_sm()
                            .border_1()
                            .border_color(if selected { p.secondary } else { bed })
                            .group_hover(clip_element_id, move |s| s.border_color(p.text)),
                    ),
            )
            .child(
                row()
                    .absolute()
                    .left_0()
                    .top_0()
                    .right_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .min_w_0()
                            .px_1()
                            .bg(bed)
                            .text_xs()
                            .text_color(p.text)
                            .truncate()
                            .child(clip.name),
                    ),
            )
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| paint_focus(bounds, &focus, p, window),
                )
                .absolute()
                .inset_0(),
            )
            .into_any_element()
    }
}

fn timeline_id(prefix: &str, id: impl std::fmt::Debug) -> SharedString {
    format!("{prefix}-{id:?}").into()
}

fn review_range(mark: Row, axis: TimeAxis, p: Palette) -> Option<AnyElement> {
    let range = if mark.status == Status::Applied {
        mark.working?
    } else {
        mark.proposed
    };
    if !axis.intersects(range.start, range.end) {
        return None;
    }
    let (left, width) = axis.interval(range.start, range.end);
    let range_span = range.end - range.start;
    let visible_start = range.start.max(axis.first);
    let visible_end = range.end.min(axis.last());
    let label_left = relative(((visible_start - range.start) / range_span) as f32);
    let label_width = relative(((visible_end - visible_start) / range_span) as f32);
    let color = if mark.active { p.ink } else { p.secondary };
    let label = match m::review_block(mark) {
        Some(reason) => format!("{} · {reason}", m::review_value(mark, false)),
        None => m::review_value(mark, false),
    };
    Some(
        div()
            .id(timeline_id("timeline-review", mark.id))
            .test_support()
            .absolute()
            .left(left)
            .w(width)
            .top_2()
            .bottom_2()
            .role(Role::Note)
            .aria_label(m::review_description(mark))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_1()
                    .right_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(color)
                    .when(mark.status == Status::Pending, |d| d.border_dashed()),
            )
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left(label_left)
                    .w(label_width)
                    .overflow_hidden()
                    .px_2()
                    .child(
                        div().flex().justify_end().overflow_hidden().child(
                            div()
                                .rounded_sm()
                                .px_1()
                                .truncate()
                                .text_xs()
                                .font_family(MONO)
                                .bg(p.panel)
                                .text_color(color)
                                .child(label),
                        ),
                    ),
            )
            .into_any_element(),
    )
}

fn paint_focus(bounds: Bounds<Pixels>, focus: &FocusHandle, p: Palette, window: &mut Window) {
    if focus.is_focused(window) && window.last_input_was_keyboard() {
        let width = window.rem_size() / 8.;
        window.paint_quad(quad(
            bounds,
            px(0.),
            transparent_black(),
            width,
            p.accent,
            BorderStyle::Solid,
        ));
    }
}

fn rect(window: &mut Window, bounds: Bounds<Pixels>, x: f32, y: f32, w: f32, h: f32, color: Hsla) {
    if w > 0. && h > 0. {
        window.paint_quad(fill(
            Bounds::new(bounds.origin + point(px(x), px(y)), size(px(w), px(h))),
            color,
        ));
    }
}

fn paint_grid(
    bounds: Bounds<Pixels>,
    axis: TimeAxis,
    looping: bool,
    ruler: bool,
    p: Palette,
    window: &mut Window,
) {
    let axis = axis.for_bounds(bounds);
    let h = f32::from(bounds.size.height);
    if looping && axis.intersects(RANGE.start, RANGE.end) {
        let start = axis.x(RANGE.start.max(axis.first));
        let end = axis.x(RANGE.end.min(axis.last()));
        rect(
            window,
            bounds,
            start,
            0.,
            end - start,
            h,
            p.selected.opacity(if ruler { 0.75 } else { 0.35 }),
        );
        if ruler {
            for (boundary, inset) in [(RANGE.start, 0.), (RANGE.end, -4.)] {
                let x = axis.x(boundary);
                if (0. ..=axis.width).contains(&x) {
                    rect(window, bounds, x + inset, 0., 4., 1., p.secondary);
                    rect(
                        window,
                        bounds,
                        (x + inset.signum()).min(axis.width - 1.),
                        0.,
                        1.,
                        h,
                        p.secondary,
                    );
                }
            }
        }
    }
    for beat in axis.first.ceil() as i32..axis.last().ceil() as i32 {
        let bar = beat % BEATS_PER_BAR as i32 == 0;
        let len = if ruler { if bar { 8. } else { 4. } } else { h };
        let color = if bar {
            if ruler { p.secondary } else { p.hairline }
        } else if ruler {
            p.faint
        } else {
            p.hairline.opacity(0.52)
        };
        rect(
            window,
            bounds,
            axis.x(f64::from(beat)),
            h - len,
            1.,
            len,
            color,
        );
    }
    if ruler {
        rect(window, bounds, 0., h - 1., axis.width, 1., p.hairline);
    }
}

fn overview_detail(session: &Session, channel: ChannelId) -> Vec<(f64, f64)> {
    let mut spans: Vec<(f64, f64)> = Vec::new();
    // At overview scale a sixteenth-note gap is too small to read. Preserve
    // longer breaths and entrances without drawing every individual sample.
    let mut add = |start: f64, end: f64| {
        if let Some(last) = spans.last_mut().filter(|last| start <= last.1 + SNAP) {
            last.1 = last.1.max(end);
        } else {
            spans.push((start, end));
        }
    };
    for clip in session
        .clips()
        .iter()
        .filter(|clip| clip.channel == channel)
    {
        match &clip.material {
            Material::Audio(peaks) => {
                let bin = (clip.end - clip.start) / peaks.len() as f64;
                let mut onset = None;
                let active = peaks.iter().map(|&(low, high)| low != 0. || high != 0.);
                for (ix, active) in active.chain(std::iter::once(false)).enumerate() {
                    if active {
                        onset.get_or_insert(ix);
                    } else if let Some(start) = onset.take() {
                        add(
                            clip.start + bin * start as f64,
                            clip.start + bin * ix as f64,
                        );
                    }
                }
            }
            Material::Midi(notes) => {
                for note in notes {
                    add(note.start, note.start + note.duration);
                }
            }
        }
    }
    spans
}

fn paint_overview(app: &FoilApp, bounds: Bounds<Pixels>, p: Palette, window: &mut Window) {
    let axis = TimeAxis::new(0., SONG_END, bounds.size.width.into());
    let h = f32::from(bounds.size.height);
    let lanes = app.session.channels().iter().filter(|c| c.id.is_source());
    let lane_h = (h - 4.) / lanes.clone().count() as f32;
    for (ix, channel) in lanes.enumerate() {
        let y = 2. + ix as f32 * lane_h;
        let detailed = &app.time.tracks[&channel.id].overview_detail;
        for &(first, end) in detailed.iter().chain(&channel.overview) {
            rect(
                window,
                bounds,
                axis.x(first),
                y,
                axis.x(end) - axis.x(first),
                (lane_h - 1.).max(1.),
                p.secondary.opacity(0.5),
            );
        }
    }
    let view = app.time.viewport;
    let start = axis.x(view.first);
    let end = axis.x(view.first + view.span);
    window.paint_quad(outline(
        Bounds::new(
            bounds.origin + point(px(start), px(1.)),
            size(px(end - start), px(h - 2.)),
        ),
        p.text,
        BorderStyle::Solid,
    ));
    if !view.axis(1.).contains(app.transport.beat) {
        rect(
            window,
            bounds,
            axis.x(app.transport.beat).min(axis.width - 1.),
            0.,
            1.,
            h,
            p.text,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{DETAIL_END, TimeAxis, Viewport, snapped};

    #[test]
    fn loop_and_playhead_share_the_axis_at_both_opening_sizes() {
        for (wide, width, loop_start, loop_end, head) in [
            (false, 560., 140., 420., 175.),
            (true, 1088., 272., 544., 306.),
        ] {
            let axis = Viewport::new(wide).axis(width);
            assert_eq!(axis.x(16.), loop_start);
            assert_eq!(axis.x(32.), loop_end);
            assert_eq!(axis.x(18.), head);
            assert_eq!(axis.beat_at(head), 18.);
        }
    }

    #[test]
    fn inverse_preserves_fractional_picks_even_with_a_panned_view() {
        let axis = TimeAxis::new(7.375, 32., 555.);
        for beat in [7.375, 15.75, 16., 31.75, 32., 39.375] {
            assert!((axis.beat_at(axis.x(beat)) - beat).abs() < 0.000_01);
        }
        assert_eq!(snapped(axis.beat_at(axis.x(31.88))), 32.);
        assert_eq!(snapped(-1.), 0.);
        assert_eq!(snapped(DETAIL_END + 1.), DETAIL_END);
    }

    #[test]
    fn manual_pan_is_bounded_and_not_reset_by_resize() {
        let mut view = Viewport::new(false);
        view.resize(true);
        assert_eq!(view, Viewport::new(true));
        view.resize(false);
        view.pan(250.);
        assert_eq!(view.first + view.span, DETAIL_END);
        view.resize(true);
        assert_eq!(view.span, 32.);
        assert_eq!(view.first, 32.);
        view.locate(16., 32.);
        assert!(view.first <= 16. && view.first + view.span >= 32.);
        view.pan(-40.);
        assert_eq!(view.first, 0.);
    }
}
