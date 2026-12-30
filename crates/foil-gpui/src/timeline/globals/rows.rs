use super::actions::TempoShape;
use super::*;
use crate::{
    layout::{GLOBAL_ROW_HEIGHT, GLOBAL_TEMPO_HEIGHT, GLOBAL_TEMPO_MIN_HEIGHT},
    messages::transport::{musical_position, tempo_value},
    theme::numeric_font,
};
use gpui_kit::assets::IconName;

/// Narrowest distance between drawn points. Closer points stay reachable by keyboard.
const POINT_SPACING: f32 = 6.;
const POINT_SIZE: f32 = 12.;
const DOT_SIZE: f32 = 8.;
/// Room a tempo point needs before its value is written beside it.
const TEMPO_LABEL_SPACING: f32 = 48.;
const SIGNATURE_WIDTH: f32 = 36.;
const MARKER_MAX_WIDTH: f32 = 160.;
/// Narrowest track header with a toggle per lane and every marker command.
const WIDE_HEADER: f32 = 208.;

/// The tempo value area keeps a twelfth of its height free above and below.
fn tempo_inset(height: Pixels) -> Pixels {
    height / 12.
}

/// Vertical position of `bpm` from the top of the lane; values outside `range` sit on its edge.
pub(crate) fn tempo_y(bpm: f64, (min, max): (u16, u16), height: Pixels) -> Pixels {
    let inset = tempo_inset(height);
    let fraction = (f64::from(max) - bpm) / f64::from(max - min);
    inset + (height - inset * 2.) * fraction.clamp(0., 1.) as f32
}

pub(crate) fn tempo_at_y(y: Pixels, (min, max): (u16, u16), height: Pixels) -> f64 {
    let inset = tempo_inset(height);
    let fraction = f32::from(y - inset) / f32::from(height - inset * 2.).max(1.);
    f64::from(max) - f64::from(fraction.clamp(0., 1.)) * f64::from(max - min)
}

/// The song as the lanes show it: the drag draft where one is open.
struct Shown {
    map: TempoMap,
    markers: MarkerTrack,
}

impl Shown {
    fn marker_beat(&self, marker: &Marker) -> f64 {
        match self.markers.base() {
            MarkerBase::Musical => marker.at() as f64 / MIDI_PPQ as f64,
            MarkerBase::Seconds => self.map.beat_at(Time::from_ticks(marker.at())),
        }
    }

    fn position(&self, beat: f64) -> String {
        musical_position(&self.map, beat).unwrap_or_default()
    }

    /// Value and position of `key`.
    fn describe(&self, key: Key, cx: &App) -> Option<(String, String)> {
        let ppq = MIDI_PPQ as f64;
        match key {
            Key::Tempo(pulse) => {
                let points = self.map.points();
                let index = points
                    .binary_search_by_key(&pulse, |point| point.pulse())
                    .ok()?;
                Some((
                    format!(
                        "{} {}",
                        tempo_value(points[index].rate().bpm()),
                        g::BPM.text(cx)
                    ),
                    self.position(pulse as f64 / ppq),
                ))
            }
            Key::Signature(bar) => {
                let meters = self.map.meters();
                let meter = meters[meters
                    .binary_search_by_key(&bar, |meter| meter.bar())
                    .ok()?];
                Some((
                    format!("{}/{}", meter.numerator(), meter.denominator()),
                    self.position(self.map.bar_start(bar).ok()? as f64 / ppq),
                ))
            }
            Key::Marker(id) => {
                let marker = self.markers.items().iter().find(|m| m.id() == id)?;
                Some(self.describe_marker(marker))
            }
        }
    }

    /// Name and position. Loops over the markers pass each one instead of looking it up.
    fn describe_marker(&self, marker: &Marker) -> (String, String) {
        let position = match self.markers.base() {
            MarkerBase::Musical => self.position(self.marker_beat(marker)),
            MarkerBase::Seconds => elapsed_time(Duration::from_secs_f64(
                Time::from_ticks(marker.at()).seconds(),
            )),
        };
        (marker.name().to_owned(), position)
    }
}

/// A menu command that runs on the owner once the menu has closed.
fn command(
    label: impl Into<SharedString>,
    view: &WeakEntity<FoilApp>,
    run: impl Fn(&mut FoilApp, &mut Window, &mut Context<FoilApp>) + 'static,
) -> PopupMenuItem {
    let view = view.clone();
    let run = Rc::new(run);
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        let view = view.clone();
        let run = run.clone();
        window.defer(cx, move |window, cx| {
            view.update(cx, |app, cx| run(app, window, cx)).ok();
        });
    })
}

fn icon_button(id: &'static str, icon: IconName, label: &'static str) -> Button {
    button(id, "")
        .icon(icon)
        .tab_stop(true)
        .tooltip(label)
        .accessibility_label(label)
}

/// A point's hit area and identity; pressing it starts the pointer gesture on `key`.
fn point_target(
    id: impl Into<ElementId>,
    key: Key,
    (value, position): (String, String),
    selected: bool,
    hit: Rc<Cell<Option<Key>>>,
    cx: &mut Context<FoilApp>,
) -> Stateful<Div> {
    let label = SharedString::from(format!("{value} · {position}"));
    let tooltip = label.clone();
    div()
        .id(id)
        .absolute()
        .role(Role::Button)
        .aria_label(label)
        .aria_selected(selected)
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |app, event: &MouseDownEvent, window, cx| {
                app.time.globals.focus(key.lane()).focus(window, cx);
                app.global_down(key.lane(), Some(key), false, event, window, cx);
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |app, _: &MouseDownEvent, window, cx| {
                hit.set(Some(key));
                app.select_global(key, window, cx);
            }),
        )
}

/// The polyline the clock follows: linear pieces in quarters, with a step at each jump.
fn paint_tempo_curve(
    bounds: Bounds<Pixels>,
    axis: &TimeAxis,
    map: &TempoMap,
    range: (u16, u16),
    color: Hsla,
    window: &mut Window,
) {
    let height = bounds.size.height;
    let vertex =
        |beat: f64, bpm: f64| bounds.origin + point(px(axis.x(beat)), tempo_y(bpm, range, height));
    let mut path = PathBuilder::stroke(px(1.5));
    let mut last: Option<gpui_kit::Point<Pixels>> = None;
    let mut line = |to: gpui_kit::Point<Pixels>| match last {
        None => {
            path.move_to(to);
            last = Some(to);
        }
        // Zoomed out, many pieces fall within one pixel.
        Some(from) if (to.x - from.x).abs() >= px(0.5) || (to.y - from.y).abs() >= px(1.) => {
            path.line_to(to);
            last = Some(to);
        }
        Some(_) => {}
    };
    let (first, end) = (axis.first(), axis.last());
    let mut pieces = map.linear_segments().peekable();
    while let Some((beat, _, bpm, slope)) = pieces.next() {
        if beat >= end {
            break;
        }
        let until = pieces.peek().map_or(end, |next| next.0.min(end));
        if until <= first {
            continue;
        }
        let from = beat.max(first);
        // On a time axis a ramp in quarters is a curve on screen.
        let steps = if axis.scale() == AxisScale::Time && slope != 0. {
            ((axis.x(until) - axis.x(from)) / 4.).ceil().max(1.) as u32
        } else {
            1
        };
        for step in 0..=steps {
            let q = from + (until - from) * f64::from(step) / f64::from(steps);
            line(vertex(q, bpm + slope * (q - beat)));
        }
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

impl FoilApp {
    pub(crate) fn global_controls(
        &self,
        l: Layout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let demo = self.session.is_demo();
        if l.header >= WIDE_HEADER {
            return row()
                .flex_none()
                .children(Lane::ALL.map(|lane| {
                    let (id, icon) = match lane {
                        Lane::Markers => ("global-toggle-markers", IconName::Bookmark),
                        Lane::Signature => ("global-toggle-signature", IconName::Hash),
                        Lane::Tempo => ("global-toggle-tempo", IconName::Gauge),
                    };
                    let open = self.time.globals.visible(lane);
                    icon_button(id, icon, lane.label().text(cx))
                        .toggled(open)
                        .selected(open)
                        .disabled(demo)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            app.toggle_global(lane, window, cx);
                        }))
                }))
                .into_any_element();
        }
        let trigger = window
            .use_keyed_state("global-tracks-focus", cx, |_, cx| {
                cx.focus_handle().tab_stop(true)
            })
            .read(cx)
            .clone();
        let view = cx.weak_entity();
        icon_button("global-tracks", IconName::List, g::GLOBAL_TRACKS.text(cx))
            .track_focus(&trigger)
            .disabled(demo)
            .dropdown_menu(move |menu, _, cx| {
                let Some(app) = view.upgrade() else {
                    return menu;
                };
                let visible = app.read(cx).time.globals.visible;
                Lane::ALL
                    .into_iter()
                    .fold(menu.action_context(trigger.clone()), |menu, lane| {
                        menu.item(
                            command(lane.label().text(cx), &view, move |app, window, cx| {
                                app.toggle_global(lane, window, cx);
                            })
                            .checked(visible[lane.index()]),
                        )
                    })
            })
            .into_any_element()
    }

    /// The open global tracks as one strip of `l.globals` that scrolls on its own.
    pub(crate) fn global_rows(
        &self,
        l: Layout,
        axis: &TimeAxis,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let globals = &self.time.globals;
        let lanes: Vec<Lane> = Lane::ALL
            .into_iter()
            .filter(|&lane| globals.visible(lane))
            .collect();
        if lanes.is_empty() || l.globals <= 0. {
            return None;
        }
        let drag = globals.drag.as_ref();
        let shown = Shown {
            map: drag
                .and_then(Drag::preview_map)
                .unwrap_or(self.session.tempo())
                .clone(),
            markers: drag
                .and_then(Drag::preview_markers)
                .unwrap_or(self.session.markers())
                .clone(),
        };
        // A tempo draft moves seconds, but the drag keeps the axis it started on.
        let others = lanes.iter().filter(|&&lane| lane != Lane::Tempo).count();
        let tempo_height = (l.globals - others as f32 * GLOBAL_ROW_HEIGHT)
            .clamp(GLOBAL_TEMPO_MIN_HEIGHT, GLOBAL_TEMPO_HEIGHT);
        let rows: Vec<AnyElement> = lanes
            .iter()
            .map(|&lane| {
                let height = if lane == Lane::Tempo {
                    tempo_height
                } else {
                    GLOBAL_ROW_HEIGHT
                };
                self.global_row(l, axis, &shown, (lane, height), window, cx)
            })
            .collect();
        let monitor = self.global_monitor(&lanes, window, cx);
        Some(
            column()
                .id("global-rows")
                .test_support()
                .flex_none()
                .w(unit(l.header + l.timeline + LANE_SCROLL_WIDTH))
                .h(unit(l.globals))
                .overflow_x_hidden()
                .overflow_y_scroll()
                .track_scroll(&self.time.globals.scroll)
                .children(rows)
                // After the rows, so their indices stay the scroll items.
                .child(monitor)
                .into_any_element(),
        )
    }

    /// Watches the drag, and reveals the lane keyboard focus moves to without holding
    /// the scroll there.
    fn global_monitor(
        &self,
        lanes: &[Lane],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let handles: Vec<FocusHandle> = lanes
            .iter()
            .map(|&lane| self.time.globals.focus(lane).clone())
            .collect();
        let scroll = self.time.globals.scroll.clone();
        let previous = window
            .use_keyed_state("global-rows-reveal", cx, |_, _| {
                Rc::new(Cell::new(None::<usize>))
            })
            .read(cx)
            .clone();
        let app = cx.weak_entity();
        canvas(
            |_, _, _| {},
            move |_, _, window, cx| {
                FoilApp::monitor_global_drag(window, app.clone(), cx);
                let current = handles
                    .iter()
                    .position(|focus| focus.contains_focused(window, cx));
                if previous.replace(current) != current
                    && let Some(index) = current
                {
                    // The rows are measured now; the next layout uses the new offset.
                    window.defer(cx, move |window, _| {
                        scroll.scroll_to_item(index);
                        window.refresh();
                    });
                }
            },
        )
        .absolute()
        .size_0()
    }

    fn global_row(
        &self,
        l: Layout,
        axis: &TimeAxis,
        shown: &Shown,
        (lane, height): (Lane, f32),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        row()
            .items_stretch()
            .flex_none()
            .w_full()
            .h(unit(height))
            .child(self.global_header(l, lane, cx))
            .child(self.global_lane(axis, shown, lane, height, window, cx))
            .child(
                div()
                    .w(unit(LANE_SCROLL_WIDTH))
                    .flex_none()
                    .bg(p.arrange_strip)
                    .border_l_1()
                    .border_b_1()
                    .border_color(p.arrange_strip_divider),
            )
            .into_any_element()
    }

    fn global_header(&self, l: Layout, lane: Lane, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let demo = self.session.is_demo();
        let wide = l.header >= WIDE_HEADER;
        let add = |id| {
            icon_button(id, IconName::Plus, g::ADD.text(cx))
                .disabled(demo)
                .on_click(cx.listener(move |app, _, window, cx| {
                    app.add_global(lane, window, cx);
                }))
        };
        let seek = |id, icon, label: &'static str, later| {
            icon_button(id, icon, label).on_click(cx.listener(move |app, _, window, cx| {
                app.seek_marker(later, window, cx);
            }))
        };
        let buttons = match lane {
            Lane::Markers => {
                let seconds = self.session.markers().base() == MarkerBase::Seconds;
                let base = if seconds { g::SECONDS } else { g::MUSICAL };
                row()
                    .flex_none()
                    .when(wide, |d| {
                        d.child(seek(
                            "marker-previous",
                            IconName::ChevronLeft,
                            g::PREVIOUS.text(cx),
                            false,
                        ))
                        .child(seek(
                            "marker-next",
                            IconName::ChevronRight,
                            g::NEXT.text(cx),
                            true,
                        ))
                        .child(
                            icon_button("marker-base", IconName::Clock, base.text(cx))
                                .toggled(seconds)
                                .selected(seconds)
                                .disabled(demo)
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.toggle_marker_base(window, cx);
                                })),
                        )
                    })
                    .child(self.marker_list(cx))
                    .child(add("marker-add"))
            }
            Lane::Signature => row().flex_none().child(add("signature-add")),
            Lane::Tempo => {
                let (min, max) = self.session.tempo_view();
                let range = button("tempo-range", format!("{min}–{max}"))
                    .tab_stop(true)
                    .font(numeric_font())
                    .tooltip(g::TEMPO_RANGE.text(cx))
                    .accessibility_label(format!("{} {min}–{max}", g::TEMPO_RANGE.text(cx)))
                    .disabled(demo)
                    .on_click(cx.listener(|app, _, window, cx| {
                        if app.global_allowed(cx) {
                            app.open_global_form(GlobalDialog::Range, window, cx);
                        }
                    }));
                row().flex_none().child(range).child(add("tempo-add"))
            }
        };
        let id = match lane {
            Lane::Markers => "marker-header",
            Lane::Signature => "signature-header",
            Lane::Tempo => "tempo-header",
        };
        let title = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .child(lane.label().text(cx));
        let content = if lane == Lane::Tempo {
            column()
                .justify_center()
                .child(row().child(title))
                .child(row().justify_end().child(buttons))
        } else {
            row().child(title).child(buttons)
        };
        content
            .id(id)
            .test_support()
            .w(unit(l.header))
            .h_full()
            .flex_none()
            .overflow_hidden()
            .px_1()
            .bg(p.track_header)
            .border_r_1()
            .border_b_1()
            .border_color(p.hairline)
            .text_size(CAPTION_SIZE)
            .text_color(p.secondary)
            .into_any_element()
    }

    /// Every marker by name and position; choosing one selects it and seeks there.
    fn marker_list(&self, cx: &Context<Self>) -> AnyElement {
        let view = cx.weak_entity();
        icon_button("marker-list", IconName::List, g::MARKERS.text(cx))
            .disabled(self.session.is_demo())
            .dropdown_menu(move |menu, _, cx| {
                let Some(app) = view.upgrade() else {
                    return menu;
                };
                let app = app.read(cx);
                let base = app.session.markers().base();
                let selected = app.time.globals.selected(Lane::Markers);
                let shown = Shown {
                    map: app.session.tempo().clone(),
                    markers: app.session.markers().clone(),
                };
                let mut menu = menu
                    .item(command(g::PREVIOUS.text(cx), &view, |app, window, cx| {
                        app.seek_marker(false, window, cx);
                    }))
                    .item(command(g::NEXT.text(cx), &view, |app, window, cx| {
                        app.seek_marker(true, window, cx);
                    }))
                    .separator();
                for (label, this) in [
                    (g::MUSICAL, MarkerBase::Musical),
                    (g::SECONDS, MarkerBase::Seconds),
                ] {
                    menu = menu.item(
                        command(label.text(cx), &view, move |app, window, cx| {
                            if app.session.markers().base() != this {
                                app.toggle_marker_base(window, cx);
                            }
                        })
                        .checked(base == this),
                    );
                }
                if !shown.markers.items().is_empty() {
                    menu = menu.separator();
                }
                for marker in shown.markers.items() {
                    let key = Key::Marker(marker.id());
                    let (name, position) = shown.describe_marker(marker);
                    menu = menu.item(
                        command(
                            format!("{name} · {position}"),
                            &view,
                            move |app, window, cx| {
                                if let Some(beat) = key.beat(&app.session) {
                                    app.seek(beat, cx);
                                    app.select_global(key, window, cx);
                                }
                            },
                        )
                        .checked(selected == Some(key)),
                    );
                }
                menu.scrollable(true)
            })
            .into_any_element()
    }

    fn global_lane(
        &self,
        axis: &TimeAxis,
        shown: &Shown,
        lane: Lane,
        height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let selected = self
            .time
            .globals
            .drag
            .as_ref()
            .and_then(Drag::selection)
            .filter(|key| key.lane() == lane)
            .or_else(|| self.time.globals.selected(lane));
        let readout = selected
            .and_then(|key| shown.describe(key, cx))
            .map(|(value, position)| SharedString::from(format!("{value} · {position}")));
        // A bar-line drag reads out its target instead, against the song before the drag.
        let fit = self
            .time
            .globals
            .drag
            .as_ref()
            .and_then(|drag| drag.bar_fit_preview(lane, self.session.tempo()));
        let fit_readout =
            fit.map(|fit| {
                let tempo = match fit.bpm {
                    Some(bpm) => format!("{} {}", tempo_value(bpm), g::BPM.text(cx)),
                    None => g::INVALID_BAR_TIME.text(cx).to_string(),
                };
                let value = SharedString::from(format!(
                    "{} {} · {:.3} s · {tempo}",
                    g::BAR.text(cx),
                    fit.bar,
                    fit.to.seconds(),
                ));
                let warning = self
                    .bar_fit_reference_moves()
                    .then(|| g::REFERENCE_FIXED.text(cx));
                let label = match warning {
                    Some(warning) => format!("{value} · {warning}"),
                    None => value.to_string(),
                };
                row()
                    .id("global-bar-fit")
                    .test_support()
                    .absolute()
                    .top_0()
                    .right_1()
                    .max_w_full()
                    .gap_2()
                    .px_1()
                    .rounded_sm()
                    .bg(p.panel)
                    .font(numeric_font())
                    .text_size(CAPTION_SIZE)
                    .text_color(p.text)
                    .role(Role::Label)
                    .aria_label(label)
                    .child(div().min_w_0().truncate().child(value))
                    .children(warning.map(|warning| {
                        div().min_w_0().truncate().text_color(p.warn).child(warning)
                    }))
            });
        let readout = readout.filter(|_| fit_readout.is_none());
        // The point under the last right click; the keyboard menu uses the selection instead.
        let hit = window
            .use_keyed_state(("global-menu-hit", lane.index()), cx, |_, _| {
                Rc::new(Cell::new(None::<Key>))
            })
            .read(cx)
            .clone();
        let points = match lane {
            Lane::Markers => self.marker_points(axis, shown, selected, &hit, cx),
            Lane::Signature => self.signature_points(axis, shown, selected, &hit, cx),
            Lane::Tempo => self.tempo_points(axis, shown, selected, height, &hit, cx),
        };
        let focus = self.time.globals.focus(lane).clone();
        let measured = self.time.globals.bounds[lane.index()].clone();
        let painted_axis = axis.clone();
        // Draft values, positioned on the axis every other row uses.
        let painted_map = (lane == Lane::Tempo).then(|| shown.map.clone());
        let range = self.session.tempo_view();
        let playing_at = self.transport.beat;
        let painted_focus = focus.clone();
        let backdrop = canvas(
            move |bounds, _, _| measured.set(bounds),
            move |bounds, _, window, _| {
                let axis = painted_axis.for_bounds(bounds);
                let height = bounds.size.height.into();
                for beat in axis.beat_ticks(12.) {
                    rect(window, bounds, axis.x(beat), 0., 1., height, p.grid_beat);
                }
                for beat in axis.bar_ticks(GRID_BAR_MIN) {
                    rect(window, bounds, axis.x(beat), 0., 1., height, p.grid_bar);
                }
                if let Some(map) = &painted_map {
                    paint_tempo_curve(bounds, &axis, map, range, p.secondary, window);
                }
                if axis.contains(playing_at) {
                    rect(
                        window,
                        bounds,
                        axis.x(playing_at),
                        0.,
                        1.,
                        height,
                        p.playhead,
                    );
                }
                paint_focus(bounds, &painted_focus, p, window);
            },
        );
        let (id, name) = match lane {
            Lane::Markers => ("marker-lane", g::MARKERS),
            Lane::Signature => ("signature-lane", g::SIGNATURE),
            Lane::Tempo => ("tempo-lane", g::TEMPO),
        };
        let view = cx.weak_entity();
        let menu_focus = focus.clone();
        let menu_hit = hit.clone();
        div()
            .id(id)
            .test_support()
            .relative()
            .w(unit(axis.width()))
            .h_full()
            .flex_none()
            .overflow_hidden()
            .key_context("FoilGlobalTrack")
            .track_focus(&focus)
            .role(Role::Group)
            .aria_label(name.text(cx))
            .when_some(readout.clone(), |d, value| d.aria_value(value))
            .capture_any_mouse_down(move |event, _, _| {
                if event.button == MouseButton::Right {
                    hit.set(None);
                }
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |app, event: &MouseDownEvent, window, cx| {
                    app.time.globals.focus(lane).focus(window, cx);
                    app.global_down(lane, None, false, event, window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_modifiers_changed(cx.listener(|app, event: &ModifiersChangedEvent, _, cx| {
                app.global_modifiers(event.modifiers, cx);
            }))
            .child(backdrop.absolute().inset_0())
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .border_b_1()
                    .border_color(p.hairline),
            )
            .children(points)
            .children(readout.map(|value| {
                div()
                    .id(("global-selection", lane.index()))
                    .test_support()
                    .absolute()
                    .top_0()
                    .right_1()
                    .max_w_full()
                    .px_1()
                    .truncate()
                    .rounded_sm()
                    .bg(p.panel)
                    .font(numeric_font())
                    .text_size(CAPTION_SIZE)
                    .text_color(p.text)
                    .role(Role::Label)
                    .aria_label(value.clone())
                    .child(value)
            }))
            .children(fit_readout)
            .context_menu(move |menu, window, cx| {
                let Some(app) = view.upgrade() else {
                    return menu;
                };
                let target = if window.last_input_was_keyboard() {
                    app.read(cx).time.globals.selected(lane)
                } else {
                    menu_hit.get()
                };
                app.read(cx).global_menu(
                    menu.action_context(menu_focus.clone())
                        .accessibility_label(name.text(cx)),
                    lane,
                    target,
                    &view,
                    cx,
                )
            })
            .into_any_element()
    }

    fn tempo_points(
        &self,
        axis: &TimeAxis,
        shown: &Shown,
        selected: Option<Key>,
        height: f32,
        hit: &Rc<Cell<Option<Key>>>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let p = palette(cx);
        let range = self.session.tempo_view();
        let ppq = MIDI_PPQ as f64;
        let points = shown.map.points();
        let x_of = |pulse: u64| axis.x(pulse as f64 / ppq);
        // Lane heights are logical units, and the mapping is proportional.
        let y_of = |bpm: f64| f32::from(tempo_y(bpm, range, px(height)));
        let first = points.partition_point(|point| (point.pulse() as f64) < axis.first() * ppq);
        let end = points.partition_point(|point| (point.pulse() as f64) <= axis.last() * ppq);
        let mut drawn: Vec<usize> = Vec::new();
        let mut last_x = f32::NEG_INFINITY;
        for (index, point) in points.iter().enumerate().take(end).skip(first) {
            let x = x_of(point.pulse());
            if x - last_x >= POINT_SPACING || selected == Some(Key::Tempo(point.pulse())) {
                drawn.push(index);
                last_x = x;
            }
        }
        let mut elements = Vec::with_capacity(drawn.len() + 1);
        for (slot, &index) in drawn.iter().enumerate() {
            let point = points[index];
            let key = Key::Tempo(point.pulse());
            let Some(description) = shown.describe(key, cx) else {
                continue;
            };
            let bpm = point.rate().bpm();
            let (x, y) = (x_of(point.pulse()), y_of(bpm));
            let chosen = selected == Some(key);
            let outside = bpm < f64::from(range.0) || bpm > f64::from(range.1);
            let room = drawn
                .get(slot + 1)
                .map_or(f32::INFINITY, |&next| x_of(points[next].pulse()) - x);
            let label =
                (chosen || outside || room >= TEMPO_LABEL_SPACING).then(|| tempo_value(bpm));
            let edge = if outside {
                p.warn
            } else if chosen {
                p.accent
            } else {
                p.secondary
            };
            elements.push(
                point_target(
                    ("tempo-point", point.pulse()),
                    key,
                    description,
                    chosen,
                    hit.clone(),
                    cx,
                )
                .test_support()
                .left(unit(x - POINT_SIZE / 2.))
                .top(unit(y - POINT_SIZE / 2.))
                .size(unit(POINT_SIZE))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .hover(move |d| d.bg(p.hover))
                .child(
                    div()
                        .size(unit(DOT_SIZE))
                        .rounded_full()
                        .border_2()
                        .border_color(edge)
                        .bg(if chosen { p.text } else { p.lane }),
                )
                .into_any_element(),
            );
            if let Some(label) = label {
                // Above the point, or below it near the top edge.
                let top = if y > height / 2. { y - 18. } else { y + 4. };
                elements.push(
                    div()
                        .absolute()
                        .left(unit(x + POINT_SIZE / 2.))
                        .top(unit(top))
                        .font(numeric_font())
                        .text_size(CAPTION_SIZE)
                        .text_color(if outside { p.warn } else { p.text })
                        .child(label)
                        .into_any_element(),
                );
            }
        }
        if let Some(Key::Tempo(pulse)) = selected
            && let Ok(index) = points.binary_search_by_key(&pulse, |point| point.pulse())
            && let Some(next) = points.get(index + 1)
            && points[index].transition() != Transition::Hold
        {
            let middle = pulse + (next.pulse() - pulse) / 2;
            let bpm = shown.map.bpm_at_pulse(middle);
            elements.push(
                div()
                    .id("tempo-handle")
                    .test_support()
                    .absolute()
                    .left(unit(x_of(middle) - POINT_SIZE / 2.))
                    .top(unit(y_of(bpm) - POINT_SIZE / 2.))
                    .size(unit(POINT_SIZE))
                    .flex()
                    .items_center()
                    .justify_center()
                    .role(Role::Button)
                    .aria_label(g::BEND.text(cx))
                    .tooltip(|window, cx| Tooltip::new(g::BEND.text(cx)).build(window, cx))
                    .hover(move |d| d.bg(p.hover))
                    .child(
                        div()
                            .size(unit(DOT_SIZE))
                            .border_1()
                            .border_color(p.accent)
                            .bg(p.panel),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |app, event: &MouseDownEvent, window, cx| {
                            app.time.globals.focus(Lane::Tempo).focus(window, cx);
                            app.global_down(
                                Lane::Tempo,
                                Some(Key::Tempo(pulse)),
                                true,
                                event,
                                window,
                                cx,
                            );
                            cx.stop_propagation();
                        }),
                    )
                    .into_any_element(),
            );
        }
        elements
    }

    fn signature_points(
        &self,
        axis: &TimeAxis,
        shown: &Shown,
        selected: Option<Key>,
        hit: &Rc<Cell<Option<Key>>>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let p = palette(cx);
        let ppq = MIDI_PPQ as f64;
        let map = &shown.map;
        let meters = map.meters();
        let first_bar = map.position((axis.first() * ppq) as u64).bar();
        // The first change is at bar 1, so one always precedes the view.
        let first = meters
            .partition_point(|meter| meter.bar() <= first_bar)
            .saturating_sub(1);
        let mut elements = Vec::new();
        let mut free_from = f32::NEG_INFINITY;
        for meter in &meters[first..] {
            let Ok(pulse) = map.bar_start(meter.bar()) else {
                break;
            };
            let beat = pulse as f64 / ppq;
            if beat > axis.last() {
                break;
            }
            let key = Key::Signature(meter.bar());
            let chosen = selected == Some(key);
            let x = axis.x(beat);
            if x + SIGNATURE_WIDTH <= 0. || x < free_from && !chosen {
                continue;
            }
            free_from = x + SIGNATURE_WIDTH;
            let Some(description) = shown.describe(key, cx) else {
                continue;
            };
            let value = description.0.clone();
            elements.push(
                point_target(
                    ("signature-point", meter.bar()),
                    key,
                    description,
                    chosen,
                    hit.clone(),
                    cx,
                )
                .test_support()
                .left(unit(x))
                .top_0p5()
                .bottom_0p5()
                .w(unit(SIGNATURE_WIDTH.min(axis.width() - x).max(0.)))
                .pl_1()
                .truncate()
                .border_l_2()
                .border_color(if chosen { p.accent } else { p.secondary })
                .when(chosen, |d| d.bg(p.selected))
                .hover(move |d| d.bg(p.hover))
                .font(numeric_font())
                .text_size(CAPTION_SIZE)
                .text_color(p.text)
                .child(value)
                .into_any_element(),
            );
        }
        elements
    }

    fn marker_points(
        &self,
        axis: &TimeAxis,
        shown: &Shown,
        selected: Option<Key>,
        hit: &Rc<Cell<Option<Key>>>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let p = palette(cx);
        let items = shown.markers.items();
        // The marker before the view still names the section on its left edge.
        let first = items
            .partition_point(|marker| shown.marker_beat(marker) < axis.first())
            .saturating_sub(1);
        let mut drawn: Vec<(&Marker, f32)> = Vec::new();
        for marker in &items[first..] {
            let beat = shown.marker_beat(marker);
            if beat > axis.last() {
                break;
            }
            let x = axis.x(beat);
            let chosen = selected == Some(Key::Marker(marker.id()));
            if chosen
                || drawn
                    .last()
                    .is_none_or(|&(_, last)| x - last >= POINT_SPACING)
            {
                drawn.push((marker, x));
            }
        }
        drawn
            .iter()
            .enumerate()
            .filter_map(|(slot, &(marker, x))| {
                let key = Key::Marker(marker.id());
                let description = shown.describe_marker(marker);
                let chosen = selected == Some(key);
                let width = drawn
                    .get(slot + 1)
                    .map_or(MARKER_MAX_WIDTH, |&(_, next)| next - x)
                    .clamp(POINT_SPACING, MARKER_MAX_WIDTH)
                    .min((axis.width() - x).max(0.));
                if x + width <= 0. {
                    return None;
                }
                Some(
                    point_target(
                        SharedString::from(marker.id().to_string()),
                        key,
                        description,
                        chosen,
                        hit.clone(),
                        cx,
                    )
                    .test_support()
                    .left(unit(x))
                    .top_0p5()
                    .bottom_0p5()
                    .w(unit(width))
                    .pl_1()
                    .truncate()
                    .border_l_2()
                    .border_color(if chosen { p.accent } else { p.secondary })
                    .bg(if chosen { p.selected } else { p.panel })
                    .hover(move |d| d.bg(p.hover))
                    .text_size(CAPTION_SIZE)
                    .text_color(p.text)
                    .child(marker.name().to_owned())
                    .into_any_element(),
                )
            })
            .collect()
    }

    fn global_menu(
        &self,
        menu: PopupMenu,
        lane: Lane,
        target: Option<Key>,
        view: &WeakEntity<Self>,
        cx: &App,
    ) -> PopupMenu {
        let mut menu = menu.item(command(g::ADD.text(cx), view, move |app, window, cx| {
            app.add_global(lane, window, cx);
        }));
        if let Some(key) = target {
            let edit = match lane {
                Lane::Markers => g::EDIT,
                Lane::Signature => g::EDIT_SIGNATURE,
                Lane::Tempo => g::EDIT_TEMPO,
            };
            let origin = matches!(key, Key::Tempo(0) | Key::Signature(1));
            menu = menu
                .item(command(edit.text(cx), view, move |app, window, cx| {
                    app.edit_global(key, window, cx);
                }))
                .item(
                    command(g::DELETE.text(cx), view, move |app, window, cx| {
                        app.delete_global(key, window, cx);
                    })
                    .disabled(origin),
                );
        }
        match lane {
            Lane::Markers => {
                for (label, later) in [(g::PREVIOUS, false), (g::NEXT, true)] {
                    menu = menu.item(command(label.text(cx), view, move |app, window, cx| {
                        app.seek_marker(later, window, cx);
                    }));
                }
            }
            Lane::Signature => {}
            Lane::Tempo => {
                let points = self.session.tempo().points();
                if let Some(Key::Tempo(pulse)) = target
                    && let Ok(index) = points.binary_search_by_key(&pulse, |point| point.pulse())
                {
                    let current = TempoShape::of(points[index]);
                    let last = index + 1 == points.len();
                    menu = menu.separator();
                    for (label, shape) in [
                        (g::JUMP, TempoShape::Jump),
                        (g::LINEAR, TempoShape::Linear),
                        (g::CURVE, TempoShape::Curve),
                    ] {
                        menu = menu.item(
                            command(label.text(cx), view, move |app, window, cx| {
                                app.select_global(Key::Tempo(pulse), window, cx);
                                app.set_tempo_shape(shape, window, cx);
                            })
                            .checked(!last && current == shape)
                            .disabled(last),
                        );
                    }
                }
                menu = menu
                    .separator()
                    .item(command(g::FIT_BAR.text(cx), view, |app, window, cx| {
                        app.open_bar_fit(window, cx);
                    }))
                    .item(command(g::TEMPO_RANGE.text(cx), view, |app, window, cx| {
                        if app.global_allowed(cx) {
                            app.open_global_form(GlobalDialog::Range, window, cx);
                        }
                    }))
                    .item(command(g::FIT.text(cx), view, |app, window, cx| {
                        app.fit_tempo_range(window, cx);
                    }));
            }
        }
        menu
    }
}
