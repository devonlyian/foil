use std::ops::RangeInclusive;

use super::rows::{tempo_at_y, tempo_y};
use super::*;

const DRAG_THRESHOLD: f32 = 4.;
/// A press this close to the tempo line starts from the line's value, not the pointer's.
const LINE_HIT_RADIUS: f32 = 6.;
/// Bend change over a drag of the whole lane height: from straight to either limit at half of it.
const BEND_SPAN: f32 = 200.;

enum Kind {
    Tempo {
        /// `None` while adding a point.
        old: Option<u64>,
        origin: TempoPoint,
        pulses: RangeInclusive<u64>,
        linear_from_previous: bool,
    },
    Bend {
        point: TempoPoint,
        bend: i8,
        end: Option<TempoRate>,
        rising: bool,
    },
    Signature {
        origin: MeterChange,
        /// The map without the dragged change, so bar lines stay put while it moves.
        base: TempoMap,
    },
    Marker {
        origin: Marker,
        /// The musical position of the marker, between pulses for one kept in seconds.
        beat: f64,
    },
    Erase(Key),
    /// A bar line dragged to a time: the tempo before it is rescaled.
    BarFit {
        bar: u64,
    },
}

/// One press on a global lane. The song changes once, on release.
pub(crate) struct Drag {
    lane: Lane,
    kind: Kind,
    press: Point<Pixels>,
    /// Latest pointer position, for a modifier change without movement.
    pointer: Point<Pixels>,
    bounds: Bounds<Pixels>,
    viewport: Viewport,
    /// The axis at the press, kept until release.
    axis: TimeAxis,
    rem: Pixels,
    focus: FocusHandle,
    tool: Tool,
    identity: (u64, u64),
    dragged: bool,
    target: Option<(u64, u64)>,
    candidate: Option<Result<(TimingChange, Option<Key>), EditError>>,
}

/// What a bar-line drag would do: the bar, its target time, and the new tempo before it.
pub(super) struct BarFitPreview {
    pub(super) bar: u64,
    pub(super) to: Time,
    pub(super) bpm: Option<f64>,
}

impl Drag {
    pub(crate) fn preview_map(&self) -> Option<&TempoMap> {
        match &self.candidate {
            Some(Ok((TimingChange::Map(map), _))) => Some(map),
            _ => None,
        }
    }

    pub(crate) fn preview_markers(&self) -> Option<&MarkerTrack> {
        match &self.candidate {
            Some(Ok((TimingChange::Markers(markers), _))) => Some(markers),
            _ => None,
        }
    }

    /// The key the selected item has in the preview.
    pub(crate) fn selection(&self) -> Option<Key> {
        if let Some(Ok((_, Some(key)))) = &self.candidate {
            return Some(*key);
        }
        match &self.kind {
            Kind::Tempo { old, .. } => old.map(Key::Tempo),
            Kind::Bend { point, .. } => Some(Key::Tempo(point.pulse())),
            Kind::Signature { origin, .. } => Some(Key::Signature(origin.bar())),
            Kind::Marker { origin, .. } => Some(Key::Marker(origin.id())),
            Kind::Erase(key) => Some(*key),
            Kind::BarFit { .. } => None,
        }
    }

    /// The readout of a bar-line drag in `lane`, once the pointer has moved.
    pub(super) fn bar_fit_preview(&self, lane: Lane, map: &TempoMap) -> Option<BarFitPreview> {
        let Kind::BarFit { bar } = self.kind else {
            return None;
        };
        let (ticks, _) = self.target.filter(|_| self.lane == lane)?;
        // The point before the bar keeps its place and takes the new tempo.
        let bpm = map.bar_start(bar).ok().and_then(|pulse| {
            let before = map.points().partition_point(|point| point.pulse() < pulse);
            let anchor = map.points().get(before.checked_sub(1)?)?.pulse();
            Some(self.preview_map()?.bpm_at_pulse(anchor))
        });
        Some(BarFitPreview {
            bar,
            to: Time::from_ticks(ticks),
            bpm,
        })
    }

    fn still_current(&self, app: &mut FoilApp, window: &Window, cx: &mut Context<FoilApp>) -> bool {
        let mut viewport = app.time.viewport;
        viewport.scale = self.viewport.scale;
        self.identity == (app.session.origin(), app.session.revision())
            && viewport == self.viewport
            && app.time.globals.visible(self.lane)
            && app.time.globals.bounds[self.lane.index()].get() == self.bounds
            && self.focus.is_focused(window)
            && app
                .clip_edit
                .as_ref()
                .is_some_and(|edit| edit.tool == self.tool)
            && app.global_allowed(cx)
    }

    /// The pulse under the pointer's horizontal travel from an item at `origin`.
    fn moved_pulse(&self, session: &Session, origin: u64, dx: Pixels, bypass: bool) -> u64 {
        let x = self.axis.x(origin as f64 / MIDI_PPQ as f64) + f32::from(dx);
        snapped_pulse(&self.viewport, &self.axis, x, bypass, session.tempo())
    }

    fn update(&mut self, session: &Session, position: Point<Pixels>, modifiers: Modifiers) -> bool {
        self.pointer = position;
        let bypass = modifiers.shift;
        let threshold = unit(DRAG_THRESHOLD).to_pixels(self.rem);
        let (mut dx, mut dy) = (position.x - self.press.x, position.y - self.press.y);
        if dx.abs() < threshold {
            dx = Pixels::ZERO;
        }
        if dy.abs() < threshold {
            dy = Pixels::ZERO;
        }
        let was_dragged = self.dragged;
        self.dragged |= dx != Pixels::ZERO || dy != Pixels::ZERO;
        // A press on an existing item changes nothing until it is dragged.
        let adding = matches!(self.kind, Kind::Tempo { old: None, .. });
        if !self.dragged && !adding {
            return false;
        }
        let map = session.tempo();
        let target = match &self.kind {
            Kind::Tempo { origin, pulses, .. } => {
                let pulse = if dx == Pixels::ZERO {
                    origin.pulse()
                } else {
                    self.moved_pulse(session, origin.pulse(), dx, bypass)
                        .clamp(*pulses.start(), *pulses.end())
                };
                let rate = if dy == Pixels::ZERO {
                    Some(origin.rate())
                } else {
                    let (view, height) = (session.tempo_view(), self.bounds.size.height);
                    TempoRate::from_bpm(dragged_bpm(origin.rate().bpm(), view, dy, height)).ok()
                };
                rate.map(|rate| (pulse, rate.nano_bpm()))
            }
            Kind::Bend { bend, rising, .. } => {
                bent(*bend, *rising, dy.into(), self.bounds.size.height.into())
                    .map(|bend| (0, u64::from(bend as u8)))
            }
            Kind::Signature { origin, base } => {
                let pulse = if dx == Pixels::ZERO {
                    map.bar_start(origin.bar()).ok()
                } else {
                    map.bar_start(origin.bar()).ok().map(|start| {
                        let x = self.axis.x(start as f64 / MIDI_PPQ as f64) + f32::from(dx);
                        pulse_under(&self.axis, x)
                    })
                };
                pulse.map(|pulse| (nearest_bar(base, pulse).max(2), 0))
            }
            Kind::Marker { origin, beat } => {
                let at = if dx == Pixels::ZERO {
                    Some(origin.at())
                } else {
                    let x = self.axis.x(*beat) + f32::from(dx);
                    marker_position(
                        session.markers().base(),
                        map,
                        &self.viewport,
                        &self.axis,
                        x,
                        bypass,
                    )
                };
                at.map(|at| (at, 0))
            }
            Kind::Erase(_) => None,
            // Never snapped: the pointer names the time, on the axis of the press.
            Kind::BarFit { .. } => (dx != Pixels::ZERO)
                .then(|| time_under(&self.axis, map, f32::from(position.x - self.bounds.left())))
                .flatten()
                .map(|to| (to.ticks(), u64::from(!modifiers.alt))),
        };
        if target == self.target {
            return was_dragged != self.dragged;
        }
        self.target = target;
        self.candidate = target.map(|target| self.change(session, target));
        true
    }

    fn change(
        &self,
        session: &Session,
        (at, value): (u64, u64),
    ) -> Result<(TimingChange, Option<Key>), EditError> {
        let map = session.tempo();
        match &self.kind {
            Kind::Tempo {
                old,
                origin,
                linear_from_previous,
                ..
            } => {
                let rate =
                    TempoRate::from_bpm(value as f64 / 1e9).map_err(EditError::InvalidTiming)?;
                let point = TempoPoint::new(at, rate, origin.transition());
                let change = tempo_change(map, *old, point, *linear_from_previous)?;
                Ok((change, Some(Key::Tempo(at))))
            }
            Kind::Bend { point, end, .. } => {
                let transition = Transition::Ramp {
                    bend: value as u8 as i8,
                    end: *end,
                };
                let next = TempoPoint::new(point.pulse(), point.rate(), transition);
                let change = tempo_change(map, Some(point.pulse()), next, false)?;
                Ok((change, Some(Key::Tempo(point.pulse()))))
            }
            Kind::Signature { origin, .. } => {
                let meter = MeterChange::new(at, origin.numerator(), origin.denominator())
                    .map_err(EditError::InvalidTiming)?;
                let map = map
                    .with_meter(Some(origin.bar()), meter)
                    .map_err(EditError::InvalidTiming)?;
                Ok((TimingChange::Map(map), Some(Key::Signature(at))))
            }
            Kind::Marker { origin, .. } => {
                let marker = Marker::new(origin.id(), origin.name().into(), at)?;
                let change = marker_change(session, Some(origin.id()), marker)?;
                Ok((change, Some(Key::Marker(origin.id()))))
            }
            Kind::Erase(_) => Err(EditError::StaleTiming),
            Kind::BarFit { bar } => {
                let map = map
                    .scale_bar(*bar, Time::from_ticks(at), value != 0)
                    .map_err(EditError::InvalidTiming)?;
                Ok((TimingChange::Map(map), None))
            }
        }
    }
}

fn pulse_under(axis: &TimeAxis, x: f32) -> u64 {
    (axis.beat_at(x).max(0.) * MIDI_PPQ as f64).round() as u64
}

/// The unquantized time under `x`, between the pulses around it.
fn time_under(axis: &TimeAxis, map: &TempoMap, x: f32) -> Option<Time> {
    let pulses = axis.beat_at(x).max(0.) * MIDI_PPQ as f64;
    let below = pulses.floor() as u64;
    let start = map.time_at_pulse(below).ok()?.ticks();
    let end = map.time_at_pulse(below.checked_add(1)?).ok()?.ticks();
    Some(Time::from_ticks(
        start + ((end - start) as f64 * pulses.fract()).round() as u64,
    ))
}

/// The bar whose line is under `x`, past the first one.
fn bar_line_at(axis: &TimeAxis, map: &TempoMap, x: f32, radius: f32) -> Option<u64> {
    let bar = nearest_bar(map, pulse_under(axis, x));
    let line = axis.x(map.bar_start(bar).ok()? as f64 / MIDI_PPQ as f64);
    (bar > 1 && (line - x).abs() <= radius).then_some(bar)
}

fn snapped_pulse(
    viewport: &Viewport,
    axis: &TimeAxis,
    x: f32,
    bypass: bool,
    map: &TempoMap,
) -> u64 {
    let beat = viewport.snap_beat(axis.beat_at(x).max(0.), bypass, map);
    (beat.max(0.) * MIDI_PPQ as f64).round() as u64
}

/// The marker position under `x`, in the unit of the track. Elapsed time left unsnapped is
/// not limited to MIDI pulses.
fn marker_position(
    base: MarkerBase,
    map: &TempoMap,
    viewport: &Viewport,
    axis: &TimeAxis,
    x: f32,
    bypass: bool,
) -> Option<u64> {
    let pulse = || snapped_pulse(viewport, axis, x, bypass, map);
    match base {
        MarkerBase::Musical => Some(pulse()),
        MarkerBase::Seconds if viewport.snap_enabled && !bypass => {
            map.time_at_pulse(pulse()).ok().map(Time::ticks)
        }
        MarkerBase::Seconds => time_under(axis, map, x).map(Time::ticks),
    }
}

pub(super) fn nearest_bar(map: &TempoMap, pulse: u64) -> u64 {
    let bar = map.position(pulse).bar();
    match (map.bar_start(bar), map.bar_start(bar + 1)) {
        (Ok(start), Ok(next)) if next - pulse < pulse - start => bar + 1,
        _ => bar,
    }
}

fn tenths(bpm: f64) -> f64 {
    (bpm * 10.).round() / 10.
}

/// The tempo of a point at `bpm` after a drag by `dy`. The drag is relative: a value outside
/// the displayed range is drawn on its edge, so it moves from its own value the way the
/// pointer does and is never pulled into the range.
fn dragged_bpm(bpm: f64, view: (u16, u16), dy: Pixels, height: Pixels) -> f64 {
    let (low, high) = (f64::from(view.0), f64::from(view.1));
    let span = tempo_y(low, view, height) - tempo_y(high, view, height);
    let next = (bpm - f64::from(dy / span) * (high - low)).clamp(bpm.min(low), bpm.max(high));
    if next == bpm { bpm } else { tenths(next) }
}

/// The bend a handle drag assigns, or `None` while it keeps the stored one: assigning a bend
/// replaces a cut curve with a whole ramp. Dragging up raises the middle of the curve,
/// whether the tempo rises or falls along it.
fn bent(start: i8, rising: bool, dy: f32, height: f32) -> Option<i8> {
    let up = -dy / height.max(1.) * BEND_SPAN;
    let change = if rising { up } else { -up };
    let bend = (f32::from(start) + change).round().clamp(-100., 100.) as i8;
    (bend != start).then_some(bend)
}

/// Where the point at `index` may move: between its neighbors, and nowhere for the origin.
fn movable_pulses(points: &[TempoPoint], index: usize) -> RangeInclusive<u64> {
    let Some(previous) = index.checked_sub(1).and_then(|ix| points.get(ix)) else {
        return 0..=0;
    };
    let end = points
        .get(index + 1)
        .map_or(u64::MAX, |next| next.pulse() - 1);
    previous.pulse() + 1..=end
}

fn move_point(map: &TempoMap, pulse: u64) -> Option<Kind> {
    let points = map.points();
    let index = points
        .binary_search_by_key(&pulse, |point| point.pulse())
        .ok()?;
    Some(Kind::Tempo {
        old: Some(pulse),
        origin: points[index],
        pulses: movable_pulses(points, index),
        linear_from_previous: false,
    })
}

fn bend_segment(map: &TempoMap, pulse: u64) -> Option<Kind> {
    let points = map.points();
    let index = points
        .binary_search_by_key(&pulse, |point| point.pulse())
        .ok()?;
    let (point, next) = (points[index], points.get(index + 1)?);
    let (bend, end) = match point.transition() {
        Transition::Hold => (0, None),
        Transition::Ramp { bend, end } => (bend, end),
        Transition::Section { bend, end, .. } => (bend, Some(end)),
    };
    Some(Kind::Bend {
        point,
        bend,
        end,
        rising: end.unwrap_or(next.rate()).bpm() >= point.rate().bpm(),
    })
}

impl FoilApp {
    /// A left press on a global lane: on an item (`key`), on a curve handle, or on empty space.
    pub(crate) fn global_down(
        &mut self,
        lane: Lane,
        key: Option<Key>,
        handle: bool,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left || self.time.gesturing() || !self.global_allowed(cx) {
            return;
        }
        let Some(tool) = self.clip_edit.as_ref().map(|edit| edit.tool) else {
            return;
        };
        let bounds = self.time.globals.bounds[lane.index()].get();
        if bounds.size.width <= Pixels::ZERO || bounds.size.height <= Pixels::ZERO {
            return;
        }
        cx.stop_propagation();
        cx.notify();
        // Cmd/Ctrl drags bar lines, even where an item sits on one.
        let fitting = event.modifiers.secondary(cx) && !handle;
        match key {
            Some(key) if !fitting => self.select_global(key, window, cx),
            _ => self.time.globals.focus(lane).focus(window, cx),
        }
        let double = event.click_count == 2;
        let editing = matches!(tool, Tool::Pointer | Tool::Paint);
        if let Some(key) = key.filter(|_| double && !fitting && !handle && tool != Tool::Eraser) {
            if let Some(dialog) = GlobalDialog::edit(key, &self.session) {
                self.open_global_form(dialog, window, cx);
            }
            return;
        }
        let map = self.session.tempo();
        let viewport = self.time.viewport;
        let axis = viewport.axis(f32::from(bounds.size.width), map);
        let x = f32::from(event.position.x - bounds.left());
        let bypass = event.modifiers.shift;
        let rem = window.rem_size();
        let kind = match (key, tool) {
            _ if fitting => {
                let radius = unit(LINE_HIT_RADIUS).to_pixels(rem).into();
                bar_line_at(&axis, map, x, radius)
                    .filter(|_| editing)
                    .map(|bar| Kind::BarFit { bar })
            }
            (Some(key), Tool::Eraser) if !handle => Some(Kind::Erase(key)),
            (Some(Key::Tempo(pulse)), _) if editing && handle => bend_segment(map, pulse),
            (Some(Key::Tempo(pulse)), _) if editing => move_point(map, pulse),
            (Some(Key::Signature(bar)), _) if editing && bar > 1 => map
                .meters()
                .iter()
                .find(|meter| meter.bar() == bar)
                .zip(map.without_meter(bar).ok())
                .map(|(&origin, base)| Kind::Signature { origin, base }),
            (Some(Key::Marker(id)), _) if editing => {
                let markers = self.session.markers();
                markers
                    .items()
                    .iter()
                    .find(|marker| marker.id() == id)
                    .map(|origin| Kind::Marker {
                        origin: origin.clone(),
                        beat: match markers.base() {
                            MarkerBase::Musical => origin.at() as f64 / MIDI_PPQ as f64,
                            MarkerBase::Seconds => map.beat_at(Time::from_ticks(origin.at())),
                        },
                    })
            }
            (None, _) if editing => match lane {
                Lane::Tempo => {
                    let pulse = snapped_pulse(&viewport, &axis, x, bypass, map);
                    move_point(map, pulse).or_else(|| {
                        let (view, height) = (self.session.tempo_view(), bounds.size.height);
                        let y = event.position.y - bounds.top();
                        let line = map.bpm_at_pulse(pulse);
                        let on_line = (y - tempo_y(line, view, height)).abs()
                            <= unit(LINE_HIT_RADIUS).to_pixels(rem);
                        let bpm = if on_line {
                            line
                        } else {
                            tenths(tempo_at_y(y, view, height))
                        };
                        let points = map.points();
                        let index = points.partition_point(|point| point.pulse() < pulse);
                        let next = points.get(index);
                        let transition = if next.is_some() {
                            Transition::Ramp { bend: 0, end: None }
                        } else {
                            Transition::Hold
                        };
                        Some(Kind::Tempo {
                            old: None,
                            origin: TempoPoint::new(
                                pulse,
                                TempoRate::from_bpm(bpm).ok()?,
                                transition,
                            ),
                            // The origin always precedes an added point.
                            pulses: points.get(index.checked_sub(1)?)?.pulse() + 1
                                ..=next.map_or(u64::MAX, |next| next.pulse() - 1),
                            linear_from_previous: next.is_none(),
                        })
                    })
                }
                Lane::Signature if double || tool == Tool::Paint => {
                    let bar = map.position(pulse_under(&axis, x)).bar();
                    let dialog = if map.meters().iter().any(|meter| meter.bar() == bar) {
                        GlobalDialog::edit(Key::Signature(bar), &self.session)
                    } else {
                        Some(GlobalDialog::Signature { old: None, bar })
                    };
                    if let Some(dialog) = dialog {
                        self.open_global_form(dialog, window, cx);
                    }
                    None
                }
                Lane::Markers if double || tool == Tool::Paint => {
                    let base = self.session.markers().base();
                    if let Some(at) = marker_position(base, map, &viewport, &axis, x, bypass) {
                        let existing = self
                            .session
                            .markers()
                            .items()
                            .iter()
                            .find(|marker| marker.at() == at)
                            .map(Marker::id);
                        match existing {
                            Some(id) => self.select_global(Key::Marker(id), window, cx),
                            None => self.open_global_form(
                                GlobalDialog::Marker { old: None, at },
                                window,
                                cx,
                            ),
                        }
                    }
                    None
                }
                Lane::Signature | Lane::Markers => None,
            },
            _ => None,
        };
        let Some(kind) = kind else {
            return;
        };
        // An empty-space press can snap onto a point, which then moves like a pressed one.
        if let (
            None,
            Kind::Tempo {
                old: Some(pulse), ..
            },
        ) = (key, &kind)
        {
            self.select_global(Key::Tempo(*pulse), window, cx);
        }
        let mut drag = Drag {
            lane,
            kind,
            press: event.position,
            pointer: event.position,
            bounds,
            viewport,
            axis,
            rem,
            focus: self.time.globals.focus(lane).clone(),
            tool,
            identity: (self.session.origin(), self.session.revision()),
            dragged: false,
            target: None,
            candidate: None,
        };
        drag.update(&self.session, event.position, event.modifiers);
        self.time.globals.drag = Some(drag);
    }

    /// Alt decides whether a bar-line drag adds an anchor, also while the pointer rests.
    pub(super) fn global_modifiers(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) {
        if let Some(drag) = &mut self.time.globals.drag
            && drag.update(&self.session, drag.pointer, modifiers)
        {
            cx.notify();
        }
    }

    /// Call once per frame while painting: follows the drag outside the lane and drops a stale one.
    pub(crate) fn monitor_global_drag(window: &mut Window, app: WeakEntity<Self>, cx: &mut App) {
        let Some(view) = app.upgrade() else {
            return;
        };
        if view.read(cx).time.globals.drag.is_some() {
            let view = app.clone();
            window.defer(cx, move |window, cx| {
                view.update(cx, |app, cx| {
                    let Some(drag) = app.time.globals.drag.take() else {
                        return;
                    };
                    if drag.still_current(app, window, cx) {
                        app.time.globals.drag = Some(drag);
                    } else {
                        cx.notify();
                    }
                })
                .ok();
            });
        }
        let moving = app.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture
                && let Some(view) = moving.upgrade()
                && view.read(cx).time.globals.drag.is_some()
            {
                view.update(cx, |app, cx| app.move_global_drag(event, window, cx));
            }
        });
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture
                && event.button == MouseButton::Left
                && let Some(view) = app.upgrade()
                && view.read(cx).time.globals.drag.is_some()
            {
                view.update(cx, |app, cx| app.finish_global_drag(event, window, cx));
            }
        });
    }

    fn move_global_drag(
        &mut self,
        event: &MouseMoveEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut drag) = self.time.globals.drag.take() else {
            return;
        };
        if !event.dragging() || !drag.still_current(self, window, cx) {
            cx.notify();
            return;
        }
        if drag.update(&self.session, event.position, event.modifiers) {
            cx.notify();
        }
        self.time.globals.drag = Some(drag);
    }

    fn finish_global_drag(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut drag) = self.time.globals.drag.take() else {
            return;
        };
        cx.stop_propagation();
        cx.notify();
        if !drag.still_current(self, window, cx) {
            return;
        }
        drag.update(&self.session, event.position, event.modifiers);
        match drag.kind {
            Kind::Erase(key) => {
                if !drag.dragged && drag.bounds.contains(&event.position) {
                    self.delete_global(key, window, cx);
                }
            }
            _ => {
                let result = match drag.candidate {
                    Some(Ok((change, key))) => self.commit_global(change, key, window, cx),
                    Some(Err(error)) => Err(error),
                    None => return,
                };
                if let Err(error) = result {
                    self.global_error(error, cx);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AxisScale, MarkerBase, TempoMap, TempoPoint, TempoRate, Time, Transition, Viewport, bent,
        dragged_bpm, marker_position, movable_pulses,
    };
    use gpui_kit::px;

    #[test]
    fn tempo_map_handle_drag_up_raises_the_middle_of_rising_and_falling_curves() {
        assert_eq!(bent(0, true, -24., 96.), Some(50));
        assert_eq!(bent(0, false, -24., 96.), Some(-50));
        assert_eq!(bent(20, true, 24., 96.), Some(-30));
        assert_eq!(bent(90, true, -96., 96.), Some(100));
        assert_eq!(bent(-90, false, 96., 96.), Some(100));
    }

    #[test]
    fn tempo_map_review_handle_drag_without_a_new_bend_writes_nothing() {
        // Sideways, or away and back to the press.
        assert_eq!(bent(35, true, 0., 96.), None);
        // Past the limit the curve already has.
        assert_eq!(bent(100, true, -48., 96.), None);
        assert_eq!(bent(-100, false, -48., 96.), None);
    }

    #[test]
    fn tempo_map_review_dragging_an_off_scale_point_keeps_its_value_and_direction() {
        // A 96-unit lane shows the 120 BPM of this view over 80 units.
        let drag = |bpm, dy| dragged_bpm(bpm, (60, 180), px(dy), px(96.));
        // Above the view: up never lowers it, down starts from the value itself.
        assert_eq!(drag(200.125, -10.), 200.125);
        assert_eq!(drag(200., 10.), 185.);
        // Below the view, mirrored.
        assert_eq!(drag(30.125, 10.), 30.125);
        assert_eq!(drag(30., -10.), 45.);
        // A point inside the view still stops at its edges.
        assert_eq!(drag(120., -8.), 132.);
        assert_eq!(drag(120., -500.), 180.);
        assert_eq!(drag(120., 500.), 60.);
    }

    #[test]
    fn tempo_map_review_unsnapped_seconds_markers_fall_between_pulses() {
        let map = TempoMap::demo();
        let mut viewport = Viewport::for_mode(true, false, 800.);
        // Four beats over more pixels than they have pulses.
        let axis = super::TimeAxis::new(0., 4., 38_400., &map, AxisScale::Beats);
        let pulse_time = |pulse| map.time_at_pulse(pulse).unwrap().ticks();
        let between = |at: u64| at > pulse_time(100) && at < pulse_time(101);
        let at = |viewport: &Viewport, base, bypass| {
            marker_position(base, &map, viewport, &axis, 1_005., bypass).unwrap()
        };
        assert!(between(at(&viewport, MarkerBase::Seconds, true)));
        // Snapping and musical positions stay on the grid and on pulses.
        let snapped = at(&viewport, MarkerBase::Seconds, false);
        assert_eq!(snapped, Time::ZERO.ticks());
        assert_eq!(at(&viewport, MarkerBase::Musical, true), 101);
        viewport.snap_enabled = false;
        assert!(between(at(&viewport, MarkerBase::Seconds, false)));
    }

    #[test]
    fn tempo_map_point_drag_stays_between_neighbors_and_keeps_the_origin() {
        let points: Vec<_> = [0, 960, 3840]
            .into_iter()
            .map(|pulse| {
                TempoPoint::new(pulse, TempoRate::from_bpm(120.).unwrap(), Transition::Hold)
            })
            .collect();
        assert_eq!(movable_pulses(&points, 0), 0..=0);
        assert_eq!(movable_pulses(&points, 1), 1..=3839);
        assert_eq!(movable_pulses(&points, 2), 961..=u64::MAX);
    }
}
