use super::*;
use foil_project::time::TempoMap;

const POINT_HIT_RADIUS: f32 = 6.;
const VALUE_INSET: f32 = 6.;
const DRAG_THRESHOLD: f32 = 4.;

#[derive(Clone, Copy, PartialEq)]
struct Geometry {
    bounds: Bounds<Pixels>,
    lanes: Bounds<Pixels>,
    viewport: Viewport,
    scroll: Pixels,
    rem: Pixels,
    scale: f32,
}

impl Geometry {
    /// A drag keeps the axis it started with, so switching the ruler scale alone is no change.
    fn unchanged(self, mut current: Self) -> bool {
        current.viewport.scale = self.viewport.scale;
        self == current
    }

    fn plot<'a>(
        self,
        map: &TempoMap,
        param: Param,
        parameter: Option<&'a PluginParameter>,
    ) -> Option<Plot<'a>> {
        Plot::new(
            self.bounds,
            &self.viewport.axis(1., map),
            param,
            parameter,
            self.rem,
        )
    }

    fn contains(self, position: Point<Pixels>) -> bool {
        self.bounds.contains(&position) && self.lanes.contains(&position)
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Candidate {
    point: AutomationPoint,
    valid: bool,
}

pub(in crate::timeline) struct PointDrag {
    location: AutomationLocation,
    original: Option<AutomationPoint>,
    press: Point<Pixels>,
    focus: FocusHandle,
    geometry: Geometry,
    tool: Tool,
    identity: (u64, u64),
    insert: bool,
    alt: bool,
    dragged: bool,
    candidate: Option<Candidate>,
}

impl PointDrag {
    fn still_current(&self, app: &FoilApp, window: &Window, cx: &App) -> bool {
        self.identity == (app.session.origin(), app.session.revision())
            && app.time.automation.location == Some(self.location)
            && app.time.automation.reaches(&app.session, self.location)
            && self.geometry.unchanged(app.point_geometry(window))
            && self.focus.is_focused(window)
            && window.is_window_active()
            && app
                .clip_edit
                .as_ref()
                .is_some_and(|edit| edit.tool == self.tool)
            && app.automation_allowed(window, cx)
    }

    fn update(&mut self, session: &Session, position: Point<Pixels>, alt: bool) -> bool {
        let threshold = unit(DRAG_THRESHOLD).to_pixels(self.geometry.rem);
        let (dx, dy) = (position.x - self.press.x, position.y - self.press.y);
        let horizontal = dx.abs() >= threshold;
        let was_dragged = self.dragged;
        self.dragged |= horizontal || dy.abs() >= threshold;
        let candidate = (|| {
            let original = self.original?;
            if self.tool == Tool::Eraser || !self.dragged || !self.geometry.contains(position) {
                return None;
            }
            let param = self.location.param;
            let parameter = session.envelope(param).and_then(Envelope::parameter);
            let plot = self
                .geometry
                .plot(session.tempo(), param, parameter.map(Arc::as_ref))?;
            let center = plot.point_at(original);
            let pulse = if horizontal {
                snapped_pulse(session, self.geometry.viewport, &plot, center.x + dx, alt)?
            } else {
                original.pulse()
            };
            let value = if dy == Pixels::ZERO {
                original.value()
            } else {
                plot.value_at(center.y + dy)
            };
            let point = AutomationPoint::new(pulse, value, original.interpolation());
            if let Some(candidate) = self.candidate.filter(|candidate| candidate.point == point) {
                return Some(candidate);
            }
            let edit = self.replace(session, original, point);
            Some(Candidate {
                point,
                valid: session.check_automation(&edit).is_ok(),
            })
        })();
        let changed = was_dragged != self.dragged || self.candidate != candidate;
        self.candidate = candidate;
        changed
    }

    fn replace(
        &self,
        session: &Session,
        original: AutomationPoint,
        point: AutomationPoint,
    ) -> AutomationEdit {
        AutomationEdit::new(
            session,
            self.location.param,
            AutomationOp::Replace {
                pulse: original.pulse(),
                point,
            },
        )
    }
}

impl FoilApp {
    fn automation_plot(&self, geometry: Geometry, param: Param) -> Option<Plot<'_>> {
        let parameter = self.time.automation.parameter(&self.session, param);
        geometry.plot(self.session.tempo(), param, parameter.map(Arc::as_ref))
    }

    fn point_geometry(&self, window: &Window) -> Geometry {
        Geometry {
            bounds: self.time.automation.bounds.get(),
            lanes: self.lanes.bounds(),
            viewport: self.time.viewport,
            scroll: self.lanes.offset().y,
            rem: window.rem_size(),
            scale: window.scale_factor(),
        }
    }

    pub(super) fn begin_point_drag(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.time.gesturing() || !self.automation_allowed(window, cx) {
            return;
        }
        let Some(location) = self.time.automation.location else {
            return;
        };
        let (Some(track), Some(edit)) = (self.time.tracks.get(&location.channel), &self.clip_edit)
        else {
            return;
        };
        let geometry = self.point_geometry(window);
        let Some(plot) = self.automation_plot(geometry, location.param) else {
            return;
        };
        if !geometry.contains(event.position) {
            return;
        }
        let original = plot.hit(self.automation_points(location.param), event.position);
        let tool = edit.tool;
        let focus = track.automation_focus.clone();
        focus.focus(window, cx);
        self.time.automation.drag = Some(PointDrag {
            location,
            original,
            press: event.position,
            focus,
            geometry,
            tool,
            identity: (self.session.origin(), self.session.revision()),
            insert: tool != Tool::Eraser && (tool == Tool::Paint || event.click_count > 1),
            alt: event.modifiers.alt,
            dragged: false,
            candidate: None,
        });
        cx.stop_propagation();
        cx.notify();
    }

    pub(in crate::timeline) fn move_point_drag(
        &mut self,
        event: &MouseMoveEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut drag) = self.time.automation.drag.take() else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) || !drag.still_current(self, window, cx)
        {
            cx.notify();
            return;
        }
        if drag.update(&self.session, event.position, event.modifiers.alt) {
            cx.notify();
        }
        self.time.automation.drag = Some(drag);
    }

    pub(in crate::timeline) fn finish_point_drag(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut drag) = self.time.automation.drag.take() else {
            return;
        };
        cx.stop_propagation();
        cx.notify();
        if !drag.still_current(self, window, cx) || !drag.geometry.contains(event.position) {
            return;
        }
        drag.update(&self.session, event.position, event.modifiers.alt);
        let param = drag.location.param;
        let edit = match (drag.tool, drag.original, drag.dragged) {
            (Tool::Eraser, Some(point), false) => AutomationEdit::new(
                &self.session,
                param,
                AutomationOp::Remove {
                    pulse: point.pulse(),
                },
            ),
            (Tool::Eraser, _, _) | (_, None, true) => return,
            (_, Some(original), true) => {
                let Some(candidate) = drag.candidate.filter(|candidate| candidate.valid) else {
                    self.error = Some(m::INVALID_AUTOMATION.into());
                    return;
                };
                drag.replace(&self.session, original, candidate.point)
            }
            (_, None, false) if drag.insert => {
                let Some(plot) = self.automation_plot(drag.geometry, param) else {
                    return;
                };
                let Some(point) =
                    insert_candidate(&self.session, drag.geometry, &plot, drag.press, drag.alt)
                else {
                    self.error = Some(m::INVALID_AUTOMATION.into());
                    return;
                };
                self.automation_edit(param, AutomationOp::Insert(point))
            }
            (_, point, false) => {
                self.time.automation.location = Some(AutomationLocation {
                    selected: point.map(|point| point.pulse()),
                    ..drag.location
                });
                return;
            }
        };
        self.edit_automation(edit, window, cx);
    }

    pub(in crate::timeline) fn cancel_point_drag(&mut self) -> bool {
        self.time.automation.drag.take().is_some()
    }

    pub(in crate::timeline) fn point_drag_changed(&self, window: &Window, cx: &App) -> bool {
        self.time
            .automation
            .drag
            .as_ref()
            .is_some_and(|drag| !drag.still_current(self, window, cx))
    }

    pub(super) fn automation_hit(
        &self,
        position: Point<Pixels>,
        window: &Window,
    ) -> Option<(Option<AutomationPoint>, AutomationPoint)> {
        let param = self.time.automation.location?.param;
        let geometry = self.point_geometry(window);
        if !geometry.contains(position) {
            return None;
        }
        let plot = self.automation_plot(geometry, param)?;
        if let Some(hit) = plot.hit(self.automation_points(param), position) {
            return Some((Some(hit), hit));
        }
        insert_candidate(
            &self.session,
            geometry,
            &plot,
            position,
            window.modifiers().alt,
        )
        .map(|candidate| (None, candidate))
    }

    pub(super) fn automation_canvas(&self, axis: &TimeAxis, cx: &App) -> AnyElement {
        let axis = axis.clone();
        let Some(location) = self.time.automation.location else {
            return Empty.into_any_element();
        };
        let param = location.param;
        let Some(track) = self.time.tracks.get(&location.channel) else {
            return Empty.into_any_element();
        };
        let base = self.automation_base(param);
        let parameter = self
            .time
            .automation
            .parameter(&self.session, param)
            .cloned();
        let focus = track.automation_focus.clone();
        let measured = Rc::clone(&self.time.automation.bounds);
        let envelope = self.session.envelope(param).cloned();
        let drag = self.time.automation.drag.as_ref();
        let selected = drag
            .and_then(|drag| drag.original.map(|point| point.pulse()))
            .or(location.selected);
        let candidate = drag.and_then(|drag| drag.candidate);
        let p = palette(cx);
        canvas(
            move |bounds, _, _| measured.set(bounds),
            move |bounds, _, window, _| {
                let parameter = parameter.as_deref();
                let Some(plot) = Plot::new(bounds, &axis, param, parameter, window.rem_size())
                else {
                    return;
                };
                let read = envelope.as_ref().is_some_and(Envelope::enabled);
                if let Some(base) = base.filter(|_| !read) {
                    let y = plot.y(base);
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.left(), y),
                            size(bounds.size.width, plot.unit(1.)),
                        ),
                        p.secondary,
                    ));
                }
                if let Some(envelope) = &envelope {
                    let points = envelope.points();
                    let replacement =
                        candidate
                            .filter(|candidate| candidate.valid)
                            .and_then(|candidate| {
                                let pulse = selected?;
                                let ix = points
                                    .binary_search_by_key(&pulse, AutomationPoint::pulse)
                                    .ok()?;
                                Some((ix, candidate.point))
                            });
                    let selected = replacement.map(|(_, point)| point.pulse()).or(selected);
                    let curve = Curve {
                        points,
                        replacement,
                    };
                    plot.paint_curve(curve, read, selected, p, window);
                    if let Some(candidate) = candidate.filter(|candidate| !candidate.valid) {
                        plot.paint_dot(candidate.point, true, p.danger, p.bg, window);
                    }
                }
                paint_focus(bounds, &focus, p, window);
            },
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }
}

fn snapped_pulse(
    session: &Session,
    viewport: Viewport,
    plot: &Plot<'_>,
    x: Pixels,
    alt: bool,
) -> Option<u64> {
    let tempo = session.tempo();
    let beat = viewport.snap_beat(
        plot.axis.beat_at((x - plot.bounds.left()).into()),
        alt,
        tempo,
    );
    tempo
        .time_at(beat)
        .and_then(|time| tempo.pulse_at(time))
        .ok()
}

fn insert_candidate(
    session: &Session,
    geometry: Geometry,
    plot: &Plot<'_>,
    position: Point<Pixels>,
    alt: bool,
) -> Option<AutomationPoint> {
    Some(AutomationPoint::new(
        snapped_pulse(session, geometry.viewport, plot, position.x, alt)?,
        plot.value_at(position.y),
        Interpolation::Linear,
    ))
}

// The candidate is ordered between its old neighbors. Replacing one point can
// change a partition by at most one, so binary searches stay on the model slice.
#[derive(Clone, Copy)]
struct Curve<'a> {
    points: &'a [AutomationPoint],
    replacement: Option<(usize, AutomationPoint)>,
}

impl Curve<'_> {
    fn at(self, ix: usize) -> AutomationPoint {
        match self.replacement {
            Some((replaced, point)) if ix == replaced => point,
            _ => self.points[ix],
        }
    }

    fn partition(self, before: impl Fn(&AutomationPoint) -> bool) -> usize {
        let index = self.points.partition_point(&before);
        match self.replacement {
            Some((ix, point)) => index + usize::from(before(&point)) - usize::from(ix < index),
            None => index,
        }
    }
}

struct Plot<'a> {
    bounds: Bounds<Pixels>,
    axis: TimeAxis,
    param: Param,
    parameter: Option<&'a PluginParameter>,
    rem: Pixels,
    inset: Pixels,
    height: Pixels,
}

impl<'a> Plot<'a> {
    fn new(
        bounds: Bounds<Pixels>,
        axis: &TimeAxis,
        param: Param,
        parameter: Option<&'a PluginParameter>,
        rem: Pixels,
    ) -> Option<Self> {
        let axis = axis.for_bounds(bounds);
        let inset = unit(VALUE_INSET).to_pixels(rem);
        let height = bounds.size.height - inset * 2.;
        (axis.width > 0. && height > Pixels::ZERO).then_some(Self {
            bounds,
            axis,
            param,
            parameter,
            rem,
            inset,
            height,
        })
    }

    fn unit(&self, value: f32) -> Pixels {
        unit(value).to_pixels(self.rem)
    }

    fn y(&self, value: f32) -> Pixels {
        let (min, max) = self.param.bounds();
        self.bounds.top() + self.inset + self.height * ((max - value) / (max - min))
    }

    fn value_at(&self, y: Pixels) -> f32 {
        let (min, max) = self.param.bounds();
        let fraction = ((y - self.bounds.top() - self.inset) / self.height).clamp(0., 1.);
        let value = max - fraction * (max - min);
        let scale = match self.parameter {
            Some(parameter) if parameter.stepped() => {
                return parameter.normalized(parameter.plain(value));
            }
            Some(_) => 1000.,
            None if self.param.integral() => 1.,
            None => 10.,
        };
        (value * scale).round() / scale
    }

    fn x(&self, pulse: u64) -> f32 {
        self.axis.x(pulse as f64 / MIDI_PPQ as f64)
    }

    fn pulse_at(&self, x: f32) -> f64 {
        self.axis.beat_at(x) * MIDI_PPQ as f64
    }

    fn point_at(&self, sample: AutomationPoint) -> Point<Pixels> {
        point(
            self.bounds.left() + px(self.x(sample.pulse())),
            self.y(sample.value()),
        )
    }

    fn hit(&self, points: &[AutomationPoint], position: Point<Pixels>) -> Option<AutomationPoint> {
        let radius = self.unit(POINT_HIT_RADIUS);
        let r = f32::from(radius);
        let x = f32::from(position.x - self.bounds.left());
        let start = points.partition_point(|point| self.x(point.pulse()) < x - r);
        let mut closest = None;
        let mut distance = r * r;
        for &sample in &points[start..] {
            let center = self.point_at(sample);
            let dx = f32::from(center.x - position.x);
            if dx > r {
                break;
            }
            let dy = f32::from(center.y - position.y);
            let squared = dx * dx + dy * dy;
            if squared < distance || (closest.is_none() && squared <= distance) {
                closest = Some(sample);
                distance = squared;
            }
        }
        closest
    }

    fn paint_curve(
        &self,
        curve: Curve<'_>,
        read: bool,
        selected: Option<u64>,
        p: Palette,
        window: &mut Window,
    ) {
        let width = self.axis.width;
        let first = curve.partition(|point| self.x(point.pulse()) < 0.);
        let end = curve.partition(|point| self.x(point.pulse()) <= width);
        let mut path = PathBuilder::stroke(self.unit(1.5));
        if !read {
            path = path.dash_array(&[self.unit(4.), self.unit(3.)]);
        }
        let at = |x, value| point(self.bounds.left() + px(x), self.y(value));
        let stepped = self.parameter.is_some_and(PluginParameter::stepped);
        // On a time-linear axis a tempo change bends even a straight segment.
        let warped = self.axis.scale() == AxisScale::Time && !self.axis.map().is_constant();
        let mut left = curve.at(first.saturating_sub(1));
        let start = if first > 0 && first < curve.points.len() && !stepped {
            left.interpolate(curve.at(first), self.pulse_at(0.))
        } else {
            left.value()
        };
        path.move_to(at(0., start));
        let mut last_x = self.x(left.pulse()).clamp(0., width);
        let mut last_value = start;
        if last_x > 0. {
            path.line_to(at(last_x, start));
        }
        for ix in first.max(1)..(end + 1).min(curve.points.len()) {
            let right = curve.at(ix);
            let projected = self.x(right.pulse());
            let end_x = projected.min(width);
            if stepped {
                path.line_to(at(end_x, last_value));
            } else if warped || left.interpolation() == Interpolation::Smooth {
                // Clip before sampling so very long offscreen segments cost no more than the viewport.
                let steps = (end_x - last_x).ceil() as usize;
                for step in 1..steps {
                    let x = last_x + (end_x - last_x) * step as f32 / steps as f32;
                    path.line_to(at(x, left.interpolate(right, self.pulse_at(x))));
                }
            }
            last_value = if projected <= width {
                right.value()
            } else if stepped {
                last_value
            } else {
                left.interpolate(right, self.pulse_at(width))
            };
            path.line_to(at(end_x, last_value));
            last_x = end_x;
            left = right;
        }
        if last_x < width {
            path.line_to(at(width, last_value));
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, if read { p.text } else { p.secondary });
        }
        let mut selected_point = None;
        for ix in first..end {
            let point = curve.at(ix);
            if Some(point.pulse()) == selected {
                selected_point = Some(point);
            } else {
                self.paint_dot(
                    point,
                    false,
                    if read { p.text } else { p.secondary },
                    p.bg,
                    window,
                );
            }
        }
        if let Some(point) = selected_point {
            self.paint_dot(point, true, p.accent, p.bg, window);
        }
    }

    fn paint_dot(
        &self,
        sample: AutomationPoint,
        ring: bool,
        ink: Hsla,
        background: Hsla,
        window: &mut Window,
    ) {
        let center = self.point_at(sample);
        let radius = self.unit(if ring { 4.5 } else { 2.5 });
        let bounds = Bounds::new(
            center - point(radius, radius),
            size(radius * 2., radius * 2.),
        );
        if ring {
            window.paint_quad(quad(
                bounds,
                radius,
                background,
                self.unit(1.5),
                ink,
                BorderStyle::Solid,
            ));
        } else {
            window.paint_quad(fill(bounds, ink).corner_radii(radius));
        }
    }
}
