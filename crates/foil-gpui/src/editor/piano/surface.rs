use std::{cell::Cell, ops::Range, rc::Rc};

use gpui_kit::{
    base::{A11yDisabledExt as _, Tab, Tabs},
    component::{
        Disableable as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    prelude::*,
};

use super::*;
use crate::{
    app_assets::StudioIcon,
    arrange::{button, chrome_group, column, row, toolbar_button, toolbar_icon_button},
    clip_edit::{SetGrid, menu::grid_button},
    layout::{
        PANEL_HEADER_HEIGHT, PIANO_CONTROLLER_FRACTION, PIANO_CONTROLLER_HEIGHT,
        PIANO_CONTROLLER_TAB_HEIGHT, PIANO_KEY_ROW, PIANO_KEY_WIDTH, PIANO_LANE_TABS_MIN_WIDTH,
        TOOLBAR_GRID_MIN_WIDTH, TOOLBAR_ICON_BUTTON_WIDTH,
    },
    theme::{BODY_SIZE, CAPTION_SIZE, Palette, TOOLBAR_ICON_SIZE, palette, unit},
    timeline::{AxisScale, Grid, TimeAxis, pointer_sweeps},
};

fn is_accidental(pitch: u8) -> bool {
    matches!(pitch % 12, 1 | 3 | 6 | 8 | 10)
}

const ACCIDENTAL_WIDTH: f32 = 0.63;
const DEFAULT_SPAN: f64 = 8.;
const MIN_SPAN: f64 = 0.25;
const MAX_SPAN: f64 = 512.;

/// Horizontal viewport chrome mirrors the piano's existing span and first beat.
#[derive(Clone, Copy)]
enum ViewControl {
    Scroll,
    Zoom,
}

impl ViewControl {
    fn fraction(self, length: f64, first: f64, span: f64) -> f64 {
        match self {
            Self::Scroll if length > span => (first / (length - span)).clamp(0., 1.),
            Self::Scroll => 0.,
            Self::Zoom => (MAX_SPAN / span).log2() / (MAX_SPAN / MIN_SPAN).log2(),
        }
    }

    fn rail(
        self,
        bounds: Bounds<Pixels>,
        length: f64,
        view: &Viewport,
        rem: Pixels,
    ) -> (Pixels, Pixels, f64) {
        let visible_fraction = match self {
            Self::Scroll if length > view.span => Some(view.span / length),
            Self::Scroll => Some(1.),
            Self::Zoom => None,
        };
        let (thumb, inset) =
            crate::editor::navigation_thumb(bounds.size.width, rem, visible_fraction);
        (thumb, inset, self.fraction(length, view.first, view.span))
    }

    fn set(self, app: &mut FoilApp, fraction: f64, window: &mut Window, cx: &mut Context<FoilApp>) {
        if !app.music_pointer_allowed(cx) {
            return;
        }
        let Some(map) = app.piano_map(window) else {
            return;
        };
        match self {
            Self::Scroll => {
                app.cancel_piano_gesture(cx);
                app.piano.view.first = map.max_first(map.span) * fraction.clamp(0., 1.);
                cx.notify();
            }
            Self::Zoom => {
                let span = MAX_SPAN / (MAX_SPAN / MIN_SPAN).powf(fraction.clamp(0., 1.));
                app.set_piano_span(&map, span, None, cx);
            }
        }
    }

    fn key(
        self,
        app: &mut FoilApp,
        key: &str,
        window: &mut Window,
        cx: &mut Context<FoilApp>,
    ) -> bool {
        let Some(map) = app.piano_map(window) else {
            return false;
        };
        let current = self.fraction(pulse_to_beat(map.length()), map.first, map.span);
        let step = match self {
            Self::Scroll if map.max_first(map.span) == 0. => return false,
            Self::Scroll => map.span / (map.max_first(map.span) * 4.),
            Self::Zoom => 1. / (MAX_SPAN / MIN_SPAN).log2(),
        };
        let fraction = match key {
            "left" => current - step,
            "right" => current + step,
            "pageup" => current - step * 4.,
            "pagedown" => current + step * 4.,
            "home" => 0.,
            "end" => 1.,
            _ => return false,
        };
        self.set(app, fraction, window, cx);
        true
    }
}

#[derive(Default)]
struct RailPointer {
    bounds: Cell<Bounds<Pixels>>,
    grab: Cell<Option<(ClipId, Pixels)>>,
}

/// Maximum note end per block of sorted onsets. A long held note remains
/// visible after panning, without scanning the intervening short notes.
#[derive(Clone, Default)]
pub(super) struct NoteIndex(Option<Arc<[u64]>>);

impl NoteIndex {
    const BLOCK: usize = 64;

    pub(super) fn new(phrase: &MidiPhrase) -> Self {
        let notes = phrase.notes();
        Self((notes.len() > Self::BLOCK).then(|| {
            notes
                .chunks(Self::BLOCK)
                .map(|block| {
                    block
                        .iter()
                        .map(|note| note.start_pulse + note.duration_pulses)
                        .max()
                        .unwrap_or_default()
                })
                .collect()
        }))
    }

    fn visible<'a>(
        &'a self,
        phrase: &'a MidiPhrase,
        range: Range<u64>,
    ) -> impl DoubleEndedIterator<Item = &'a MidiNote> {
        let notes = phrase.notes();
        notes[..notes.partition_point(|note| note.start_pulse < range.end)]
            .chunks(Self::BLOCK)
            .enumerate()
            .filter(move |(ix, _)| self.0.as_ref().is_none_or(|ends| ends[*ix] > range.start))
            .flat_map(|(_, block)| block)
            .filter(move |note| note.start_pulse + note.duration_pulses > range.start)
    }
}

#[derive(Clone)]
pub(super) struct Viewport {
    bounds: Rc<Cell<Bounds<Pixels>>>,
    first: f64,
    span: f64,
    center_row: f32,
}

impl Viewport {
    pub(super) fn new() -> Self {
        Self {
            bounds: Rc::default(),
            first: 0.,
            span: DEFAULT_SPAN,
            center_row: 127.5 - f32::from(MIDDLE_C),
        }
    }

    pub(super) fn reset(&mut self) {
        self.first = 0.;
        self.span = DEFAULT_SPAN;
        self.center_row = 127.5 - f32::from(MIDDLE_C);
    }

    fn pan(&mut self, beats: f64, rows: f32, map: &Map) -> bool {
        let first = (map.first + beats).clamp(0., map.max_first(self.span));
        let center =
            (map.top_row + map.rows() / 2. + rows).clamp(map.rows() / 2., 128. - map.rows() / 2.);
        let changed = first != map.first || center != map.top_row + map.rows() / 2.;
        self.first = first;
        self.center_row = center;
        changed
    }

    fn reveal(&mut self, cursor: Cursor, map: &Map) {
        let time = pulse_to_beat(cursor.pulse);
        let horizontal = if time < map.first {
            time - map.first
        } else if time >= map.first + self.span {
            time - map.first - self.span + map.beats_over(px(1.))
        } else {
            0.
        };
        let row = f32::from(127 - cursor.pitch);
        let vertical = if row < map.top_row {
            row - map.top_row
        } else {
            (row + 1. - map.top_row - map.rows()).max(0.)
        };
        self.pan(horizontal, vertical, map);
    }
}

/// A single measured axis: the same transform locates every time in the roll,
/// and its inverse turns both note and data-lane pointer hits into pulses.
struct Map {
    bounds: Bounds<Pixels>,
    notes: Bounds<Pixels>,
    lane: Bounds<Pixels>,
    ruler: Bounds<Pixels>,
    axis: TimeAxis,
    pulses: Range<u64>,
    first: f64,
    span: f64,
    top_row: f32,
    row: Pixels,
    pixel: Pixels,
}

impl Map {
    fn new(
        bounds: Bounds<Pixels>,
        rem: Pixels,
        scale: f32,
        view: &Viewport,
        pulses: Range<u64>,
        tempo: &TempoMap,
        scale_mode: AxisScale,
    ) -> Option<Self> {
        let row = unit(PIANO_KEY_ROW).to_pixels(rem);
        let gutter = unit(PIANO_KEY_WIDTH).to_pixels(rem);
        let ruler_height = unit(PANEL_HEADER_HEIGHT).to_pixels(rem);
        let tabs = unit(PIANO_CONTROLLER_TAB_HEIGHT).to_pixels(rem);
        let lane_height = unit(PIANO_CONTROLLER_HEIGHT)
            .to_pixels(rem)
            .min(bounds.size.height * PIANO_CONTROLLER_FRACTION);
        if bounds.size.width <= gutter || bounds.size.height <= ruler_height + tabs + lane_height {
            return None;
        }
        let width = bounds.size.width - gutter;
        let x = bounds.left() + gutter;
        let ruler = Bounds::new(point(x, bounds.top()), size(width, ruler_height));
        let notes = Bounds::new(
            ruler.bottom_left(),
            size(
                width,
                bounds.size.height - ruler_height - tabs - lane_height,
            ),
        );
        let lane = Bounds::new(
            point(x, bounds.bottom() - lane_height),
            size(width, lane_height),
        );
        let rows = (notes.size.height / row).min(128.);
        let first = view.first.clamp(
            0.,
            (pulse_to_beat(pulses.end - pulses.start) - view.span).max(0.),
        );
        Some(Self {
            bounds,
            notes,
            lane,
            ruler,
            first,
            span: view.span,
            pulses: pulses.clone(),
            axis: TimeAxis::new(
                pulse_to_beat(pulses.start) + first,
                view.span,
                width.into(),
                tempo,
                scale_mode,
            ),
            top_row: (view.center_row - rows / 2.).clamp(0., 128. - rows),
            row,
            pixel: px(1. / scale),
        })
    }

    /// Quarter notes covered by `dx` from the left edge, on either axis scale.
    fn beats_over(&self, dx: Pixels) -> f64 {
        self.axis.beat_at(dx.into()) - self.axis.beat_at(0.)
    }

    fn rows(&self) -> f32 {
        (self.notes.size.height / self.row).min(128.)
    }
    fn visible_pitches(&self) -> impl Iterator<Item = u8> {
        // A white key can extend half a row past its pitch on either side.
        let first = (self.top_row - 0.5).floor() as u8;
        let end = ((self.top_row + self.rows() + 0.5).ceil() as u8).min(128);
        (first..end).map(|row| 127 - row)
    }

    fn length(&self) -> u64 {
        self.pulses.end - self.pulses.start
    }
    fn max_first(&self, span: f64) -> f64 {
        (pulse_to_beat(self.length()) - span).max(0.)
    }
    fn x(&self, pulse: u64) -> Pixels {
        self.beat_x(pulse_to_beat(self.pulses.start + pulse))
    }
    fn beat_x(&self, beat: f64) -> Pixels {
        self.notes.left() + px(self.axis.x(beat))
    }
    fn relative_beat(&self, x: Pixels) -> f64 {
        self.axis.beat_at((x - self.notes.left()).into()) - pulse_to_beat(self.pulses.start)
    }
    fn pulse_at(&self, x: Pixels) -> i64 {
        (self.relative_beat(x) * MIDI_PPQ as f64).round() as i64
    }
    fn relative_pulse(&self, x: Pixels, grid: Option<Grid>) -> i64 {
        let pulse = self.pulse_at(x);
        grid.map_or(pulse, |grid| {
            snap_relative(grid, self.pulses.start, pulse, self.axis.map())
        })
    }

    fn pitch_at(&self, y: Pixels) -> i16 {
        127 - (self.top_row + (y - self.notes.top()) / self.row).floor() as i16
    }
    fn y(&self, pitch: u8) -> Pixels {
        self.notes.top() + self.row * (f32::from(127 - pitch) - self.top_row)
    }

    fn key_at(&self, at: Point<Pixels>) -> Option<u8> {
        if at.x >= self.notes.left()
            || !self.bounds.contains(&at)
            || !(self.notes.top()..self.notes.bottom()).contains(&at.y)
        {
            return None;
        }
        let pitch = u8::try_from(self.pitch_at(at.y))
            .ok()
            .filter(|p| *p < 128)?;
        let gutter = self.notes.left() - self.bounds.left();
        if is_accidental(pitch) && at.x >= self.bounds.left() + gutter * ACCIDENTAL_WIDTH {
            Some(if at.y < self.y(pitch) + self.row / 2. {
                pitch + 1
            } else {
                pitch - 1
            })
        } else {
            Some(pitch)
        }
    }
    fn lane_value(&self, y: Pixels) -> f32 {
        (self.lane.bottom() - y) / self.lane.size.height * 127.
    }
    fn note(&self, note: &MidiNote) -> Bounds<Pixels> {
        let x = self.x(note.start_pulse);
        let end = self.x(note.start_pulse + note.duration_pulses);
        Bounds::new(
            point(x, self.y(note.pitch) + self.row * 0.125),
            size((end - x).max(self.pixel), self.row * 0.75),
        )
    }
    fn stem(&self, pulse: u64, value: u8) -> Point<Pixels> {
        point(
            self.x(pulse),
            self.lane.bottom() - self.lane.size.height * (f32::from(value) / 127.),
        )
    }

    fn visible_pulses(&self) -> Range<u64> {
        let left = (self.relative_beat(self.notes.left()) * MIDI_PPQ as f64).floor() as u64;
        let right = (self.relative_beat(self.notes.right()) * MIDI_PPQ as f64).ceil() as u64;
        left..right
    }

    fn points_in_view<'a>(&self, phrase: &'a MidiPhrase) -> &'a [MidiCc] {
        let pulses = self.visible_pulses();
        &phrase.cc()[phrase
            .cc()
            .partition_point(|point| point.pulse < pulses.start)
            ..phrase
                .cc()
                .partition_point(|point| point.pulse < pulses.end)]
    }
}

#[derive(Clone, Copy)]
enum Drag {
    Move,
    Left,
    Right,
    Value,
    Box { extend: bool },
    Paint { start: i64, pitch: u8 },
    Erase,
}

pub(super) struct Gesture {
    identity: (u64, u64),
    bounds: Bounds<Pixels>,
    rem: Pixels,
    scale: f32,
    mode: Drag,
    origin_pointer: Point<Pixels>,
    pointer: Point<Pixels>,
    pulse: i64,
    pitch: i16,
    value: f32,
    anchor: Option<u64>,
    delete_on_click: Option<EventId>,
    erased: BTreeSet<EventId>,
    before: Arc<BTreeSet<EventId>>,
    previous_active: Option<EventId>,
    previous_cursor: Cursor,
    previous_lane: Lane,
    dragged: bool,
    scroller_pending: bool,
    delta: Option<(i64, i16)>,
    invalid: Option<PianoEditError>,
    move_note: Option<MidiNote>,
    preview_key: Option<(u8, u8)>,
    preview_generation: Option<u64>,
}

impl Gesture {
    pub(super) fn restore_selection(self, piano: &mut PianoState) {
        piano.selected = self.before;
        piano.active = self.previous_active;
        piano.cursor = self.previous_cursor;
        piano.lane = self.previous_lane;
    }
}

struct RollMark {
    event: Event,
    beats: Range<f64>,
    label: String,
}

struct RollPaint {
    focus: FocusHandle,
    pressed_keys: u128,
    index: NoteIndex,
    selected: Arc<BTreeSet<EventId>>,
    lane: Lane,
    grid: Grid,
    cursor: Cursor,
    selection_box: Option<(i64, i16, Point<Pixels>)>,
    marks: Vec<RollMark>,
    invalid: bool,
}

impl FoilApp {
    pub(crate) fn locate_piano_change(
        &mut self,
        value: &foil_project::review::music::MusicValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((clip, event)) = comparison_event(value) else {
            return;
        };
        self.piano.locate(event);
        let cursor = self.piano.cursor;
        if let Some(event) = self
            .session
            .clip(clip)
            .and_then(|clip| phrase(clip))
            .and_then(|phrase| events(phrase).find(|e| e.id() == event.id()))
        {
            self.piano.select(event, false);
        } else {
            self.piano.selected = Arc::default();
            self.piano.active = None;
        }
        // The roll may not yet have a measured viewport on the first Locate.
        self.piano.cursor = cursor;
        if let Some(map) = self.piano_map(window) {
            self.piano.view.reveal(cursor, &map);
        } else {
            self.piano.view.first =
                (pulse_to_beat(cursor.pulse) - self.piano.view.span / 2.).max(0.);
            self.piano.view.center_row = 127.5 - f32::from(cursor.pitch);
        }
        self.piano.focus(window, cx);
    }

    pub(in crate::editor) fn piano_roll(
        &self,
        clip: &Arc<Clip>,
        value: f32,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = palette(cx);
        let measure = Rc::clone(&self.piano.view.bounds);
        let weak = cx.weak_entity();
        let view = self.piano.view.clone();
        let projected = Arc::clone(self.piano_projection(clip));
        let playhead = self.transport.beat;
        let viewport = self.time.viewport();
        let lane = self.piano.lane;
        let tempo = self.session.tempo().clone();
        let scale_mode = viewport.scale;
        let state = RollPaint {
            focus: self.piano.focus.clone(),
            pressed_keys: self.piano.performance.pitches()
                | self.piano.preview_pitch.map_or(0, |pitch| 1 << pitch),
            index: self
                .piano
                .draft
                .as_ref()
                .map_or(&self.piano.index, |draft| &draft.index)
                .clone(),
            selected: Arc::clone(&self.piano.selected),
            lane,
            grid: viewport.grid,
            cursor: self.piano.cursor,
            marks: self
                .track_comparison_changes(clip.channel())
                .filter_map(|change| {
                    let side = change.after().or_else(|| change.before())?;
                    let (target, event) = comparison_event(&side.value)?;
                    if target != clip.id() {
                        return None;
                    }
                    let (beats, label) = self.comparison_mark(change, side, cx)?;
                    Some(RollMark {
                        event,
                        beats,
                        label,
                    })
                })
                .collect(),
            selection_box: self
                .piano
                .gesture
                .as_ref()
                .filter(|g| matches!(g.mode, Drag::Box { .. }) && g.dragged)
                .map(|g| (g.pulse, g.pitch, g.pointer)),
            invalid: self
                .piano
                .gesture
                .as_ref()
                .is_some_and(|g| g.invalid.is_some()),
        };
        let grid = div()
            .id("piano-grid")
            .test_support()
            .role(Role::Group)
            .aria_label(m::PIANO_GRID.text(cx))
            .aria_description(m::EMPTY_PIANO.text(cx))
            .track_focus(&self.piano.focus)
            .key_context("FoilPiano FoilPerformance")
            .on_action(cx.listener(|app, grid: &SetGrid, window, cx| {
                if app.music_pointer_allowed(cx) {
                    app.set_grid(grid.grid, window, cx);
                    app.piano.focus(window, cx);
                }
                cx.stop_propagation();
            }))
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .on_key_down(cx.listener(|app, event, window, cx| {
                if !app.performance_key_down(event, window, cx) {
                    app.piano_key(event, window, cx);
                }
            }))
            .on_key_up(cx.listener(Self::performance_key_up))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |app, event, window, cx| {
                    app.press_piano(event, value, window, cx)
                }),
            )
            .on_scroll(cx.listener(Self::scroll_piano))
            .child(
                canvas(
                    move |bounds, _, _| measure.set(bounds),
                    move |bounds, _, window, cx| {
                        let Some(pulses) = projected.pulse_range() else {
                            return;
                        };
                        let Some(map) = Map::new(
                            bounds,
                            window.rem_size(),
                            window.scale_factor(),
                            &view,
                            pulses,
                            &tempo,
                            scale_mode,
                        ) else {
                            return;
                        };
                        let Some(phrase) = phrase(&projected) else {
                            return;
                        };
                        let mut painter = super::super::Painter {
                            pixel: px(1. / window.scale_factor()),
                            rem: window.rem_size(),
                            window,
                            cx,
                            colors,
                        };
                        painter.roll(&map, phrase, projected.channel(), &state, value, playhead);
                        Self::monitor_piano(painter.window, weak.clone());
                    },
                )
                .size_full(),
            );
        column()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(grid.size_full())
                    .child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .right_0()
                            .h(unit(PIANO_CONTROLLER_HEIGHT))
                            .max_h(relative(PIANO_CONTROLLER_FRACTION))
                            .child(self.piano_lane_tabs(width - PIANO_KEY_WIDTH, colors, cx)),
                    ),
            )
            .child(self.piano_event_list(clip, colors, cx))
            .child(self.piano_navigation(clip, colors, window, cx))
            .into_any_element()
    }

    pub(in crate::editor) fn piano_toolbar(&self, cx: &mut Context<Self>) -> [AnyElement; 2] {
        let p = palette(cx);
        let viewport = self.time.viewport();
        let tool = self.piano.tool;
        let grid_focus = self.piano.focus.clone();
        let quantize_allowed =
            self.piano_clip()
                .and_then(|clip| phrase(clip))
                .is_some_and(|phrase| {
                    phrase
                        .notes()
                        .iter()
                        .any(|note| self.piano.selected.contains(&note.id))
                });
        let tools = chrome_group(p).children(
            [
                (PianoTool::Pointer, "piano-tool", StudioIcon::Pointer, "1"),
                (
                    PianoTool::Paint,
                    "piano-tool-paint",
                    StudioIcon::Pencil,
                    "3",
                ),
                (
                    PianoTool::Eraser,
                    "piano-tool-eraser",
                    StudioIcon::Eraser,
                    "4",
                ),
            ]
            .map(|(choice, id, icon, shortcut)| {
                toolbar_icon_button(id, icon, choice.label(cx), cx)
                    .tooltip(format!("{} ({shortcut})", choice.label(cx)))
                    .selected(tool == choice)
                    .toggled(tool == choice)
                    .when(tool == choice, |b| {
                        b.bg(p.tool_selected).text_color(p.tool_selected_icon)
                    })
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.set_piano_tool(choice, window, cx);
                    }))
            }),
        );
        let quantize_settings = chrome_group(p)
            .child(
                toolbar_button(button("piano-quantize", "Q"))
                    .w(unit(TOOLBAR_ICON_BUTTON_WIDTH))
                    .text_size(TOOLBAR_ICON_SIZE)
                    .accessibility_label(m::QUANTIZE.text(cx))
                    .tooltip(format!("{} (Q)", m::QUANTIZE.text(cx)))
                    .disabled(!quantize_allowed)
                    .on_click(cx.listener(|app, _, window, cx| {
                        app.quantize_piano(app.piano.strength, window, cx);
                        app.piano.focus(window, cx);
                    })),
            )
            .child(
                toolbar_button(Button::new("piano-strength").ghost().xsmall())
                    .min_w(unit(TOOLBAR_GRID_MIN_WIDTH))
                    .accessibility_label(m::QUANTIZE_STRENGTH.text(cx))
                    .tooltip(m::QUANTIZE_STRENGTH.text(cx))
                    .child(
                        column()
                            .w_full()
                            .items_center()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(CAPTION_SIZE)
                                    .text_color(p.caption)
                                    .child(m::QUANTIZE.text(cx)),
                            )
                            .child(
                                row()
                                    .relative()
                                    .w_full()
                                    .justify_center()
                                    .text_size(BODY_SIZE)
                                    .text_color(p.value)
                                    .child(format!("{}%", self.piano.strength))
                                    .child(
                                        div().absolute().right_0().child(
                                            StudioIcon::Caret
                                                .icon()
                                                .size(unit(8.))
                                                .text_color(p.toolbar_caret),
                                        ),
                                    ),
                            ),
                    )
                    .on_click(cx.listener(|app, _, w, cx| app.open_piano_strength(w, cx))),
            )
            .child(grid_button(
                "piano-grid-size",
                viewport.grid,
                false,
                move |_, _| Some(grid_focus.clone()),
                cx,
            ))
            .child(
                toolbar_icon_button(
                    "piano-snap",
                    StudioIcon::Snap,
                    messages::clip_edit::SNAP.text(cx),
                    cx,
                )
                .selected(viewport.snap_enabled)
                .toggled(viewport.snap_enabled)
                .when(viewport.snap_enabled, |b| {
                    b.bg(p.tool_selected).text_color(p.tool_selected_icon)
                })
                .on_click(cx.listener(|app, _, window, cx| {
                    app.toggle_snap(cx);
                    app.piano.focus(window, cx);
                })),
            );
        [tools, quantize_settings].map(IntoElement::into_any_element)
    }

    pub(in crate::editor) fn piano_draw_settings(
        &self,
        scroll: ScrollHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let disabled = !self.music_pointer_allowed(cx);
        let velocity = m::DEFAULT_VELOCITY.text(cx);
        let length = m::DRAW_LENGTH.text(cx);
        let follow_grid = m::FOLLOW_GRID.text(cx);
        let draw_length = self.piano.draw_grid.map_or(follow_grid, Grid::label);
        let default_velocity = self.piano.default_velocity;
        let view = cx.weak_entity();
        let field = |label, control: AnyElement| {
            column()
                .flex_none()
                .gap_1()
                .child(div().text_color(p.caption).child(label))
                .child(control)
        };
        let overlap_help = m::PREVENT_OVERLAPS_HELP.text(cx);
        let preview_help = m::PREVIEW_NOTES_HELP.text(cx);
        let preview_group = window
            .use_keyed_state("piano-preview-focus-group", cx, |window, cx| {
                let group = cx.focus_handle();
                let reveal = cx.on_focus_in(&group, window, move |_, _, cx| {
                    scroll.scroll_to_bottom();
                    cx.notify();
                });
                (group, reveal)
            })
            .read(cx)
            .0
            .clone();
        column()
            .flex_none()
            .gap_2()
            .px_2()
            .py_1()
            .border_t_1()
            .border_color(p.hairline)
            .text_size(CAPTION_SIZE)
            .child(field(
                velocity,
                button("piano-default-velocity", default_velocity.to_string())
                    .w_full()
                    .accessibility_label(format!("{velocity}: {default_velocity}"))
                    .bg(p.control)
                    .disabled(disabled)
                    .on_click(cx.listener(|app, _, w, cx| app.open_default_velocity(w, cx)))
                    .into_any_element(),
            ))
            .child(field(
                length,
                button("piano-draw-length", draw_length)
                    .w_full()
                    .accessibility_label(format!("{length}: {draw_length}"))
                    .bg(p.control)
                    .dropdown_caret(true)
                    .disabled(disabled)
                    .dropdown_menu(move |mut menu, _, cx| {
                        let Some(app) = view.upgrade() else {
                            return menu;
                        };
                        let selected = app.read(cx).piano.draw_grid;
                        for grid in std::iter::once(None).chain(Grid::ALL.map(Some)) {
                            let view = view.clone();
                            menu = menu.item(
                                PopupMenuItem::new(grid.map_or(follow_grid, Grid::label))
                                    .checked(grid == selected)
                                    .on_click(move |_, _, cx| {
                                        view.update(cx, |app, cx| {
                                            if app.music_pointer_allowed(cx) {
                                                app.cancel_piano_gesture(cx);
                                                app.piano.draw_grid = grid;
                                                cx.notify();
                                            }
                                        })
                                        .ok();
                                    }),
                            );
                        }
                        menu.scrollable(true)
                    })
                    .into_any_element(),
            ))
            .child(
                Checkbox::new("piano-prevent-overlap")
                    .small()
                    .min_h_6()
                    .label(m::PREVENT_OVERLAPS.text(cx))
                    .tooltip(overlap_help)
                    .checked(self.piano.prevent_overlap)
                    .disabled(disabled)
                    .on_change(cx.listener(|app, checked: &bool, _, cx| {
                        if app.music_pointer_allowed(cx) {
                            app.cancel_piano_gesture(cx);
                            app.piano.prevent_overlap = *checked;
                            cx.notify();
                        }
                    })),
            )
            .child(
                div()
                    .track_focus(&preview_group)
                    // Space activates the checkbox, not Foil's transport.
                    .key_context("Input")
                    .child(
                        Checkbox::new("piano-preview-notes")
                            .small()
                            .min_h_6()
                            .label(m::PREVIEW_NOTES.text(cx))
                            .aria_description(preview_help)
                            .tooltip(preview_help)
                            .checked(self.piano.preview_notes)
                            .disabled(disabled)
                            .on_change(cx.listener(|app, checked: &bool, _, cx| {
                                app.set_piano_note_preview(*checked, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn set_piano_lane(&mut self, lane: Lane, cx: &mut Context<Self>) {
        if self.music_pointer_allowed(cx) && self.piano.lane != lane {
            self.cancel_piano_gesture(cx);
            self.piano.lane = lane;
            cx.notify();
        }
    }

    fn piano_lane_tabs(&self, width: f32, p: Palette, cx: &mut Context<Self>) -> Div {
        let lane = self.piano.lane;
        let wide = width >= PIANO_LANE_TABS_MIN_WIDTH;
        let view = cx.weak_entity();
        row()
            .absolute()
            .bottom(relative(1.))
            .left(unit(PIANO_KEY_WIDTH))
            .right_0()
            .h(unit(PIANO_CONTROLLER_TAB_HEIGHT))
            .bg(p.arrange_strip)
            .when(wide, |bar| {
                bar.child(
                    Tabs::new("piano-controller-tabs")
                        .aria_label(m::CONTROLLER_LANES.text(cx))
                        .flex()
                        .gap_1()
                        .px_1()
                        .children(Lane::CHOICES.map(|choice| {
                            let id = match choice {
                                Lane::Velocity => "piano-velocity-lane",
                                Lane::Cc => "piano-cc-lane",
                                Lane::Modulation => "piano-modulation-lane",
                            };
                            let label = choice.label();
                            Tab::new(id)
                                .accessibility_label(label.text(cx))
                                .h(unit(PIANO_CONTROLLER_TAB_HEIGHT))
                                .px_2()
                                .rounded(unit(2.))
                                .text_size(CAPTION_SIZE)
                                .border_1()
                                .border_color(p.arrange_strip)
                                .selected(lane == choice)
                                .styles(|s| {
                                    s.selected(|s| {
                                        s.bg(p.tool_selected).text_color(p.tool_selected_icon)
                                    })
                                })
                                .when(lane != choice, |b| b.hover(move |b| b.bg(p.hover)))
                                .focus_visible(move |b| b.border_color(p.accent))
                                .child(label.text(cx))
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.set_piano_lane(choice, cx);
                                }))
                        })),
                )
            })
            .when(!wide, |bar| {
                bar.child(
                    button("piano-controller-lanes", lane.label().text(cx))
                        .h(unit(PIANO_CONTROLLER_TAB_HEIGHT))
                        .text_size(CAPTION_SIZE)
                        .accessibility_label(format!(
                            "{}: {}",
                            m::CONTROLLER_LANES.text(cx),
                            lane.label().text(cx)
                        ))
                        .dropdown_caret(true)
                        .dropdown_menu(move |mut menu, _, cx| {
                            let Some(app) = view.upgrade() else {
                                return menu;
                            };
                            let current = app.read(cx).piano.lane;
                            for choice in Lane::CHOICES {
                                let view = view.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(choice.label().text(cx))
                                        .checked(choice == current)
                                        .on_click(move |_, _, cx| {
                                            view.update(cx, |app, cx| {
                                                app.set_piano_lane(choice, cx)
                                            })
                                            .ok();
                                        }),
                                );
                            }
                            menu
                        }),
                )
            })
            .when(lane != Lane::Velocity, |tabs| {
                tabs.child(
                    button("piano-add-cc", m::ADD_CC.text(cx))
                        .h(unit(PIANO_CONTROLLER_TAB_HEIGHT))
                        .text_size(CAPTION_SIZE)
                        .on_click(cx.listener(|app, _, w, cx| app.open_insert_cc(w, cx))),
                )
            })
    }

    fn piano_navigation(
        &self,
        clip: &Clip,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let zoom = |id, label: messages::Message, icon, direction| {
            toolbar_icon_button(id, icon, label.text(cx), cx)
                .h_6()
                .on_click(cx.listener(move |app, _, window, cx| {
                    app.zoom_piano(direction, None, window, cx);
                }))
        };
        let out = zoom(
            "piano-zoom-out",
            messages::clip_edit::ZOOM_OUT,
            StudioIcon::ZoomOut,
            -1,
        );
        let plus = zoom(
            "piano-zoom-in",
            messages::clip_edit::ZOOM_IN,
            StudioIcon::ZoomIn,
            1,
        );
        let length = clip
            .pulse_range()
            .map_or(0., |range| pulse_to_beat(range.end - range.start));
        row()
            .h_6()
            .flex_none()
            .pl(unit(PIANO_KEY_WIDTH))
            .bg(p.arrange_strip)
            .child(self.piano_view_rail(ViewControl::Scroll, length, window, cx))
            .child(out)
            .child(self.piano_view_rail(ViewControl::Zoom, length, window, cx))
            .child(plus)
    }

    fn piano_view_rail(
        &self,
        control: ViewControl,
        length: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (id, role, label, enabled) = match control {
            ViewControl::Scroll => (
                "piano-scroll",
                Role::ScrollBar,
                messages::timeline::SCROLL,
                length > self.piano.view.span,
            ),
            ViewControl::Zoom => (
                "piano-zoom-slider",
                Role::Slider,
                messages::timeline::ZOOM,
                true,
            ),
        };
        let p = palette(cx);
        let state = window.use_keyed_state(id, cx, |_, cx| {
            (
                Rc::new(RailPointer::default()),
                cx.focus_handle().tab_stop(true),
            )
        });
        let (pointer, focus) = state.read(cx).clone();
        let measure = Rc::clone(&pointer);
        let press = Rc::clone(&pointer);
        let focus_on_press = focus.clone();
        let view = self.piano.view.clone();
        let app = cx.weak_entity();
        let step = |key| {
            let view = cx.weak_entity();
            move |_: Option<&gpui_kit::accesskit::ActionData>, window: &mut Window, cx: &mut App| {
                view.update(cx, |app, cx| control.key(app, key, window, cx))
                    .ok();
            }
        };
        let value = match control {
            ViewControl::Scroll => format!(
                "{:.0}%",
                control.fraction(length, view.first, view.span) * 100.
            ),
            ViewControl::Zoom => format!("{:.1}×", DEFAULT_SPAN / view.span),
        };
        div()
            .id(id)
            .test_support()
            .role(role)
            .aria_label(label.text(cx))
            .aria_value(value)
            .aria_orientation(Orientation::Horizontal)
            .h_full()
            .map(|d| match control {
                ViewControl::Scroll => d.flex_1().min_w_0(),
                ViewControl::Zoom => d.w(unit(90.)).flex_none(),
            })
            .when(enabled, |d| {
                d.track_focus(&focus)
                    .border_1()
                    .border_color(p.arrange_strip)
                    .focus_visible(move |d| d.border_color(p.accent))
                    .on_key_down(cx.listener(move |app, e: &KeyDownEvent, window, cx| {
                        if !e.keystroke.modifiers.modified()
                            && control.key(app, &e.keystroke.key, window, cx)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .on_a11y_action(AccessibleAction::Increment, step("right"))
                    .on_a11y_action(AccessibleAction::Decrement, step("left"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |app, event: &MouseDownEvent, window, cx| {
                            if !app.music_pointer_allowed(cx) {
                                return;
                            }
                            let Some(clip) = app.piano.clip else { return };
                            focus_on_press.focus(window, cx);
                            let bounds = press.bounds.get();
                            let (thumb, inset, fraction) =
                                control.rail(bounds, length, &app.piano.view, window.rem_size());
                            let travel = bounds.size.width - inset * 2. - thumb;
                            let start = bounds.left() + inset + thumb / 2.;
                            let offset = event.position.x - (start + travel * fraction as f32);
                            let on_thumb = offset.abs() <= thumb / 2.;
                            press
                                .grab
                                .set(Some((clip, if on_thumb { offset } else { Pixels::ZERO })));
                            if !on_thumb && travel > Pixels::ZERO {
                                control.set(
                                    app,
                                    f64::from((event.position.x - start) / travel),
                                    window,
                                    cx,
                                );
                            }
                            window.refresh();
                        }),
                    )
            })
            .child(
                canvas(
                    move |bounds, _, _| measure.bounds.set(bounds),
                    move |bounds, _, window, _| {
                        let (thumb, inset, fraction) =
                            control.rail(bounds, length, &view, window.rem_size());
                        let travel = (bounds.size.width - inset * 2. - thumb).max(Pixels::ZERO);
                        let bar = |x, width, height, color| {
                            fill(
                                Bounds::new(
                                    point(x, bounds.center().y - height / 2.),
                                    size(width, height),
                                ),
                                color,
                            )
                            .corner_radii(height / 2.)
                        };
                        let x = bounds.left() + inset;
                        let rem = window.rem_size();
                        if matches!(control, ViewControl::Zoom) {
                            window.paint_quad(bar(
                                x,
                                travel + thumb,
                                unit(2.).to_pixels(rem),
                                p.arrange_zoom_track,
                            ));
                        }
                        let height = if matches!(control, ViewControl::Zoom) {
                            10.
                        } else {
                            6.
                        };
                        let color = if enabled && bounds.contains(&window.mouse_position()) {
                            p.secondary
                        } else {
                            p.arrange_scroll_thumb
                        };
                        window.paint_quad(bar(
                            x + travel * fraction as f32,
                            thumb,
                            unit(height).to_pixels(rem),
                            color,
                        ));
                        if pointer.grab.get().is_none() {
                            return;
                        }
                        let drag = Rc::clone(&pointer);
                        let app = app.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase != DispatchPhase::Capture {
                                return;
                            }
                            if !event.dragging() {
                                drag.grab.set(None);
                                return;
                            }
                            let Some((clip, offset)) = drag.grab.get() else {
                                return;
                            };
                            if travel > Pixels::ZERO {
                                app.update(cx, |app, cx| {
                                    if app.piano.clip == Some(clip) {
                                        let fraction =
                                            (event.position.x - offset - x - thumb / 2.) / travel;
                                        control.set(app, f64::from(fraction), window, cx);
                                    }
                                })
                                .ok();
                            }
                        });
                        let release = Rc::clone(&pointer);
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, _| {
                            if phase == DispatchPhase::Capture && event.button == MouseButton::Left
                            {
                                release.grab.set(None);
                            }
                        });
                    },
                )
                .size_full(),
            )
            .a11y_disabled(!enabled)
    }

    fn piano_event_list(&self, clip: &Arc<Clip>, p: Palette, cx: &mut Context<Self>) -> Div {
        let clip = self.piano_projection(clip);
        let locale = Locale::get(cx);
        let active = self
            .piano
            .active
            .and_then(|id| events(phrase(clip)?).find(|event| event.id() == id));
        let label = active.zip(clip.pulse_range()).map_or_else(
            || m::MIDI_EVENTS.text(cx).to_owned(),
            |(event, pulses)| event.label(pulses.start, locale),
        );
        let direction = |id, glyph, step| {
            button(id, glyph)
                .accessibility_label(if step < 0 {
                    m::PREVIOUS_MIDI_EVENT.text(cx)
                } else {
                    m::NEXT_MIDI_EVENT.text(cx)
                })
                .on_click(cx.listener(move |app, _, w, cx| {
                    app.navigate_piano_events(step, false, w, cx);
                    app.piano.list_focus.focus(w, cx);
                }))
        };
        row()
            .h_6()
            .flex_none()
            .min_w_0()
            .px_2()
            .gap_1()
            .border_t_1()
            .border_color(p.hairline)
            .child(direction("piano-previous-event", "‹", -1))
            .child(
                div()
                    .id("piano-event-list")
                    .test_support()
                    .role(Role::ListBox)
                    .aria_label(m::MIDI_EVENTS.text(cx))
                    .aria_value(label.clone())
                    .track_focus(&self.piano.list_focus)
                    .focus_visible(|d| d.bg(p.selected).text_color(p.ink))
                    .key_context("FoilPianoEvents")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .on_key_down(cx.listener(Self::piano_list_key))
                    .child(if let Some(event) = active {
                        div()
                            .id(("piano-event", event.id().0))
                            .role(Role::ListBoxOption)
                            .aria_label(label.clone())
                            .aria_selected(self.piano.selected.contains(&event.id()))
                            .truncate()
                            .child(label)
                            .into_any_element()
                    } else {
                        div().truncate().child(label).into_any_element()
                    }),
            )
            .child(direction("piano-next-event", "›", 1))
            .child(
                button("piano-edit-event", m::EDIT_EVENT_MENU.text(cx))
                    .disabled(active.is_none())
                    .on_click(cx.listener(|app, _, w, cx| app.open_piano_event(w, cx))),
            )
            .children(self.extension_piano_menu(cx))
    }

    fn piano_map(&self, window: &Window) -> Option<Map> {
        Map::new(
            self.piano.view.bounds.get(),
            window.rem_size(),
            window.scale_factor(),
            &self.piano.view,
            self.piano_clip()?.pulse_range()?,
            self.session.tempo(),
            self.time.viewport().scale,
        )
    }

    fn zoom_piano(
        &mut self,
        direction: i32,
        at: Option<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.music_pointer_allowed(cx) {
            return;
        }
        let Some(map) = self.piano_map(window) else {
            return;
        };
        let span = (self.piano.view.span * 2_f64.powi(-direction)).clamp(MIN_SPAN, MAX_SPAN);
        self.set_piano_span(&map, span, at, cx);
        self.piano.focus(window, cx);
    }

    fn set_piano_span(&mut self, map: &Map, span: f64, at: Option<Pixels>, cx: &mut Context<Self>) {
        self.cancel_piano_gesture(cx);
        let anchor = at
            .map_or_else(
                || pulse_to_beat(self.piano.cursor.pulse),
                |x| map.relative_beat(x),
            )
            .clamp(map.first, map.first + map.span);
        let origin = pulse_to_beat(map.pulses.start);
        let first = map.axis.zoom_first(origin + anchor, span) - origin;
        self.piano.view.span = span;
        self.piano.view.first = first.clamp(0., map.max_first(span));
        cx.notify();
    }

    fn scroll_piano(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.music_pointer_allowed(cx) {
            return;
        }
        let Some(map) = self.piano_map(window) else {
            return;
        };
        self.cancel_piano_gesture(cx);
        cx.stop_propagation();
        let delta = event.delta.pixel_delta(map.row);
        if event.modifiers.secondary(cx) && delta.y != Pixels::ZERO {
            self.zoom_piano(
                if delta.y > Pixels::ZERO { 1 } else { -1 },
                Some(event.position.x),
                window,
                cx,
            );
            return;
        }
        let (dx, dy) = if event.modifiers.shift && delta.x == Pixels::ZERO {
            (delta.y, Pixels::ZERO)
        } else {
            (delta.x, delta.y)
        };
        if self
            .piano
            .view
            .pan(map.beats_over(-dx), -dy / map.row, &map)
        {
            cx.notify();
        }
    }

    fn set_piano_tool(&mut self, tool: PianoTool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.music_pointer_allowed(cx) {
            return;
        }
        self.cancel_piano_gesture(cx);
        self.piano.tool = tool;
        self.piano.focus(window, cx);
        cx.notify();
    }

    fn piano_step(&self, later: bool, trim: bool) -> i64 {
        let view = self.time.viewport();
        if !view.snap_enabled {
            return if later { 1 } else { -1 };
        }
        let Some(clip) = self.piano_clip() else {
            return 0;
        };
        let Some(range) = clip.pulse_range() else {
            return 0;
        };
        let anchor = self
            .piano
            .active
            .and_then(|id| events(phrase(clip)?).find(|event| event.id() == id))
            .map_or(self.piano.cursor.pulse, |event| match (event, trim) {
                (Event::Note(note), true) => note.start_pulse + note.duration_pulses,
                _ => event.pulse(),
            });
        let absolute = i128::from(range.start) + i128::from(anchor);
        (view.grid.next_pulse(absolute, later, self.session.tempo()) - absolute) as i64
    }

    fn piano_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.piano.focus.is_focused(window)
            || self.typing(window, cx)
            || !self.music_pointer_allowed(cx)
        {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if key == "q"
            && modifiers.alt
            && modifiers.number_of_modifiers() == 1
            && !event.is_held
            && self.piano.gesture.is_none()
        {
            self.quantize_piano(50, window, cx);
        } else if modifiers.secondary(cx) && modifiers.number_of_modifiers() == 1 {
            match key {
                "c" => self.copy_piano_events(),
                "v" => self.paste_piano_events(window, cx),
                _ => return,
            }
        } else if !modifiers.alt && !modifiers.control && !modifiers.platform && !modifiers.function
        {
            match (key, modifiers.shift) {
                ("1", false) => self.set_piano_tool(PianoTool::Pointer, window, cx),
                ("3", false) => self.set_piano_tool(PianoTool::Paint, window, cx),
                ("4", false) => self.set_piano_tool(PianoTool::Eraser, window, cx),
                ("q", false) if !event.is_held && self.piano.gesture.is_none() => {
                    self.quantize_piano(self.piano.strength, window, cx);
                }
                ("enter", false) if !event.is_held => self.insert_piano_note(window, cx),
                ("n", false) => self.toggle_snap(cx),
                ("=" | "+", false) => self.zoom_piano(1, None, window, cx),
                ("-", false) => self.zoom_piano(-1, None, window, cx),
                ("delete" | "backspace", false) => {
                    let changes = self
                        .piano
                        .selected
                        .iter()
                        .copied()
                        .map(MidiChange::Delete)
                        .collect();
                    self.apply_piano_changes(Ok(changes), false, window, cx);
                }
                ("left" | "right", shift) => {
                    let pulse = self.piano_step(key == "right", shift);
                    self.move_piano_with_keys(
                        if shift {
                            MoveEvent::TrimEnd(pulse)
                        } else {
                            MoveEvent::Position { pulse, pitch: 0 }
                        },
                        window,
                        cx,
                    );
                }
                ("up" | "down", shift) => {
                    let step = if key == "up" { 1 } else { -1 };
                    self.move_piano_with_keys(
                        if shift {
                            MoveEvent::Value(step)
                        } else {
                            MoveEvent::Position {
                                pulse: 0,
                                pitch: step,
                            }
                        },
                        window,
                        cx,
                    );
                }
                ("tab", _) if self.piano.gesture.is_some() => {
                    self.cancel_piano_gesture(cx);
                    return;
                }
                _ => return,
            }
        } else {
            return;
        }
        cx.stop_propagation();
    }

    fn move_piano_with_keys(
        &mut self,
        direction: MoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_piano_gesture(cx);
        let Some(map) = self.piano_map(window) else {
            return;
        };
        if self.piano.selected.is_empty() {
            if let MoveEvent::Position { pulse, pitch } = direction {
                self.piano.cursor.pulse = self
                    .piano
                    .cursor
                    .pulse
                    .saturating_add_signed(pulse)
                    .min(map.length() - 1);
                self.piano.cursor.pitch =
                    (i16::from(self.piano.cursor.pitch) + pitch).clamp(0, 127) as u8;
                self.piano.view.reveal(self.piano.cursor, &map);
                cx.notify();
            }
        } else {
            let value_change = matches!(direction, MoveEvent::Value(_));
            let lane = self.piano.lane;
            let changes = self.piano_event_changes(|event| {
                if value_change && !lane.accepts(event) {
                    return Ok(None);
                }
                direction.change(event)
            });
            let revision = self.session.revision();
            if self.apply_piano_changes(changes, !value_change, window, cx)
                && let Some(id) = self.piano.active
                && let Some(event) = self
                    .piano_clip()
                    .and_then(|clip| events(phrase(clip)?).find(|event| event.id() == id))
                    .filter(|event| !value_change || lane.accepts(*event))
            {
                self.reveal_event(event, &map);
                if self.session.revision() != revision
                    && matches!(direction, MoveEvent::Position { pitch, .. } if pitch != 0)
                    && let Event::Note(note) = event
                {
                    self.preview_piano_note(note.channel, note.pitch, note.velocity, false, cx);
                }
                cx.notify();
            }
        }
    }

    fn piano_list_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.piano.list_focus.is_focused(window)
            || self.typing(window, cx)
            || !self.music_pointer_allowed(cx)
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        if !event.keystroke.modifiers.modified() {
            match key {
                "enter" if !event.is_held => self.open_piano_event(window, cx),
                "left" | "up" => self.navigate_piano_events(-1, false, window, cx),
                "right" | "down" => self.navigate_piano_events(1, false, window, cx),
                "home" => self.navigate_piano_events(1, true, window, cx),
                "end" => self.navigate_piano_events(-1, true, window, cx),
                _ => return,
            }
            cx.stop_propagation();
        }
    }

    fn navigate_piano_events(
        &mut self,
        direction: i32,
        end: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(phrase) = self.piano_clip().and_then(|clip| phrase(clip)) else {
            return;
        };
        let key = |event: &Event| (event.pulse(), event.id());
        let active = (!end)
            .then_some(self.piano.active)
            .flatten()
            .and_then(|id| events(phrase).find(|event| event.id() == id))
            .as_ref()
            .map(key);
        let next = events(phrase).filter(|event| {
            active.is_none_or(|active| {
                if direction < 0 {
                    key(event) < active
                } else {
                    key(event) > active
                }
            })
        });
        let next = if direction < 0 {
            next.max_by_key(key)
        } else {
            next.min_by_key(key)
        };
        if let Some(event) = next {
            self.piano.select(event, false);
            if let Some(map) = self.piano_map(window) {
                self.reveal_event(event, &map);
            }
            cx.notify();
        }
    }

    fn reveal_event(&mut self, event: Event, map: &Map) {
        self.piano.cursor.pulse = event.pulse();
        if let Event::Note(note) = event {
            self.piano.cursor.pitch = note.pitch;
        }
        self.piano.view.reveal(self.piano.cursor, map);
    }

    fn press_piano(
        &mut self,
        event: &MouseDownEvent,
        percent: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(map) = self.piano_map(window) else {
            return;
        };
        let at = event.position;
        if !map.bounds.contains(&at) {
            return;
        }
        if let Some(pitch) = map.key_at(at) {
            self.press_performance_pointer(pitch, window, cx);
            cx.stop_propagation();
            return;
        }
        if !self.music_pointer_allowed(cx) {
            return;
        }
        self.piano.focus(window, cx);
        cx.stop_propagation();
        self.cancel_piano_gesture(cx);
        let Some(phrase) = self.piano_clip().and_then(|clip| phrase(clip)) else {
            return;
        };
        let view = self.time.viewport();
        let notes = map.notes.contains(&at);
        let pulse = map.pulse_at(at.x);
        let relative = map.relative_pulse(at.x, view.snap_enabled.then_some(view.grid));
        let pitch = map.pitch_at(at.y);
        let value = map.lane_value(at.y);
        let hit = if notes {
            self.piano
                .index
                .visible(phrase, map.visible_pulses())
                .rev()
                .find_map(|note| {
                    let rect = map.note(note);
                    if !rect.contains(&at) {
                        return None;
                    }
                    let edge = unit(6.)
                        .to_pixels(window.rem_size())
                        .min(rect.size.width / 4.);
                    let mode = if at.x < rect.left() + edge {
                        Drag::Left
                    } else if at.x > rect.right() - edge {
                        Drag::Right
                    } else {
                        Drag::Move
                    };
                    Some((Event::Note(*note), mode))
                })
        } else if map.lane.contains(&at) {
            let px_tolerance = unit(6.).to_pixels(window.rem_size());
            let stems = match self.piano.lane {
                Lane::Velocity => self
                    .piano
                    .index
                    .visible(phrase, map.visible_pulses())
                    .copied()
                    .map(Event::Note)
                    .find_nearest(at, &map, percent, px_tolerance),
                Lane::Cc | Lane::Modulation => map
                    .points_in_view(phrase)
                    .iter()
                    .copied()
                    .map(Event::Cc)
                    .filter(|event| self.piano.lane.accepts(*event))
                    .find_nearest(at, &map, percent, px_tolerance),
            };
            stems.map(|event| (event, Drag::Value))
        } else {
            None
        };
        let before = Arc::clone(&self.piano.selected);
        let previous_active = self.piano.active;
        let previous_cursor = self.piano.cursor;
        let previous_lane = self.piano.lane;
        let tool = self.piano.tool;
        let mut anchor = None;
        let mut delete_on_click = None;
        let mode = if notes && tool == PianoTool::Eraser {
            Drag::Erase
        } else if let Some((event_at, mode)) = hit {
            if let Event::Note(note) = event_at
                && notes
                && (tool == PianoTool::Paint
                    || tool == PianoTool::Pointer && event.click_count == 2)
            {
                delete_on_click = Some(note.id);
            }
            anchor = Some(match (event_at, mode) {
                (Event::Note(note), Drag::Right) => note.start_pulse + note.duration_pulses,
                _ => event_at.pulse(),
            });
            if !self.piano.selected.contains(&event_at.id()) || event.modifiers.shift {
                self.piano.select(event_at, event.modifiers.shift);
                if !self.piano.selected.contains(&event_at.id()) {
                    cx.notify();
                    return;
                }
            } else {
                self.piano.active = Some(event_at.id());
                self.piano.locate(event_at);
            }
            mode
        } else {
            let cursor = Cursor {
                pulse: relative.clamp(0, map.length() as i64 - 1) as u64,
                pitch: pitch.clamp(0, 127) as u8,
            };
            if notes && (tool == PianoTool::Paint || event.click_count == 2) {
                Drag::Paint {
                    start: relative,
                    pitch: cursor.pitch,
                }
            } else {
                if map.ruler.contains(&at) || map.lane.contains(&at) || notes {
                    self.piano.cursor.pulse = cursor.pulse;
                }
                if notes {
                    self.piano.cursor.pitch = cursor.pitch;
                }
                if !event.modifiers.shift {
                    self.piano.selected = Arc::default();
                    self.piano.active = None;
                }
                if !notes {
                    cx.notify();
                    return;
                }
                Drag::Box {
                    extend: event.modifiers.shift,
                }
            }
        };
        let move_note = match (hit, mode) {
            (Some((Event::Note(note), _)), Drag::Move) => Some(note),
            _ => None,
        };
        if tool == PianoTool::Pointer
            && delete_on_click.is_none()
            && let Some(note) = move_note
        {
            self.preview_piano_note(note.channel, note.pitch, note.velocity, false, cx);
        }
        self.piano.gesture = Some(Gesture {
            identity: (self.session.origin(), self.session.revision()),
            bounds: map.bounds,
            rem: window.rem_size(),
            scale: window.scale_factor(),
            mode,
            origin_pointer: at,
            pointer: at,
            pulse: if matches!(mode, Drag::Box { .. }) {
                relative
            } else {
                pulse
            },
            pitch,
            value,
            anchor,
            delete_on_click,
            erased: BTreeSet::new(),
            before,
            previous_active,
            previous_cursor,
            previous_lane,
            dragged: false,
            scroller_pending: false,
            delta: None,
            invalid: None,
            move_note,
            preview_key: move_note.map(|note| (note.channel, note.pitch)),
            preview_generation: None,
        });
        self.update_piano_gesture(at, window, true, cx);
        cx.notify();
    }

    fn monitor_piano(window: &mut Window, app: WeakEntity<Self>) {
        let leaving = app.clone();
        window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture
                && let Some(view) = leaving.upgrade()
                && view.read(cx).piano_pointer_held()
            {
                view.update(cx, |app, cx| app.cancel_performance_pointer(cx));
            }
        });
        let moving = app.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture
                && let Some(view) = moving.upgrade()
                && (view.read(cx).piano.gesture.is_some() || view.read(cx).piano_pointer_held())
            {
                view.update(cx, |app, cx| {
                    if event.dragging() {
                        if app.piano.gesture.is_some() {
                            app.update_piano_gesture(event.position, window, true, cx);
                            app.schedule_piano_scroll(window, cx);
                        }
                    } else {
                        app.cancel_piano_gesture(cx);
                        app.cancel_performance_pointer(cx);
                    }
                });
            }
        });
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture
                && event.button == MouseButton::Left
                && let Some(view) = app.upgrade()
                && (view.read(cx).piano.gesture.is_some() || view.read(cx).piano_pointer_held())
            {
                view.update(cx, |app, cx| {
                    if app.piano.gesture.is_some() {
                        app.release_piano(event, window, cx);
                    }
                    app.release_performance_pointer(cx);
                });
            }
        });
    }

    fn piano_pointer_held(&self) -> bool {
        self.piano.preview_held || self.piano.performance.pointer_held()
    }

    /// With audition deferred, report a new preview key to play after commit.
    fn update_piano_gesture(
        &mut self,
        pointer: Point<Pixels>,
        window: &Window,
        audition: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let map = self.piano_map(window);
        let valid = self.piano.gesture.as_ref().is_some_and(|gesture| {
            gesture.identity == (self.session.origin(), self.session.revision())
                && map.as_ref().is_some_and(|map| map.bounds == gesture.bounds)
                && gesture.rem == window.rem_size()
                && gesture.scale == window.scale_factor()
        });
        if !valid || !self.music_pointer_allowed(cx) || !self.piano.focus.is_focused(window) {
            self.cancel_piano_gesture(cx);
            return false;
        }
        let (Some(mut gesture), Some(map)) = (self.piano.gesture.take(), map) else {
            return false;
        };
        let previous = std::mem::replace(&mut gesture.pointer, pointer);
        let delta = pointer - gesture.origin_pointer;
        let threshold = unit(3.).to_pixels(window.rem_size());
        gesture.dragged |= delta.x.abs().max(delta.y.abs()) >= threshold;
        let view = self.time.viewport();
        let grid = view.snap_enabled.then_some(view.grid);
        let mut preview = None;
        if matches!(gesture.mode, Drag::Erase) {
            let before = gesture.erased.len();
            if let Some(phrase) = self.piano_clip().and_then(|clip| phrase(clip)) {
                gesture.erased.extend(
                    self.piano
                        .index
                        .visible(phrase, map.visible_pulses())
                        .filter(|note| {
                            intersection(map.note(note), map.notes)
                                .is_some_and(|bounds| pointer_sweeps(bounds, previous, pointer))
                        })
                        .map(|note| note.id),
                );
            }
            if before != gesture.erased.len() {
                let changes = gesture
                    .erased
                    .iter()
                    .copied()
                    .map(MidiChange::Delete)
                    .collect();
                gesture.invalid = self.preview_piano_changes(Ok(changes), false, false).err();
                cx.notify();
            }
        } else if let Drag::Paint { start, pitch } = gesture.mode {
            let grid_end = start + self.piano.draw_pulses(view.grid) as i64;
            let end = if gesture.dragged && delta.x >= threshold {
                let end = map.relative_pulse(pointer.x, grid);
                if end > start { end } else { grid_end }
            } else {
                grid_end
            };
            let dv = if gesture.dragged {
                (-delta.y / map.row * 8.).round() as i16
            } else {
                0
            };
            if gesture.delta != Some((end, dv)) {
                gesture.delta = Some((end, dv));
                let velocity = (i16::from(self.piano.default_velocity) + dv.clamp(-127, 127))
                    .clamp(1, 127) as u8;
                let changes = u64::try_from(start)
                    .map_err(|_| EditError::ClipBounds)
                    .map(|at| {
                        vec![MidiChange::InsertNote(NoteInput::new(
                            0,
                            pitch,
                            at,
                            (end - start) as u64,
                            velocity,
                        ))]
                    });
                gesture.invalid = self.preview_piano_changes(changes, true, true).err();
                if self.piano.draft.is_some() {
                    preview = Some((0, pitch, velocity));
                }
                cx.notify();
            }
        } else if gesture.dragged {
            let pulse = map.pulse_at(pointer.x);
            let pitch = map.pitch_at(pointer.y);
            let raw = pulse.saturating_sub(gesture.pulse);
            let dp = if let (Some(grid), Some(anchor)) = (grid, gesture.anchor)
                && delta.x.abs() >= threshold
            {
                snap_relative(grid, map.pulses.start, anchor as i64 + raw, map.axis.map())
                    - anchor as i64
            } else {
                raw
            };
            let coordinate = match gesture.mode {
                Drag::Move => (dp, pitch.saturating_sub(gesture.pitch)),
                Drag::Left | Drag::Right => (dp, 0),
                Drag::Value => {
                    let scale = if self.piano.lane == Lane::Velocity {
                        self.piano
                            .clip
                            .and_then(|id| self.value(foil_project::session::Param::Velocity(id)))
                            .unwrap_or(100.)
                            / 100.
                    } else {
                        1.
                    };
                    (
                        0,
                        ((map.lane_value(pointer.y) - gesture.value) / scale).round() as i16,
                    )
                }
                Drag::Box { .. } => (map.relative_pulse(pointer.x, grid), pitch),
                Drag::Paint { .. } | Drag::Erase => unreachable!(),
            };
            if gesture.delta != Some(coordinate) {
                gesture.delta = Some(coordinate);
                let (x, y) = coordinate;
                if let Drag::Box { extend } = gesture.mode {
                    self.piano.selected = if extend {
                        Arc::clone(&gesture.before)
                    } else {
                        Arc::default()
                    };
                    if let Some(phrase) = self
                        .piano
                        .clip
                        .and_then(|id| self.session.clip(id))
                        .and_then(|clip| phrase(clip))
                    {
                        let (left, right) = (
                            gesture.pulse.min(x).max(0) as u64,
                            gesture.pulse.max(x).max(0) as u64,
                        );
                        let pitches = gesture.pitch.min(y)..=gesture.pitch.max(y);
                        let notes = self
                            .piano
                            .index
                            .visible(phrase, left..right.saturating_add(1))
                            .filter(|note| pitches.contains(&i16::from(note.pitch)))
                            .map(|note| note.id);
                        Arc::make_mut(&mut self.piano.selected).extend(notes);
                    }
                    self.piano.active = self.piano.selected.last().copied();
                } else {
                    let change = match gesture.mode {
                        Drag::Move => MoveEvent::Position { pulse: x, pitch: y },
                        Drag::Left => MoveEvent::TrimStart(x),
                        Drag::Right => MoveEvent::TrimEnd(x),
                        Drag::Value => MoveEvent::Value(y),
                        _ => unreachable!(),
                    };
                    let changes = self.piano_event_changes(|event| {
                        if matches!(gesture.mode, Drag::Value) && !self.piano.lane.accepts(event) {
                            return Ok(None);
                        }
                        change.change(event)
                    });
                    gesture.invalid = self
                        .preview_piano_changes(changes, false, !matches!(gesture.mode, Drag::Value))
                        .err();
                    if gesture.invalid.is_none()
                        && let Some(note) = gesture.move_note
                        && let Ok(pitch) = u8::try_from(i32::from(note.pitch) + i32::from(y))
                    {
                        preview = Some((note.channel, pitch, note.velocity));
                    }
                }
                cx.notify();
            }
        }
        let mut preview_on_commit = false;
        if self.piano.preview_notes
            && let Some((channel, pitch, velocity)) = preview
            && gesture.preview_key != Some((channel, pitch))
        {
            gesture.preview_key = Some((channel, pitch));
            if audition {
                let previous = self.piano.preview_generation;
                self.preview_piano_note(channel, pitch, velocity, false, cx);
                gesture.preview_generation = self
                    .piano
                    .preview_generation
                    .filter(|generation| Some(*generation) != previous);
            } else {
                preview_on_commit = true;
            }
        }
        self.piano.gesture = Some(gesture);
        preview_on_commit
    }

    fn preview_piano_changes(
        &mut self,
        changes: Result<Vec<MidiChange>, EditError>,
        inserted: bool,
        note_geometry_may_change: bool,
    ) -> Result<(), PianoEditError> {
        self.piano.draft = None;
        let changes = changes?;
        let check_overlap =
            self.piano.prevent_overlap && note_geometry_may_change && changes_notes(&changes);
        let Some(edit) = self.piano_edit(changes) else {
            return Ok(());
        };
        let delta = self.session.preview_midi(&edit)?;
        if check_overlap {
            Self::validate_piano_overlap(&delta)?;
        }
        if let Some(clip) = delta.after().first()
            && let Some(phrase) = phrase(clip)
        {
            self.piano.draft = Some(Draft {
                edit,
                inserted,
                clip: Arc::clone(clip),
                index: NoteIndex::new(phrase),
            });
        }
        Ok(())
    }

    fn release_piano(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let preview_on_commit = self.update_piano_gesture(event.position, window, false, cx);
        let Some(gesture) = self.piano.gesture.take() else {
            return;
        };
        cx.stop_propagation();
        if let Some(draft) = self.piano.draft.take() {
            let pending_generation = gesture.preview_generation.filter(|&generation| {
                self.piano.preview_generation == Some(generation)
                    && self.piano_preview_pending(generation)
            });
            let revision = self.session.revision();
            if self.commit_piano_edit(draft.edit, draft.inserted, window, cx)
                && self.session.revision() != revision
            {
                let unheard = pending_generation
                    .is_some_and(|generation| self.piano_preview_pending(generation));
                if (preview_on_commit || unheard)
                    && let Some(note) = self
                        .piano_active_note()
                        .filter(|note| gesture.preview_key == Some((note.channel, note.pitch)))
                {
                    self.preview_piano_note(note.channel, note.pitch, note.velocity, false, cx);
                }
            } else if gesture.preview_generation == self.piano.preview_generation {
                self.stop_piano_preview(cx);
            }
        } else if let Some(error) = gesture.invalid.clone() {
            if gesture.preview_generation == self.piano.preview_generation {
                self.stop_piano_preview(cx);
            }
            gesture.restore_selection(&mut self.piano);
            self.report_piano_edit_error(error, cx);
        } else if !gesture.dragged
            && let Some(id) = gesture.delete_on_click
        {
            self.apply_piano_changes(Ok(vec![MidiChange::Delete(id)]), false, window, cx);
        } else if !gesture.dragged
            && self.piano.preview_notes
            && self.piano.tool == PianoTool::Pointer
            && matches!(gesture.mode, Drag::Left | Drag::Right | Drag::Value)
            && let Some(note) = self.piano_active_note()
        {
            // A click on a handle selects a note; dragging the handle is silent.
            self.preview_piano_note(note.channel, note.pitch, note.velocity, false, cx);
        }
        cx.notify();
    }

    fn piano_active_note(&self) -> Option<MidiNote> {
        let id = self.piano.active?;
        phrase(self.piano_clip()?)?
            .notes()
            .iter()
            .find(|note| note.id == id)
            .copied()
    }

    fn schedule_piano_scroll(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(map) = self.piano_map(window) else {
            return;
        };
        let Some(gesture) = &mut self.piano.gesture else {
            return;
        };
        if !gesture.dragged || gesture.scroller_pending || matches!(gesture.mode, Drag::Value) {
            return;
        }
        let edge = unit(12.).to_pixels(window.rem_size());
        let at = gesture.pointer;
        let step = |at: Pixels, low: Pixels, high: Pixels| {
            if at < low + edge {
                -1.
            } else if at > high - edge {
                1.
            } else {
                0.
            }
        };
        let x = f64::from(step(at.x, map.notes.left(), map.notes.right()))
            * map.beats_over(map.notes.size.width / 50.);
        let y = if matches!(gesture.mode, Drag::Move | Drag::Box { .. }) {
            step(at.y, map.notes.top(), map.notes.bottom()) / 2.
        } else {
            0.
        };
        if (x == 0. || (map.first + x).clamp(0., map.max_first(map.span)) == map.first)
            && (y == 0. || (map.top_row + y).clamp(0., 128. - map.rows()) == map.top_row)
        {
            return;
        }
        gesture.scroller_pending = true;
        let identity = gesture.identity;
        let origin = gesture.origin_pointer;
        let weak = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            weak.update(cx, |app, cx| {
                let Some(gesture) = &mut app.piano.gesture else {
                    return;
                };
                if gesture.identity != identity || gesture.origin_pointer != origin {
                    return;
                }
                gesture.scroller_pending = false;
                let pointer = gesture.pointer;
                if pointer != at {
                    app.schedule_piano_scroll(window, cx);
                    return;
                }
                let Some(map) = app.piano_map(window) else {
                    return;
                };
                if app.piano.view.pan(x, y, &map) {
                    app.update_piano_gesture(pointer, window, true, cx);
                    cx.notify();
                    app.schedule_piano_scroll(window, cx);
                }
            })
            .ok();
        });
    }
}

fn snap_relative(grid: Grid, origin: u64, pulse: i64, tempo: &TempoMap) -> i64 {
    let origin = i128::from(origin);
    (grid.snap_pulse(origin + i128::from(pulse), tempo) - origin) as i64
}

trait NearestStem: Iterator<Item = Event> + Sized {
    fn find_nearest(
        self,
        at: Point<Pixels>,
        map: &Map,
        percent: f32,
        tolerance: Pixels,
    ) -> Option<Event> {
        self.filter_map(|event| {
            let strength = match event {
                Event::Note(note) => super::super::velocity_level(note.velocity, percent),
                Event::Cc(cc) => cc.value,
            };
            let head = map.stem(event.pulse(), strength);
            let dx = (head.x - at.x).abs();
            let dy = (head.y - at.y).abs();
            (head.x >= map.lane.left() && dx <= tolerance && at.y >= head.y - tolerance)
                .then_some((event, dx + dy))
        })
        .min_by(|(_, left), (_, right)| {
            left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(event, _)| event)
    }
}
impl<I: Iterator<Item = Event>> NearestStem for I {}

impl super::super::Painter<'_> {
    fn roll(
        &mut self,
        map: &Map,
        phrase: &MidiPhrase,
        track: ChannelId,
        piano: &RollPaint,
        percent: f32,
        playhead: f64,
    ) {
        let p = self.colors;
        let detail = p.track(track).0;
        self.window.paint_quad(fill(map.bounds, p.panel));
        self.window.paint_quad(fill(map.ruler, p.ruler));
        let left = map.x(0);
        let right = map.x(map.length());
        for (area, part) in [
            (map.notes, p.piano_part),
            (map.lane, p.piano_controller_part),
        ] {
            self.window.paint_quad(fill(area, p.piano_background));
            if let Some(part_bounds) = intersection(
                Bounds::new(
                    point(left, area.top()),
                    size(right - left, area.size.height),
                ),
                area,
            ) {
                self.window.paint_quad(fill(part_bounds, part));
                if area == map.notes {
                    for pitch in map.visible_pitches().filter(|p| is_accidental(*p)) {
                        let stripe = Bounds::new(
                            point(part_bounds.left(), map.y(pitch)),
                            size(part_bounds.size.width, map.row),
                        );
                        if let Some(stripe) = intersection(stripe, part_bounds) {
                            self.window.paint_quad(fill(stripe, p.piano_part_stripe));
                        }
                    }
                }
                self.rect(
                    part_bounds.origin,
                    size(part_bounds.size.width, self.pixel),
                    p.well,
                );
                self.rect(
                    point(part_bounds.left(), part_bounds.bottom() - self.pixel),
                    size(part_bounds.size.width, self.pixel),
                    p.well,
                );
            }
            self.time_grid(area, &map.axis, piano.grid);
            for x in [left, right] {
                if (area.left()..area.right()).contains(&x) {
                    self.rect(
                        point(x, area.top()),
                        size(self.pixel, area.size.height),
                        p.well,
                    );
                }
            }
        }
        self.ruler_ticks(map.ruler, &map.axis, piano.grid);
        self.piano_keys(map, piano.pressed_keys);
        self.piano_controller_scale(map);
        let visible = map.visible_pulses();
        let start = visible.start;
        for note in piano.index.visible(phrase, visible) {
            let velocity = super::super::velocity_level(note.velocity, percent);
            let opacity = 0.38 + 0.62 * f32::from(velocity) / 127.;
            let selected = piano.selected.contains(&note.id);
            let bounds = map.note(note);
            if let Some(rect) = intersection(bounds, map.notes) {
                self.window.paint_quad(fill(rect, detail.opacity(opacity)));
                if selected {
                    self.window
                        .paint_quad(outline(rect, p.text, BorderStyle::Solid));
                    let grip = unit(4.).to_pixels(self.rem);
                    if bounds.size.width > grip * 4. {
                        for x in [bounds.left() + grip, bounds.right() - grip] {
                            if rect.left() <= x && x < rect.right() {
                                self.rect(
                                    point(x, rect.top() + self.pixel),
                                    size(self.pixel, rect.size.height - self.pixel * 2.),
                                    p.text.opacity(0.7),
                                );
                            }
                        }
                    }
                }
            }
            if piano.lane.accepts(Event::Note(*note)) && note.start_pulse >= start {
                self.roll_stem(map, note.start_pulse, velocity, selected, detail);
            }
        }
        if piano.lane != Lane::Velocity {
            for cc in map
                .points_in_view(phrase)
                .iter()
                .filter(|&&cc| piano.lane.accepts(Event::Cc(cc)))
            {
                self.roll_stem(
                    map,
                    cc.pulse,
                    cc.value,
                    piano.selected.contains(&cc.id),
                    detail,
                );
            }
        }
        for mark in &piano.marks {
            let (bounds, area) = match mark.event {
                Event::Note(note) => {
                    let x = map.beat_x(mark.beats.start);
                    let end = map.beat_x(mark.beats.end);
                    (
                        Bounds::new(
                            point(x, map.y(note.pitch) + map.row * 0.125),
                            size((end - x).max(map.pixel), map.row * 0.75),
                        ),
                        map.notes,
                    )
                }
                Event::Cc(cc) if piano.lane.accepts(mark.event) => {
                    let stem = point(
                        map.beat_x(mark.beats.start),
                        map.lane.bottom() - map.lane.size.height * (f32::from(cc.value) / 127.),
                    );
                    let width = unit(8.).to_pixels(self.rem);
                    (
                        Bounds::new(point(stem.x, stem.y - width / 2.), size(width, width)),
                        map.lane,
                    )
                }
                Event::Cc(_) => continue,
            };
            if let Some(border) = intersection(bounds, area) {
                self.window
                    .paint_quad(outline(border, p.ink, BorderStyle::Dashed));
                self.label(mark.label.clone(), border.origin, map.row);
            }
        }
        if let Some((pulse, pitch, at)) = piano.selection_box {
            let x0 = map.notes.left()
                + px(map
                    .axis
                    .x(pulse_to_beat(map.pulses.start) + pulse as f64 / MIDI_PPQ as f64));
            let y0 = map.notes.top() + map.row * (f32::from(127 - pitch) - map.top_row);
            if let Some(rect) = intersection(
                Bounds::new(
                    point(x0.min(at.x), y0.min(at.y)),
                    size(
                        (x0 - at.x).abs().max(self.pixel),
                        (y0 - at.y).abs().max(self.pixel),
                    ),
                ),
                map.notes,
            ) {
                self.window.paint_quad(fill(rect, p.selected.opacity(0.35)));
                self.window
                    .paint_quad(outline(rect, p.secondary, BorderStyle::Solid));
            }
        }
        if self.window.is_window_active() && piano.focus.is_focused(self.window) {
            let bounds = Bounds::new(
                point(map.x(piano.cursor.pulse), map.y(piano.cursor.pitch)),
                size(unit(4.).to_pixels(self.rem), map.row),
            );
            if let Some(bounds) = intersection(bounds, map.notes) {
                self.window.paint_quad(fill(bounds, p.accent));
            }
            self.window.paint_quad(outline(
                map.bounds,
                if piano.invalid { p.danger } else { p.accent },
                BorderStyle::Solid,
            ));
        }
        if phrase.notes().is_empty() {
            self.label(
                m::EMPTY_PIANO.text(self.cx),
                map.notes.origin
                    + point(unit(8.).to_pixels(self.rem), unit(8.).to_pixels(self.rem)),
                map.row,
            );
        }
        let x = map.beat_x(playhead);
        if x >= map.ruler.left() && x < map.ruler.right() {
            self.rect(
                point(x, map.ruler.top()),
                size(self.pixel, map.bounds.size.height),
                p.text,
            );
        }
    }

    fn piano_keys(&mut self, map: &Map, pressed: u128) {
        let p = self.colors;
        let keyboard = Bounds::new(
            point(map.bounds.left(), map.notes.top()),
            size(map.notes.left() - map.bounds.left(), map.notes.size.height),
        );
        for accidental in [false, true] {
            for pitch in map
                .visible_pitches()
                .filter(|p| is_accidental(*p) == accidental)
            {
                let top = map.y(pitch);
                let (y, bottom, width) = if accidental {
                    (top, top + map.row, keyboard.size.width * ACCIDENTAL_WIDTH)
                } else {
                    let above = f32::from(u8::from(pitch < 127 && is_accidental(pitch + 1)));
                    let below = f32::from(u8::from(pitch > 0 && is_accidental(pitch - 1)));
                    (
                        top - map.row * above / 2.,
                        top + map.row * (1. + below / 2.),
                        keyboard.size.width,
                    )
                };
                if let Some(key) = intersection(
                    Bounds::new(point(keyboard.left(), y), size(width, bottom - y)),
                    keyboard,
                ) {
                    let fill_color = if pressed & (1 << pitch) != 0 {
                        p.tool_selected
                    } else if accidental {
                        p.piano_accidental_key
                    } else {
                        p.piano_natural_key
                    };
                    let line_color = if accidental { p.well } else { p.piano_key_line };
                    self.window.paint_quad(fill(key, fill_color));
                    self.rect(
                        point(key.left(), key.bottom() - self.pixel),
                        size(key.size.width, self.pixel),
                        line_color,
                    );
                    if pitch % 12 == 0
                        && top >= keyboard.top()
                        && top + map.row <= keyboard.bottom()
                    {
                        let color = if pressed & (1 << pitch) != 0 {
                            p.tool_selected_icon
                        } else {
                            p.piano_key_label
                        };
                        self.paint_label_color(
                            pitch_name(pitch),
                            point(keyboard.right() - unit(18.).to_pixels(self.rem), top),
                            map.row,
                            CAPTION_SIZE,
                            color,
                        );
                    }
                }
            }
        }
        self.rect(
            point(keyboard.right() - self.pixel, keyboard.top()),
            size(self.pixel, keyboard.size.height),
            p.well,
        );
    }

    fn piano_controller_scale(&mut self, map: &Map) {
        let p = self.colors;
        let left = map.bounds.left();
        let right = map.lane.left();
        let height = map.lane.size.height;
        let top = map.lane.top();
        let bounds = Bounds::new(point(left, top), size(right - left, height));
        self.window.paint_quad(fill(bounds, p.panel));
        self.window
            .paint_quad(outline(bounds, p.well, BorderStyle::Solid));
        let label_height = unit(11.).to_pixels(self.rem);
        for step in 0..=8 {
            let y = (top + height * (step as f32 / 8.)).min(map.lane.bottom() - self.pixel);
            let label = match step {
                0 => Some("127"),
                4 => Some("64"),
                8 => Some("0"),
                _ => None,
            };
            let tick = unit(if label.is_some() { 5. } else { 3. }).to_pixels(self.rem);
            self.rect(point(right - tick, y), size(tick, self.pixel), p.secondary);
            if let Some(label) = label {
                self.paint_label_color(
                    label,
                    point(
                        right - unit(26.).to_pixels(self.rem),
                        (y - label_height / 2.)
                            .clamp(top, (map.lane.bottom() - label_height).max(top)),
                    ),
                    label_height,
                    CAPTION_SIZE,
                    p.caption,
                );
            }
        }
    }

    fn roll_stem(&mut self, map: &Map, pulse: u64, value: u8, selected: bool, detail: Hsla) {
        let stem = map.stem(pulse, value);
        let width = unit(3.).to_pixels(self.rem);
        if let Some(rect) = intersection(
            Bounds::new(
                point(stem.x, stem.y.min(map.lane.bottom() - width)),
                size(width, (map.lane.bottom() - stem.y).max(width)),
            ),
            map.lane,
        ) {
            self.window
                .paint_quad(fill(rect, if selected { self.colors.text } else { detail }));
        }
    }
}

fn comparison_event(value: &foil_project::review::music::MusicValue) -> Option<(ClipId, Event)> {
    use foil_project::review::music::MusicValue;
    match value {
        MusicValue::Note { clip, note } => Some((*clip, Event::Note(*note))),
        MusicValue::Cc { clip, point } => Some((*clip, Event::Cc(*point))),
        _ => None,
    }
}

fn intersection(a: Bounds<Pixels>, b: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    let left = a.left().max(b.left());
    let right = a.right().min(b.right());
    let top = a.top().max(b.top());
    let bottom = a.bottom().min(b.bottom());
    (left < right && top < bottom)
        .then(|| Bounds::new(point(left, top), size(right - left, bottom - top)))
}

#[cfg(test)]
mod tests {
    use super::{
        Grid, MidiClipInput, MidiEdit, MidiOp, NoteIndex, NoteInput, PIANO_NAME, phrase,
        snap_relative,
    };
    use crate::editor::piano::bars_length;
    use foil_project::{
        session::{Command, Session},
        time::{MIDI_PPQ, MeterChange, TempoMap},
    };

    #[test]
    fn tempo_map_piano_bars_and_snap_follow_meter_changes() {
        let audio = TempoMap::audio();
        let map = TempoMap::new(
            audio.points().to_vec(),
            vec![
                MeterChange::new(1, 4, 4).unwrap(),
                MeterChange::new(2, 7, 16).unwrap(),
                MeterChange::new(3, 3, 4).unwrap(),
            ],
        )
        .unwrap();
        assert_eq!(bars_length(&map, 0, 3), Some(3840 + 1680 + 2880));
        // A start inside a bar still counts that bar's meter first.
        assert_eq!(bars_length(&map, 4000, 2), Some(1680 + 2880));
        assert_eq!(bars_length(&map, 0, u64::MAX), None);
        // A clip starting mid-bar snaps to the grid restarted at bar 3 (pulse 5520).
        assert_eq!(
            snap_relative(Grid::Quarter, 960, 5500 - 960, &map),
            5520 - 960
        );
        assert_eq!(
            snap_relative(Grid::Quarter, 960, 6470 - 960, &map),
            6480 - 960
        );
    }

    #[test]
    fn held_note_from_an_earlier_block_is_still_visible_after_panning() {
        let mut session = Session::empty();
        let notes = std::iter::once(NoteInput::new(0, 60, 0, 257, 96))
            .chain((1..=257).map(|pulse| NoteInput::new(0, 61, pulse, 1, 96)))
            .collect();
        session
            .execute(Command::Midi(MidiEdit::new(
                &session,
                vec![MidiOp::AddTrack {
                    name: PIANO_NAME.into(),
                    clips: vec![MidiClipInput::new("Test", 0, 4 * MIDI_PPQ, notes, vec![])],
                }],
            )))
            .unwrap();
        let phrase = phrase(&session.clips()[0]).unwrap();
        let index = NoteIndex::new(phrase);
        let onsets = |range| {
            index
                .visible(phrase, range)
                .map(|note| note.start_pulse)
                .collect::<Vec<_>>()
        };
        assert_eq!(onsets(255..257), [0, 255, 256]);
        assert_eq!(onsets(257..258), [257]);
    }
}
