use std::collections::BTreeSet;

use super::*;
use crate::{
    clip_edit::{
        RangeEnds, Tool,
        audio_timing::{FitRefusal, FitValue, file_impact, fit_text, prepare_fit},
    },
    messages::{Locale, Message, Notice, audio_timing as timing_copy, sentence},
};
use foil_project::{
    session::{
        Command, EditError,
        editing::{ClipEdit, ClipPreview, Edge, EditBasis, Operation, Selection},
        midi::MidiEdit,
        timing::{AudioAnchor, AudioTempo, TimingEdit},
    },
    time::TempoMap,
};

const DRAG_THRESHOLD: f32 = 4.;
const EDGE_LIMIT: f32 = 6.;

#[derive(Clone, Copy, PartialEq)]
struct Geometry {
    ruler: Bounds<Pixels>,
    lanes: Bounds<Pixels>,
    right: Pixels,
    metrics: RowMetrics,
    scroll: Pixels,
    rem: Pixels,
    viewport: Viewport,
}

impl Geometry {
    /// A drag keeps the axis it started with, so switching the ruler scale alone is no change.
    fn unchanged(self, mut current: Self) -> bool {
        current.viewport.scale = self.viewport.scale;
        self == current
    }

    fn axis(self, map: &TempoMap) -> TimeAxis {
        self.viewport.axis(self.ruler.size.width.into(), map)
    }

    fn hit(self, position: Point<Pixels>, rows: usize, map: &TempoMap) -> Option<(usize, f64)> {
        if !self.lanes.contains(&position)
            || position.x < self.ruler.left()
            || position.x >= self.right
        {
            return None;
        }
        Some((
            self.row_at(position.y, rows)?,
            self.beat_at(position.x, map),
        ))
    }

    fn row_at(self, y: Pixels, rows: usize) -> Option<usize> {
        self.metrics.hit(y - self.lanes.top() - self.scroll, rows)
    }

    fn beat_at(self, x: Pixels, map: &TempoMap) -> f64 {
        self.axis(map).beat_at((x - self.ruler.left()).into())
    }

    fn sweep_clips(
        self,
        app: &FoilApp,
        from: Point<Pixels>,
        to: Point<Pixels>,
        erased: &mut BTreeSet<ClipId>,
    ) {
        let top = from.y.min(to.y).max(self.lanes.top());
        let bottom = from.y.max(to.y).min(self.lanes.bottom());
        let left = from.x.min(to.x).max(self.ruler.left());
        let right = from.x.max(to.x).min(self.right);
        if top > bottom || left > right {
            return;
        }
        let rows = app.time.order.len();
        let y0 = self.lanes.top() + self.scroll;
        let Some(first) = self.metrics.owner(top - y0, rows) else {
            return;
        };
        let last = self.metrics.owner(bottom - y0, rows).unwrap_or(rows - 1);
        let tempo = app.session.tempo();
        let axis = self.axis(tempo);
        let origin = self.ruler.left();
        for (index, track) in app.time.order[first..=last].iter().enumerate() {
            let y = y0 + self.metrics.top(first + index);
            if y + self.metrics.lane <= top || y > bottom {
                continue;
            }
            let (top, bottom) = (
                y.max(self.lanes.top()),
                (y + self.metrics.lane).min(self.lanes.bottom()),
            );
            if let Some(track) = app.time.tracks.get(track) {
                for clip in app.visible_clips(track, &axis) {
                    let beats = clip.beat_range(tempo);
                    let x0 = (origin + px(axis.x(beats.start))).max(origin);
                    let x1 = (origin + px(axis.x(beats.end))).min(self.right);
                    if x0 <= right
                        && x1 >= left
                        && x0 < x1
                        && pointer_sweeps(
                            Bounds::new(point(x0, top), size(x1 - x0, bottom - top)),
                            from,
                            to,
                        )
                    {
                        erased.insert(clip.id());
                    }
                }
            }
        }
    }

    fn edge_at(self, time: &Range<Time>, tempo: &TempoMap, x: Pixels) -> Option<Edge> {
        let bounds = tempo.beat_at(time.start)..tempo.beat_at(time.end);
        let axis = self.axis(tempo);
        let local = f32::from(x - self.ruler.left());
        let zone = edge_zone(
            &axis,
            &bounds,
            f32::from(unit(EDGE_LIMIT).to_pixels(self.rem)),
        );
        let from = axis.x(bounds.start);
        let to = axis.x(bounds.end);
        if bounds.start >= axis.first() && (from..from + zone).contains(&local) {
            Some(Edge::Start)
        } else if bounds.end <= axis.last() && (to - zone..=to).contains(&local) {
            Some(Edge::End)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Endpoint {
    row: usize,
    at: Time,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Rectangle {
    anchor: Endpoint,
    active: Endpoint,
}

impl Rectangle {
    fn rows(self) -> Range<usize> {
        self.anchor.row.min(self.active.row)..self.anchor.row.max(self.active.row) + 1
    }

    fn time(self) -> Range<Time> {
        self.anchor.at.min(self.active.at)..self.anchor.at.max(self.active.at)
    }
}

struct MoveFrom {
    selection: Selection,
    at: Time,
    row: usize,
    /// The grabbed clip's first detected downbeat snaps instead of `at`.
    downbeat: Option<Downbeat>,
}

#[derive(Clone, Copy)]
struct Downbeat {
    /// Where the grabbed clip starts.
    start: Time,
    /// Where the downbeat sounds.
    at: Time,
    /// A pinned passage keeps its own clock on any track.
    pinned: bool,
}

impl Downbeat {
    /// The selection start that puts this downbeat on the grid, for a drag that would
    /// otherwise leave the selection, first heard at `from`, at `raw`. The grabbed clip
    /// keeps the distance from that start that `Operation::Move` gives it on a `mode`
    /// track: elapsed time when fixed, beats otherwise.
    fn selection_start(
        self,
        from: Time,
        raw: Time,
        mode: AudioTempo,
        map: &TempoMap,
        snap: impl Fn(f64) -> f64,
    ) -> Result<Time, EditError> {
        let time = |beat| map.time_at(beat).map_err(|_| EditError::ClipBounds);
        let shift = |at: Time, ticks: i128| {
            u64::try_from(i128::from(at.ticks()) + ticks)
                .map(Time::from_ticks)
                .map_err(|_| EditError::ClipBounds)
        };
        let spacing = i128::from(self.start.ticks()) - i128::from(from.ticks());
        let beats = map.beat_at(self.start) - map.beat_at(from);
        let musical = mode != AudioTempo::Fixed && spacing != 0 && !map.is_constant();
        let start = if musical {
            time(map.beat_at(raw) + beats)?
        } else {
            shift(raw, spacing)?
        };
        // The downbeat's lead is musical where the length follows the tempo, and elapsed
        // time otherwise.
        let start = if mode == AudioTempo::Stretch && !self.pinned {
            let lead = map.beat_at(self.at) - map.beat_at(self.start);
            time(snap(map.beat_at(start) + lead) - lead)?
        } else {
            let lead = i128::from(self.at.ticks()) - i128::from(self.start.ticks());
            shift(time(snap(map.beat_at(shift(start, lead)?)))?, -lead)?
        };
        if musical {
            time(map.beat_at(start) - beats)
        } else {
            shift(start, -spacing)
        }
    }
}

enum Kind {
    Click,
    Box {
        kept: Vec<ClipId>,
        primary: Option<ClipId>,
    },
    Range,
    RangeEdge {
        fixed: Endpoint,
        dragged: Endpoint,
    },
    Move(MoveFrom),
    Trim {
        clip: ClipId,
        edge: Edge,
        from: Time,
    },
    Split(Vec<ClipId>),
    /// Alt on a WAV edge: the other edge stays and the clip is stretched to the pointer.
    Fit {
        clip: ClipId,
        edge: Edge,
        from: Time,
        fixed: Time,
        /// The drawn length sets the file's tempo instead of the clip's speed.
        define_file: bool,
    },
    Paint,
    Erase {
        clips: BTreeSet<ClipId>,
        last: Point<Pixels>,
    },
}

impl Kind {
    fn action(&self) -> Message {
        match self {
            Self::Click => unreachable!("a click has no preview"),
            Self::Box { .. } => m::BOX_SELECT,
            Self::Range | Self::RangeEdge { .. } => m::SELECT_RANGE,
            Self::Move(_) => m::MOVE_CLIPS,
            Self::Trim { .. } => m::TRIM_CLIP,
            Self::Split(_) => m::SPLIT_CLIPS,
            Self::Fit {
                define_file: false, ..
            } => timing_copy::FIT_CLIP,
            Self::Fit {
                define_file: true, ..
            } => timing_copy::DEFINE_TEMPO,
            Self::Paint => m::PAINT_CLIP,
            Self::Erase { .. } => crate::messages::clip_edit::ERASER,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Select(Rectangle),
    Move { at: Time, track: ChannelId },
    At(Time),
    Paint { start: u64, end: u64 },
}

enum Caption {
    Unchanged,
    Invalid(EditError),
    Blocked(Message),
    Fit {
        range: Range<Time>,
        value: FitValue,
    },
    Destination {
        track: ChannelId,
        rows: usize,
        time: Range<Time>,
        replace: usize,
    },
}

struct Candidate {
    target: Result<Target, EditError>,
    snapped: bool,
    edit: Option<(ClipEdit, ClipPreview)>,
    /// The dragged range and the checked timing edit of a fit.
    fit: Option<(Range<Time>, TimingEdit)>,
    caption: Caption,
    version: u64,
    invalid: bool,
}

pub(super) struct Gesture {
    kind: Kind,
    selected_tool: Tool,
    tool: Tool,
    clip: Option<ClipId>,
    track: ChannelId,
    row: usize,
    at: Point<Pixels>,
    beat: f64,
    click_count: usize,
    shift: bool,
    focus: Option<FocusHandle>,
    origin: u64,
    revision: u64,
    geometry: Geometry,
    dragged: bool,
    basis: Option<EditBasis>,
    candidate: Option<Candidate>,
    displayed: Option<(u64, ClipPreview)>,
    painted: Rc<Cell<u64>>,
    version: u64,
}

impl Gesture {
    fn still_current(&self, app: &FoilApp, window: &Window, cx: &App) -> bool {
        self.origin == app.session.origin()
            && self.revision == app.session.revision()
            && self.geometry.unchanged(app.clip_geometry(window))
            && self.focus == window.focused(cx)
            && app.clip_pointer_allowed(window, cx)
            && app
                .clip_edit
                .as_ref()
                .is_some_and(|edit| edit.tool == self.selected_tool)
    }

    fn target(
        &self,
        app: &FoilApp,
        row: usize,
        beat: f64,
        horizontal: bool,
        shift: bool,
    ) -> Result<Target, EditError> {
        let tempo = app.session.tempo();
        let time = |beat: f64, bypass| {
            tempo
                .time_at(self.geometry.viewport.snap_beat(beat, bypass, tempo))
                .map_err(|_| EditError::ClipBounds)
        };
        // A drag moves a point as far as the pointer went along the axis it started with:
        // in beats, or in elapsed time on a time-linear axis. `None` is before the song.
        let dragged = |from: Time| -> Result<Option<f64>, EditError> {
            Ok(match self.geometry.viewport.scale {
                AxisScale::Beats => {
                    Some(tempo.beat_at(from) + (beat - self.beat)).filter(|raw| *raw >= 0.)
                }
                AxisScale::Time => from
                    .ticks()
                    .saturating_add(time(beat, true)?.ticks())
                    .checked_sub(time(self.beat, true)?.ticks())
                    .map(|ticks| tempo.beat_at(Time::from_ticks(ticks))),
            })
        };
        let offset = |at: Time, range_edge| {
            if !horizontal {
                return Ok(at);
            }
            let raw = dragged(at)?;
            if range_edge {
                let end = self.geometry.viewport.pan_end();
                time(raw.map_or(0., |raw| raw.min(end)), shift)
            } else {
                time(raw.ok_or(EditError::ClipBounds)?, shift)
            }
        };
        let rectangle = |bypass| -> Result<Target, EditError> {
            Ok(Target::Select(Rectangle {
                anchor: Endpoint {
                    row: self.row,
                    at: time(self.beat, bypass)?,
                },
                active: Endpoint {
                    row,
                    at: time(beat, bypass)?,
                },
            }))
        };
        match &self.kind {
            Kind::Box { .. } => rectangle(shift),
            Kind::Range => rectangle(shift),
            Kind::RangeEdge { fixed, dragged } => Ok(Target::Select(Rectangle {
                anchor: *fixed,
                active: Endpoint {
                    row: dragged.row,
                    at: offset(dragged.at, true)?,
                },
            })),
            Kind::Move(from) => {
                let delta = row as isize - self.row as isize;
                let track = from
                    .row
                    .checked_add_signed(delta)
                    .and_then(|ix| app.time.tracks().get(ix).copied())
                    .ok_or(EditError::TrackBounds)?;
                let snapping = horizontal && self.geometry.viewport.snap_enabled && !shift;
                let at = match from.downbeat.filter(|_| snapping) {
                    None => offset(from.at, false)?,
                    Some(downbeat) => {
                        // The grabbed clip lands on the pointer's row.
                        let mode = app
                            .time
                            .tracks()
                            .get(row)
                            .and_then(|id| app.session.channel(*id))
                            .ok_or(EditError::TrackBounds)?
                            .tempo_mode();
                        let raw = time(dragged(from.at)?.ok_or(EditError::ClipBounds)?, true)?;
                        downbeat.selection_start(from.at, raw, mode, tempo, |beat| {
                            self.geometry.viewport.snap_beat(beat, false, tempo)
                        })?
                    }
                };
                Ok(Target::Move { at, track })
            }
            Kind::Trim { from, .. } | Kind::Fit { from, .. } => {
                Ok(Target::At(offset(*from, false)?))
            }
            Kind::Split(_) => Ok(Target::At(time(beat, shift)?)),
            Kind::Paint if row == self.row => {
                let view = self.geometry.viewport;
                let pulse =
                    |beat| (view.snap_beat(beat, false, tempo) * MIDI_PPQ as f64).round() as u64;
                let anchor = pulse(self.beat);
                let end = if horizontal { pulse(beat) } else { anchor };
                Ok(Target::Paint {
                    start: anchor.min(end),
                    end: if end == anchor {
                        // A snapped cell ends early where the bar does.
                        let grid = view.arrange_grid();
                        if view.snap_enabled {
                            u64::try_from(grid.next_pulse(i128::from(anchor), true, tempo))
                                .map_err(|_| EditError::ClipBounds)?
                        } else {
                            anchor
                                .checked_add(grid.pulses())
                                .ok_or(EditError::ClipBounds)?
                        }
                    } else {
                        anchor.max(end)
                    },
                })
            }
            Kind::Paint => Err(EditError::TrackBounds),
            Kind::Click | Kind::Erase { .. } => unreachable!("no drag target"),
        }
    }

    fn retain_displayed(&mut self, previous: Option<Candidate>) {
        // Pointer events can be coalesced before paint. Keep the last actually
        // displayed replacement, rather than authorizing the last calculated one.
        if let Some(candidate) = previous
            && candidate.version == self.painted.get()
        {
            self.displayed = candidate
                .edit
                .map(|(_, preview)| (candidate.version, preview));
        }
    }

    fn update(&mut self, app: &FoilApp, position: Point<Pixels>, shift: bool, cx: &App) -> bool {
        if let Kind::Erase { clips, last } = &mut self.kind {
            let before = clips.len();
            let from = std::mem::replace(last, position);
            self.geometry.sweep_clips(app, from, position, clips);
            return clips.len() != before;
        }
        let delta = position - self.at;
        let threshold = unit(DRAG_THRESHOLD).to_pixels(self.geometry.rem);
        let horizontal = delta.x.abs() >= threshold;
        self.dragged |= horizontal || delta.y.abs() >= threshold;
        let active = match self.kind {
            Kind::Click => false,
            Kind::Split(_) => !self.dragged && self.click_count == 1,
            Kind::Paint => true,
            _ => self.dragged,
        };
        if !active {
            let previous = self.candidate.take();
            let changed = previous.is_some();
            self.retain_displayed(previous);
            return changed;
        }
        let hit = self
            .geometry
            .hit(position, app.time.tracks().len(), app.session.tempo());
        let target = hit.map_or(Err(EditError::TrackBounds), |(row, beat)| {
            self.target(app, row, beat, horizontal, shift)
        });
        let snapped =
            self.geometry.viewport.snap_enabled && (!shift || matches!(self.kind, Kind::Paint));
        if self
            .candidate
            .as_ref()
            .is_some_and(|c| c.target == target && c.snapped == snapped)
        {
            return false;
        }
        let operation = match (&self.kind, &target) {
            (Kind::Move(from), Ok(Target::Move { at, track })) => Some(Operation::Move {
                selection: from.selection.clone(),
                at: *at,
                track: *track,
            }),
            (Kind::Trim { clip, edge, .. }, Ok(Target::At(at))) => Some(Operation::Trim {
                clip: *clip,
                edge: *edge,
                at: *at,
            }),
            (Kind::Split(clips), Ok(Target::At(at))) => Some(Operation::Split {
                clips: clips.clone(),
                at: *at,
            }),
            _ => None,
        };
        let mut fit = None;
        let (edit, caption, invalid) = match (operation, &target) {
            (Some(operation), _) => {
                let request = app.clip_request(operation);
                match self
                    .basis
                    .get_or_insert_with(|| app.session.edit_basis())
                    .preview(&app.session, &request)
                {
                    Ok(preview) => {
                        let caption = if preview.is_empty() {
                            Caption::Unchanged
                        } else {
                            preview_edit_caption(&preview)
                        };
                        (Some((request, preview)), caption, false)
                    }
                    Err(error) => (None, Caption::Invalid(error), true),
                }
            }
            (None, Ok(Target::Select(rect))) => {
                let time = rect.time();
                let rows = rect.rows();
                let caption = if time.is_empty() {
                    Caption::Unchanged
                } else {
                    Caption::Destination {
                        track: app.time.order[rows.start],
                        rows: rows.len(),
                        time,
                        replace: 0,
                    }
                };
                (None, caption, false)
            }
            (None, _)
                if matches!(self.kind, Kind::Paint)
                    && !app
                        .session
                        .channel(self.track)
                        .is_some_and(Channel::is_instrument) =>
            {
                (None, Caption::Blocked(m::PAINT_NEEDS_INSTRUMENT), true)
            }
            (None, _) if matches!(self.kind, Kind::Paint) && self.clip.is_some() => {
                (None, Caption::Invalid(EditError::MidiOverlap), true)
            }
            (None, Ok(Target::Paint { start, end })) => {
                let operation = FoilApp::midi_paint_op(self.track, *start, *end, cx);
                let edit = MidiEdit::new(&app.session, vec![operation]);
                match app.session.preview_midi(&edit) {
                    Ok(delta) => {
                        let time = delta
                            .after()
                            .first()
                            .and_then(|clip| clip.time_range())
                            .expect("painting prepares one MIDI clip");
                        (
                            None,
                            Caption::Destination {
                                track: self.track,
                                rows: 1,
                                time,
                                replace: 0,
                            },
                            false,
                        )
                    }
                    Err(error) => (None, Caption::Invalid(error), true),
                }
            }
            (None, Err(_)) if matches!(self.kind, Kind::Paint) => {
                (None, Caption::Blocked(m::PAINT_SAME_TRACK), true)
            }
            (None, Err(_)) => (None, Caption::Unchanged, true),
            (None, Ok(Target::At(at))) => {
                let Kind::Fit {
                    clip,
                    edge,
                    fixed,
                    define_file,
                    ..
                } = self.kind
                else {
                    unreachable!("trims and splits have an operation")
                };
                let range = match edge {
                    Edge::Start => *at..fixed,
                    Edge::End => fixed..*at,
                };
                if range.is_empty() {
                    (None, Caption::Invalid(EditError::ClipBounds), true)
                } else {
                    match prepare_fit(&app.session, clip, range.clone(), define_file) {
                        Ok(prepared) => {
                            fit = Some((range, prepared.edit));
                            let caption = Caption::Fit {
                                range: prepared.range,
                                value: prepared.value,
                            };
                            (None, caption, false)
                        }
                        Err(FitRefusal::NeedsStretch) => {
                            (None, Caption::Blocked(timing_copy::NEEDS_STRETCH), true)
                        }
                        Err(FitRefusal::Edit(error)) => (None, Caption::Invalid(error), true),
                    }
                }
            }
            _ => unreachable!("the drag target must match its operation"),
        };
        self.version += 1;
        let previous = self.candidate.replace(Candidate {
            target,
            snapped,
            edit,
            fit,
            caption,
            version: self.version,
            invalid,
        });
        self.retain_displayed(previous);
        true
    }
}

impl FoilApp {
    fn clip_geometry(&self, window: &Window) -> Geometry {
        let l = self.layout(window);
        let rem = window.rem_size();
        let lanes = self.lanes.bounds();
        let ruler = self.time.ruler_bounds.get();
        let metrics = self.time.row_metrics(l, rem);
        let scrollable = metrics.top(self.time.order.len() + usize::from(!self.session.is_demo()))
            > unit(l.lane_area()).to_pixels(rem);
        let right = if scrollable {
            lanes.right() - Scrollbar::width()
        } else {
            lanes.right()
        };
        Geometry {
            ruler,
            lanes,
            right: right.min(ruler.right()),
            metrics,
            scroll: self.lanes.offset().y,
            rem,
            viewport: self.time.viewport,
        }
    }

    pub(crate) fn lane_hit(
        &self,
        position: Point<Pixels>,
        window: &Window,
    ) -> Option<(ChannelId, f64)> {
        let (ix, beat) = self.clip_geometry(window).hit(
            position,
            self.time.order.len(),
            self.session.tempo(),
        )?;
        Some((self.time.order[ix], beat))
    }

    pub(super) fn begin_clip_gesture(
        &mut self,
        track: ChannelId,
        clip: Option<ClipId>,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let geometry = self.clip_geometry(window);
        let Some((row, beat)) = geometry.hit(
            event.position,
            self.time.tracks().len(),
            self.session.tempo(),
        ) else {
            return;
        };
        if self.refuse_during_recording(cx)
            || self.time.gesturing()
            || self.time.order[row] != track
            || !self.clip_pointer_allowed(window, cx)
        {
            return;
        }
        let Some(edit) = &self.clip_edit else { return };
        let selected_tool = edit.tool;
        let tool = if event.modifiers.alt {
            Tool::Pointer
        } else {
            selected_tool
        };
        let shift = event.modifiers.shift;
        let tempo = self.session.tempo();
        let selected_range = match edit.selection.as_ref() {
            Some(Selection::Range { tracks, time }) if tracks.contains(&track) => {
                Some((tracks, time))
            }
            _ => None,
        };
        let range_edge = matches!(tool, Tool::Pointer | Tool::Range)
            .then(|| {
                selected_range.and_then(|(_, time)| geometry.edge_at(time, tempo, event.position.x))
            })
            .flatten();
        let in_range = selected_range.is_some_and(|(_, time)| {
            (tempo.beat_at(time.start)..tempo.beat_at(time.end)).contains(&beat)
        });
        let kind = if tool == Tool::Paint {
            Kind::Paint
        } else if tool == Tool::Eraser {
            let clips = match edit.selection.as_ref() {
                Some(Selection::Clips(ids))
                    if clip.is_some_and(|id| ids.binary_search(&id).is_ok()) =>
                {
                    ids.iter().copied().collect()
                }
                Some(Selection::Range { tracks, time }) if in_range => tracks
                    .iter()
                    .flat_map(|track| self.time.clips_in_time(*track, time.clone()))
                    .collect(),
                _ => clip.into_iter().collect(),
            };
            Kind::Erase {
                clips,
                last: event.position,
            }
        } else if tool != Tool::Split
            && let Some(edge) = range_edge
        {
            let Some(ends) = edit.range else { return };
            let (_, time) = selected_range.unwrap();
            let at = if edge == Edge::Start {
                time.start
            } else {
                time.end
            };
            let (fixed, dragged) = if ends.active.1 == at {
                (ends.anchor, ends.active)
            } else {
                (ends.active, ends.anchor)
            };
            let endpoint = |(track, at)| Endpoint {
                row: self.time.track_index(track).unwrap(),
                at,
            };
            Kind::RangeEdge {
                fixed: endpoint(fixed),
                dragged: endpoint(dragged),
            }
        } else if tool != Tool::Split && in_range {
            let (tracks, time) = selected_range.unwrap();
            Kind::Move(MoveFrom {
                selection: edit.selection.as_ref().unwrap().clone(),
                at: time.start,
                row: self.time.track_index(tracks[0]).unwrap(),
                downbeat: None,
            })
        } else {
            match (tool, clip) {
                (Tool::Range, _) => Kind::Range,
                (Tool::Split, None) => Kind::Click,
                (Tool::Split, Some(id)) => {
                    let clips = match &edit.selection {
                        Some(Selection::Clips(ids)) if ids.binary_search(&id).is_ok() => {
                            ids.clone()
                        }
                        Some(Selection::Range { tracks, time }) if in_range => tracks
                            .iter()
                            .flat_map(|track| self.time.clips_in_time(*track, time.clone()))
                            .collect(),
                        _ => vec![id],
                    };
                    Kind::Split(clips)
                }
                (Tool::Pointer, Some(id)) => {
                    let Some(pressed) = self.time.clip(id) else {
                        return;
                    };
                    let wav = matches!(pressed.material(), Material::Wav(_));
                    let Some(time) = pressed.time_range() else {
                        return;
                    };
                    if let Some(edge) = geometry.edge_at(&time, tempo, event.position.x) {
                        let from = if edge == Edge::Start {
                            time.start
                        } else {
                            time.end
                        };
                        if event.modifiers.alt && wav {
                            Kind::Fit {
                                clip: id,
                                edge,
                                from,
                                fixed: if edge == Edge::Start {
                                    time.end
                                } else {
                                    time.start
                                },
                                define_file: event.modifiers.secondary(cx),
                            }
                        } else {
                            Kind::Trim {
                                clip: id,
                                edge,
                                from,
                            }
                        }
                    } else {
                        let ids = match &edit.selection {
                            Some(Selection::Clips(ids)) if ids.binary_search(&id).is_ok() => {
                                Some(ids)
                            }
                            _ => None,
                        };
                        let (mut at, mut top_row) = (time.start, row);
                        if let Some(ids) = ids {
                            for selected in ids {
                                let Some(clip) = self.time.clip(*selected) else {
                                    return;
                                };
                                at = at.min(clip.time_range().unwrap().start);
                                top_row =
                                    top_row.min(self.time.track_index(clip.channel()).unwrap());
                            }
                        }
                        let downbeat = self.session.downbeat_sync(id).map(|at| Downbeat {
                            start: time.start,
                            at,
                            pinned: pressed.placement().is_some_and(|placement| {
                                matches!(placement.anchor(), AudioAnchor::Pinned { .. })
                            }),
                        });
                        Kind::Move(MoveFrom {
                            selection: Selection::Clips(ids.cloned().unwrap_or_else(|| vec![id])),
                            at,
                            row: top_row,
                            downbeat,
                        })
                    }
                }
                (Tool::Paint | Tool::Eraser, _) => unreachable!(),
                (Tool::Pointer, None) => {
                    let kept = match (&edit.selection, shift) {
                        (Some(Selection::Clips(ids)), true) => ids.clone(),
                        _ => Vec::new(),
                    };
                    Kind::Box {
                        primary: edit.primary.filter(|id| kept.binary_search(id).is_ok()),
                        kept,
                    }
                }
            }
        };
        let mut gesture = Gesture {
            kind,
            selected_tool,
            tool,
            clip,
            track,
            row,
            at: event.position,
            beat,
            click_count: event.click_count,
            shift,
            focus: window.focused(cx),
            origin: self.session.origin(),
            revision: self.session.revision(),
            geometry,
            dragged: false,
            basis: None,
            candidate: None,
            displayed: None,
            painted: Rc::default(),
            version: 0,
        };
        gesture.update(self, event.position, shift, cx);
        self.time.gesture = Some(gesture);
        cx.notify();
        cx.stop_propagation();
    }

    pub(super) fn monitor_clip_gesture(window: &mut Window, app: WeakEntity<Self>) {
        let moving = app.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture
                && let Some(view) = moving.upgrade()
                && view.read(cx).time.gesturing()
            {
                view.update(cx, |app, cx| {
                    if app.time.automation.drag.is_some() {
                        app.move_point_drag(event, window, cx);
                    } else {
                        app.move_clip_gesture(event, window, cx);
                    }
                });
            }
        });
        let release = app.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture
                && event.button == MouseButton::Left
                && let Some(view) = release.upgrade()
                && view.read(cx).time.gesturing()
            {
                view.update(cx, |app, cx| {
                    if app.time.automation.drag.is_some() {
                        app.finish_point_drag(event, window, cx);
                    } else {
                        app.finish_clip_gesture(event, window, cx);
                    }
                });
            }
        });
        window.on_mouse_event(move |event: &ScrollEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture
                && let Some(view) = app.upgrade()
                && view.read(cx).time.gesturing()
                && view.read(cx).lanes.bounds().contains(&event.position)
            {
                view.update(cx, |app, cx| app.cancel_clip_gesture(cx));
            }
        });
    }

    fn move_clip_gesture(
        &mut self,
        event: &MouseMoveEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut gesture) = self.time.gesture.take() else {
            return;
        };
        if !event.dragging() || !gesture.still_current(self, window, cx) {
            cx.notify();
            return;
        }
        if gesture.update(self, event.position, event.modifiers.shift, cx) {
            cx.notify();
        }
        self.time.gesture = Some(gesture);
    }

    fn finish_clip_gesture(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut gesture) = self.time.gesture.take() else {
            return;
        };
        cx.notify();
        if cx.has_active_drag() {
            return;
        }
        cx.stop_propagation();
        if !gesture.still_current(self, window, cx) {
            return;
        }
        let hit = gesture.geometry.hit(
            event.position,
            self.time.tracks().len(),
            self.session.tempo(),
        );
        if hit.is_none() && !matches!(gesture.kind, Kind::Paint | Kind::Erase { .. }) {
            return;
        }
        gesture.update(self, event.position, event.modifiers.shift, cx);
        if let Kind::Erase { clips, .. } = gesture.kind {
            if !clips.is_empty() {
                let operation = Operation::Delete(Selection::Clips(clips.into_iter().collect()));
                self.request_clip_edit(self.clip_request(operation), window, cx);
            }
            return;
        }
        if let Some(candidate) = gesture.candidate.take() {
            if let Some((range, edit)) = candidate.fit {
                if let Kind::Fit {
                    clip,
                    define_file: true,
                    ..
                } = gesture.kind
                {
                    // A file tempo reaches every use of the file, so it is confirmed first.
                    self.select_clip(clip, window, cx);
                    self.open_clip_fit(true, Some(range), window, cx);
                } else {
                    self.execute(Command::Timing(Box::new(edit)), window, cx);
                }
            } else if let Some((edit, preview)) = candidate.edit {
                if !preview.is_empty() {
                    let painted = gesture.painted.get();
                    let already_shown = candidate.version == painted
                        || gesture.displayed.is_some_and(|(version, before)| {
                            version == painted && before == preview
                        });
                    if (preview.replacement_count() == 0 && preview.fade_changes().is_empty())
                        || already_shown
                    {
                        self.execute(Command::EditClips(edit), window, cx);
                    } else {
                        self.request_clip_edit(edit, window, cx);
                    }
                }
            } else if let Ok(Target::Select(rect)) = candidate.target {
                self.finish_clip_selection(gesture.kind, rect, window, cx);
            } else if let (false, Ok(Target::Paint { start, end })) =
                (candidate.invalid, candidate.target.as_ref())
            {
                let operation = Self::midi_paint_op(gesture.track, *start, *end, cx);
                self.create_midi_clip(operation, window, cx);
            } else if candidate.invalid {
                if let Caption::Blocked(message) = candidate.caption {
                    self.error = Some(Notice::formatted(move |locale| {
                        message.in_locale(locale).into()
                    }));
                    cx.notify();
                    return;
                }
                let action = gesture.kind.action();
                let error = match (candidate.caption, candidate.target) {
                    (Caption::Invalid(error), _) | (_, Err(error)) => error,
                    _ => unreachable!("invalid preview has an edit error"),
                };
                let snapped = candidate.snapped;
                self.error = Some(Notice::formatted(move |locale| {
                    m::preview_invalid(locale, action.in_locale(locale), &error, snapped)
                }));
                cx.notify();
            }
            return;
        }
        let Some((row, beat)) = hit else {
            return;
        };
        if gesture.dragged || row != gesture.row {
            return;
        }
        match (&gesture.kind, gesture.tool, gesture.clip) {
            (
                Kind::Move(MoveFrom {
                    selection: Selection::Range { .. },
                    ..
                })
                | Kind::RangeEdge { .. },
                _,
                _,
            ) => {
                self.time.focus_ruler(window, cx);
                cx.notify();
            }
            (_, Tool::Pointer, Some(id)) if gesture.shift => {
                self.toggle_clip_selection(id, window, cx)
            }
            (_, Tool::Pointer, Some(id)) if gesture.click_count == 2 => {
                self.focus_timeline_clip(id, window, cx);
                self.open_timeline_clip(id, window, cx);
            }
            (_, Tool::Pointer, Some(id)) => {
                self.select_clip(id, window, cx);
                self.focus_timeline_clip(id, window, cx);
                self.refresh_waveforms(window);
                cx.notify();
            }
            (_, Tool::Pointer, None)
                if gesture.click_count == 2
                    && self.empty_midi_clip_at(gesture.track, beat, window, cx) => {}
            (_, _, None) => {
                self.selected = gesture.track;
                self.set_clip_selection(None, None, window, cx);
                self.seek_in_lanes(event.position, window, cx);
                if self.time.first_clip(gesture.track).is_none() {
                    self.focus_timeline_channel(gesture.track, window, cx);
                }
                self.refresh_waveforms(window);
            }
            _ => (),
        }
    }

    fn finish_clip_selection(
        &mut self,
        kind: Kind,
        rect: Rectangle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let time = rect.time();
        let tracks = &self.time.order[rect.rows()];
        match kind {
            Kind::Box { mut kept, primary } => {
                if !time.is_empty() {
                    for &track in tracks {
                        kept.extend(self.time.clips_in_time(track, time.clone()));
                    }
                }
                self.set_clip_selection(Some(Selection::Clips(kept)), primary, window, cx);
                self.focus_visible_clip_selection(None, window, cx);
            }
            Kind::Range | Kind::RangeEdge { .. } if !time.is_empty() => {
                let ends = RangeEnds {
                    anchor: (self.time.order[rect.anchor.row], rect.anchor.at),
                    active: (self.time.order[rect.active.row], rect.active.at),
                };
                self.set_clip_selection(
                    Some(Selection::Range {
                        tracks: tracks.to_vec(),
                        time,
                    }),
                    None,
                    window,
                    cx,
                );
                self.clip_edit.as_mut().unwrap().range = Some(ends);
                self.time.focus_ruler(window, cx);
            }
            _ => return,
        }
        self.refresh_waveforms(window);
        cx.notify();
    }

    pub(crate) fn cancel_clip_gesture(&mut self, cx: &mut Context<Self>) -> bool {
        if self.time.gesture.take().is_none() && !self.cancel_point_drag() {
            return false;
        }
        cx.notify();
        true
    }

    pub(super) fn cancel_changed_clip_geometry(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self
            .time
            .gesture
            .as_ref()
            .is_some_and(|g| !g.geometry.unchanged(self.clip_geometry(window)))
            || self.point_drag_changed(window, cx)
        {
            self.cancel_clip_gesture(cx);
        }
    }

    pub(crate) fn timeline_tracks_visible(
        &self,
        first: ChannelId,
        last: ChannelId,
        window: &Window,
    ) -> bool {
        let layout = self.layout(window);
        let Some(top) = self.time.track_index(first) else {
            return false;
        };
        let bottom = if first == last {
            top
        } else if let Some(ix) = self.time.track_index(last) {
            ix
        } else {
            return false;
        };
        let rem = window.rem_size();
        let metrics = self.time.row_metrics(layout, rem);
        let height = unit(layout.lane_area()).to_pixels(rem);
        let scroll = -self.lanes.offset().y;
        layout.show_arrange
            && metrics.top(top) < scroll + height
            && metrics.top(bottom) + metrics.lane > scroll
    }

    fn clip_in_view(&self, clip: &Clip, window: &Window) -> bool {
        let tempo = self.session.tempo();
        let beats = clip.beat_range(tempo);
        self.time
            .viewport
            .axis(1., tempo)
            .intersects(beats.start, beats.end)
            && self.timeline_tracks_visible(clip.channel(), clip.channel(), window)
    }

    pub(crate) fn focus_visible_clip_selection(
        &self,
        fallback: Option<ClipId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Selection gestures may keep a primary outside the area the user is editing.
        let visible = self.clip_id().and_then(|primary| {
            [Some(primary), fallback]
                .into_iter()
                .flatten()
                .filter_map(|id| self.time.clips.get(&id))
                .find(|view| self.clip_in_view(&view.clip, window))
        });
        if let Some(view) = visible {
            self.time.pending_header_focus.set(None);
            self.time.pending_clip_focus.set(None);
            view.focus.focus(window, cx);
        } else {
            self.time.focus_ruler(window, cx);
        }
    }

    pub(crate) fn focus_timeline_clip(
        &self,
        id: ClipId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.time.pending_header_focus.set(None);
        self.time.pending_clip_focus.set(None);
        if !self.layout(window).show_arrange {
            self.focus.focus(window, cx);
            return;
        }
        let Some(view) = self.time.clips.get(&id) else {
            self.focus_timeline_channel(self.selected, window, cx);
            return;
        };
        if view.focus.is_rendered(window) && self.clip_in_view(&view.clip, window) {
            view.focus.focus(window, cx);
            return;
        }
        let channel = view.clip.channel();
        let previous = window.focused(cx);
        self.time.pending_clip_focus.set(Some(id));
        cx.on_next_frame(window, move |app, window, cx| {
            if app.time.pending_clip_focus.get() != Some(id) {
                return;
            }
            app.time.pending_clip_focus.set(None);
            if window.focused(cx) != previous
                || app.replacing()
                || app.audio_modal()
                || app.import.modal()
                || app.adjustments.editing()
                || app.mixer.overlay_open()
            {
                return;
            }
            if !app.layout(window).show_arrange {
                app.focus.focus(window, cx);
            } else if let Some(clip) = app
                .time
                .clips
                .get(&id)
                .filter(|c| app.clip_in_view(&c.clip, window))
            {
                // This callback runs before GPUI draws. The current geometry, not the
                // last rendered tree, decides whether the stable handle will be present.
                clip.focus.focus(window, cx);
            } else {
                app.focus_timeline_channel(channel, window, cx);
            }
        });
    }
}

fn edge_zone(axis: &TimeAxis, beats: &Range<f64>, limit: f32) -> f32 {
    let width = axis.x(beats.end.min(axis.last())) - axis.x(beats.start.max(axis.first()));
    (width / 4.).clamp(0., limit)
}

pub(super) fn clip_trim_insets(beats: &Range<f64>, axis: &TimeAxis) -> [f32; 2] {
    let zone = edge_zone(axis, beats, EDGE_LIMIT);
    [beats.start >= axis.first(), beats.end <= axis.last()]
        .map(|visible| if visible { zone } else { 0. })
}

impl FoilApp {
    pub(super) fn clip_trim_handles(
        &self,
        time: &Range<f64>,
        axis: &TimeAxis,
        selected: bool,
        p: Palette,
    ) -> impl Iterator<Item = Div> + use<> {
        let pointer = self
            .clip_edit
            .as_ref()
            .is_some_and(|edit| edit.tool == Tool::Pointer);
        [Edge::Start, Edge::End]
            .into_iter()
            .zip(clip_trim_insets(time, axis))
            .filter(move |&(_, width)| pointer && width > 0.)
            .map(move |(edge, width)| resize_handle(edge, width, selected, p))
    }

    pub(super) fn paint_cursor(&self, instrument: bool, occupied: bool) -> Option<CursorStyle> {
        let gesture = self.time.gesture.as_ref();
        let tool = gesture.map_or(self.clip_edit.as_ref()?.tool, |gesture| gesture.tool);
        let blocked = gesture
            .and_then(|gesture| gesture.candidate.as_ref())
            .is_some_and(|candidate| candidate.invalid);
        (tool == Tool::Paint).then_some(if instrument && !occupied && !blocked {
            CursorStyle::Crosshair
        } else {
            CursorStyle::OperationNotAllowed
        })
    }

    pub(super) fn erasing_clip(&self, id: ClipId) -> bool {
        self.time
            .gesture
            .as_ref()
            .is_some_and(|g| matches!(&g.kind, Kind::Erase { clips, .. } if clips.contains(&id)))
    }

    pub(super) fn clip_lane_highlights(
        &self,
        id: ChannelId,
        axis: &TimeAxis,
        p: Palette,
    ) -> Vec<Div> {
        let mut layers = Vec::new();
        let Some(edit) = &self.clip_edit else {
            return layers;
        };
        let tempo = self.session.tempo();
        let candidate = self
            .time
            .gesture
            .as_ref()
            .and_then(|g| g.candidate.as_ref());
        let selection = match candidate.map(|c| &c.target) {
            Some(Ok(Target::Select(rect)))
                if !rect.time().is_empty() && self.time.order[rect.rows()].contains(&id) =>
            {
                Some((rect.time(), true))
            }
            Some(Ok(Target::Select(_))) => None,
            _ => match &edit.selection {
                Some(Selection::Range { tracks, time }) if tracks.contains(&id) => {
                    Some((time.clone(), false))
                }
                _ => None,
            },
        };
        if let Some((time, drawing)) = selection {
            let beats = tempo.beat_at(time.start)..tempo.beat_at(time.end);
            if let Some(mut band) = highlight(axis, &beats) {
                band = band.bg(p.selected.opacity(0.40));
                for edge in [Edge::Start, Edge::End] {
                    let visible = if edge == Edge::Start {
                        beats.start >= axis.first()
                    } else {
                        beats.end <= axis.last()
                    };
                    if visible {
                        let width = edge_zone(axis, &beats, EDGE_LIMIT);
                        band = if drawing || !matches!(edit.tool, Tool::Pointer | Tool::Range) {
                            edge_border(band, edge).border_color(p.secondary)
                        } else {
                            band.child(resize_handle(edge, width, true, p))
                        };
                    }
                }
                layers.push(band);
            }
        }
        if let Some(Candidate {
            target: Ok(Target::Paint { start, end }),
            invalid,
            ..
        }) = candidate
            && self.time.gesture.as_ref().is_some_and(|g| g.track == id)
        {
            let beats = *start as f64 / MIDI_PPQ as f64..*end as f64 / MIDI_PPQ as f64;
            if let Some(outline) = highlight(axis, &beats) {
                let color = if *invalid { p.danger } else { p.secondary };
                layers.push(
                    outline
                        .bg(p.selected.opacity(0.40))
                        .border_1()
                        .border_dashed()
                        .border_color(color),
                );
            }
        }
        if let Some((range, _)) = candidate.and_then(|c| c.fit.as_ref())
            && self.time.gesture.as_ref().is_some_and(|g| g.track == id)
            && let Some(outline) = highlight(
                axis,
                &(tempo.beat_at(range.start)..tempo.beat_at(range.end)),
            )
        {
            layers.push(outline.border_1().border_color(p.text));
        }
        if let Some((_, preview)) = candidate
            .and_then(|c| c.edit.as_ref())
            .filter(|(_, p)| !p.is_empty())
        {
            let destination = preview
                .destination_range()
                .and_then(|selection| match selection {
                    Selection::Range { tracks, time } if tracks.contains(&id) => Some(time),
                    _ => None,
                });
            let ghost = |time: &Range<Time>| {
                highlight(axis, &(tempo.beat_at(time.start)..tempo.beat_at(time.end)))
            };
            if let Some(outline) = destination.and_then(ghost) {
                layers.push(outline.border_1().border_color(p.text));
            } else if preview.destination_range().is_none() {
                layers.extend(preview.destinations().iter().filter_map(|(track, time)| {
                    (*track == id)
                        .then(|| ghost(time).map(|d| d.border_1().border_color(p.text)))
                        .flatten()
                }));
            }
            layers.extend(preview.replaced().iter().filter_map(|(track, time)| {
                (*track == id)
                    .then(|| {
                        ghost(time).map(|d| {
                            d.top_2()
                                .bottom_2()
                                .bg(p.well.opacity(0.30))
                                .border_1()
                                .border_dashed()
                                .border_color(p.text)
                        })
                    })
                    .flatten()
            }));
        }
        layers
    }

    pub(super) fn clip_gesture_status(
        &self,
        l: Layout,
        p: Palette,
        cx: &App,
    ) -> Option<AnyElement> {
        let gesture = self.time.gesture.as_ref()?;
        let locale = Locale::get(cx);
        if let Kind::Erase { clips, .. } = &gesture.kind {
            return (!clips.is_empty()).then(|| {
                clip_preview_banner(l, p, m::eraser_preview(locale, clips.len()), false)
                    .into_any_element()
            });
        }
        let candidate = gesture.candidate.as_ref()?;
        let painted = gesture.painted.clone();
        let version = candidate.version;
        let action = gesture.kind.action().text(cx);
        let mut label = match (&candidate.caption, &candidate.target) {
            (Caption::Blocked(message), _) => message.in_locale(locale).into(),
            (Caption::Invalid(error), _) | (_, Err(error)) => {
                m::preview_invalid(locale, action, error, candidate.snapped)
            }
            (Caption::Unchanged, _) => m::preview_unchanged(locale, action, candidate.snapped),
            (Caption::Fit { range, value }, _) => {
                let mut result = fit_text(locale, self.session.tempo(), range, *value);
                if let (FitValue::FileTempo(_), Some(Material::Wav(media))) = (
                    value,
                    gesture
                        .clip
                        .and_then(|id| self.session.clip(id))
                        .map(|clip| clip.material()),
                ) {
                    result.push_str(" · ");
                    result.push_str(&file_impact(&self.session, *media, locale));
                }
                sentence!(
                    locale,
                    timing_copy::FIT_PREVIEW,
                    action = action,
                    result = result
                )
            }
            (
                Caption::Destination {
                    track,
                    rows,
                    time,
                    replace,
                },
                _,
            ) => {
                let channel = self.session.channel(*track)?;
                m::clip_preview(
                    locale,
                    action,
                    channel.name(),
                    *rows,
                    &crate::messages::clip_edit::time_bounds(time, self.session.tempo()),
                    candidate.snapped,
                    *replace,
                )
            }
        };
        if candidate
            .edit
            .as_ref()
            .is_some_and(|(_, preview)| !preview.fade_changes().is_empty())
        {
            label.push(' ');
            label.push_str(crate::messages::adjustment::FADE_REMOVAL.text(cx));
        }
        Some(
            clip_preview_banner(l, p, label, candidate.invalid)
                .child(
                    canvas(|_, _, _| {}, move |_, _, _, _| painted.set(version))
                        .absolute()
                        .inset_0(),
                )
                .into_any_element(),
        )
    }
}

fn clip_preview_banner(
    l: Layout,
    p: Palette,
    label: String,
    invalid: bool,
) -> impl ParentElement + IntoElement {
    let label = SharedString::from(label);
    div()
        .id("clip-edit-preview")
        .test_support()
        .absolute()
        .top_1()
        .left(unit(l.header + 4.))
        .right_1()
        .px_2()
        .bg(p.panel)
        .text_color(p.text)
        .text_xs()
        .role(Role::Status)
        .aria_label(label.clone())
        .child(label)
        .when(invalid, |d| d.cursor(CursorStyle::OperationNotAllowed))
}

fn highlight(axis: &TimeAxis, beats: &Range<f64>) -> Option<Div> {
    (beats.start < beats.end && axis.intersects(beats.start, beats.end)).then(|| {
        let (left, width) =
            axis.interval(beats.start.max(axis.first()), beats.end.min(axis.last()));
        div().absolute().left(left).w(width).top_1().bottom_1()
    })
}

fn edge_border(div: Div, edge: Edge) -> Div {
    match edge {
        Edge::Start => div.border_l_1(),
        Edge::End => div.border_r_1(),
    }
}

fn resize_handle(edge: Edge, width: f32, selected: bool, p: Palette) -> Div {
    let d = div()
        .absolute()
        .top_0()
        .bottom_0()
        .w(unit(width))
        .cursor(CursorStyle::ResizeLeftRight);
    let d = match edge {
        Edge::Start => d.left_0(),
        Edge::End => d.right_0(),
    };
    let d = d.hover(move |d| d.bg(p.selected.opacity(0.75)));
    if selected {
        edge_border(d, edge).border_color(p.secondary)
    } else {
        d
    }
}

fn preview_edit_caption(preview: &ClipPreview) -> Caption {
    let replace = preview.replacement_count();
    if let Some(Selection::Range { tracks, time }) = preview.destination_range() {
        return Caption::Destination {
            track: tracks[0],
            rows: tracks.len(),
            time: time.clone(),
            replace,
        };
    }
    let Some((first, time)) = preview.destinations().first() else {
        return Caption::Unchanged;
    };
    let mut last_track = *first;
    let mut rows = 1;
    let mut bounds = time.clone();
    for (track, time) in &preview.destinations()[1..] {
        if *track != last_track {
            last_track = *track;
            rows += 1;
        }
        bounds.start = bounds.start.min(time.start);
        bounds.end = bounds.end.max(time.end);
    }
    Caption::Destination {
        track: *first,
        rows,
        time: bounds,
        replace,
    }
}

#[cfg(test)]
mod tests {
    use foil_project::{
        session::timing::AudioTempo,
        time::{MeterChange, TICKS_PER_SECOND, TempoPoint, TempoRate, Transition},
    };

    use super::{Downbeat, TempoMap, Time};

    #[test]
    fn tempo_map_review_downbeat_snap_keeps_move_spacing() {
        let point = |pulse, bpm| {
            let rate = TempoRate::from_bpm(bpm).unwrap();
            TempoPoint::new(pulse, rate, Transition::Hold)
        };
        // 120 BPM for four quarters, then 60 BPM.
        let map = TempoMap::new(
            vec![point(0, 120.), point(3840, 60.)],
            vec![MeterChange::new(1, 4, 4).unwrap()],
        )
        .unwrap();
        let time = |seconds: f64| Time::from_ticks((seconds * TICKS_PER_SECOND as f64) as u64);
        // The grabbed clip starts a second after the selection, two quarters in, and its
        // downbeat sounds half a second later.
        let downbeat = Downbeat {
            start: time(1.),
            at: time(1.5),
            pinned: false,
        };
        // Follow: beats to the grabbed clip, then elapsed time to the downbeat, which lands
        // on the sixth quarter. Stretch: the downbeat is a quarter into the clip.
        for (mode, expected) in [(AudioTempo::Follow, 1.75), (AudioTempo::Stretch, 1.5)] {
            let at = downbeat
                .selection_start(Time::ZERO, time(1.6), mode, &map, f64::round)
                .unwrap();
            assert_eq!(at, time(expected), "{mode:?}");
        }
    }
}
