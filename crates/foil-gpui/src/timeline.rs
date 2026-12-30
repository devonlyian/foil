use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use foil_project::{
    review::{Row, Status},
    session::{
        BARS, Channel, ChannelId, Clip, ClipId, Command, Material, Param, RANGE, Session,
        timing::MarkerBase,
    },
    time::{MIDI_PPQ, TICKS_PER_SECOND, TempoMap, Time},
};

use gpui_kit::{
    component::{
        Disableable, Selectable,
        button::Button,
        menu::{ContextMenuExt, DropdownMenu as _, PopupMenu, PopupMenuItem},
        scroll::Scrollbar,
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};

use crate::{
    adjustment::Site,
    app_assets::StudioIcon,
    arrange::{FoilApp, Inspector, Overview, button, column, row, toolbar_icon_button},
    browser::InstrumentDrag,
    clip_edit::{ToggleClipSelection, Tool, audio_timing::track_tempo_menu, menu::tool_menu},
    document::PrintRequest,
    editor::material,
    import::ImportTarget,
    layout::{
        ARRANGE_STRIP_HEIGHT, LANE_SCROLL_WIDTH, Layout, Panels, RULER_HEIGHT, RULER_RULE_HEIGHT,
        RULER_STRIP_HEIGHT, RULER_TICKS_HEIGHT,
    },
    messages::{
        self, Locale, analysis as analysis_copy, audio_timing as timing_copy,
        clip_edit as edit_copy, editor as piano_copy, import as import_copy, mixer as mixer_copy,
        overlaps as overlap_copy, print as print_copy, recording as rec, timeline as m,
        transport::elapsed_time,
    },
    recording::RecordingSetup,
    theme::{CAPTION_SIZE, MONO, Palette, RULER_TEXT_SIZE, palette, unit},
    waveforms::WaveSpan,
};

mod axis;
pub(crate) use axis::{AxisScale, TimeAxis};
mod automation;
use automation::AutomationLane;
pub(crate) use automation::AutomationLocation;
mod chrome;
mod gesture;
pub(crate) mod globals;
use globals::GlobalTracks;

/// The demo song is fixed 4/4: sixteen bars in detail, `BARS` bars in the overview.
const DETAIL_END: f64 = 64.;
const SONG_END: f64 = BARS as f64 * 4.;
/// Narrowest span (quarter notes) a resize opens with.
const MIN_DEFAULT_SPAN: f64 = 4.;

const HEADER_STRIPE_WIDTH: f32 = 10.;
const HEADER_NUMBER_WIDTH: f32 = 25.;
const HEADER_CONTROL_WIDTH: f32 = 23.;
const HEADER_ROW_HEIGHT: f32 = 22.;
const HEADER_ROUTING_WIDTH: f32 = 132.;
const HEADER_INLINE_MIN_WIDTH: f32 = 208.;

/// The channels Arrange gives a row: the tracks, then the groups.
pub(crate) fn timeline_channels(session: &Session) -> impl Iterator<Item = &Channel> + Clone {
    session
        .channels()
        .iter()
        .filter(|channel| channel.id().can_send())
}

pub(crate) fn source_track_menu(
    mut menu: PopupMenu,
    view: WeakEntity<FoilApp>,
    cx: &App,
) -> PopupMenu {
    let Some(app) = view.upgrade() else {
        return menu;
    };
    let app = app.read(cx);
    let channels = app.session.channels();
    let mut names = HashMap::new();
    for channel in channels.iter().filter(|channel| channel.id().is_source()) {
        *names.entry(channel.name()).or_insert(0usize) += 1;
    }
    if names.is_empty() {
        return menu.item(PopupMenuItem::new(m::NO_SOURCE_TRACKS.text(cx)).disabled(true));
    }

    let origin = app.session.origin();
    for (ix, channel) in channels.iter().enumerate() {
        let id = channel.id();
        if !id.is_source() {
            continue;
        }
        let name = if names[channel.name()] > 1 {
            format!("{} · {}", ix + 1, channel.name()).into()
        } else {
            SharedString::from(channel.shared_name())
        };
        let view = view.clone();
        menu = menu.item(
            PopupMenuItem::new(name)
                .checked(app.selected == id)
                .on_click(move |_, window, cx| {
                    view.update(cx, |app, cx| {
                        if app.session.origin() == origin
                            && app.session.channel(id).is_some()
                            && (app.session.is_demo() || app.music_pointer_allowed(cx))
                        {
                            app.select_channel(id, window, cx);
                            app.reveal_timeline_channel(id, window);
                            app.reveal_mix_channel(id, window);
                            app.refresh_waveforms(window);
                            cx.notify();
                        }
                    })
                    .ok();
                }),
        );
    }
    menu.scrollable(true)
}

#[derive(Clone, Copy)]
struct TrackHeaderLayout {
    width: f32,
    inline: bool,
    compact: bool,
    details: bool,
    top_inset: f32,
    slider: bool,
    routing: bool,
}

impl TrackHeaderLayout {
    fn new(layout: Layout) -> Self {
        let [_, overview, tiny, small, _, medium, ..] = Panels::LANE_HEIGHTS;
        let inline = layout.header >= HEADER_INLINE_MIN_WIDTH;
        Self {
            width: layout.header,
            inline,
            compact: layout.lane < overview || !inline && layout.lane < tiny,
            details: layout.lane >= small || inline && layout.lane >= tiny,
            top_inset: if layout.lane >= overview { 2. } else { 0. },
            slider: layout.lane >= small,
            routing: layout.lane >= medium,
        }
    }

    fn detail_inset(self) -> f32 {
        if self.inline { HEADER_NUMBER_WIDTH } else { 4. }
    }
}

#[derive(Clone, Copy)]
struct HeaderToggle {
    active: bool,
    disabled: bool,
}

#[cfg_attr(debug_assertions, inline(never))]
fn header_control_segment(control: Button, separator: bool, p: Palette) -> AnyElement {
    div()
        .h_full()
        .w(unit(HEADER_CONTROL_WIDTH))
        .flex_none()
        .when(separator, |d| d.border_l_1().border_color(p.header_edge))
        .child(control.w_full().min_w_0().h_full().px_0().rounded_none())
        .into_any_element()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Grid {
    Whole,
    Half,
    Quarter,
    Eighth,
    #[default]
    Sixteenth,
    ThirtySecond,
    SixtyFourth,
}

impl Grid {
    pub(crate) const ALL: [Self; 7] = [
        Self::Whole,
        Self::Half,
        Self::Quarter,
        Self::Eighth,
        Self::Sixteenth,
        Self::ThirtySecond,
        Self::SixtyFourth,
    ];

    pub(crate) const fn pulses(self) -> u64 {
        (MIDI_PPQ * 4) / (1 << self as u32)
    }

    pub(crate) const fn beats(self) -> f64 {
        self.pulses() as f64 / MIDI_PPQ as f64
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Whole => "1/1",
            Self::Half => "1/2",
            Self::Quarter => "1/4",
            Self::Eighth => "1/8",
            Self::Sixteenth => "1/16",
            Self::ThirtySecond => "1/32",
            Self::SixtyFourth => "1/64",
        }
    }
}
const ZOOM_MIN: f64 = 1.;
const ZOOM_MAX: f64 = 512.;
/// Studio Pro's default zoom: a beat is 50 pt wide (a 4/4 bar is 200 pt) at every window size.
const DEFAULT_BEAT_WIDTH: f32 = 50.;
/// Studio Pro's ruler numbers sit 2.5 pt lower than a top-aligned 12 pt line.
const RULER_TEXT_TOP: f32 = 2.5;
/// Narrowest beat (pt) that gets a `bar.beat` ruler label.
const RULER_BEAT_LABEL_MIN: f64 = 36.;
/// Narrowest spacing (pt) of numbered bars, and of bar lines in the grid.
const RULER_BAR_LABEL_MIN: f64 = 48.;
const GRID_BAR_MIN: f64 = 2.;
const WHEEL_ZOOM_STEP: f32 = 40.;
/// Lower lanes show where a channel is covered without the name of what covers it.
const MASKED_NAME_MIN_LANE: f32 = 48.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RulerUnit {
    #[default]
    Bars,
    Seconds,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Viewport {
    pub(crate) first: f64,
    pub(crate) span: f64,
    pub(crate) snap_enabled: bool,
    pub(crate) grid: Grid,
    pub(crate) ruler_unit: RulerUnit,
    pub(crate) adaptive_grid: Option<Grid>,
    zoomed: bool,
    manual: bool,
    demo: bool,
    play_end: f64,
    take_end: f64,
    recording_end: f64,
    marker_end: f64,
    /// Bar line at or after all content and map changes; outside the demo, panning
    /// reaches one view past it.
    content_end: f64,
    pub(crate) scale: AxisScale,
}

impl Viewport {
    fn new(wide: bool) -> Self {
        Self::for_mode(wide, true, 0.)
    }

    /// `width` is the visible timeline width in pt; the demo keeps its fixed comparison spans.
    fn for_mode(wide: bool, demo: bool, width: f32) -> Self {
        Self {
            first: if demo && !wide { 8. } else { 0. },
            span: if demo {
                if wide { 64. } else { 32. }
            } else {
                (f64::from(width) / f64::from(DEFAULT_BEAT_WIDTH)).clamp(MIN_DEFAULT_SPAN, ZOOM_MAX)
            },
            snap_enabled: true,
            grid: Grid::default(),
            ruler_unit: RulerUnit::default(),
            adaptive_grid: None,
            zoomed: false,
            manual: false,
            demo,
            play_end: if demo { DETAIL_END } else { 0. },
            take_end: 0.,
            recording_end: 0.,
            marker_end: 0.,
            content_end: 0.,
            scale: AxisScale::default(),
        }
    }

    pub(crate) fn pan_end(self) -> f64 {
        if self.demo {
            DETAIL_END
        } else {
            self.content_end + self.span
        }
    }

    /// Call after the content ends or the map changes.
    fn refresh_end(&mut self, map: &TempoMap) {
        let last_tempo = map.points().last().map_or(0, |point| point.pulse());
        let last_meter = map
            .meters()
            .last()
            .and_then(|meter| map.bar_start(meter.bar()).ok())
            .unwrap_or(0);
        let end = self
            .play_end
            .max(self.take_end)
            .max(self.recording_end)
            .max(self.marker_end)
            .max(last_tempo.max(last_meter) as f64 / MIDI_PPQ as f64);
        // Project ticks may put an end that sits on a bar line just past it.
        let pulse = (end * MIDI_PPQ as f64 - 1e-6).ceil().max(0.) as u64;
        let position = map.position(pulse);
        let line = if position.beat() == 1 && position.offset() == 0 {
            pulse
        } else {
            map.bar_start(position.bar() + 1).unwrap_or(pulse)
        };
        self.content_end = line as f64 / MIDI_PPQ as f64;
    }

    fn overview_end(self) -> f64 {
        if self.demo { SONG_END } else { self.pan_end() }
    }

    pub(crate) fn arrange_grid(self) -> Grid {
        self.adaptive_grid.unwrap_or(self.grid)
    }

    fn refresh_adaptive_grid(&mut self, width: f32) {
        if self.adaptive_grid.is_some() {
            self.adaptive_grid = Some(
                Grid::ALL
                    .into_iter()
                    .rev()
                    .find(|grid| {
                        grid.pulses() >= self.grid.pulses()
                            && grid.beats() * f64::from(width) / self.span >= 8.
                    })
                    .unwrap_or(Grid::Whole),
            );
        }
    }

    pub(crate) fn snap_beat(self, beat: f64, bypass: bool, map: &TempoMap) -> f64 {
        if self.snap_enabled && !bypass {
            self.arrange_grid().snap_beat(beat, map)
        } else {
            beat
        }
    }

    pub(crate) fn snapped(self, beat: f64, map: &TempoMap) -> f64 {
        self.snap_beat(beat, false, map).clamp(0., self.pan_end())
    }

    pub(crate) fn step_cursor(self, beat: f64, later: bool, map: &TempoMap) -> f64 {
        let next = if self.snap_enabled {
            self.arrange_grid().next_beat(beat, later, map)
        } else {
            beat + if later { 1. } else { -1. } / MIDI_PPQ as f64
        };
        next.clamp(0., self.pan_end())
    }

    pub(crate) fn axis(self, width: f32, map: &TempoMap) -> TimeAxis {
        TimeAxis::new(self.first, self.span, width, map, self.scale)
    }

    fn overview_axis(self, width: f32, map: &TempoMap) -> TimeAxis {
        TimeAxis::new(0., self.overview_end(), width, map, self.scale)
    }

    fn contains(self, beat: f64) -> bool {
        (self.first..self.first + self.span).contains(&beat)
    }

    fn resize(&mut self, wide: bool, width: f32) {
        if !self.manual && !self.zoomed {
            let default = Self::for_mode(wide, self.demo, width);
            self.first = default.first;
            self.span = default.span;
        }
        self.refresh_adaptive_grid(width);
    }

    pub(crate) fn zoom_available(self, direction: i32) -> bool {
        !self.demo
            && match direction.cmp(&0) {
                std::cmp::Ordering::Greater => self.span > ZOOM_MIN,
                std::cmp::Ordering::Less => self.span < ZOOM_MAX,
                std::cmp::Ordering::Equal => self.zoomed || self.manual,
            }
    }

    /// Keeps `anchor` at the same place on screen.
    fn zoom_at(&mut self, anchor: f64, span: f64, map: &TempoMap) -> bool {
        let span = span.clamp(ZOOM_MIN, ZOOM_MAX);
        if span == self.span {
            return false;
        }
        let first = self.axis(1., map).zoom_first(anchor, span);
        self.span = span;
        self.first = first.clamp(0., self.pan_end() - span);
        self.zoomed = true;
        true
    }

    fn reset_zoom(&mut self, wide: bool, width: f32) {
        self.zoomed = false;
        self.manual = false;
        self.resize(wide, width);
    }

    fn pan(&mut self, first: f64) -> bool {
        let first = first.clamp(0., self.pan_end() - self.span);
        if first == self.first {
            return false;
        }
        self.first = first;
        self.manual = true;
        true
    }

    fn locate(&mut self, start: f64, end: f64) {
        if start < self.first || end - start >= self.span {
            self.pan(start);
        } else if end > self.first + self.span {
            self.pan(end - self.span);
        }
    }

    fn reveal_beat(&mut self, beat: f64) -> bool {
        if beat < self.first {
            self.pan(beat)
        } else if beat >= self.first + self.span {
            self.pan(beat - self.span / 2.)
        } else {
            false
        }
    }
}

pub(crate) fn pointer_sweeps(
    bounds: Bounds<Pixels>,
    from: Point<Pixels>,
    to: Point<Pixels>,
) -> bool {
    let mut enter = 0_f32;
    let mut leave = 1_f32;
    for (start, end, low, high) in [
        (from.x, to.x, bounds.left(), bounds.right()),
        (from.y, to.y, bounds.top(), bounds.bottom()),
    ] {
        let delta = end - start;
        if delta == Pixels::ZERO {
            if start < low || start >= high {
                return false;
            }
        } else {
            let a = (low - start) / delta;
            let b = (high - start) / delta;
            enter = enter.max(a.min(b));
            leave = leave.min(a.max(b));
            if enter > leave {
                return false;
            }
        }
    }
    enter <= leave
}

fn zoom_modifier(modifiers: Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        modifiers.platform
    } else {
        modifiers.control
    }
}

fn wheel_zoom_steps(remainder: &mut f32, delta: f32) -> i32 {
    if delta.is_sign_positive() != remainder.is_sign_positive() {
        *remainder = 0.;
    }
    let total = *remainder + delta;
    *remainder = total % 1.;
    // More than nine steps cannot affect the 1–512 beat span.
    (total as i32).clamp(-9, 9)
}

struct TrackView {
    automation_group: FocusHandle,
    automation_focus: FocusHandle,
    _automation_blur: Subscription,
    row_focus: FocusHandle,
    name_focus: FocusHandle,
    actions_focus: FocusHandle,
    overview_detail: Vec<(f64, f64)>,
    /// Sorted by start. Priority between overlapping clips is applied when drawing.
    clips: Vec<ClipId>,
    /// The latest end among `clips[..=i]`, so overlaps are found by bisection. Empty in the demo.
    ends: Vec<Time>,
    _focus: Subscription,
}

struct ClipView {
    clip: Arc<Clip>,
    focus: FocusHandle,
}

#[derive(Clone, Copy, PartialEq)]
struct DropPreview {
    target: ImportTarget,
    count: usize,
    conflict: Option<crate::messages::Message>,
}

#[derive(Clone, Copy, PartialEq)]
struct LaneGeometry {
    bounds: Bounds<Pixels>,
    scroll: Pixels,
    rem: Pixels,
    scale: f32,
}

struct TabContinuation {
    focus: FocusHandle,
    _subscription: Subscription,
}

struct LoopDrag {
    anchor: f64,
    cursor: f64,
    press: Pixels,
}

struct RulerDrag {
    start: Point<Pixels>,
    axis: TimeAxis,
    viewport: Viewport,
    identity: (u64, u64),
    dragged: bool,
}

pub(crate) struct Timeline {
    pub(crate) globals: GlobalTracks,
    automation: AutomationLane,
    viewport: Viewport,
    ruler: FocusHandle,
    overview: FocusHandle,
    chrome: chrome::ArrangeStrip,
    tracks: BTreeMap<ChannelId, TrackView>,
    clips: BTreeMap<ClipId, ClipView>,
    order: Vec<ChannelId>,
    continuation: Option<[TabContinuation; 2]>,
    _ruler_blur: Option<Subscription>,
    pending_header_focus: Cell<Option<ChannelId>>,
    pending_clip_focus: Cell<Option<ClipId>>,
    gesture: Option<gesture::Gesture>,
    drop_preview: Option<DropPreview>,
    instrument_drop: Option<(InstrumentDrag, InstrumentDrop)>,
    keyboard_drop: Option<ExternalPaths>,
    window_bounds: Rc<Cell<Bounds<Pixels>>>,
    lane_geometry: Rc<Cell<Option<LaneGeometry>>>,
    ruler_bounds: Rc<Cell<Bounds<Pixels>>>,
    overview_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// How far across the overview's viewport box the pointer holds it, `0..=1`.
    grab: Option<f64>,
    loop_drag: Option<LoopDrag>,
    ruler_drag: Option<RulerDrag>,
    wheel_zoom_remainder: f32,
}

#[derive(Clone, Copy, PartialEq)]
enum InstrumentDrop {
    Empty(f64),
    Occupied,
    Outside,
}

impl Timeline {
    pub(crate) fn new(wide: bool, width: f32, demo: bool, cx: &mut App) -> Self {
        Self {
            viewport: if demo {
                Viewport::new(wide)
            } else {
                Viewport::for_mode(wide, false, width)
            },
            globals: GlobalTracks::new(cx),
            automation: AutomationLane::default(),
            ruler: cx.focus_handle().tab_stop(true),
            overview: cx.focus_handle().tab_stop(true),
            chrome: chrome::ArrangeStrip::new(cx),
            tracks: BTreeMap::new(),
            clips: BTreeMap::new(),
            order: Vec::new(),
            continuation: None,
            _ruler_blur: None,
            pending_header_focus: Cell::default(),
            pending_clip_focus: Cell::default(),
            gesture: None,
            drop_preview: None,
            instrument_drop: None,
            keyboard_drop: None,
            window_bounds: Rc::default(),
            lane_geometry: Rc::default(),
            ruler_bounds: Rc::default(),
            overview_bounds: Rc::default(),
            grab: None,
            loop_drag: None,
            ruler_drag: None,
            wheel_zoom_remainder: 0.,
        }
    }

    pub(crate) fn connect(
        &mut self,
        session: &Session,
        window: &mut Window,
        cx: &mut Context<FoilApp>,
    ) {
        if !session.is_demo() && self.continuation.is_none() {
            self._ruler_blur = Some(cx.on_blur(&self.ruler, window, |app, _, _| {
                if let Some(edit) = &mut app.clip_edit
                    && edit.selection.is_none()
                {
                    edit.range = None;
                }
            }));
            self.continuation = Some([false, true].map(|later| {
                let focus = cx.focus_handle().tab_stop(true);
                let subscription = cx.on_focus(&focus, window, move |app, window, cx| {
                    let visible = app.visible_timeline_rows(app.layout(window), window);
                    let ix = if later {
                        Some(visible.end)
                    } else {
                        visible.start.checked_sub(1)
                    };
                    if let Some(id) = ix.and_then(|ix| app.time.order.get(ix)).copied() {
                        app.focus_timeline_channel(id, window, cx);
                        app.refresh_waveforms(window);
                        cx.notify();
                    }
                });
                TabContinuation {
                    focus,
                    _subscription: subscription,
                }
            }));
        }
        self.order.clear();
        self.order
            .extend(timeline_channels(session).map(Channel::id));
        let stale_picker = self.automation.close_stale_picker(session, cx);
        if stale_picker {
            self.focus_ruler(window, cx);
        } else if self
            .automation
            .location
            .is_some_and(|loc| !self.automation.reaches(session, loc))
            && let Some(handle) = window.focused(cx)
            && self
                .tracks
                .values()
                .any(|track| track.automation_group.contains(&handle, window))
        {
            self.focus_ruler(window, cx);
        }
        self.restore_automation(self.automation.location, session);
        self.tracks.retain(|id, _| session.channel(*id).is_some());
        for &id in &self.order {
            self.tracks
                .entry(id)
                .or_insert_with(|| {
                    let row_focus = cx.focus_handle();
                    let focus = cx.on_focus_in(&row_focus, window, move |app, window, cx| {
                        if app.reveal_timeline_channel(id, window) {
                            app.refresh_waveforms(window);
                            cx.notify();
                        }
                    });
                    let automation_focus = cx.focus_handle().tab_stop(true);
                    let blur = cx.on_blur(&automation_focus, window, move |app, _, cx| {
                        if app.time.automation.drag.is_some()
                            && app
                                .time
                                .automation
                                .location
                                .is_some_and(|loc| loc.channel == id)
                        {
                            app.cancel_clip_gesture(cx);
                        }
                    });
                    TrackView {
                        row_focus,
                        name_focus: cx.focus_handle().tab_stop(true),
                        actions_focus: cx.focus_handle().tab_stop(true),
                        automation_group: cx.focus_handle(),
                        automation_focus,
                        _automation_blur: blur,
                        overview_detail: Vec::new(),
                        clips: Vec::new(),
                        ends: Vec::new(),
                        _focus: focus,
                    }
                })
                .clips
                .clear();
        }
        let live: HashSet<_> = session.clips().iter().map(|clip| clip.id()).collect();
        self.clips.retain(|id, _| live.contains(id));
        for clip in session.clips() {
            let view = self.clips.entry(clip.id()).or_insert_with(|| ClipView {
                clip: Arc::clone(clip),
                focus: cx.focus_handle().tab_stop(true),
            });
            if !Arc::ptr_eq(&view.clip, clip) {
                view.clip = Arc::clone(clip);
            }
            if let Some(track) = self.tracks.get_mut(&clip.channel()) {
                track.clips.push(clip.id());
            }
        }
        let tempo = session.tempo();
        let clips = &self.clips;
        for track in self.tracks.values_mut() {
            if session.is_demo() {
                track.clips.sort_unstable_by(|a, b| {
                    clips[a]
                        .clip
                        .beat_range(tempo)
                        .start
                        .total_cmp(&clips[b].clip.beat_range(tempo).start)
                        .then_with(|| a.cmp(b))
                });
            } else {
                track
                    .clips
                    .sort_unstable_by_key(|id| (clips[id].clip.time_range().unwrap().start, *id));
            }
            track.ends.clear();
            if !session.is_demo() {
                let mut latest = Time::ZERO;
                track.ends.extend(track.clips.iter().map(|id| {
                    latest = latest.max(clips[id].clip.time_range().unwrap().end);
                    latest
                }));
            }
            track.overview_detail =
                overview_detail(track.clips.iter().map(|id| clips[id].clip.as_ref()), tempo);
        }
        if !session.is_demo() {
            self.viewport.play_end = tempo.beat_at(session.end_time());
            self.viewport.take_end = session
                .takes()
                .iter()
                .map(|take| tempo.beat_at(take.time_range().end))
                .fold(0., f64::max);
            self.refresh_markers(session);
        }
    }

    pub(crate) fn refresh_markers(&mut self, session: &Session) {
        let markers = session.markers();
        let tempo = session.tempo();
        self.viewport.marker_end =
            markers
                .items()
                .last()
                .map_or(0., |marker| match markers.base() {
                    MarkerBase::Musical => marker.at() as f64 / MIDI_PPQ as f64,
                    MarkerBase::Seconds => tempo.beat_at(Time::from_ticks(marker.at())),
                });
        self.viewport.refresh_end(tempo);
        self.viewport.first = self
            .viewport
            .first
            .min(self.viewport.pan_end() - self.viewport.span);
    }

    pub(crate) fn waveform_zoom_db(&self) -> f32 {
        self.chrome.waveform_zoom_db()
    }

    /// The rows that hold clips. Group rows follow them.
    pub(crate) fn tracks(&self) -> &[ChannelId] {
        &self.order[..self.order.partition_point(|id| id.is_source())]
    }

    fn clips_in_time(
        &self,
        track: ChannelId,
        time: Range<Time>,
    ) -> impl Iterator<Item = ClipId> + '_ {
        let (clips, ends) = self
            .tracks
            .get(&track)
            .map_or((&[][..], &[][..]), |t| (&t.clips[..], &t.ends[..]));
        let first = ends.partition_point(|&end| end <= time.start);
        let start = time.start;
        clips[first..]
            .iter()
            .copied()
            .take_while(move |id| self.clips[id].clip.time_range().unwrap().start < time.end)
            .filter(move |id| self.clips[id].clip.time_range().unwrap().end > start)
    }

    pub(crate) fn range_contains_clips(&self, tracks: &[ChannelId], time: &Range<Time>) -> bool {
        !time.is_empty()
            && tracks
                .iter()
                .any(|id| self.clips_in_time(*id, time.clone()).next().is_some())
    }

    pub(crate) fn gesturing(&self) -> bool {
        self.gesture.is_some() || self.automation.drag.is_some() || self.globals.busy()
    }

    pub(crate) fn input_busy(&self) -> bool {
        self.drop_preview.is_some()
            || self.keyboard_drop.is_some()
            || self.loop_drag.is_some()
            || self.ruler_drag.is_some()
            || self.grab.is_some()
    }

    pub(crate) fn track_index(&self, id: ChannelId) -> Option<usize> {
        self.order.iter().position(|channel| *channel == id)
    }

    pub(crate) fn track_near(&self, ix: usize) -> Option<ChannelId> {
        self.order
            .get(ix.min(self.order.len().saturating_sub(1)))
            .copied()
    }

    pub(crate) fn first_clip(&self, id: ChannelId) -> Option<ClipId> {
        self.tracks.get(&id)?.clips.first().copied()
    }

    pub(crate) fn clip(&self, id: ClipId) -> Option<&Arc<Clip>> {
        self.clips.get(&id).map(|view| &view.clip)
    }

    pub(crate) fn cancel_loop_drag(&mut self) -> bool {
        self.loop_drag.take().is_some() | self.ruler_drag.take().is_some()
    }

    pub(crate) fn clear_drop_preview(&mut self) -> bool {
        self.keyboard_drop = None;
        self.drop_preview.take().is_some()
    }

    pub(crate) fn automation_location(&self) -> Option<AutomationLocation> {
        self.automation.location
    }

    pub(crate) fn restore_automation(
        &mut self,
        location: Option<AutomationLocation>,
        session: &Session,
    ) {
        self.automation.location = location
            .filter(|loc| self.automation.reaches(session, *loc))
            .map(|mut loc| {
                loc.selected = loc.selected.filter(|pulse| {
                    session.envelope(loc.param).is_some_and(|curve| {
                        curve
                            .points()
                            .binary_search_by_key(pulse, |point| point.pulse())
                            .is_ok()
                    })
                });
                loc
            });
        if self.automation.location.is_none() {
            self.automation.caller = None;
        }
    }

    fn row_metrics(&self, layout: Layout, rem: Pixels) -> RowMetrics {
        RowMetrics {
            lane: unit(layout.lane).to_pixels(rem),
            expanded: self
                .automation
                .location
                .and_then(|loc| self.track_index(loc.channel)),
            extra: unit(crate::layout::AUTOMATION_LANE_HEIGHT).to_pixels(rem),
        }
    }

    fn visible_rows(&self, height: Pixels, offset: Pixels, metrics: RowMetrics) -> Range<usize> {
        let count = self.order.len();
        if self.viewport.demo {
            return 0..count;
        }
        let first = metrics
            .owner((-offset).max(Pixels::ZERO), count)
            .unwrap_or(count)
            .saturating_sub(1);
        let bottom = height - offset;
        let end = metrics.owner(bottom, count).map_or(count, |i| {
            (i + 1 + usize::from(bottom > metrics.top(i))).min(count)
        });
        first..end.max(first)
    }

    pub(crate) fn resize(&mut self, wide: bool, width: f32) {
        self.viewport.resize(wide, width);
    }

    pub(crate) fn refresh_adaptive_grid(&mut self, width: f32) {
        self.viewport.refresh_adaptive_grid(width);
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

    pub(crate) fn follow(&mut self, beat: f64) -> bool {
        if self.loop_drag.is_some() || self.viewport.contains(beat) {
            return false;
        }
        let span = self.viewport.span;
        let first = self.viewport.first;
        self.viewport
            .pan(first + ((beat - first) / span).floor() * span)
    }

    pub(crate) fn ruler_focus(&self) -> &FocusHandle {
        &self.ruler
    }

    pub(crate) fn focus_ruler(&self, window: &mut Window, cx: &mut App) {
        self.pending_header_focus.set(None);
        self.pending_clip_focus.set(None);
        self.ruler.focus(window, cx);
    }

    fn pan_pointer(&mut self, position: Point<Pixels>, map: &TempoMap) -> bool {
        let Some(grab) = self.grab else { return false };
        let bounds = self.overview_bounds.get();
        let axis = self.viewport.overview_axis(bounds.size.width.into(), map);
        let x = (position.x - bounds.left()).into();
        self.viewport
            .pan(first_under(&axis, x, grab, self.viewport.span))
    }
}

/// The left edge of a `span`-quarter window whose drawn box has the point `grab` of the way
/// across it at `x`. On a time-linear axis the box widens and narrows with the tempo, so the
/// offset cannot be counted in beats.
fn first_under(axis: &TimeAxis, x: f32, grab: f64, span: f64) -> f64 {
    let beat = axis.beat_at(x);
    if axis.scale() == AxisScale::Beats || axis.map().is_constant() {
        return beat - grab * span;
    }
    let x = f64::from(x);
    let (mut low, mut high) = (beat - span, beat);
    for _ in 0..40 {
        let first = (low + high) * 0.5;
        let start = f64::from(axis.x(first));
        if start + (f64::from(axis.x(first + span)) - start) * grab < x {
            low = first;
        } else {
            high = first;
        }
    }
    (low + high) * 0.5
}

actions!(
    foil_timeline,
    [
        PanEarlier,
        PanLater,
        SeekEarlier,
        SeekLater,
        PanPageEarlier,
        PanPageLater,
        TrackUp,
        TrackDown,
        FirstTrack,
        LastTrack,
        ClipEarlier,
        ClipLater,
        EditClip
    ]
);

#[derive(Clone, Copy, PartialEq)]
struct RowMetrics {
    lane: Pixels,
    expanded: Option<usize>,
    extra: Pixels,
}

impl RowMetrics {
    fn top(self, i: usize) -> Pixels {
        let top = self.lane * i as f32;
        if self.expanded.is_some_and(|expanded| i > expanded) {
            top + self.extra
        } else {
            top
        }
    }

    fn owner(self, y: Pixels, rows: usize) -> Option<usize> {
        if y < Pixels::ZERO || self.lane <= Pixels::ZERO || y >= self.top(rows) {
            return None;
        }
        let mut y = y;
        if let Some(i) = self.expanded {
            if y >= self.top(i + 1) {
                y -= self.extra;
            } else if y >= self.top(i) {
                return Some(i);
            }
        }
        Some((y / self.lane).floor() as usize)
    }

    fn hit(self, y: Pixels, rows: usize) -> Option<usize> {
        let i = self.owner(y, rows)?;
        (y < self.top(i) + self.lane).then_some(i)
    }
}

pub(crate) fn bind_keys(cx: &mut App) {
    automation::bind_keys(cx);
    cx.bind_keys([
        KeyBinding::new("left", PanEarlier, Some("FoilOverview")),
        KeyBinding::new("right", PanLater, Some("FoilOverview")),
        KeyBinding::new("left", SeekEarlier, Some("FoilRuler")),
        KeyBinding::new("right", SeekLater, Some("FoilRuler")),
        KeyBinding::new("pageup", PanPageEarlier, Some("FoilRuler")),
        KeyBinding::new("pagedown", PanPageLater, Some("FoilRuler")),
        KeyBinding::new("pageup", PanPageEarlier, Some("FoilOverview")),
        KeyBinding::new("pagedown", PanPageLater, Some("FoilOverview")),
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
    pub(crate) fn resize_timeline(&mut self, window: &Window) {
        let layout = self.layout(window);
        if layout.show_arrange {
            self.time.resize(layout.wide_axis, layout.timeline);
        }
    }

    pub(crate) fn sync_recording_timeline(&mut self) {
        self.time.viewport.recording_end = if self.recording_busy() {
            let (looping, punch) = self.recording_ranges();
            let tempo = self.session.tempo();
            looping.into_iter().chain(punch).fold(
                self.time.viewport.recording_end.max(self.transport.beat),
                |end, range| end.max(tempo.beat_at(range.end)),
            )
        } else {
            0.
        };
        self.time.viewport.refresh_end(self.session.tempo());
        let end = self.time.viewport.pan_end();
        self.time.viewport.first = self
            .time
            .viewport
            .first
            .min((end - self.time.viewport.span).max(0.));
    }

    pub(crate) fn play_end_beat(&self) -> f64 {
        self.time.viewport.play_end
    }

    pub(crate) fn loop_beats(&self) -> Option<Range<f64>> {
        self.transport
            .looping
            .then(|| {
                if self.session.is_demo() {
                    RANGE
                } else {
                    self.audio_loop_beats()
                }
            })
            .filter(|range| !range.is_empty())
    }

    pub(crate) fn cursor_beat(&self, beat: f64) -> f64 {
        beat.clamp(0., self.time.viewport.pan_end())
    }

    pub(crate) fn pan_timeline(&mut self, beats: f64, window: &Window, cx: &mut Context<Self>) {
        if let Some(audio) = &mut self.audio {
            audio.follow = false;
        }
        if self.time.viewport.pan(self.time.viewport.first + beats) {
            let notified = self.cancel_clip_gesture(cx);
            self.refresh_waveforms(window);
            if !notified {
                cx.notify();
            }
        }
    }

    pub(crate) fn reveal_beat(&mut self, beat: f64) {
        if self.time.viewport.reveal_beat(beat)
            && let Some(audio) = &mut self.audio
        {
            audio.follow = false;
        }
    }

    pub(crate) fn toggle_snap(&mut self, cx: &mut Context<Self>) {
        self.time.viewport.snap_enabled = !self.time.viewport.snap_enabled;
        self.snap_changed(cx);
    }

    pub(crate) fn set_grid(&mut self, grid: Grid, window: &Window, cx: &mut Context<Self>) {
        if self.time.viewport.grid != grid {
            self.time.viewport.grid = grid;
            self.refresh_arrange_snap(window);
            self.snap_changed(cx);
        }
    }

    pub(crate) fn set_ruler_unit(&mut self, unit: RulerUnit, cx: &mut Context<Self>) {
        if self.time.viewport.ruler_unit != unit {
            self.time.viewport.ruler_unit = unit;
            cx.notify();
        }
    }

    pub(crate) fn set_adaptive_snap(
        &mut self,
        enabled: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.time.viewport.adaptive_grid.is_some() != enabled {
            self.time.viewport.adaptive_grid = enabled.then_some(self.time.viewport.grid);
            self.refresh_arrange_snap(window);
            self.snap_changed(cx);
        }
    }

    fn refresh_arrange_snap(&mut self, window: &Window) {
        if self.time.viewport.adaptive_grid.is_some() {
            self.time
                .refresh_adaptive_grid(self.layout(window).timeline);
        }
    }

    fn snap_changed(&mut self, cx: &mut Context<Self>) {
        self.cancel_clip_gesture(cx);
        self.cancel_piano_gesture(cx);
        self.cancel_take_selection(cx);
        cx.notify();
    }

    pub(crate) fn zoom_timeline(
        &mut self,
        direction: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = self.time.viewport;
        if !view.zoom_available(direction) {
            return;
        }
        if direction != 0 {
            self.zoom_timeline_to(view.span * 2_f64.powi(-direction.signum()), window, cx);
            return;
        }
        self.time.wheel_zoom_remainder = 0.;
        let layout = self.layout(window);
        self.time
            .viewport
            .reset_zoom(layout.wide_axis, layout.timeline);
        self.timeline_zoom_changed(window, cx);
    }

    fn zoom_timeline_to(&mut self, span: f64, window: &Window, cx: &mut Context<Self>) {
        let view = self.time.viewport;
        let ruler = self.time.ruler_bounds.get();
        let position = window.mouse_position();
        let map = self.session.tempo();
        let anchor = if (ruler.left()..ruler.right()).contains(&position.x)
            && self.timeline_content_bounds(window).contains(&position)
        {
            view.axis(ruler.size.width.into(), map)
                .beat_at((position.x - ruler.left()).into())
        } else if view.contains(self.transport.beat) {
            self.transport.beat
        } else {
            view.axis(1., map).beat_at(0.5)
        };
        self.time.wheel_zoom_remainder = 0.;
        if self.time.viewport.zoom_at(anchor, span, map) {
            self.timeline_zoom_changed(window, cx);
        }
    }

    fn timeline_zoom_changed(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.refresh_arrange_snap(window);
        let notified = self.cancel_clip_gesture(cx);
        if let Some(audio) = &mut self.audio {
            audio.follow = false;
        }
        self.refresh_waveforms(window);
        if !notified {
            cx.notify();
        }
    }

    pub(crate) fn reset_zoom_wheel(&mut self, modifiers: Modifiers) {
        if !zoom_modifier(modifiers) {
            self.time.wheel_zoom_remainder = 0.;
        }
    }

    pub(crate) fn monitor_zoom(window: &mut Window, app: WeakEntity<Self>) {
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture {
                app.update(cx, |app, cx| app.zoom_wheel(event, window, cx))
                    .ok();
            }
        });
    }

    fn zoom_wheel(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.source != ScrollSource::Pointer || !self.clip_pointer_allowed(window, cx) {
            return;
        }
        let step = unit(WHEEL_ZOOM_STEP).to_pixels(window.rem_size());
        let delta = event.delta.pixel_delta(step);
        let ruler = self.time.ruler_bounds.get();
        let position = event.position;
        let over_ruler = ruler.contains(&position);
        let over_lanes = self.lanes.bounds().contains(&position);
        // Global rows share the time axis but keep the plain wheel for their own scroll.
        let over_globals = self.time.globals.scroll.bounds().contains(&position)
            && (ruler.left()..ruler.right()).contains(&position.x)
            && self.layout(window).globals > 0.;
        if !over_ruler && !over_lanes && !over_globals {
            return;
        }
        if event.modifiers.control && delta.y != Pixels::ZERO {
            self.step_lane_height(delta.y > Pixels::ZERO, window, cx);
            cx.stop_propagation();
            return;
        }
        let view = self.time.viewport;
        if event.modifiers.shift || (over_ruler || over_globals) && delta.x != Pixels::ZERO {
            let dx = if delta.x == Pixels::ZERO {
                delta.y
            } else {
                delta.x
            };
            let axis = view.axis(ruler.size.width.into(), self.session.tempo());
            self.pan_timeline(axis.beat_at((-dx).into()) - view.first, window, cx);
            cx.stop_propagation();
            return;
        }
        if !over_ruler
            && !(zoom_modifier(event.modifiers)
                && (over_globals || self.lane_hit(position, window).is_some()))
        {
            return;
        }
        let delta = delta.y / step;
        if delta == 0. {
            return;
        }
        if !view.zoom_available(delta.signum() as i32) {
            self.time.wheel_zoom_remainder = 0.;
            return;
        }
        let steps = wheel_zoom_steps(&mut self.time.wheel_zoom_remainder, delta);
        cx.stop_propagation();
        if steps != 0 {
            let map = self.session.tempo();
            let axis = view.axis(ruler.size.width.into(), map);
            let anchor = axis.beat_at((position.x - ruler.left()).into());
            if self
                .time
                .viewport
                .zoom_at(anchor, view.span * 2_f64.powi(-steps), map)
            {
                self.timeline_zoom_changed(window, cx);
            }
        }
    }

    pub(crate) fn step_lane_height(
        &mut self,
        taller: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let height = self.layout(window).lane;
        let mut heights = Panels::LANE_HEIGHTS.into_iter();
        let next = if taller {
            heights.find(|value| *value > height)
        } else {
            heights.rfind(|value| *value < height)
        };
        if let Some(height) = next {
            self.change_lane_height(height, window, cx);
        }
    }

    pub(crate) fn change_lane_height(
        &mut self,
        height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = self.layout(window);
        if !before.show_arrange {
            return;
        }
        self.panels.set_lane_height(height);
        let height = self.layout(window).lane;
        if before.lane == height {
            return;
        }
        self.cancel_clip_gesture(cx);
        let rem = window.rem_size();
        let old = self.time.row_metrics(before, rem);
        let new = self.time.row_metrics(self.layout(window), rem);
        let offset = self.lanes.offset();
        let rows = self.time.order.len() + 1;
        let i = old.owner(-offset.y, rows).unwrap_or(0);
        let within = -offset.y - old.top(i);
        let top = new.top(i)
            + if within >= old.lane {
                new.lane + (within - old.lane)
            } else {
                new.lane * (within / old.lane)
            };
        let maximum = (new.top(rows) - unit(before.lane_area()).to_pixels(rem)).max(Pixels::ZERO);
        self.lanes
            .set_offset(point(offset.x, -top.clamp(Pixels::ZERO, maximum)));
        if let Some(editing) = &self.clip_edit
            && let Some(index) = Panels::LANE_HEIGHTS
                .iter()
                .position(|choice| *choice == height)
            && editing.lane_slider.read(cx).value().end() != index as f32
        {
            editing
                .lane_slider
                .update(cx, |slider, cx| slider.set_value(index as f32, window, cx));
        }
        self.refresh_waveforms(window);
        cx.notify();
    }

    fn update_ruler_drag(
        &mut self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = &mut self.time.ruler_drag else {
            return;
        };
        if drag.identity != (self.session.origin(), self.session.revision()) {
            self.time.ruler_drag = None;
            return;
        }
        let delta = position.y - drag.start.y;
        drag.dragged |= delta.abs() >= unit(4.).to_pixels(window.rem_size());
        if !drag.dragged || drag.viewport.demo {
            return;
        }
        let from = drag.viewport;
        let mut next = from;
        let anchor = drag
            .axis
            .beat_at((drag.start.x - self.time.ruler_bounds.get().left()).into());
        let factor = f64::from(delta / unit(WHEEL_ZOOM_STEP).to_pixels(window.rem_size())).exp2();
        next.zoom_at(anchor, from.span * factor, drag.axis.map());
        if self.time.viewport != next {
            self.time.viewport = next;
            self.timeline_zoom_changed(window, cx);
        }
    }

    fn monitor_ruler_drag(window: &mut Window, app: WeakEntity<Self>) {
        let moving = app.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture
                && let Some(view) = moving.upgrade()
                && view.read(cx).time.ruler_drag.is_some()
            {
                view.update(cx, |app, cx| {
                    if event.dragging() {
                        app.update_ruler_drag(event.position, window, cx);
                    } else {
                        app.time.ruler_drag = None;
                    }
                });
            }
        });
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture
                && event.button == MouseButton::Left
                && let Some(view) = app.upgrade()
                && view.read(cx).time.ruler_drag.is_some()
            {
                view.update(cx, |app, cx| {
                    app.update_ruler_drag(event.position, window, cx);
                    if let Some(drag) = app.time.ruler_drag.take()
                        && !drag.dragged
                        && app.time.ruler_bounds.get().contains(&event.position)
                    {
                        let beat = drag.axis.beat_at(
                            (event.position.x - app.time.ruler_bounds.get().left()).into(),
                        );
                        let beat =
                            drag.viewport
                                .snap_beat(beat, event.modifiers.alt, drag.axis.map());
                        app.seek(beat.clamp(0., drag.viewport.pan_end()), cx);
                    }
                    cx.stop_propagation();
                });
            }
        });
    }

    pub(crate) fn cancel_loop_drag(&mut self, cx: &mut Context<Self>) -> bool {
        let cancelled = self.time.cancel_loop_drag();
        if cancelled {
            cx.notify();
        }
        cancelled
    }

    pub(crate) fn clear_drop_preview(&mut self, cx: &mut Context<Self>) -> bool {
        let cleared = self.time.clear_drop_preview();
        if cleared {
            cx.notify();
        }
        cleared
    }

    pub(crate) fn reveal_timeline_channel(&self, id: ChannelId, window: &Window) -> bool {
        let Some(ix) = self.time.track_index(id) else {
            return false;
        };
        let layout = self.layout(window);
        if !layout.show_arrange {
            return false;
        }
        let metrics = self.time.row_metrics(layout, window.rem_size());
        let visible = unit(layout.lane_area()).to_pixels(window.rem_size());
        let offset = self.lanes.offset();
        let top = metrics.top(ix);
        let bottom = top + metrics.lane;
        let y = if top < -offset.y {
            -top
        } else if bottom > visible - offset.y {
            visible - bottom
        } else {
            return false;
        };
        self.lanes.set_offset(point(offset.x, y));
        true
    }

    pub(crate) fn owns_header_actions(&self, id: ChannelId, focus: &FocusHandle) -> bool {
        self.time
            .tracks
            .get(&id)
            .is_some_and(|track| &track.actions_focus == focus)
    }

    pub(crate) fn focus_timeline_channel(
        &self,
        id: ChannelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.time.pending_header_focus.set(None);
        self.time.pending_clip_focus.set(None);
        if let Some(track) = self.time.tracks.get(&id) {
            let scrolled = self.reveal_timeline_channel(id, window);
            if track.name_focus.is_rendered(window) && !scrolled {
                track.name_focus.focus(window, cx);
            } else {
                // Keep shortcuts available while virtualization brings the target into view.
                self.focus.focus(window, cx);
                self.time.pending_header_focus.set(Some(id));
                cx.on_next_frame(window, move |app, window, cx| {
                    if app.time.pending_header_focus.get() == Some(id) {
                        app.time.pending_header_focus.set(None);
                        if app.focus.is_focused(window)
                            && let Some(track) = app.time.tracks.get(&id)
                        {
                            track.name_focus.focus(window, cx);
                        }
                    }
                });
            }
        } else if self.layout(window).show_arrange {
            self.time.focus_ruler(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }

    fn timeline_content_bounds(&self, window: &Window) -> Bounds<Pixels> {
        let mut bounds = self.time.window_bounds.get();
        let strip = unit(ARRANGE_STRIP_HEIGHT).to_pixels(window.rem_size());
        bounds.size.height = (bounds.size.height - strip).max(Pixels::ZERO);
        bounds
    }

    fn drop_target(&self, window: &Window) -> Option<ImportTarget> {
        let l = self.layout(window);
        let bounds = self.timeline_content_bounds(window);
        let cursor = window.mouse_position();
        if !self.allows_import() || !l.show_arrange || !bounds.contains(&cursor) {
            return None;
        }
        let metrics = self.time.row_metrics(l, window.rem_size());
        let y = cursor.y - self.lanes.bounds().top() - self.lanes.offset().y;
        if self.lanes.bounds().contains(&cursor)
            && metrics
                .expanded
                .is_some_and(|i| y >= metrics.top(i) + metrics.lane && y < metrics.top(i + 1))
        {
            return None;
        }
        let ruler = self.time.ruler_bounds.get();
        let x = cursor.x - ruler.left();
        if x < Pixels::ZERO {
            return Some(ImportTarget::drop_at(0., None));
        }
        let tempo = self.session.tempo();
        let axis = self.time.viewport.axis(ruler.size.width.into(), tempo);
        let channel = self.lane_hit(cursor, window).map(|(channel, _)| channel);
        // A group takes no clips, and a drop on it must not make a new track.
        if channel.is_some_and(ChannelId::is_group) {
            return None;
        }
        let beat = self.time.viewport.snapped(axis.beat_at(x.into()), tempo);
        let at = tempo.time_at(beat).ok()?;
        Some(ImportTarget::drop_at(tempo.beat_at(at), channel))
    }

    fn instrument_drop_at(
        &self,
        drag: &InstrumentDrag,
        window: &Window,
        cx: &App,
    ) -> Option<InstrumentDrop> {
        let layout = self.layout(window);
        let rem = window.rem_size();
        let at = window.mouse_position();
        let ruler = self.time.ruler_bounds.get();
        let scroll = self.lanes.bounds();
        if drag.stamp != (self.session.origin(), self.session.revision())
            || !self.allows_midi_creation()
            || self.composing(cx)
            || !layout.show_arrange
            || !scroll.contains(&at)
            || at.x < ruler.left()
            || at.x >= ruler.right()
        {
            return None;
        }
        let first_empty = scroll.top()
            + self.lanes.offset().y
            + self
                .time
                .row_metrics(layout, rem)
                .top(self.time.order.len());
        if at.y < first_empty {
            return Some(InstrumentDrop::Occupied);
        }
        let tempo = self.session.tempo();
        let beat = self
            .time
            .viewport
            .axis(ruler.size.width.into(), tempo)
            .beat_at((at.x - ruler.left()).into());
        Some(InstrumentDrop::Empty(
            self.time.viewport.snapped(beat, tempo),
        ))
    }

    pub(crate) fn preview_instrument_drop(
        &mut self,
        event: &DragMoveEvent<InstrumentDrag>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let drag = event.drag(cx);
        let target = self
            .instrument_drop_at(drag, window, cx)
            .unwrap_or(InstrumentDrop::Outside);
        if self
            .time
            .instrument_drop
            .as_ref()
            .is_none_or(|(previous, old_target)| {
                *old_target != target
                    || previous.stamp != drag.stamp
                    || previous.key != drag.key
                    || previous.name != drag.name
            })
        {
            self.time.instrument_drop = Some((drag.clone(), target));
            cx.notify();
        }
    }

    fn finish_instrument_drop(
        &mut self,
        drag: &InstrumentDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self.instrument_drop_at(drag, window, cx);
        self.time.instrument_drop = None;
        if let Some(InstrumentDrop::Empty(beat)) = target {
            self.drop_instrument(drag, beat, window, cx);
        } else if target == Some(InstrumentDrop::Occupied) {
            self.error = Some(piano_copy::DROP_INSTRUMENT.into());
        }
        cx.notify();
    }

    pub(crate) fn cancel_instrument_drop(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.time.instrument_drop.take().is_none() || !cx.stop_active_drag(window) {
            return false;
        }
        cx.notify();
        true
    }

    pub(super) fn empty_midi_clip_at(
        &mut self,
        track: ChannelId,
        beat: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self
            .session
            .channel(track)
            .is_some_and(Channel::is_instrument)
        {
            return false;
        }
        self.open_new_midi_clip(track, beat, window, cx);
        true
    }

    fn visible_timeline_rows(&self, l: Layout, window: &Window) -> Range<usize> {
        let rem = window.rem_size();
        self.time.visible_rows(
            unit(l.lane_area()).to_pixels(rem),
            self.lanes.offset().y,
            self.time.row_metrics(l, rem),
        )
    }

    fn track_spacer(&self, height: Pixels, later: bool) -> Div {
        let spacer = div().flex_none().h(height);
        if let Some(continuation) = &self.time.continuation {
            spacer.track_focus(&continuation[usize::from(later)].focus)
        } else {
            spacer
        }
    }

    pub(crate) fn browser_file_target(&self, path: &Path) -> ImportTarget {
        let channel = self.selected.is_source().then_some(self.selected);
        let beat = self
            .time
            .viewport()
            .snapped(self.transport.beat, self.session.tempo());
        self.file_target(ImportTarget::drop_at(beat, channel), &[path])
    }

    pub(crate) fn submit_browser_file(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self.browser_file_target(&path);
        self.begin_import(vec![path], target, window, cx);
    }

    fn file_target(&self, target: ImportTarget, paths: &[impl AsRef<Path>]) -> ImportTarget {
        if paths
            .iter()
            .all(|path| foil_project::session::midi::smf::is_midi_path(path.as_ref()))
        {
            ImportTarget::drop_at(target.beat(), None)
        } else {
            target
        }
    }

    pub(crate) fn file_drop_conflict(
        &self,
        target: ImportTarget,
        paths: &[impl AsRef<Path>],
    ) -> Option<crate::messages::Message> {
        let channel = self.session.channel(target.channel()?)?;
        if !channel.is_audio_track() {
            return Some(import_copy::AUDIO_TRACK_REQUIRED);
        }
        // Layering keeps what is under the drop.
        if self.audio_layers() {
            return None;
        }
        let track = self.time.tracks.get(&channel.id())?;
        let start = self.session.tempo().time_at(target.beat()).ok()?;
        let length = paths.iter().try_fold(Time::ZERO, |length, path| {
            length
                .checked_add(self.browser_wav_duration(path.as_ref())?)
                .ok()
        });
        let end = length.and_then(|duration| start.checked_add(duration).ok());
        let ix = track.ends.partition_point(|&end| end <= start);
        let range = self
            .time
            .clips
            .get(track.clips.get(ix)?)?
            .clip
            .time_range()?;
        (range.contains(&start) || end.is_some_and(|end| end > range.start))
            .then_some(import_copy::OCCUPIED)
    }

    fn preview_drop(
        &mut self,
        event: &DragMoveEvent<ExternalPaths>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.allows_import() {
            return;
        }
        self.cancel_clip_gesture(cx);
        let paths = event.drag(cx).paths();
        let preview = self.drop_target(window).map(|target| {
            let target = self.file_target(target, paths);
            DropPreview {
                target,
                count: paths.len(),
                conflict: self.file_drop_conflict(target, paths),
            }
        });
        if preview.is_some() && window.last_input_was_keyboard() {
            let paths = event.drag(cx);
            if self.time.keyboard_drop.as_ref() != Some(paths) {
                self.time.keyboard_drop = Some(paths.clone());
            }
        } else {
            self.time.keyboard_drop = None;
        }
        if preview != self.time.drop_preview {
            self.time.drop_preview = preview;
            cx.notify();
        }
    }

    fn submit_drop(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        if self.refuse_during_recording(cx) {
            return;
        }
        let target = self.drop_target(window);
        self.clear_drop_preview(cx);
        if let Some(target) = target {
            self.begin_import(paths.paths().to_vec(), target, window, cx);
        }
    }

    fn submit_keyboard_drop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // GPUI 0.3.16 suppresses on_drop's hover hit test after a keystroke:
        // native drag events translate to mouse events after updating modality.
        let Some(paths) = self.time.keyboard_drop.take() else {
            return;
        };
        if self.refuse_during_recording(cx) {
            return;
        }
        let target = self.drop_target(window);
        self.clear_drop_preview(cx);
        if let Some(target) = target
            && cx.stop_active_drag(window)
        {
            self.begin_import(paths.0.into_vec(), target, window, cx);
            cx.stop_propagation();
        }
    }

    fn visible_clips<'a>(
        &'a self,
        track: &'a TrackView,
        axis: &TimeAxis,
    ) -> impl Iterator<Item = &'a Arc<Clip>> + use<'a> {
        let tempo = self.session.tempo();
        let (from, to) = (axis.first(), axis.last());
        let first = track
            .ends
            .partition_point(|&end| tempo.beat_at(end) <= from);
        track.clips[first..]
            .iter()
            .map(|id| &self.time.clips[id].clip)
            .take_while(move |clip| clip.beat_range(tempo).start < to)
            .filter(move |clip| clip.beat_range(tempo).end > from)
    }

    /// Hatching where one clip covers another, unless the track plays both.
    fn covered_marks(
        &self,
        id: ChannelId,
        track: &TrackView,
        axis: &TimeAxis,
        p: Palette,
        cx: &App,
    ) -> Vec<AnyElement> {
        let mut covered: Vec<Range<Time>> = Vec::new();
        if self.session.is_demo() || self.session.channel(id).is_none_or(Channel::play_overlaps) {
            return Vec::new();
        }
        let mut latest = Time::ZERO;
        for time in self
            .visible_clips(track, axis)
            .filter_map(|clip| clip.time_range())
        {
            let end = time.end.min(latest);
            if time.start < end {
                match covered.last_mut() {
                    Some(last) if time.start <= last.end => last.end = last.end.max(end),
                    _ => covered.push(time.start..end),
                }
            }
            latest = latest.max(time.end);
        }
        let tempo = self.session.tempo();
        covered
            .into_iter()
            .filter_map(|time| {
                let beats = tempo.beat_at(time.start)..tempo.beat_at(time.end);
                if !axis.intersects(beats.start, beats.end) {
                    return None;
                }
                let (left, width) =
                    axis.interval(beats.start.max(axis.first()), beats.end.min(axis.last()));
                Some(
                    div()
                        .id(timeline_id("covered", (id, time.start.ticks())))
                        .test_support()
                        .role(Role::Note)
                        .aria_label(overlap_copy::COVERED_CLIP.text(cx))
                        .absolute()
                        .left(left)
                        .w(width)
                        .bottom_1()
                        .h_2()
                        .bg(pattern_slash(p.secondary, 1., 3.))
                        .into_any_element(),
                )
            })
            .collect()
    }

    pub(crate) fn refresh_waveforms(&mut self, window: &Window) {
        if self.waveforms.is_none() {
            return;
        }
        let l = self.layout(window);
        let scale = f64::from(window.scale_factor());
        let rem = window.rem_size();
        let to_device = |units| f64::from(f32::from(unit(units).to_pixels(rem))) * scale;
        let mut views = Vec::new();
        let tempo = self.session.tempo();
        if l.show_arrange {
            let rows = self.visible_timeline_rows(l, window);
            let axis = self.time.viewport.axis(l.timeline, tempo);
            for id in &self.time.order[rows] {
                for clip in self.visible_clips(&self.time.tracks[id], &axis) {
                    let beats = clip.beat_range(tempo);
                    let visible = beats.start.max(axis.first())..beats.end.min(axis.last());
                    let width = axis.x(visible.end) - axis.x(visible.start);
                    let local = local_axis(&axis, &visible, width);
                    views.extend(WaveSpan::new(clip, &local, visible, to_device(width)));
                }
            }
        }
        if l.show_dock && self.panels.dock == Some(crate::layout::Dock::Edit) {
            if self.showing_takes() {
                self.demand_take_waveforms(l, window, &mut views);
            } else if let Some(clip) = self
                .selected_clip()
                .filter(|clip| matches!(clip.material(), Material::Wav(_)))
            {
                let full = clip.beat_range(tempo);
                let visible = self.audio_view.visible(clip.id(), full);
                let width = l.dock_width - crate::editor::gutter(l.dock_width);
                let local = TimeAxis::new(
                    visible.start,
                    visible.end - visible.start,
                    width,
                    tempo,
                    self.time.viewport.scale,
                );
                views.extend(WaveSpan::new(clip, &local, visible, to_device(width)));
            }
        }
        if let Some(waves) = &mut self.waveforms {
            waves.demand(views);
        }
    }

    fn move_track(
        &mut self,
        from: ChannelId,
        nav: TrackNav,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = || timeline_channels(&self.session).map(Channel::id);
        let Some(ix) = rows().position(|id| id == from) else {
            return;
        };
        let last = rows().count() - 1;
        let target = match nav {
            TrackNav::Previous => ix.saturating_sub(1),
            TrackNav::Next => (ix + 1).min(last),
            TrackNav::First => 0,
            TrackNav::Last => last,
        };
        let Some(id) = rows().nth(target) else {
            return;
        };
        self.select_channel(id, window, cx);
        self.focus_timeline_channel(id, window, cx);
        self.refresh_waveforms(window);
        cx.notify();
    }

    fn move_clip(&mut self, id: ClipId, later: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(from) = self.time.clip(id) else {
            return;
        };
        let tempo = self.session.tempo();
        let start = from.beat_range(tempo).start;
        let Some(track) = self.time.tracks.get(&from.channel()) else {
            return;
        };
        let candidates = track
            .clips
            .iter()
            .map(|id| (*id, self.time.clips[id].clip.beat_range(tempo)));
        // Layered clips can share a start; the ID keeps each of them reachable.
        let order = |(a, x): &(ClipId, Range<f64>), (b, y): &(ClipId, Range<f64>)| {
            x.start.total_cmp(&y.start).then_with(|| a.cmp(b))
        };
        let next = if later {
            candidates
                .filter(|(other, beats)| (beats.start, *other) > (start, id))
                .min_by(order)
        } else {
            candidates
                .filter(|(other, beats)| (beats.start, *other) < (start, id))
                .max_by(order)
        };
        if let Some((id, beats)) = next
            && let Some(focus) = self.time.clips.get(&id).map(|clip| clip.focus.clone())
        {
            let view = self.time.viewport;
            if beats.start >= view.first + view.span || beats.end <= view.first {
                let meter = tempo.meter_at((beats.start * MIDI_PPQ as f64).round() as u64);
                let bar = meter.bar_pulses() as f64 / MIDI_PPQ as f64;
                self.time.locate(beats.start, beats.start + bar);
            }
            self.select_clip(id, window, cx);
            if self.session.is_demo() {
                focus.focus(window, cx);
            } else {
                self.focus_timeline_clip(id, window, cx);
            }
            self.refresh_waveforms(window);
            cx.notify();
        }
    }

    fn open_timeline_clip(&mut self, id: ClipId, window: &mut Window, cx: &mut Context<Self>) {
        if self.time.clip(id).is_some() {
            self.select_clip(id, window, cx);
            self.takes.set_shown(false);
            self.show_edit(window, cx);
        }
    }

    pub(crate) fn automation_focused(&self, window: &Window, cx: &App) -> bool {
        self.time
            .automation
            .location
            .and_then(|loc| self.time.tracks.get(&loc.channel))
            .is_some_and(|track| {
                window
                    .focused(cx)
                    .is_some_and(|handle| track.automation_group.contains(&handle, window))
            })
    }

    pub(crate) fn show_automation_lane(
        &mut self,
        param: Option<Param>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let layout = self.layout(window);
        if self.session.is_demo() || !layout.show_arrange {
            return;
        }
        let previous = self.time.automation.location;
        let location = param.and_then(|param| {
            self.time.automation.remember(&self.session, param);
            Some(AutomationLocation {
                channel: self.session.automation_channel(param)?,
                param,
                selected: None,
            })
        });
        if param.is_some()
            && !location.is_some_and(|loc| self.time.automation.reaches(&self.session, loc))
        {
            return;
        }
        self.cancel_clip_gesture(cx);
        self.time.automation.location = location;
        let rem = window.rem_size();
        let metrics = self.time.row_metrics(layout, rem);
        let height = unit(layout.lane_area()).to_pixels(rem);
        let offset = self.lanes.offset();
        let mut scroll = -offset.y;
        if let Some(i) = metrics.expanded {
            let top = metrics.top(i) + metrics.lane;
            scroll = scroll.clamp((metrics.top(i + 1) - height).min(top), top);
        }
        let maximum = (metrics.top(self.time.order.len() + 1) - height).max(Pixels::ZERO);
        self.lanes
            .set_offset(point(offset.x, -scroll.clamp(Pixels::ZERO, maximum)));
        if let Some(loc) = location {
            let focus = &self.time.tracks[&loc.channel].automation_focus;
            self.time.pending_header_focus.set(None);
            self.time.pending_clip_focus.set(None);
            focus.focus(window, cx);
        } else if let Some(previous) = previous {
            if let Some(caller) = self
                .time
                .automation
                .caller
                .take()
                .filter(|h| h.is_rendered(window))
            {
                caller.focus(window, cx);
            } else {
                self.focus_timeline_channel(previous.channel, window, cx);
            }
        }
        self.refresh_waveforms(window);
        cx.notify();
    }

    fn automation_menu(
        mut menu: PopupMenu,
        view: WeakEntity<Self>,
        caller: FocusHandle,
        cx: &App,
    ) -> PopupMenu {
        let Some(owner) = view.upgrade() else {
            return menu;
        };
        let app = owner.read(cx);
        let id = app.selected;
        let origin = app.session.origin();
        let available = app.time.track_index(id).is_some();
        let active = app.time.automation.location.map(|loc| loc.param);
        menu = menu.separator();
        if !available {
            menu =
                menu.item(PopupMenuItem::new(m::SELECT_AUTOMATION_TRACK.text(cx)).disabled(true));
        }
        for (param, label) in [
            (Param::Gain(id), m::VOLUME_AUTOMATION),
            (Param::Pan(id), m::PAN_AUTOMATION),
        ] {
            let view = view.clone();
            let caller = caller.clone();
            let checked = active == Some(param);
            menu = menu.item(
                PopupMenuItem::new(label.text(cx))
                    .checked(checked)
                    .disabled(!available)
                    .on_click(move |_, window, cx| {
                        let view = view.clone();
                        let caller = caller.clone();
                        window.defer(cx, move |window, cx| {
                            view.update(cx, |app, cx| {
                                if app.session.origin() == origin
                                    && app.time.track_index(id).is_some()
                                {
                                    app.time.automation.caller = Some(caller);
                                    app.show_automation_lane(
                                        (!checked).then_some(param),
                                        window,
                                        cx,
                                    );
                                }
                            })
                            .ok();
                        });
                    }),
            );
        }
        if available {
            menu = menu.item(app.parameter_picker_item(id, &caller, &view, cx));
        }
        menu
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn arrange_track_controls(
        &self,
        layout: Layout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let demo = self.session.is_demo();
        let busy = self.recording_busy();
        let view = cx.weak_entity();
        let picker = window
            .use_keyed_state("arrange-track-list-focus", cx, |_, cx| {
                cx.focus_handle().tab_stop(true)
            })
            .read(cx)
            .clone();
        let menu_view = view.clone();
        let options = window
            .use_keyed_state("arrange-options-focus", cx, |_, cx| {
                cx.focus_handle().tab_stop(true)
            })
            .read(cx)
            .clone();
        let globals = (!demo).then(|| self.global_controls(layout, window, cx));
        let stretch_new = self.session.stretch_new_tracks();
        let settings = toolbar_icon_button(
            "arrange-track-options",
            StudioIcon::Settings,
            m::TRACK_OPTIONS.text(cx),
            cx,
        )
        .h_6()
        .track_focus(&options)
        .dropdown_menu(move |menu, _, cx| {
            let menu = menu
                .menu_with_check(
                    messages::INSPECTOR.text(cx),
                    layout.show_inspector,
                    Box::new(Inspector),
                )
                .menu_with_check(
                    messages::OVERVIEW.text(cx),
                    layout.overview > 0.,
                    Box::new(Overview),
                );
            if demo {
                menu
            } else {
                let menu =
                    menu.menu_with_enable(rec::SETUP.text(cx), Box::new(RecordingSetup), !busy);
                let view = menu_view.clone();
                let menu = menu.item(
                    PopupMenuItem::new(timing_copy::STRETCH_NEW.text(cx))
                        .checked(stretch_new)
                        .disabled(busy)
                        .on_click(move |_, window, cx| {
                            let view = view.clone();
                            window.defer(cx, move |window, cx| {
                                view.update(cx, |app, cx| {
                                    app.toggle_stretch_new_tracks(window, cx)
                                })
                                .ok();
                            });
                        }),
                );
                let menu = Self::automation_menu(menu, menu_view.clone(), options.clone(), cx);
                match menu_view.upgrade().map(|app| app.read(cx).selected) {
                    Some(track) if track.is_source() => {
                        Self::print_menu(menu.separator(), track, &menu_view, &options, cx)
                    }
                    _ => menu,
                }
            }
        });
        row()
            .flex_1()
            .min_h_0()
            .justify_between()
            .px_1()
            .bg(palette(cx).header)
            .child(row().flex_none().gap_1().child(settings).children(globals))
            .when(!demo && layout.header >= 160., |r| {
                let id = self.selected;
                let enabled = self.time.track_index(id).is_some();
                let opened = self
                    .time
                    .automation
                    .location
                    .is_some_and(|loc| loc.channel == id);
                let focus = window
                    .use_keyed_state("arrange-automation-focus", cx, |_, cx| {
                        cx.focus_handle().tab_stop(true)
                    })
                    .read(cx)
                    .clone();
                let label = if enabled {
                    m::AUTOMATION
                } else {
                    m::SELECT_AUTOMATION_TRACK
                };
                r.child(
                    toolbar_icon_button(
                        "arrange-automation",
                        StudioIcon::Automation,
                        label.text(cx),
                        cx,
                    )
                    .h_6()
                    .track_focus(&focus)
                    .selected(opened)
                    .disabled(!enabled)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.time.automation.caller = Some(focus.clone());
                        app.show_automation_lane((!opened).then_some(Param::Gain(id)), window, cx);
                    })),
                )
            })
            .child(
                row()
                    .flex_none()
                    .gap_1()
                    .child(
                        toolbar_icon_button(
                            "arrange-track-list",
                            StudioIcon::TrackList,
                            m::TRACK_LIST.text(cx),
                            cx,
                        )
                        .h_6()
                        .track_focus(&picker)
                        .dropdown_menu(move |menu, _, cx| {
                            source_track_menu(menu.action_context(picker.clone()), view.clone(), cx)
                        }),
                    )
                    .when(!demo, |r| r.child(self.arrange_add_track(cx))),
            )
            .into_any_element()
    }

    pub(crate) fn timeline(
        &self,
        l: Layout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let demo = self.session.is_demo();
        let view = self.time.viewport;
        let axis = view.axis(l.timeline, self.session.tempo());
        let review = self.session.review(self.transport.beat);
        let playing_at = self.transport.beat;
        let loop_beats = self.loop_beats();
        let grid_loop = loop_beats.clone();
        let time_header = row()
            .items_stretch()
            .flex_none()
            .h(unit(l.overview + RULER_HEIGHT))
            .child(
                column()
                    .flex_none()
                    .w(unit(l.header))
                    .border_r_1()
                    .border_color(p.gutter_edge)
                    .child(div().h(px(1.)).flex_none().bg(p.header_edge))
                    .child(self.arrange_track_controls(l, window, cx))
                    .child(
                        div()
                            .h(unit(RULER_RULE_HEIGHT))
                            .flex_none()
                            .bg(p.header_rule),
                    ),
            )
            .child(
                column()
                    .w(unit(l.timeline))
                    .flex_none()
                    .when(l.overview > 0., |d| {
                        d.child(self.timeline_overview(l.overview, cx))
                    })
                    .child(self.timeline_ruler(&axis, cx)),
            )
            .child(
                column()
                    .w(unit(LANE_SCROLL_WIDTH))
                    .flex_none()
                    .when(l.overview > 0., |d| {
                        d.child(div().h(unit(l.overview)).flex_none().bg(p.overview))
                    })
                    .child(
                        div()
                            .h(unit(RULER_STRIP_HEIGHT))
                            .flex_none()
                            .bg(p.overview)
                            .border_t_1()
                            .border_color(p.overview_edge),
                    )
                    .child(div().h(unit(RULER_TICKS_HEIGHT)).flex_none().bg(p.ruler))
                    .child(
                        div()
                            .h(unit(RULER_RULE_HEIGHT))
                            .flex_none()
                            .bg(p.gutter)
                            .border_t_1()
                            .border_color(p.ruler_rule),
                    ),
            );
        let visible = self.visible_timeline_rows(l, window);
        let device_per_unit = (window.rem_size() / 16.) * window.scale_factor();
        let metrics = self.time.row_metrics(l, window.rem_size());
        let rows = self.time.order[visible.clone()]
            .iter()
            .filter_map(|&id| {
                let track = self.session.channel(id)?;
                let focus = self.time.tracks.get(&id)?;
                let mark = review.and_then(|review| {
                    review.rows.into_iter().find(|mark| {
                        mark.proposed.channel == id && mark.status != Status::Discarded
                    })
                });
                let source = row()
                    .items_stretch()
                    .w_full()
                    .h(unit(l.lane))
                    .flex_none()
                    .border_b_1()
                    .border_color(p.hairline)
                    .track_focus(&focus.row_focus)
                    .on_drop::<crate::browser::EffectDrag>(cx.listener(
                        move |app, effect, window, cx| {
                            app.drop_effect(
                                effect,
                                crate::browser::EffectDestination::Insert(id),
                                window,
                                cx,
                            );
                        },
                    ))
                    .child(self.timeline_header(l, track, focus, mark, cx))
                    .child(self.timeline_lane(id, &axis, focus, mark, device_per_unit.into(), cx))
                    .into_any_element();
                let lane = self
                    .time
                    .automation
                    .location
                    .filter(|loc| loc.channel == id)
                    .map(|_| self.automation_lane(l, &axis, id, focus, window, cx));
                Some(std::iter::once(source).chain(lane))
            })
            .flatten();
        let scroller = column()
            .id("timeline-scroll")
            .test_support()
            .h_full()
            .w(unit(l.header + l.timeline))
            .overflow_x_hidden()
            .overflow_y_scroll()
            .track_scroll(&self.lanes)
            .when(visible.start > 0, |d| {
                d.child(self.track_spacer(metrics.top(visible.start), false))
            })
            .children(rows)
            .when(visible.end < self.time.order.len(), |d| {
                d.child(self.track_spacer(
                    metrics.top(self.time.order.len()) - metrics.top(visible.end),
                    true,
                ))
            })
            .when(!demo, |d| {
                d.on_drag_move::<ExternalPaths>(cx.listener(FoilApp::preview_drop))
                    .on_drop::<ExternalPaths>(cx.listener(FoilApp::submit_drop))
                    .on_drop::<InstrumentDrag>(cx.listener(Self::finish_instrument_drop))
                    .on_click(cx.listener(move |app, event: &ClickEvent, w, cx| {
                        if !app.clip_pointer_allowed(w, cx) {
                            return;
                        }
                        let first_empty = app.lanes.bounds().top()
                            + app.lanes.offset().y
                            + metrics.top(app.time.order.len() + 1);
                        if event.position().y >= first_empty {
                            app.seek_in_lanes(event.position(), w, cx);
                        }
                    }))
                    .child(self.add_lane(l, cx))
            });
        let grid_axis = axis.clone();
        let grid = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                paint_grid(
                    bounds,
                    &grid_axis,
                    view,
                    grid_loop.as_ref(),
                    false,
                    p,
                    window,
                )
            },
        );
        let head_axis = axis.clone();
        let head = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let axis = head_axis.for_bounds(bounds);
                if axis.contains(playing_at) {
                    rect(
                        window,
                        bounds,
                        axis.x(playing_at),
                        0.,
                        1.,
                        bounds.size.height.into(),
                        p.playhead,
                    );
                }
            },
        );

        let measured = self.time.window_bounds.clone();
        let scroll = self.lanes.clone();
        let lane_geometry = self.time.lane_geometry.clone();
        let weak = cx.weak_entity();
        let keyboard_drop =
            cx.listener(|app, _: &MouseUpEvent, w, cx| app.submit_keyboard_drop(w, cx));
        let monitor = canvas(
            move |bounds, _, _| measured.set(bounds),
            move |bounds, _, window, _| {
                FoilApp::monitor_ruler_drag(window, weak.clone());
                FoilApp::monitor_arrange_strip(window, weak.clone());
                if !demo {
                    FoilApp::monitor_clip_gesture(window, weak.clone());
                    FoilApp::monitor_zoom(window, weak.clone());
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                        if phase == DispatchPhase::Capture
                            && event.button == MouseButton::Left
                            && window.last_input_was_keyboard()
                            && cx.has_active_drag()
                        {
                            keyboard_drop(event, window, cx);
                        }
                    });
                }
                let drop_view = weak.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture
                        && event.button == MouseButton::Left
                        && let Some(view) = drop_view.upgrade()
                        && view.read(cx).time.instrument_drop.is_some()
                    {
                        if window.last_input_was_keyboard() && cx.stop_active_drag(window) {
                            // The capture path consumes the drag before the native drop can run.
                            view.update(cx, |app, cx| {
                                if let Some((drag, _)) = app.time.instrument_drop.take() {
                                    app.finish_instrument_drop(&drag, window, cx);
                                }
                            });
                            cx.stop_propagation();
                        } else {
                            window.defer(cx, move |_, cx| {
                                view.update(cx, |app, cx| {
                                    if app.time.instrument_drop.take().is_some() {
                                        cx.notify();
                                    }
                                });
                            });
                        }
                    }
                });
                let geometry = LaneGeometry {
                    bounds,
                    scroll: scroll.offset().y,
                    rem: window.rem_size(),
                    scale: window.scale_factor(),
                };
                if !demo && lane_geometry.replace(Some(geometry)) != Some(geometry) {
                    let weak = weak.clone();
                    window.on_next_frame(move |w, cx| {
                        weak.update(cx, |app, cx| {
                            app.cancel_changed_clip_geometry(w, cx);
                            app.refresh_waveforms(w);
                            cx.notify();
                        })
                        .ok();
                    });
                }
            },
        );
        self.global_handlers(column().id("timeline"), cx)
            .relative()
            .test_support()
            .w(unit(l.header + l.timeline + LANE_SCROLL_WIDTH))
            .h(unit(l.upper))
            .flex_none()
            .overflow_hidden()
            .bg(p.lane)
            .when_some(self.clip_edit.as_ref(), |timeline, edit| {
                timeline
                    .track_focus(&edit.timeline_focus)
                    .key_context("FoilTimeline")
                    .on_drop::<ExternalPaths>(cx.listener(FoilApp::submit_drop))
                    .on_file_drop_exit(cx.listener(|app, _, _, cx| {
                        app.clear_drop_preview(cx);
                    }))
            })
            .child(time_header)
            .children(self.global_rows(l, &axis, window, cx))
            .child(
                div()
                    .relative()
                    .min_h_0()
                    .flex_1()
                    .overflow_hidden()
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .w(unit(l.header))
                            .bg(p.panel)
                            .border_r_1()
                            .border_color(p.gutter_edge),
                    )
                    .child(
                        grid.absolute()
                            .top_0()
                            .bottom_0()
                            .left(unit(l.header))
                            .w(unit(l.timeline)),
                    )
                    .child(scroller)
                    .child(
                        head.absolute()
                            .top_0()
                            .bottom_0()
                            .left(unit(l.header))
                            .w(unit(l.timeline)),
                    )
                    .child(self.lane_scroller(l, window, cx)),
            )
            .child(self.arrange_strip(l, window, cx))
            .child(monitor.absolute().inset_0())
            .children(self.clip_gesture_status(l, p, cx))
            .when_some(
                self.time.instrument_drop.as_ref().filter(|(drag, target)| {
                    *target != InstrumentDrop::Outside
                        && cx.has_active_drag()
                        && drag.stamp == (self.session.origin(), self.session.revision())
                }),
                |timeline, (drag, target)| {
                    let (beat, caption): (_, SharedString) = match *target {
                        InstrumentDrop::Empty(beat) => (
                            Some(beat),
                            format!(
                                "{} · {} · {}",
                                piano_copy::DROP_NEW_TRACK.text(cx),
                                drag.name,
                                import_copy::project_position(self.session.tempo(), beat)
                            )
                            .into(),
                        ),
                        InstrumentDrop::Occupied => (
                            None,
                            format!("{} · {}", drag.name, piano_copy::DROP_INSTRUMENT.text(cx))
                                .into(),
                        ),
                        InstrumentDrop::Outside => unreachable!("outside the instrument drop area"),
                    };
                    timeline
                        .when_some(beat, |d, beat| {
                            let x = axis.x(beat).clamp(0., axis.width);
                            let y = ((self.lanes.offset().y + metrics.top(self.time.order.len()))
                                / window.rem_size()
                                * 16.)
                                .max(0.)
                                + l.overview
                                + RULER_HEIGHT
                                + l.globals;
                            let height = (l.upper - ARRANGE_STRIP_HEIGHT - y).min(l.lane);
                            d.when(height > 0., |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .left(unit(l.header + x))
                                        .top(unit(y))
                                        .w(unit(
                                            (axis.x(beat + 32.) - axis.x(beat)).min(axis.width - x),
                                        ))
                                        .h(unit(height))
                                        .border_1()
                                        .border_color(p.accent)
                                        .bg(p.selected.opacity(0.5)),
                                )
                            })
                        })
                        .child(
                            div()
                                .id("instrument-drop-preview")
                                .test_support()
                                .role(Role::Status)
                                .aria_label(caption.clone())
                                .absolute()
                                .top_1()
                                .left(unit(l.header + 4.))
                                .px_2()
                                .bg(p.panel)
                                .child(caption),
                        )
                },
            )
            .when_some(
                self.time
                    .drop_preview
                    .filter(|_| cx.has_active_drag() && self.allows_import()),
                |d, preview| {
                    let beat = preview.target.beat();
                    let target = preview.conflict.map_or_else(
                        || preview.target.caption(&self.session, cx),
                        |reason| reason.text(cx),
                    );
                    let text = import_copy::drop_preview(
                        crate::messages::Locale::get(cx),
                        self.session.tempo(),
                        beat,
                        preview.count,
                        target,
                    );
                    let x = axis.x(beat).clamp(0., axis.width);
                    d.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom(unit(ARRANGE_STRIP_HEIGHT))
                            .left(unit(l.header + x))
                            .border_l_1()
                            .border_color(p.accent),
                    )
                    .child(
                        div()
                            .id("import-drop-preview")
                            .test_support()
                            .absolute()
                            .top_1()
                            .left(unit(l.header + 4.))
                            .px_2()
                            .bg(p.panel)
                            .text_color(p.text)
                            .child(text),
                    )
                },
            )
            .into_any_element()
    }

    fn seek_in_lanes(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bounds = self.time.ruler_bounds.get();
        let x = position.x - bounds.left();
        if x < Pixels::ZERO || x > bounds.size.width {
            return;
        }
        let tempo = self.session.tempo();
        let beat = self
            .time
            .viewport
            .axis(bounds.size.width.into(), tempo)
            .beat_at(x.into());
        let beat = self.time.viewport.snapped(beat, tempo);
        self.time.focus_ruler(window, cx);
        self.seek(beat, cx);
    }

    fn add_lane(&self, l: Layout, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        row()
            .id("add-lane")
            .test_support()
            .h(unit(l.lane))
            .flex_none()
            .items_stretch()
            .child(
                div()
                    .w(unit(l.header))
                    .flex_none()
                    .border_r_1()
                    .border_color(p.gutter_edge),
            )
            .child(
                row()
                    .flex_1()
                    .px_2()
                    .gap_2()
                    .when(self.time.tracks().is_empty(), |lane| {
                        lane.child(
                            button("empty-add-instrument", piano_copy::ADD_INSTRUMENT.text(cx))
                                .disabled(!self.allows_midi_creation())
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.add_instrument_track(None, window, cx);
                                })),
                        )
                        .child(self.import_button(
                            "empty-import-wav",
                            import_copy::IMPORT_WAV.text(cx),
                            false,
                        ))
                        .child(
                            button("empty-recording-setup", rec::SETUP.text(cx))
                                .tab_stop(true)
                                .on_click(cx.listener(|app, _, w, cx| {
                                    app.open_recording_setup(None, w, cx)
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("empty-lane")
                            .flex_1()
                            .h_full()
                            .on_click(cx.listener(|app, event: &ClickEvent, w, cx| {
                                app.seek_in_lanes(event.position(), w, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn timeline_overview(&self, height: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let measured = self.time.overview_bounds.clone();
        let focus = self.time.overview.clone();
        let weak = cx.weak_entity();
        let move_grab = cx.listener(|app, event: &MouseMoveEvent, window, cx| {
            if !event.dragging() {
                app.time.grab = None;
            } else if app.time.pan_pointer(event.position, app.session.tempo()) {
                app.refresh_waveforms(window);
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
            .bg(p.overview)
            .track_focus(&self.time.overview)
            .role(Role::Slider)
            .aria_label(m::OVERVIEW.text(cx))
            .aria_description(m::OVERVIEW_PAN.text(cx))
            .aria_value({
                let map = self.session.tempo();
                let view = self.time.viewport;
                let pulse = |beat: f64| (beat * MIDI_PPQ as f64).round() as u64;
                format!(
                    "{}–{}",
                    map.position(pulse(view.first)).bar(),
                    map.position(pulse(view.first + view.span).saturating_sub(1))
                        .bar()
                )
            })
            .key_context("FoilOverview")
            .on_action(cx.listener(|app, _: &PanEarlier, w, cx| {
                let delta =
                    chrome::bar_pan_delta(app.session.tempo(), app.time.viewport.first, false);
                app.pan_timeline(delta, w, cx)
            }))
            .on_action(cx.listener(|app, _: &PanLater, w, cx| {
                let delta =
                    chrome::bar_pan_delta(app.session.tempo(), app.time.viewport.first, true);
                app.pan_timeline(delta, w, cx)
            }))
            .on_action(cx.listener(|app, _: &PanPageEarlier, w, cx| {
                app.pan_timeline(-app.time.viewport.span, w, cx)
            }))
            .on_action(cx.listener(|app, _: &PanPageLater, w, cx| {
                app.pan_timeline(app.time.viewport.span, w, cx)
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, event: &MouseDownEvent, window, cx| {
                    app.time.overview.focus(window, cx);
                    app.cancel_clip_gesture(cx);
                    if let Some(audio) = &mut app.audio {
                        audio.follow = false;
                    }
                    let bounds = app.time.overview_bounds.get();
                    let axis = app
                        .time
                        .viewport
                        .overview_axis(bounds.size.width.into(), app.session.tempo());
                    let x = f32::from(event.position.x - bounds.left());
                    let view = app.time.viewport;
                    let left = axis.x(view.first);
                    let right = axis.x(view.first + view.span);
                    if (left..=right).contains(&x) && left < right {
                        app.time.grab = Some(f64::from((x - left) / (right - left)));
                    } else {
                        app.time.grab = Some(0.5);
                        if app.time.pan_pointer(event.position, app.session.tempo()) {
                            app.refresh_waveforms(window);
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

    fn marker_beat(&self, x: Pixels) -> f64 {
        let bounds = self.time.ruler_bounds.get();
        self.time
            .viewport
            .axis(bounds.size.width.into(), self.session.tempo())
            .beat_at((x - bounds.left()).into())
    }

    fn loop_marker(&self, axis: &TimeAxis, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let copy = crate::messages::transport::LOOP_MARKER.text(cx);
        let actual = self.audio_loop_beats();
        let preview = self.time.loop_drag.as_ref().and_then(|drag| {
            if drag.anchor == drag.cursor {
                return None;
            }
            let tempo = self.session.tempo();
            let start = self.snapped_loop_time(drag.anchor.min(drag.cursor))?;
            let end = self.snapped_loop_time(drag.anchor.max(drag.cursor))?;
            Some(tempo.beat_at(start)..tempo.beat_at(end))
        });
        let range = preview.as_ref().unwrap_or(&actual);
        let enabled = self.play_end_beat() > 0.;
        let (left, width) = axis.interval(
            range.start.max(axis.first()),
            range
                .end
                .min(axis.last())
                .max(range.start.max(axis.first())),
        );
        let summary = if enabled {
            crate::messages::transport::loop_bounds(
                crate::messages::Locale::get(cx),
                self.session.tempo(),
                range.start,
                range.end,
            )
        } else {
            crate::messages::transport::EMPTY_PLAY.text(cx).to_owned()
        };
        div()
            .id("loop-marker")
            .test_support()
            .relative()
            .w_full()
            .h(unit(RULER_STRIP_HEIGHT))
            .flex_none()
            .bg(p.overview)
            .border_t_1()
            .border_color(p.overview_edge)
            .role(Role::Label)
            .aria_label(copy)
            .aria_value(summary)
            .aria_description(crate::messages::transport::LOOP_DRAG.text(cx))
            .overflow_hidden()
            .when(enabled, |d| {
                d.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|app, event: &MouseDownEvent, window, cx| {
                        if app.refuse_during_recording(cx) || app.recording_modal() {
                            return;
                        }
                        app.cancel_clip_gesture(cx);
                        let ruler = app.time.ruler_bounds.get();
                        let axis = app
                            .time
                            .viewport
                            .axis(ruler.size.width.into(), app.session.tempo());
                        let x = f32::from(event.position.x - ruler.left());
                        let loop_range = app.audio_loop_beats();
                        let tolerance = f32::from(unit(6.).to_pixels(window.rem_size()));
                        let closest = [
                            (loop_range.start, loop_range.end),
                            (loop_range.end, loop_range.start),
                        ]
                        .into_iter()
                        .filter(|(edge, _)| (axis.x(*edge) - x).abs() <= tolerance)
                        .min_by(|(a, _), (b, _)| {
                            (axis.x(*a) - x).abs().total_cmp(&(axis.x(*b) - x).abs())
                        });
                        let at = app.marker_beat(event.position.x);
                        let (cursor, anchor) = if loop_range.is_empty() {
                            (at, at)
                        } else {
                            closest.unwrap_or((at, at))
                        };
                        app.time.loop_drag = Some(LoopDrag {
                            anchor,
                            cursor,
                            press: event.position.x,
                        });
                        app.time.focus_ruler(window, cx);
                    }),
                )
                .capture_any_mouse_up(cx.listener(|app, event: &MouseUpEvent, _, cx| {
                    if event.button != MouseButton::Left {
                        return;
                    }
                    if let Some(drag) = app.time.loop_drag.take() {
                        let at = app.marker_beat(event.position.x);
                        if drag.press != event.position.x && drag.anchor != at {
                            app.set_audio_loop_beats(drag.anchor.min(at), drag.anchor.max(at), cx);
                        } else {
                            cx.notify();
                        }
                    }
                }))
                .child(
                    canvas(|_, _, _| {}, {
                        let moved = cx.listener(|app, event: &MouseMoveEvent, _, cx| {
                            let at = app.marker_beat(event.position.x);
                            if let Some(drag) = &mut app.time.loop_drag {
                                if !event.dragging() {
                                    app.time.loop_drag = None;
                                } else {
                                    drag.cursor = at;
                                }
                                cx.notify();
                            }
                        });
                        move |_, _, window, _| {
                            window.on_mouse_event(
                                move |event: &MouseMoveEvent, phase, window, cx| {
                                    if phase == DispatchPhase::Capture {
                                        moved(event, window, cx);
                                    }
                                },
                            );
                        }
                    })
                    .absolute()
                    .inset_0(),
                )
            })
            .when(
                enabled && !range.is_empty() && axis.intersects(range.start, range.end),
                |d| {
                    d.child(
                        div()
                            .absolute()
                            .left(left)
                            .w(width)
                            .h_full()
                            .border_x_1()
                            .border_color(p.secondary)
                            .when(self.transport.looping || preview.is_some(), |d| {
                                d.bg(p.selected)
                            }),
                    )
                },
            )
            .children(self.recording_ranges().0.and_then(|range| {
                self.recording_span(
                    "recording-loop-range",
                    axis,
                    range,
                    p.secondary,
                    rec::LOOP.text(cx),
                    0.12,
                )
            }))
            .children(self.recording_ranges().1.and_then(|range| {
                self.recording_span(
                    "recording-punch-range",
                    axis,
                    range,
                    p.accent,
                    rec::PUNCH.text(cx),
                    0.18,
                )
            }))
            .into_any_element()
    }

    fn recording_span(
        &self,
        id: impl Into<ElementId>,
        axis: &TimeAxis,
        range: Range<Time>,
        color: Hsla,
        label: &'static str,
        fill_opacity: f32,
    ) -> Option<AnyElement> {
        let tempo = self.session.tempo();
        let (start, end) = (tempo.beat_at(range.start), tempo.beat_at(range.end));
        if !axis.intersects(start, end) {
            return None;
        }
        let (left, width) = axis.interval(start.max(axis.first()), end.min(axis.last()));
        Some(
            div()
                .id(id)
                .test_support()
                .role(Role::Label)
                .aria_label(label)
                .absolute()
                .left(left)
                .w(width)
                .top_0()
                .bottom_0()
                .border_x_1()
                .border_color(color)
                .bg(color.opacity(fill_opacity))
                .into_any_element(),
        )
    }

    fn timeline_ruler(&self, axis: &TimeAxis, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let markers = [
            (0., 16., m::INTRO.text(cx)),
            (16., 32., m::VERSE.text(cx)),
            (32., DETAIL_END, m::CHORUS.text(cx)),
        ];
        let marker_labels = markers
            .into_iter()
            .filter(|&(start, end, _)| self.session.is_demo() && axis.intersects(start, end))
            .map(|(start, end, title)| {
                let (left, width) = axis.interval(start.max(axis.first()), end.min(axis.last()));
                div()
                    .absolute()
                    .left(left)
                    .w(width)
                    .h_full()
                    .overflow_hidden()
                    .px_2()
                    .flex()
                    .items_end()
                    .line_height(unit(12.))
                    .child(title)
            });
        let demo = self.session.is_demo();
        let tempo = self.session.tempo();
        let seconds = self.time.viewport.ruler_unit == RulerUnit::Seconds;
        let pulse = |beat: f64| (beat * MIDI_PPQ as f64).round() as u64;
        // The demo also numbers the bar that starts left of the view.
        let partial_demo_bar = demo
            .then(|| tempo.bar_start(tempo.position(pulse(axis.first())).bar()))
            .and_then(Result::ok)
            .map(|start| start as f64 / MIDI_PPQ as f64)
            .filter(|&start| start < axis.first());
        let bars = (!seconds)
            .then(|| {
                let mut ticks = partial_demo_bar
                    .into_iter()
                    .chain(axis.bar_ticks(if demo { 0. } else { RULER_BAR_LABEL_MIN }))
                    .peekable();
                std::iter::from_fn(move || {
                    let beat = ticks.next()?;
                    let next = ticks.peek().copied().unwrap_or(axis.last());
                    Some((
                        beat.max(axis.first()),
                        next.min(axis.last()),
                        tempo.position(pulse(beat)).bar().to_string(),
                    ))
                })
            })
            .into_iter()
            .flatten();
        let clock = seconds
            .then(|| seconds_ticks(axis))
            .into_iter()
            .flatten()
            .map(|(beat, next, millis)| {
                (
                    beat,
                    next.min(axis.last()),
                    elapsed_time(Duration::from_millis(millis)),
                )
            });
        let numbers = bars.chain(clock).map(|(first, last, label)| {
            let (left, width) = axis.interval(first, last);
            div()
                .absolute()
                .left(left)
                .w(width)
                .h_full()
                .pl_1()
                .pt(unit(RULER_TEXT_TOP))
                .overflow_hidden()
                .text_size(RULER_TEXT_SIZE)
                .text_color(p.text)
                .child(label)
        });
        // Studio Pro labels every beat as `bar.beat` once a beat is wide enough to hold it.
        let beat_labels = (!seconds && !demo)
            .then(|| {
                axis.beat_ticks(RULER_BEAT_LABEL_MIN)
                    .filter_map(move |beat| {
                        let position = tempo.position(pulse(beat));
                        if position.beat() == 1 {
                            return None;
                        }
                        let length = tempo.meter_at(pulse(beat)).beat_pulses();
                        let end = beat + length as f64 / MIDI_PPQ as f64;
                        if f64::from(axis.x(end) - axis.x(beat)) < RULER_BEAT_LABEL_MIN {
                            return None;
                        }
                        let (left, width) = axis.interval(beat, end.min(axis.last()));
                        Some(
                            div()
                                .absolute()
                                .left(left)
                                .w(width)
                                .h_full()
                                .pl_1()
                                .pt(unit(RULER_TEXT_TOP))
                                .overflow_hidden()
                                .text_size(CAPTION_SIZE)
                                .text_color(p.caption)
                                .child(format!("{}.{}", position.bar(), position.beat())),
                        )
                    })
            })
            .into_iter()
            .flatten();
        let measured = self.time.ruler_bounds.clone();
        let focus = self.time.ruler.clone();
        let loop_beats = self.loop_beats();
        let beat = self.transport.beat;
        let position = crate::messages::transport::musical_position(self.session.tempo(), beat)
            .map_or_else(|| "—".into(), SharedString::from);
        let view = self.time.viewport;
        let position = if seconds {
            tempo.time_at(beat).ok().map_or_else(
                || "—".into(),
                |time| elapsed_time(Duration::from_secs_f64(time.seconds())).into(),
            )
        } else {
            position
        };
        column()
            .w_full()
            .h(unit(RULER_HEIGHT))
            .flex_none()
            .text_xs()
            .child(if demo {
                div()
                    .w_full()
                    .h(unit(RULER_STRIP_HEIGHT))
                    .flex_none()
                    .bg(p.overview)
                    .border_t_1()
                    .border_color(p.overview_edge)
                    .into_any_element()
            } else {
                self.loop_marker(axis, cx)
            })
            .child(
                div()
                    .id("timeline-ruler")
                    .test_support()
                    .relative()
                    .w_full()
                    .h(unit(RULER_TICKS_HEIGHT))
                    .flex_none()
                    .bg(p.ruler)
                    .text_color(p.secondary)
                    .track_focus(&self.time.ruler)
                    .key_context("FoilRuler")
                    .role(Role::Slider)
                    .aria_label(m::RULER.text(cx))
                    .aria_description(m::RULER_SEEK.text(cx))
                    .aria_value(position)
                    .on_action(cx.listener(|app, _: &SeekEarlier, _, cx| {
                        let beat = app.time.viewport.step_cursor(
                            app.transport.beat,
                            false,
                            app.session.tempo(),
                        );
                        app.seek(beat, cx)
                    }))
                    .on_action(cx.listener(|app, _: &SeekLater, _, cx| {
                        let beat = app.time.viewport.step_cursor(
                            app.transport.beat,
                            true,
                            app.session.tempo(),
                        );
                        app.seek(beat, cx)
                    }))
                    .on_action(cx.listener(|app, _: &PanPageEarlier, w, cx| {
                        app.pan_timeline(-app.time.viewport.span, w, cx)
                    }))
                    .on_action(cx.listener(|app, _: &PanPageLater, w, cx| {
                        app.pan_timeline(app.time.viewport.span, w, cx)
                    }))
                    .on_mouse_down(MouseButton::Left, {
                        let axis = axis.clone();
                        cx.listener(move |app, event: &MouseDownEvent, window, cx| {
                            if app.refuse_during_recording(cx)
                                || (!demo && !app.clip_pointer_allowed(window, cx))
                                || app.time.gesturing()
                            {
                                return;
                            }
                            app.time.focus_ruler(window, cx);
                            let bounds = app.time.ruler_bounds.get();
                            app.time.ruler_drag = Some(RulerDrag {
                                start: event.position,
                                axis: axis.for_bounds(bounds),
                                viewport: app.time.viewport,
                                identity: (app.session.origin(), app.session.revision()),
                                dragged: false,
                            });
                        })
                    })
                    .child(
                        canvas(move |bounds, _, _| measured.set(bounds), {
                            let axis = axis.clone();
                            move |bounds, _, window, _| {
                                paint_grid(
                                    bounds,
                                    &axis,
                                    view,
                                    loop_beats.as_ref(),
                                    true,
                                    p,
                                    window,
                                );
                                let painted_axis = axis.for_bounds(bounds);
                                let h = f32::from(bounds.size.height);
                                if seconds {
                                    for (tick, _, _) in seconds_ticks(&axis) {
                                        rect(
                                            window,
                                            bounds,
                                            painted_axis.x(tick),
                                            h - 8.,
                                            1.,
                                            8.,
                                            p.secondary,
                                        );
                                    }
                                }
                                let axis = painted_axis;
                                if axis.contains(beat) {
                                    rect(
                                        window,
                                        bounds,
                                        axis.x(beat) - 3.,
                                        h - 8.,
                                        7.,
                                        4.,
                                        p.playhead,
                                    );
                                    rect(window, bounds, axis.x(beat), h - 4., 1., 4., p.playhead);
                                }
                            }
                        })
                        .absolute()
                        .inset_0(),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .line_height(unit(12.))
                            .children(numbers)
                            .children(beat_labels)
                            .children(marker_labels),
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
            .child(
                div()
                    .w_full()
                    .h(unit(RULER_RULE_HEIGHT))
                    .flex_none()
                    .bg(p.gutter)
                    .border_t_1()
                    .border_color(p.ruler_rule),
            )
            .into_any_element()
    }

    // Keep the rows behind type-erasure boundaries: in debug builds the nested
    // GPUI builders otherwise exhaust the stack while Arrange and Edit render.
    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header(
        &self,
        layout: Layout,
        channel: &Channel,
        track: &TrackView,
        mark: Option<Row>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let layout = TrackHeaderLayout::new(layout);
        let body = self.timeline_header_body(layout, channel, track, mark, cx);
        let p = palette(cx);
        let id = channel.id();
        let (color, _) = p.track(id);
        row()
            .id(timeline_id("timeline-header", id))
            .test_support()
            .items_stretch()
            .w(unit(layout.width))
            .h_full()
            .flex_none()
            .bg(if self.selected == id {
                p.track_header_selected
            } else {
                p.track_header
            })
            .border_r_1()
            .border_color(p.hairline)
            .child(div().w(unit(HEADER_STRIPE_WIDTH)).flex_none().bg(color))
            .child(body)
            .into_any_element()
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_body(
        &self,
        layout: TrackHeaderLayout,
        channel: &Channel,
        track: &TrackView,
        mark: Option<Row>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = channel.id();
        let controls = self.timeline_header_controls(channel, track, layout.compact, cx);
        let (leading, wrapped) = if layout.inline || layout.compact {
            (Some(controls), None)
        } else {
            let actions = (!self.session.is_demo() && id.is_source())
                .then(|| self.timeline_header_menu(channel, &track.actions_focus, None, cx));
            (actions, Some(controls))
        };
        let review = mark
            .filter(|_| !layout.compact)
            .map(|mark| self.timeline_header_review(id, mark, layout.width, cx));
        let (detail_review, wrapped_review) = if layout.details {
            (review, None)
        } else {
            (None, review)
        };
        let peak = if layout.compact {
            None
        } else {
            self.timeline_header_input_peak(channel, cx)
        };
        let gain = if layout.slider {
            self.timeline_header_gain(id, cx)
        } else {
            None
        };
        let (title_peak, detail_peak) = if layout.details {
            (None, peak)
        } else {
            (peak, None)
        };
        let title = self.timeline_header_title(channel, track, leading, title_peak, cx);
        let mut body = column()
            .flex_1()
            .min_w_0()
            .pr(unit(if layout.inline { 18. } else { 4. }))
            .pt(unit(layout.top_inset))
            .child(title);
        let inset = layout.detail_inset();
        if let Some(controls) = wrapped {
            body = body.child(Self::timeline_header_wrapped(
                controls,
                wrapped_review,
                inset,
            ));
        }
        if layout.details {
            body = body.child(Self::timeline_header_details(
                gain,
                detail_peak,
                detail_review,
                inset,
            ));
        }
        if layout.routing {
            body = body.child(self.timeline_header_routing(channel, inset, cx));
        }
        body.into_any_element()
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_title(
        &self,
        channel: &Channel,
        track: &TrackView,
        leading: Option<AnyElement>,
        value: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = channel.id();
        let p = palette(cx);
        let fg = if self.selected == id {
            p.value
        } else {
            p.secondary
        };
        let number = self.timeline_header_number(id, fg);
        let name = self.timeline_header_name(channel, track, fg, cx);
        let kind = self.timeline_header_kind(channel, fg, cx);
        row()
            .h(unit(HEADER_ROW_HEIGHT))
            .flex_none()
            .children(number)
            .children(leading.map(|controls| div().flex_none().mr_1().child(controls)))
            .child(name)
            .children(value)
            .child(kind)
            .into_any_element()
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_wrapped(
        controls: AnyElement,
        review: Option<AnyElement>,
        inset: f32,
    ) -> AnyElement {
        row()
            .h(unit(HEADER_ROW_HEIGHT))
            .flex_none()
            .pl(unit(inset))
            .gap_1()
            .child(controls)
            .children(review)
            .into_any_element()
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_details(
        gain: Option<AnyElement>,
        peak: Option<AnyElement>,
        review: Option<AnyElement>,
        inset: f32,
    ) -> AnyElement {
        row()
            .h_4()
            .flex_none()
            .pl(unit(inset))
            .gap_1()
            .children(gain)
            .children(peak)
            .children(review)
            .into_any_element()
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_name(
        &self,
        channel: &Channel,
        track: &TrackView,
        fg: Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = channel.id();
        let channel_name = SharedString::from(channel.shared_name());
        let accessible = if self.session.is_frozen(id) {
            format!("{channel_name} · {}", print_copy::FROZEN.text(cx)).into()
        } else {
            channel_name.clone()
        };
        let name = button(timeline_id("header-name", id), "")
            .track_focus(&track.name_focus)
            .w_full()
            .min_w_0()
            .h(unit(HEADER_ROW_HEIGHT))
            .px_0()
            .accessibility_label(accessible.clone())
            .tooltip(accessible)
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_ellipsis()
                    .text_xs()
                    .text_color(fg)
                    .font_weight(FontWeight::MEDIUM)
                    .child(channel_name),
            )
            .on_click(cx.listener(move |app, _, w, cx| {
                app.select_channel(id, w, cx);
                app.focus_timeline_channel(id, w, cx);
                app.refresh_waveforms(w);
                cx.notify();
            }));
        div()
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
            .on_action(cx.listener(move |app, _: &EditClip, w, cx| {
                app.select_channel(id, w, cx);
                if id.is_group() {
                    return;
                }
                if app.clip_id().is_none() && app.empty_midi_clip_at(id, app.transport.beat, w, cx)
                {
                    return;
                }
                app.show_edit(w, cx);
            }))
            .child(name)
            .into_any_element()
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_number(&self, id: ChannelId, fg: Hsla) -> Option<AnyElement> {
        let index = self.time.track_index(id)?;
        if id.is_group() {
            // Groups are not numbered, but their names stay in the tracks' column.
            let cell = div().w(unit(HEADER_NUMBER_WIDTH)).flex_none();
            return Some(cell.into_any_element());
        }
        let number = SharedString::from((index + 1).to_string());
        Some(
            div()
                .id(timeline_id("header-number", id))
                .test_support()
                .role(Role::Label)
                .aria_label(number.clone())
                .w(unit(HEADER_NUMBER_WIDTH))
                .flex_none()
                .text_center()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(fg)
                .child(number)
                .into_any_element(),
        )
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_kind(&self, channel: &Channel, fg: Hsla, cx: &App) -> AnyElement {
        let frozen = self.session.is_frozen(channel.id());
        let (icon, kind) =
            if channel.is_instrument() || self.session.freezes_instrument(channel.id()) {
                (StudioIcon::Instruments, m::INSTRUMENT_TRACK)
            } else if channel.id().is_group() {
                (StudioIcon::Console, mixer_copy::GROUP)
            } else {
                (StudioIcon::AudioTrack, m::AUDIO_TRACK)
            };
        let icon = if frozen { StudioIcon::Freeze } else { icon };
        let (detail, failed) = channel.instrument().map_or_else(
            || {
                let kind = kind.text(cx);
                let detail = if frozen {
                    format!("{} · {kind}", print_copy::FROZEN.text(cx)).into()
                } else {
                    SharedString::from(kind)
                };
                (detail, false)
            },
            |name| self.instrument_slot_detail(channel, name, cx),
        );
        div()
            .id(timeline_id("header-type", channel.id()))
            .test_support()
            .role(Role::Label)
            .aria_label(if channel.is_instrument() {
                SharedString::from(format!("{} · {detail}", kind.text(cx)))
            } else {
                detail.clone()
            })
            .flex_none()
            .when(frozen || channel.is_instrument(), |element| {
                element.tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
            })
            .child(icon.icon().size(unit(16.)).text_color(fg))
            .when(failed, |element| {
                element.child(div().text_color(palette(cx).danger).child("!"))
            })
            .into_any_element()
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_controls(
        &self,
        channel: &Channel,
        track: &TrackView,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = channel.id();
        let mapping = self.recording.track(id);
        let monitored =
            mapping.is_some_and(|track| track.is_monitored()) || self.midi_monitored(id);
        let blocked = if self.session.is_frozen(id) {
            Some([print_copy::RECORDING_FROZEN; 2])
        } else if self.can_record(channel) {
            None
        } else {
            Some([m::RECORD_UNAVAILABLE, m::MONITOR_UNAVAILABLE])
        };
        let busy = self.recording_busy();
        let arm = HeaderToggle {
            active: mapping.is_some_and(|track| track.is_armed())
                || self.recording.midi_arm() == Some(id),
            disabled: blocked.is_some() || busy,
        };
        let monitor = HeaderToggle {
            active: monitored,
            disabled: blocked.is_some() || busy && (!monitored || channel.is_instrument()),
        };
        if compact {
            return self.timeline_header_menu(
                channel,
                &track.actions_focus,
                Some((arm, monitor)),
                cx,
            );
        }
        let p = palette(cx);
        // A group has nothing to record or monitor.
        let recording = (!id.is_group()).then(|| {
            [
                Self::timeline_header_arm(channel, arm, blocked.map(|b| b[0]), p, cx),
                Self::timeline_header_monitor(channel, monitor, blocked.map(|b| b[1]), p, cx),
            ]
        });
        let mute = self.timeline_header_mix_toggle(channel, false, p, cx);
        let solo = self.timeline_header_mix_toggle(channel, true, p, cx);
        row()
            .h(unit(HEADER_ROW_HEIGHT))
            .flex_none()
            .rounded_sm()
            .border_1()
            .border_color(p.header_rule)
            .overflow_hidden()
            .bg(if self.selected == id {
                p.track_header_button_selected
            } else {
                p.track_header_button
            })
            .child(mute)
            .child(solo)
            .children(recording.into_iter().flatten())
            .into_any_element()
    }

    /// What can be rendered from `track`. The dialog says why something cannot be.
    fn print_menu(
        mut menu: PopupMenu,
        track: ChannelId,
        view: &WeakEntity<Self>,
        focus: &FocusHandle,
        cx: &App,
    ) -> PopupMenu {
        let frozen = view
            .upgrade()
            .is_some_and(|app| app.read(cx).session.is_frozen(track));
        let freeze = if frozen {
            (PrintRequest::Unfreeze, print_copy::UNFREEZE_MENU)
        } else {
            (PrintRequest::Freeze, print_copy::FREEZE_MENU)
        };
        for (request, label) in [freeze, (PrintRequest::Bounce, print_copy::BOUNCE_MENU)] {
            let (view, focus) = (view.clone(), focus.clone());
            menu = menu.item(
                PopupMenuItem::new(label.text(cx)).on_click(move |_, window, cx| {
                    let (view, focus) = (view.clone(), focus.clone());
                    // The menu gives the focus back first.
                    window.defer(cx, move |window, cx| {
                        view.update(cx, |app, cx| {
                            app.open_print(request, track, Some(focus), window, cx);
                        })
                        .ok();
                    });
                }),
            );
        }
        menu
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_menu(
        &self,
        channel: &Channel,
        focus: &FocusHandle,
        toggles: Option<(HeaderToggle, HeaderToggle)>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let app = cx.weak_entity();
        let id = channel.id();
        let muted = self.session.silenced(id);
        let solo = self.session.heard_in_solo(id);
        let safe = self.session.solo_safe(id);
        let instrument = !self.session.is_demo() && channel.is_instrument();
        let prints = !self.session.is_demo() && id.is_source();
        let audio = (!self.session.is_demo() && channel.is_audio_track()).then(|| {
            (
                channel.play_overlaps(),
                channel.tempo_mode(),
                self.recording_busy(),
            )
        });
        let focus = focus.clone();
        button(timeline_id("header-actions", id), "…")
            .track_focus(&focus)
            .h(unit(HEADER_ROW_HEIGHT))
            .accessibility_label(edit_copy::TRACK_ACTIONS.text(cx))
            .tooltip(edit_copy::TRACK_ACTIONS.text(cx))
            .dropdown_menu(move |menu, window, cx| {
                let mut menu = menu.action_context(focus.clone());
                if let Some((arm, monitor)) = toggles {
                    let labels = [
                        (m::MUTE.text(cx), muted, false),
                        (m::SOLO.text(cx), solo, false),
                        (m::SOLO_SAFE.text(cx), safe, false),
                        (m::ARM.text(cx), arm.active, arm.disabled),
                        (m::MONITOR.text(cx), monitor.active, monitor.disabled),
                    ];
                    // A group only mutes and solos.
                    let commands = if id.is_group() { 3 } else { labels.len() };
                    for (index, (label, checked, disabled)) in
                        labels.into_iter().take(commands).enumerate()
                    {
                        let app = app.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label)
                                .checked(checked)
                                .disabled(disabled)
                                .on_click(move |_, w, cx| {
                                    let app = app.clone();
                                    w.defer(cx, move |w, cx| {
                                        app.update(cx, |app, cx| match index {
                                            0 => app.execute(Command::Mute(id), w, cx),
                                            1 => app.execute(Command::Solo(id), w, cx),
                                            2 => app.execute(Command::SoloSafe(id), w, cx),
                                            3 => app.toggle_track_arm(id, w, cx),
                                            _ => app.toggle_track_monitor(id, w, cx),
                                        })
                                        .ok();
                                    });
                                }),
                        );
                    }
                }
                if prints {
                    if toggles.is_some() {
                        menu = menu.separator();
                    }
                    menu = Self::print_menu(menu, id, &app, &focus, cx);
                }
                if let Some((checked, mode, busy)) = audio {
                    let view = app.clone();
                    menu = menu.submenu(
                        timing_copy::TRACK_TEMPO.text(cx),
                        window,
                        cx,
                        move |menu, _, cx| track_tempo_menu(menu, &view, id, mode, busy, cx),
                    );
                    let app = app.clone();
                    menu = menu.item(
                        PopupMenuItem::new(overlap_copy::PLAY_OVERLAPS.text(cx))
                            .checked(checked)
                            .disabled(busy)
                            .on_click(move |_, w, cx| {
                                let app = app.clone();
                                w.defer(cx, move |w, cx| {
                                    app.update(cx, |app, cx| app.toggle_play_overlaps(id, w, cx))
                                        .ok();
                                });
                            }),
                    );
                }
                if instrument && let Some(view) = app.upgrade() {
                    menu = menu.separator();
                    view.read(cx)
                        .instrument_slot_menu(menu, id, &focus, &app, cx)
                } else {
                    menu
                }
            })
            .into_any_element()
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_mix_toggle(
        &self,
        channel: &Channel,
        solo: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        header_control_segment(self.channel_toggle("header", channel, solo, cx), solo, p)
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_arm(
        channel: &Channel,
        arm: HeaderToggle,
        blocked: Option<messages::Message>,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = channel.id();
        let locale = crate::messages::Locale::get(cx);
        let label = SharedString::from(rec::track_toggle(
            locale,
            m::ARM.text(cx),
            channel.name(),
            arm.active,
        ));
        let ink = if arm.active {
            p.on_danger
        } else if arm.disabled {
            p.faint
        } else {
            p.track_header_button_idle
        };
        let tooltip = if let Some(reason) = blocked {
            reason.text(cx).into()
        } else if channel.is_instrument() {
            rec::MIDI_ARM_COMMAND.text(cx).into()
        } else {
            label.clone()
        };
        let control = button(timeline_id("header-arm", id), "")
            .tab_stop(true)
            .disabled(arm.disabled)
            .selected(arm.active)
            .toggled(arm.active)
            .when(arm.active, |b| b.bg(p.danger))
            .child(StudioIcon::Record.icon().size(unit(11.)).text_color(ink))
            .accessibility_label(label)
            .tooltip(tooltip)
            .on_click(cx.listener(move |app, _, w, cx| app.toggle_track_arm(id, w, cx)));
        header_control_segment(control, true, p)
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_monitor(
        channel: &Channel,
        monitor: HeaderToggle,
        blocked: Option<messages::Message>,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = channel.id();
        let locale = crate::messages::Locale::get(cx);
        let label = SharedString::from(rec::track_toggle(
            locale,
            m::MONITOR.text(cx),
            channel.name(),
            monitor.active,
        ));
        let ink = if monitor.active {
            p.on_accent
        } else if monitor.disabled {
            p.faint
        } else {
            p.track_header_button_idle
        };
        let tooltip = if let Some(reason) = blocked {
            reason.text(cx).into()
        } else if channel.is_instrument() {
            rec::MIDI_MONITOR_COMMAND.text(cx).into()
        } else {
            label.clone()
        };
        let control = button(timeline_id("header-monitor", id), "")
            .tab_stop(true)
            .disabled(monitor.disabled)
            .selected(monitor.active)
            .toggled(monitor.active)
            .when(monitor.active, |b| b.bg(p.accent))
            .child(
                StudioIcon::TrackMonitor
                    .icon()
                    .size(unit(11.))
                    .text_color(ink),
            )
            .accessibility_label(label)
            .tooltip(tooltip)
            .on_click(cx.listener(move |app, _, w, cx| app.toggle_track_monitor(id, w, cx)));
        header_control_segment(control, true, p)
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_input_peak(&self, channel: &Channel, cx: &App) -> Option<AnyElement> {
        let p = palette(cx);
        let id = channel.id();
        let meter = self
            .audio
            .as_ref()?
            .status
            .input_meters
            .iter()
            .find(|meter| meter.track == id)?;
        let db = foil_audio::peak_db(meter.peak[0].max(meter.peak[1]));
        let locale = crate::messages::Locale::get(cx);
        let peak = rec::input_peak(locale, db);
        Some(
            row()
                .id(timeline_id("header-input-peak", id))
                .test_support()
                .role(Role::Label)
                .aria_label(rec::input_peak_description(
                    locale,
                    &peak,
                    channel.name(),
                    meter.overloads,
                ))
                .font_family(MONO)
                .text_xs()
                .text_color(p.secondary)
                .max_w(unit(40.))
                .min_w_0()
                .gap_1()
                .child(div().min_w_0().text_ellipsis().child(peak))
                .when(meter.overloads > 0, |level| {
                    level.child(div().size_1().flex_none().bg(p.danger))
                })
                .into_any_element(),
        )
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_review(&self, id: ChannelId, mark: Row, width: f32, cx: &App) -> AnyElement {
        let p = palette(cx);
        let locale = crate::messages::Locale::get(cx);
        let compact = width < 160.;
        let label = if compact {
            if mark.status == Status::Applied {
                "✓".into()
            } else {
                "Δ".into()
            }
        } else {
            m::review_value(locale, mark, true)
        };
        div()
            .id(timeline_id("header-review", id))
            .test_support()
            .when(compact, |note| note.flex_none().w_4())
            .when(!compact, |note| note.flex_1())
            .min_w_0()
            .rounded_sm()
            .truncate()
            .text_center()
            .text_xs()
            .role(Role::Note)
            .aria_label(m::review_description(locale, mark))
            .font_family(MONO)
            .text_color(if mark.active { p.ink } else { p.secondary })
            .bg(p.panel)
            .border_1()
            .border_color(p.outline)
            .when(mark.status == Status::Pending, |d| d.border_dashed())
            .child(label)
            .into_any_element()
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_routing(
        &self,
        channel: &Channel,
        inset: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let input = (!self.session.is_demo() && channel.id().is_source())
            .then(|| self.timeline_header_input(channel, cx));
        let instrument = channel
            .instrument()
            .map(|name| self.timeline_header_instrument(channel, name, cx));
        column()
            .flex_none()
            .max_w(unit(HEADER_ROUTING_WIDTH))
            .gap(unit(2.))
            .mt_1()
            .ml(unit(inset))
            .children(input)
            .children(instrument)
            .into_any_element()
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_input(&self, channel: &Channel, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let id = channel.id();
        let locale = crate::messages::Locale::get(cx);
        let (input_label, input): (_, SharedString) = if channel.is_instrument() {
            (
                rec::MIDI_INPUT.text(cx),
                self.midi_route()
                    .filter(|route| route.track == id)
                    .map_or_else(
                        || SharedString::from(rec::NO_ROUTE.text(cx)),
                        |route| {
                            SharedString::from(rec::midi_source(locale, &route.source).to_owned())
                        },
                    ),
            )
        } else {
            (
                rec::RECORDING_INPUT.text(cx),
                self.recording.track(id).map_or_else(
                    || rec::NO_ROUTE.text(cx).into(),
                    |mapping| rec::route(locale, mapping.route()).into(),
                ),
            )
        };
        let label = format!("{input_label} · {input}");
        button(timeline_id("header-input", id), "")
            .h_4()
            .bg(p.track_header_route)
            .border_1()
            .border_color(p.header_edge)
            .tab_stop(true)
            .disabled(self.recording_busy())
            .accessibility_label(label.clone())
            .tooltip(label)
            .child(div().flex_1().min_w_0().text_ellipsis().child(input))
            .child(StudioIcon::Caret.icon().size(unit(9.)))
            .on_click(cx.listener(move |app, _, w, cx| {
                app.open_recording_setup(Some(id), w, cx);
            }))
            .into_any_element()
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_instrument(
        &self,
        channel: &Channel,
        instrument: &str,
        cx: &App,
    ) -> AnyElement {
        let (detail, failed) = self.instrument_slot_detail(channel, instrument, cx);
        let p = palette(cx);
        row()
            .id(timeline_id("header-instrument", channel.id()))
            .test_support()
            .role(Role::Label)
            .aria_label(detail.clone())
            .tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
            .h_4()
            .gap_1()
            .px_1()
            .rounded_sm()
            .bg(p.track_header_route)
            .border_1()
            .border_color(p.header_edge)
            .text_xs()
            .child(StudioIcon::Instruments.icon().size(unit(10.)))
            .child(div().min_w_0().text_ellipsis().child(instrument.to_owned()))
            .when(failed, |row| {
                row.child(div().flex_none().text_color(p.danger).child("!"))
            })
            .into_any_element()
    }

    #[cfg_attr(debug_assertions, inline(never))]
    fn timeline_header_gain(&self, id: ChannelId, cx: &mut Context<Self>) -> Option<AnyElement> {
        let param = Param::Gain(id);
        let value = self.value(param)?;
        let slider = self.slider(Site::Header, param, false, cx);
        Some(
            row()
                .id(timeline_id("header-gain", id))
                .test_support()
                .flex_1()
                .h_full()
                .min_w_0()
                .max_w(unit(HEADER_ROUTING_WIDTH))
                .role(Role::Label)
                .aria_label(m::GAIN.text(cx))
                .aria_value(m::db(value))
                .child(slider)
                .into_any_element(),
        )
    }

    fn timeline_lane(
        &self,
        id: ChannelId,
        axis: &TimeAxis,
        track: &TrackView,
        mark: Option<Row>,
        device_per_unit: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let instrument = self.session.channel(id).is_some_and(Channel::is_instrument);
        // Later children are drawn on top, so the highest layer goes last.
        let mut shown: Vec<_> = self.visible_clips(track, axis).collect();
        shown.sort_by_key(|clip| clip.layer());
        // A group's lane holds no clips: it selects the group and places the cursor.
        let group = id.is_group();
        let lane = div()
            .id(timeline_id("timeline-lane", id))
            .test_support()
            .relative()
            // Use the ruler's width rather than the rounded remainder of a scroll row.
            .w(unit(axis.width))
            .flex_none()
            .h_full()
            .overflow_hidden()
            .when(self.selected == id, |d| d.bg(p.selected.opacity(0.18)))
            .when_some(
                self.paint_cursor(instrument, false).filter(|_| !group),
                |d, cursor| {
                    d.cursor(cursor).when(!instrument, |d| {
                        d.tooltip(|window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(
                                m::PAINT_NEEDS_INSTRUMENT.text(cx),
                            )
                            .build(window, cx)
                        })
                    })
                },
            )
            .when(!self.session.is_demo() && !group, |d| {
                d.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |app, event, w, cx| {
                        app.begin_clip_gesture(id, None, event, w, cx);
                    }),
                )
            })
            .when(group, |d| {
                d.on_click(cx.listener(move |app, event: &ClickEvent, w, cx| {
                    if app.clip_pointer_allowed(w, cx) {
                        app.select_channel(id, w, cx);
                        app.seek_in_lanes(event.position(), w, cx);
                    }
                }))
            })
            .children(shown.into_iter().filter_map(|clip| {
                let clip = self.piano_projection(clip);
                let beats = clip.beat_range(self.session.tempo());
                if !axis.intersects(beats.start, beats.end) {
                    return None;
                }
                let value = self.value(clip.param())?;
                self.timeline_clip(clip, beats, axis, value, device_per_unit, cx)
            }))
            .children(self.covered_marks(id, track, axis, p, cx))
            .when_some(mark, |d, mark| d.children(review_range(mark, axis, p, cx)))
            .children(self.track_comparison_changes(id).filter_map(|change| {
                let side = change
                    .after()
                    .filter(|side| side.track == Some(id))
                    .or_else(|| change.before().filter(|side| side.track == Some(id)))?;
                let (beats, label) = self.comparison_mark(change, side, cx)?;
                if !axis.intersects(beats.start, beats.end) {
                    return None;
                }
                let (left, width) =
                    axis.interval(beats.start.max(axis.first()), beats.end.min(axis.last()));
                Some(
                    div()
                        .id(crate::comparison::music_id("compare-mark", change.key()))
                        .test_support()
                        .role(Role::Note)
                        .aria_label(label.clone())
                        .absolute()
                        .left(left)
                        .top_1()
                        .w(width)
                        .min_w_1()
                        .bottom_1()
                        .border_1()
                        .border_dashed()
                        .border_color(p.ink)
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .max_w_full()
                                .truncate()
                                .bg(p.panel)
                                .text_color(p.ink)
                                .font_family(MONO)
                                .px_1()
                                .child(label),
                        ),
                )
            }))
            .children(self.masked_marks(id, axis, p, cx))
            .children(self.clip_lane_highlights(id, axis, p))
            .children(self.recorded_range(id).and_then(|range| {
                self.recording_span(
                    timeline_id("recorded-range", id),
                    axis,
                    range,
                    p.danger,
                    rec::RECORDED_INPUT.text(cx),
                    0.25,
                )
            }));
        if let Some(edit) = self.clip_edit.as_ref().filter(|_| !group) {
            let app = cx.weak_entity();
            let enabled = self.allows_midi_creation();
            let ruler = Rc::clone(&self.time.ruler_bounds);
            let focus = self.time.ruler.clone();
            let tool = edit.tool;
            let axis = axis.clone();
            lane.context_menu(move |menu, window, cx| {
                let menu = tool_menu(menu.action_context(focus.clone()), tool, cx);
                let bounds = ruler.get();
                let start = (!window.last_input_was_keyboard() && bounds.size.width > Pixels::ZERO)
                    .then(|| {
                        axis.for_bounds(bounds)
                            .beat_at((window.mouse_position().x - bounds.left()).into())
                    });
                let Some(view) = app.upgrade() else {
                    return menu;
                };
                let tempo_items = |menu: PopupMenu, cx: &App| {
                    view.read(cx)
                        .lane_tempo_menu(menu.separator(), &app, id, start, cx)
                };
                if !instrument {
                    return tempo_items(menu, cx);
                }
                let app = app.clone();
                let menu = menu.separator().item(
                    PopupMenuItem::new(piano_copy::NEW_MIDI_CLIP.text(cx))
                        .disabled(!enabled)
                        .on_click(move |_, window, cx| {
                            let app = app.clone();
                            window.defer(cx, move |window, cx| {
                                app.update(cx, |app, cx| {
                                    app.open_new_midi_clip(
                                        id,
                                        start.unwrap_or(app.transport.beat),
                                        window,
                                        cx,
                                    );
                                })
                                .ok();
                            });
                        }),
                );
                tempo_items(menu, cx)
            })
            .into_any_element()
        } else {
            lane.into_any_element()
        }
    }

    /// Where the channel chosen in the Analysis panel is covered, along the bottom of its lane.
    fn masked_marks(
        &self,
        id: ChannelId,
        axis: &TimeAxis,
        p: Palette,
        cx: &App,
    ) -> impl Iterator<Item = impl IntoElement> {
        let locale = Locale::get(cx);
        let named = self.panels.lane() >= MASKED_NAME_MIN_LANE;
        let tempo = self.session.tempo();
        self.masked_passages(id)
            .filter(move |(_, beats, _)| axis.intersects(beats.start, beats.end))
            .map(move |(frame, beats, masker)| {
                let start = beats.start.max(axis.first());
                let (left, width) = axis.interval(start, beats.end.min(axis.last()));
                div()
                    .id(timeline_id("masked", (id, frame)))
                    .test_support()
                    .role(Role::Note)
                    .aria_label(analysis_copy::masked_passage(locale, tempo, masker, &beats))
                    .absolute()
                    .left(left)
                    .w(width)
                    .min_w_1()
                    .bottom_0()
                    .flex()
                    .flex_col()
                    .items_start()
                    .when(named, |mark| {
                        mark.child(
                            div()
                                .max_w_full()
                                .truncate()
                                .px_1()
                                .bg(p.panel)
                                .text_color(p.text)
                                .text_size(CAPTION_SIZE)
                                .child(masker.clone()),
                        )
                    })
                    .child(div().w_full().h_1().bg(p.secondary))
            })
    }

    fn timeline_clip(
        &self,
        clip: &Arc<Clip>,
        beats: Range<f64>,
        axis: &TimeAxis,
        value: f32,
        device_per_unit: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let p = palette(cx);
        let (_, bed) = p.track(clip.channel());
        let id = clip.id();
        let focus = self.time.clips.get(&id)?.focus.clone();
        let selected = self.clip_selected(id);
        let demo = self.session.is_demo();
        let channel = clip.channel();
        let trim_handles = self.clip_trim_handles(&beats, axis, selected, p);
        let visible_start = beats.start.max(axis.first());
        let visible_end = beats.end.min(axis.last());
        let visible_width = axis.x(visible_end) - axis.x(visible_start);
        let local = local_axis(axis, &(visible_start..visible_end), visible_width);
        let (left, width) = axis.interval(visible_start, visible_end);
        let fade_handles = (selected
            && self
                .clip_edit
                .as_ref()
                .is_none_or(|edit| edit.tool == Tool::Pointer))
        .then(|| {
            self.fade_handles(
                clip,
                &local,
                gesture::clip_trim_insets(&beats, axis),
                &cx.weak_entity(),
                cx,
            )
        })
        .flatten();
        let device_width = f64::from(visible_width * device_per_unit);
        let wav = WaveSpan::new(clip, &local, visible_start..visible_end, device_width);
        let midi = matches!(clip.material(), Material::Midi(_));
        let (material_left, material_width) = if wav.is_some() || midi {
            (relative(0.), relative(1.))
        } else {
            (
                relative((axis.x(beats.start) - axis.x(visible_start)) / visible_width),
                relative((axis.x(beats.end) - axis.x(beats.start)) / visible_width),
            )
        };
        let status = wav
            .as_ref()
            .and_then(|span| self.waveform_feedback(span, cx));
        let material = if let Some(span) = wav {
            crate::editor::wav_material(
                Arc::clone(clip),
                local,
                value,
                span,
                self.time.waveform_zoom_db(),
                None,
                cx,
            )
        } else {
            let shown = if midi {
                local
            } else {
                let width = axis.x(beats.end) - axis.x(beats.start);
                local_axis(axis, &beats, width)
            };
            material(Arc::clone(clip), shown, value, cx)
        };
        let clip_element_id = timeline_id("timeline-clip", id);
        let name = SharedString::from(clip.shared_name());
        let muted = clip.muted().then(|| print_copy::MUTED.text(cx));
        let accessible = match muted {
            Some(muted) => format!("{name} · {muted}").into(),
            None => name.clone(),
        };
        Some(
            div()
                .id(clip_element_id.clone())
                .test_support()
                .accessibility_id(clip_element_id.clone())
                .group(clip_element_id.clone())
                .absolute()
                .left(left)
                .w(width)
                // Match WaveSpan's minimum raster column without moving either edit boundary.
                .when(!demo, |clip| clip.min_w(unit(1. / device_per_unit)))
                .top_1()
                .bottom_1()
                .rounded_sm()
                .overflow_hidden()
                .bg(bed)
                .when_some(self.paint_cursor(midi, true), |d, cursor| {
                    d.cursor(cursor).tooltip(move |window, cx| {
                        let reason = if midi {
                            m::PAINT_OCCUPIED
                        } else {
                            m::PAINT_NEEDS_INSTRUMENT
                        };
                        gpui_kit::component::tooltip::Tooltip::new(reason.text(cx))
                            .build(window, cx)
                    })
                })
                .role(Role::Button)
                .aria_label(accessible)
                .aria_description(if demo || midi {
                    m::CLIP_EDIT.text(cx)
                } else {
                    m::AUDIO_CLIP_EDIT.text(cx)
                })
                .aria_selected(selected)
                .when(self.erasing_clip(id), |d| {
                    d.border_1()
                        .border_dashed()
                        .border_color(p.danger)
                        .opacity(0.52)
                })
                .track_focus(&focus)
                .key_context("FoilClip")
                .when(!demo, |d| {
                    d.capture_any_mouse_down(|event, w, _| {
                        if event.button == MouseButton::Left {
                            // Do not retarget focus until a click or edit succeeds.
                            w.prevent_default();
                        }
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |app, event, w, cx| {
                            app.begin_clip_gesture(channel, Some(id), event, w, cx);
                        }),
                    )
                    .on_action(cx.listener(
                        move |app, _: &ToggleClipSelection, w, cx| {
                            if app.clip_input_allowed(w, cx) && !app.time.gesturing() {
                                app.toggle_clip_selection(id, w, cx);
                            } else {
                                cx.propagate();
                            }
                        },
                    ))
                })
                .on_click(cx.listener(move |app, event: &ClickEvent, w, cx| {
                    if !demo
                        && (matches!(event, ClickEvent::Mouse(_)) || !app.clip_input_allowed(w, cx))
                    {
                        return;
                    }
                    cx.stop_propagation();
                    if let Some(clip) = app.time.clips.get(&id) {
                        clip.focus.focus(w, cx);
                    }
                    if event.click_count() == 2 {
                        app.open_timeline_clip(id, w, cx);
                    } else {
                        app.select_clip(id, w, cx);
                        app.refresh_waveforms(w);
                        cx.notify();
                    }
                }))
                .on_action(
                    cx.listener(move |app, _: &EditClip, w, cx| app.open_timeline_clip(id, w, cx)),
                )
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
                        .child(
                            div()
                                .size_full()
                                .when(muted.is_some(), |notes| notes.opacity(0.35))
                                .child(material),
                        )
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
                                .child(name),
                        )
                        .children(muted.map(|muted| {
                            div()
                                .flex_none()
                                .px_1()
                                .bg(bed)
                                .text_xs()
                                .text_color(p.secondary)
                                .child(muted)
                        }))
                        .children(status),
                )
                .children(trim_handles)
                .children(fade_handles)
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| paint_focus(bounds, &focus, p, window),
                    )
                    .absolute()
                    .inset_0(),
                )
                .into_any_element(),
        )
    }
}

fn timeline_id(prefix: &str, id: impl std::fmt::Debug) -> SharedString {
    format!("{prefix}-{id:?}").into()
}

/// The same projection restricted to `beats`, drawn `width` units wide.
fn local_axis(axis: &TimeAxis, beats: &Range<f64>, width: f32) -> TimeAxis {
    TimeAxis::new(
        beats.start,
        beats.end - beats.start,
        width,
        axis.map(),
        axis.scale(),
    )
}

fn review_range(mark: Row, axis: &TimeAxis, p: Palette, cx: &App) -> Option<AnyElement> {
    let range = if mark.status == Status::Applied {
        mark.working?
    } else {
        mark.proposed
    };
    if !axis.intersects(range.start, range.end) {
        return None;
    }
    let (left, width) = axis.interval(range.start, range.end);
    let range_width = axis.x(range.end) - axis.x(range.start);
    let visible_start = axis.x(range.start.max(axis.first()));
    let visible_end = axis.x(range.end.min(axis.last()));
    let label_left = relative((visible_start - axis.x(range.start)) / range_width);
    let label_width = relative((visible_end - visible_start) / range_width);
    let color = if mark.active { p.ink } else { p.secondary };
    let label = match m::review_block(crate::messages::Locale::get(cx), mark) {
        Some(reason) => format!(
            "{} · {reason}",
            m::review_value(crate::messages::Locale::get(cx), mark, false)
        ),
        None => m::review_value(crate::messages::Locale::get(cx), mark, false),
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
            .aria_label(m::review_description(
                crate::messages::Locale::get(cx),
                mark,
            ))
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

pub(crate) fn paint_focus(
    bounds: Bounds<Pixels>,
    focus: &FocusHandle,
    p: Palette,
    window: &mut Window,
) {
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

/// Tick labels and paint share the same zero-based clock grid.
fn seconds_ticks(axis: &TimeAxis) -> impl Iterator<Item = (f64, f64, u64)> + '_ {
    const TICKS_PER_MILLISECOND: u64 = TICKS_PER_SECOND / 1000;
    const MIN_TIME_TICK_SPACING: f64 = 80.;

    let tempo = axis.map();
    let range = (|| {
        if axis.width() <= 0. {
            return None;
        }
        let first = tempo.time_at(axis.first()).ok()?.ticks();
        let end = tempo.time_at(axis.last()).ok()?.ticks();
        if first >= end {
            return None;
        }
        let needed_ms = (end - first) as f64 / TICKS_PER_MILLISECOND as f64 * MIN_TIME_TICK_SPACING
            / f64::from(axis.width());
        let base = 10_f64.powf(needed_ms.max(1.).log10().floor());
        let step_ms = [1., 2., 5., 10.]
            .into_iter()
            .map(|multiple| multiple * base)
            .find(|&interval| interval >= needed_ms)? as u64;
        let first_ms = first.div_ceil(TICKS_PER_MILLISECOND);
        let end_ms = end.div_ceil(TICKS_PER_MILLISECOND);
        Some((
            first_ms.div_ceil(step_ms)..end_ms.div_ceil(step_ms),
            step_ms,
        ))
    })();
    let beat_at =
        move |millis: u64| tempo.beat_at(Time::from_ticks(millis * TICKS_PER_MILLISECOND));
    // The step fits the average tempo; on a beat-linear axis slower passages are
    // narrower, so ticks that would crowd the previous label are dropped.
    let mut last_x = f64::NEG_INFINITY;
    range
        .into_iter()
        .flat_map(|(ticks, step_ms)| ticks.map(move |index| (index * step_ms, step_ms)))
        .filter_map(move |(millis, step_ms)| {
            let beat = beat_at(millis);
            if !axis.contains(beat) {
                return None;
            }
            let x = f64::from(axis.x(beat));
            if x - last_x < MIN_TIME_TICK_SPACING - 0.5 {
                return None;
            }
            last_x = x;
            Some((beat, beat_at(millis + step_ms), millis))
        })
}

fn paint_grid(
    bounds: Bounds<Pixels>,
    axis: &TimeAxis,
    view: Viewport,
    loop_beats: Option<&Range<f64>>,
    ruler: bool,
    p: Palette,
    window: &mut Window,
) {
    let axis = axis.for_bounds(bounds);
    let h = f32::from(bounds.size.height);
    if let Some(range) = loop_beats.filter(|range| axis.intersects(range.start, range.end)) {
        let start = axis.x(range.start.max(axis.first()));
        let end = axis.x(range.end.min(axis.last()));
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
            for (boundary, inset) in [(range.start, 0.), (range.end, -4.)] {
                let x = axis.x(boundary);
                if (0. ..=axis.width()).contains(&x) {
                    rect(window, bounds, x + inset, 0., 4., 1., p.secondary);
                    rect(
                        window,
                        bounds,
                        (x + inset.signum()).min(axis.width() - 1.),
                        0.,
                        1.,
                        h,
                        p.secondary,
                    );
                }
            }
        }
    }
    if ruler && view.ruler_unit == RulerUnit::Seconds {
        return;
    }
    let grid = view.arrange_grid().beats();
    let tick_step = if view.demo {
        grid.min(1.)
    } else {
        axis.grid_step(grid, 8.)
    };
    let position = |beat: f64| axis.map().position((beat * MIDI_PPQ as f64).round() as u64);
    for beat in axis
        .grid_ticks(tick_step)
        .filter(|&beat| {
            let at = position(beat);
            at.beat() != 1 || at.offset() != 0
        })
        .chain(axis.bar_ticks(GRID_BAR_MIN))
    {
        let at = position(beat);
        let bar = at.beat() == 1 && at.offset() == 0;
        let len = if ruler { if bar { 8. } else { 4. } } else { h };
        let color = if ruler {
            if bar { p.secondary } else { p.faint }
        } else if bar {
            p.grid_bar
        } else if at.offset() == 0 {
            p.grid_beat
        } else {
            p.grid_subdivision
        };
        rect(window, bounds, axis.x(beat), h - len, 1., len, color);
    }
}

fn overview_detail<'a>(
    clips: impl Iterator<Item = &'a Clip>,
    tempo: &foil_project::time::TempoMap,
) -> Vec<(f64, f64)> {
    let mut spans: Vec<(f64, f64)> = Vec::new();
    // At overview scale a sixteenth-note gap is too small to read. Preserve
    // longer breaths and entrances without drawing every individual sample.
    let mut add = |start: f64, end: f64| {
        if let Some(last) = spans
            .last_mut()
            .filter(|last| start <= last.1 + Grid::Sixteenth.beats())
        {
            last.1 = last.1.max(end);
        } else {
            spans.push((start, end));
        }
    };
    for clip in clips {
        match clip.material() {
            Material::Audio(peaks) => {
                let beats = clip.beat_range(tempo);
                let bin = (beats.end - beats.start) / peaks.len() as f64;
                let mut onset = None;
                let active = peaks.iter().map(|&(low, high)| low != 0. || high != 0.);
                for (ix, active) in active.chain(std::iter::once(false)).enumerate() {
                    if active {
                        onset.get_or_insert(ix);
                    } else if let Some(start) = onset.take() {
                        add(
                            beats.start + bin * start as f64,
                            beats.start + bin * ix as f64,
                        );
                    }
                }
            }
            Material::DemoMidi(notes) => {
                for note in notes {
                    add(note.start, note.start + note.duration);
                }
            }
            Material::Midi(phrase) => {
                if let Some(pulses) = clip.pulse_range() {
                    for note in phrase.notes() {
                        let start = pulses.start + note.start_pulse;
                        let end = start + note.duration_pulses;
                        add(start as f64 / MIDI_PPQ as f64, end as f64 / MIDI_PPQ as f64);
                    }
                }
            }
            Material::Wav(_) => {}
        }
    }
    spans
}

fn paint_overview(app: &FoilApp, bounds: Bounds<Pixels>, p: Palette, window: &mut Window) {
    let axis = app
        .time
        .viewport
        .overview_axis(bounds.size.width.into(), app.session.tempo());
    let h = f32::from(bounds.size.height);
    if !app.session.is_demo()
        && let Some(range) = app.loop_beats()
    {
        let start = axis.x(range.start);
        let end = axis.x(range.end);
        rect(window, bounds, start, 0., end - start, h, p.selected);
        rect(window, bounds, start, 0., 1., h, p.secondary);
        rect(window, bounds, end, 0., 1., h, p.secondary);
    }
    let lanes = app.session.channels().iter().filter(|c| c.id().is_source());
    let lane_h = (h - 4.) / lanes.clone().count().max(1) as f32;
    for (ix, channel) in lanes.enumerate() {
        let y = 2. + ix as f32 * lane_h;
        let Some(track) = app.time.tracks.get(&channel.id()) else {
            continue;
        };
        let spans = track
            .overview_detail
            .iter()
            .chain(channel.overview())
            .copied();
        let real = track
            .clips
            .iter()
            .filter(|id| !app.session.is_demo() && app.time.clips[id].clip.is_audio())
            .map(|id| {
                let beats = app.time.clips[id].clip.beat_range(app.session.tempo());
                (beats.start, beats.end)
            });
        for (first, end) in spans.chain(real) {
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
    if !view.contains(app.transport.beat) {
        rect(
            window,
            bounds,
            axis.x(app.transport.beat).min(axis.width() - 1.),
            0.,
            1.,
            h,
            p.text,
        );
    }
}

#[cfg(test)]
mod tests {
    use foil_project::time::{MeterChange, TempoPoint, TempoRate, Transition};

    use super::{
        AxisScale, DETAIL_END, Grid, TempoMap, TimeAxis, Viewport, first_under, seconds_ticks,
        wheel_zoom_steps,
    };

    #[test]
    fn tempo_map_review_overview_box_follows_the_pointer_in_elapsed_time() {
        let map = song(&[(0, 120.), (7680, 60.)], &[(1, 4, 4)]);
        let axis = TimeAxis::new(0., 32., 1000., &map, AxisScale::Time);
        // Around the change the box is narrower before it and wider after it.
        for x in [axis.x(8.), axis.x(5.), 600.] {
            for grab in [0.25, 0.5, 1.] {
                let first = first_under(&axis, x, grab, 8.);
                let left = f64::from(axis.x(first));
                let right = f64::from(axis.x(first + 8.));
                let held = left + (right - left) * grab;
                assert!((held - f64::from(x)).abs() < 0.01, "{x} {grab} {held}");
            }
        }
    }

    fn song(changes: &[(u64, f64)], meters: &[(u64, u8, u8)]) -> TempoMap {
        TempoMap::new(
            changes
                .iter()
                .map(|&(pulse, bpm)| {
                    let rate = TempoRate::from_bpm(bpm).unwrap();
                    TempoPoint::new(pulse, rate, Transition::Hold)
                })
                .collect(),
            meters
                .iter()
                .map(|&(bar, numerator, denominator)| {
                    MeterChange::new(bar, numerator, denominator).unwrap()
                })
                .collect(),
        )
        .unwrap()
    }

    fn axis(first: f64, span: f64, width: f32, map: &TempoMap) -> TimeAxis {
        TimeAxis::new(first, span, width, map, AxisScale::Beats)
    }

    #[test]
    fn tempo_map_panning_reaches_one_view_past_the_bar_after_content_and_changes() {
        // Bar 1 is 4/4, then 3/4: bar lines at 0, 4, 7, 10, 13.
        let map = song(&[(0, 120.)], &[(1, 4, 4), (2, 3, 4)]);
        let mut view = Viewport::for_mode(false, false, 800.);
        for (content, line) in [(0., 4.), (7., 7.), (7.5, 10.)] {
            view.play_end = content;
            view.refresh_end(&map);
            assert_eq!(view.pan_end(), line + view.span);
        }

        // A tempo change after the last content stays reachable.
        let map = song(&[(0, 120.), (40 * 960, 60.)], &[(1, 4, 4)]);
        view.play_end = 4.;
        view.refresh_end(&map);
        assert_eq!(view.pan_end(), 40. + view.span);
    }

    #[test]
    fn tempo_map_zoom_holds_the_anchor_under_the_pointer_on_both_scales() {
        let map = song(&[(0, 120.), (8 * 960, 60.)], &[(1, 4, 4)]);
        for scale in [AxisScale::Beats, AxisScale::Time] {
            let mut view = Viewport::for_mode(false, false, 1600.);
            view.scale = scale;
            view.play_end = 100.;
            view.refresh_end(&map);
            view.pan(2.);
            let width = 600.;
            let x = view.axis(width, &map).x(9.);
            assert!(view.zoom_at(9., 16., &map));
            assert!((view.axis(width, &map).x(9.) - x).abs() < 0.01);
        }
    }

    #[test]
    fn tempo_map_clock_ticks_follow_elapsed_time_across_a_tempo_change() {
        // Two seconds at 120 BPM reach beat 4; each later second adds one beat.
        let map = song(&[(0, 120.), (4 * 960, 60.)], &[(1, 4, 4)]);
        let axis = axis(0., 8., 800., &map);
        let ticks: Vec<_> = seconds_ticks(&axis).collect();
        assert_eq!(
            ticks,
            [
                (0., 2., 0),
                (2., 4., 1000),
                (4., 5., 2000),
                (5., 6., 3000),
                (6., 7., 4000),
                (7., 8., 5000),
            ]
        );
    }

    #[test]
    fn loop_and_playhead_share_the_axis_at_both_opening_sizes() {
        for (wide, width, loop_start, loop_end, head) in [
            (false, 560., 140., 420., 175.),
            (true, 1088., 272., 544., 306.),
        ] {
            let axis = Viewport::new(wide).axis(width, &TempoMap::demo());
            assert_eq!(axis.x(16.), loop_start);
            assert_eq!(axis.x(32.), loop_end);
            assert_eq!(axis.x(18.), head);
            assert_eq!(axis.beat_at(head), 18.);
        }
    }

    #[test]
    fn inverse_preserves_fractional_picks_even_with_a_panned_view() {
        let map = TempoMap::demo();
        let axis = axis(7.375, 32., 555., &map);
        for beat in [7.375, 15.75, 16., 31.75, 32., 39.375] {
            assert!((axis.beat_at(axis.x(beat)) - beat).abs() < 0.000_01);
        }
        let view = Viewport::new(false);
        assert_eq!(view.snapped(axis.beat_at(axis.x(31.88)), &map), 32.);
        assert_eq!(view.snapped(-1., &map), 0.);
        assert_eq!(view.snapped(DETAIL_END + 1., &map), DETAIL_END);
    }

    #[test]
    fn manual_pan_is_bounded_and_not_reset_by_resize() {
        let mut view = Viewport::new(false);
        view.resize(true, 0.);
        assert_eq!(view, Viewport::new(true));
        view.resize(false, 0.);
        view.pan(250.);
        assert_eq!(view.first + view.span, DETAIL_END);
        view.resize(true, 0.);
        assert_eq!(view.span, 32.);
        assert_eq!(view.first, 32.);
        view.locate(16., 32.);
        assert!(view.first <= 16. && view.first + view.span >= 32.);
        view.pan(-40.);
        assert_eq!(view.first, 0.);
    }

    #[test]
    fn audio_zoom_keeps_the_anchor_and_snap_across_resize_and_reset() {
        let mut view = Viewport::for_mode(false, false, 1600.);
        let map = TempoMap::audio();
        view.play_end = 100.125;
        view.refresh_end(&map);
        view.snap_enabled = false;
        view.resize(false, 1600.);
        let width = 560.;
        let x = width / 4.;
        let beat = view.axis(width, &map).beat_at(x);
        assert_eq!(beat, 8.);
        assert!(view.zoom_at(beat, 16., &map));
        assert_eq!(view.axis(width, &map).x(beat), x);
        view.resize(true, 3200.);
        assert_eq!(view.axis(width, &map).x(beat), x);
        assert_eq!((view.first, view.span), (4., 16.));
        assert_eq!(view.snapped(4.126, &map), 4.126);

        view.reset_zoom(true, 3200.);
        assert_eq!((view.first, view.span), (0., 64.));
        assert_eq!(view.snapped(4.126, &map), 4.126);
        assert!(!view.zoom_available(0));
        view.resize(false, 1600.);
        assert_eq!(view.span, 32.);
    }

    #[test]
    fn audio_zoom_limits_and_locating_long_clips_respect_the_song_edges() {
        let mut view = Viewport::for_mode(false, false, 1600.);
        let map = TempoMap::audio();
        view.play_end = 123.5;
        view.refresh_end(&map);
        view.pan(400.);
        assert!(view.zoom_at(153., 0.25, &map));
        assert_eq!(view.span, 1.);
        assert!(!view.zoom_available(1));
        assert!(!view.zoom_at(124., 0.5, &map));
        assert_eq!(view.first + view.span, view.pan_end());

        view.locate(10.25, 60.25);
        assert_eq!(view.first, 10.25);
        view.locate(10.75, 20.75);
        assert_eq!(view.first, 10.75);

        assert!(view.zoom_at(11.25, 2048., &map));
        assert_eq!(view.span, 512.);
        assert_eq!(view.first, 0.);
        assert!(!view.zoom_available(-1));
        assert!(!view.zoom_at(11.25, 1024., &map));
    }

    #[test]
    fn revealing_the_right_boundary_brings_it_inside_the_viewport() {
        let mut view = Viewport::for_mode(false, false, 1600.);
        view.play_end = 80.;
        view.refresh_end(&TempoMap::audio());
        assert!(view.reveal_beat(32.));
        assert!(view.contains(32.));
        assert!(!view.reveal_beat(32.));
        assert!(view.reveal_beat(4.));
        assert!(view.contains(4.));
    }

    #[test]
    fn display_grid_stays_on_song_origin_without_coarsening_fixed_snap() {
        let mut view = Viewport::for_mode(false, false, 1600.);
        let map = TempoMap::audio();
        view.play_end = 1000.;
        view.refresh_end(&map);
        view.zoom_at(0., 512., &map);
        view.pan(7.375);
        let axis = view.axis(544., &map);
        view.grid = Grid::Eighth;
        assert_eq!(axis.grid_step(view.grid.beats(), 8.), 8.);
        assert_eq!(axis.bar_ticks(48.).take(2).collect::<Vec<_>>(), [64., 128.]);
        assert_eq!(view.snap_beat(8.25, false, &map), 8.5);
        assert_eq!(view.snap_beat(8.125, true, &map), 8.125);
        assert_eq!(view.snapped(-0.125, &map), 0.);
        assert_eq!(view.snapped(view.pan_end() + 3., &map), view.pan_end());
    }

    #[test]
    fn adaptive_snap_coarsens_at_zoom_without_overwriting_manual_grid() {
        let mut view = Viewport::for_mode(false, false, 800.);
        view.adaptive_grid = Some(view.grid);
        let map = TempoMap::audio();
        view.resize(false, 800.);
        assert_eq!(view.snap_beat(0.24, false, &map), 0.25);

        view.zoom_at(0., 40., &map);
        view.refresh_adaptive_grid(800.);
        assert_eq!(view.snap_beat(0.24, false, &map), 0.);
        assert_eq!(view.step_cursor(0., true, &map), 0.5);
        assert_eq!(view.snap_beat(0.24, true, &map), 0.24);
        assert_eq!(view.grid.snap_beat(0.24, &map), 0.25);

        view.grid = Grid::Quarter;
        view.refresh_adaptive_grid(800.);
        assert_eq!(view.step_cursor(0., true, &map), 1.);
        view.refresh_adaptive_grid(1.);
        assert_eq!(view.step_cursor(0., true, &map), 4.);
        view.adaptive_grid = None;
        assert_eq!(view.step_cursor(0., true, &map), 1.);
    }

    #[test]
    fn clock_ticks_are_anchored_to_zero_and_exclude_the_right_edge() {
        let tempo = TempoMap::audio();
        let picked = axis(1.5, 4.5, 225., &tempo);
        let ticks: Vec<_> = seconds_ticks(&picked)
            .map(|(beat, _, millis)| (beat, millis))
            .collect();
        assert_eq!(ticks, [(2., 1000), (4., 2000)]);
        assert_eq!(picked.x(ticks[0].0), 25.);
        let narrow = axis(1.5, 4.5, 100., &tempo);
        assert_eq!(seconds_ticks(&narrow).next(), Some((4., 8., 2000)));
        let zoomed = axis(0., 0.004, 1600., &tempo);
        assert_eq!(seconds_ticks(&zoomed).count(), 2);
        for empty in [axis(1.5, 4.5, 0., &tempo), axis(f64::MAX, 1., 200., &tempo)] {
            assert!(seconds_ticks(&empty).next().is_none());
        }
    }

    #[test]
    fn wheel_keeps_fractional_steps_until_the_direction_changes() {
        let mut remainder = 0.;
        assert_eq!(wheel_zoom_steps(&mut remainder, 0.75), 0);
        assert_eq!(wheel_zoom_steps(&mut remainder, 1.75), 2);
        assert_eq!(wheel_zoom_steps(&mut remainder, 0.5), 1);
        assert_eq!(wheel_zoom_steps(&mut remainder, 0.75), 0);
        assert_eq!(wheel_zoom_steps(&mut remainder, -0.75), 0);
        assert_eq!(wheel_zoom_steps(&mut remainder, -0.25), -1);
    }
}
