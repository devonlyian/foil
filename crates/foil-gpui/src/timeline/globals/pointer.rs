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
        pulse: u64,
    },
    Erase(Key),
}

/// One press on a global lane. The song changes once, on release.
pub(crate) struct Drag {
    lane: Lane,
    kind: Kind,
    press: Point<Pixels>,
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
    candidate: Option<Result<(TimingChange, Key), EditError>>,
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
        if let Some(Ok((_, key))) = &self.candidate {
            return Some(*key);
        }
        match &self.kind {
            Kind::Tempo { old, .. } => old.map(Key::Tempo),
            Kind::Bend { point, .. } => Some(Key::Tempo(point.pulse())),
            Kind::Signature { origin, .. } => Some(Key::Signature(origin.bar())),
            Kind::Marker { origin, .. } => Some(Key::Marker(origin.id())),
            Kind::Erase(key) => Some(*key),
        }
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

    fn update(&mut self, session: &Session, position: Point<Pixels>, bypass: bool) -> bool {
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
                    let y = tempo_y(origin.rate().bpm(), view, height) + dy;
                    TempoRate::from_bpm(tenths(tempo_at_y(y, view, height))).ok()
                };
                rate.map(|rate| (pulse, rate.nano_bpm()))
            }
            Kind::Bend { bend, rising, .. } => {
                let bend = bent(*bend, *rising, dy.into(), self.bounds.size.height.into());
                Some((0, u64::from(bend as u8)))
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
            Kind::Marker { origin, pulse } => {
                let at = if dx == Pixels::ZERO {
                    Some(origin.at())
                } else {
                    let pulse = self.moved_pulse(session, *pulse, dx, bypass);
                    marker_position(session, pulse)
                };
                at.map(|at| (at, 0))
            }
            Kind::Erase(_) => None,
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
    ) -> Result<(TimingChange, Key), EditError> {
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
                Ok((change, Key::Tempo(at)))
            }
            Kind::Bend { point, end, .. } => {
                let transition = Transition::Ramp {
                    bend: value as u8 as i8,
                    end: *end,
                };
                let next = TempoPoint::new(point.pulse(), point.rate(), transition);
                let change = tempo_change(map, Some(point.pulse()), next, false)?;
                Ok((change, Key::Tempo(point.pulse())))
            }
            Kind::Signature { origin, .. } => {
                let meter = MeterChange::new(at, origin.numerator(), origin.denominator())
                    .map_err(EditError::InvalidTiming)?;
                let map = map
                    .with_meter(Some(origin.bar()), meter)
                    .map_err(EditError::InvalidTiming)?;
                Ok((TimingChange::Map(map), Key::Signature(at)))
            }
            Kind::Marker { origin, .. } => {
                let marker = Marker::new(origin.id(), origin.name().into(), at)?;
                let change = marker_change(session, Some(origin.id()), marker)?;
                Ok((change, Key::Marker(origin.id())))
            }
            Kind::Erase(_) => Err(EditError::StaleTiming),
        }
    }
}

fn pulse_under(axis: &TimeAxis, x: f32) -> u64 {
    (axis.beat_at(x).max(0.) * MIDI_PPQ as f64).round() as u64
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

fn marker_position(session: &Session, pulse: u64) -> Option<u64> {
    match session.markers().base() {
        MarkerBase::Musical => Some(pulse),
        MarkerBase::Seconds => session.tempo().time_at_pulse(pulse).ok().map(Time::ticks),
    }
}

fn nearest_bar(map: &TempoMap, pulse: u64) -> u64 {
    let bar = map.position(pulse).bar();
    match (map.bar_start(bar), map.bar_start(bar + 1)) {
        (Ok(start), Ok(next)) if next - pulse < pulse - start => bar + 1,
        _ => bar,
    }
}

fn tenths(bpm: f64) -> f64 {
    (bpm * 10.).round() / 10.
}

/// Dragging up raises the middle of the curve, whether the tempo rises or falls along it.
fn bent(start: i8, rising: bool, dy: f32, height: f32) -> i8 {
    let up = -dy / height.max(1.) * BEND_SPAN;
    let change = if rising { up } else { -up };
    (f32::from(start) + change).round().clamp(-100., 100.) as i8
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
        match key {
            Some(key) => self.select_global(key, window, cx),
            None => self.time.globals.focus(lane).focus(window, cx),
        }
        let double = event.click_count == 2;
        let editing = matches!(tool, Tool::Pointer | Tool::Paint);
        if let Some(key) = key.filter(|_| double && !handle && tool != Tool::Eraser) {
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
                    .and_then(|origin| {
                        let pulse = match markers.base() {
                            MarkerBase::Musical => origin.at(),
                            MarkerBase::Seconds => {
                                map.pulse_at(Time::from_ticks(origin.at())).ok()?
                            }
                        };
                        Some(Kind::Marker {
                            origin: origin.clone(),
                            pulse,
                        })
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
                    let pulse = snapped_pulse(&viewport, &axis, x, bypass, map);
                    if let Some(at) = marker_position(&self.session, pulse) {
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
        drag.update(&self.session, event.position, bypass);
        self.time.globals.drag = Some(drag);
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
        if drag.update(&self.session, event.position, event.modifiers.shift) {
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
        drag.update(&self.session, event.position, event.modifiers.shift);
        match drag.kind {
            Kind::Erase(key) => {
                if !drag.dragged && drag.bounds.contains(&event.position) {
                    self.delete_global(key, window, cx);
                }
            }
            _ => {
                let result = match drag.candidate {
                    Some(Ok((change, key))) => self.commit_global(change, Some(key), window, cx),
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
    use super::{TempoPoint, TempoRate, Transition, bent, movable_pulses};

    #[test]
    fn tempo_map_handle_drag_up_raises_the_middle_of_rising_and_falling_curves() {
        assert_eq!(bent(0, true, -24., 96.), 50);
        assert_eq!(bent(0, false, -24., 96.), -50);
        assert_eq!(bent(20, true, 24., 96.), -30);
        assert_eq!(bent(90, true, -96., 96.), 100);
        assert_eq!(bent(-90, false, 96., 96.), 100);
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
