use std::ops::Range;

use foil_project::{
    session::{
        Clip, ClipId, Command, EditError, Session,
        editing::{ClipEdit, Operation},
    },
    time::{TICKS_PER_SECOND, Time},
};
use gpui_kit::{component::Disableable as _, prelude::*, *};

use crate::{
    arrange::{FoilApp, button, column, row},
    messages::{Locale, Message, adjustment as m},
    theme::{MONO, Palette, palette, unit},
    timeline::TimeAxis,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FadeTarget {
    In(ClipId),
    Out(ClipId),
    Crossfade(ClipId, ClipId),
}

pub(crate) fn milliseconds(time: Time) -> f64 {
    time.seconds() * 1_000.
}

impl FadeTarget {
    fn label(self) -> Message {
        match self {
            Self::In(_) => m::FADE_IN,
            Self::Out(_) => m::FADE_OUT,
            Self::Crossfade(..) => m::CROSSFADE,
        }
    }

    pub(crate) fn caption(self, session: &Session, cx: &App) -> Option<String> {
        let label = self.label().text(cx);
        Some(match self {
            Self::In(id) | Self::Out(id) => m::parameter(session.clip(id)?.name(), label),
            Self::Crossfade(left, right) => format!(
                "{label} · {} / {}",
                session.clip(left)?.name(),
                session.clip(right)?.name()
            ),
        })
    }

    pub(crate) fn value(self, session: &Session) -> Result<(Time, Time), EditError> {
        let id = match self {
            Self::In(id) | Self::Out(id) => id,
            Self::Crossfade(left, right) => {
                let value = session
                    .crossfades()
                    .binary_search_by_key(&(left, right), |fade| (fade.left, fade.right))
                    .ok()
                    .map_or(Time::ZERO, |ix| session.crossfades()[ix].duration());
                return session
                    .crossfade_limit(left, right)
                    .map(|maximum| (value, maximum));
            }
        };
        let clip = session.clip(id).ok_or(EditError::Invalid)?;
        let (a, b) = clip.fades().ok_or(EditError::FadeBounds)?;
        let range = clip.time_range().expect("WAV has a time range");
        let (value, other) = if matches!(self, Self::In(_)) {
            (a, b)
        } else {
            (b, a)
        };
        let len = range.end.ticks() - range.start.ticks();
        let opposite_blend = match self {
            Self::In(_) => session
                .crossfades()
                .binary_search_by_key(&id, |fade| fade.left)
                .ok()
                .map_or(0, |ix| session.crossfades()[ix].before_ticks),
            Self::Out(_) => session
                .crossfades()
                .iter()
                .find(|fade| fade.right == id)
                .map_or(0, |fade| fade.after_ticks),
            Self::Crossfade(..) => unreachable!(),
        };
        Ok((
            value,
            Time::from_ticks(len - other.ticks().max(opposite_blend)),
        ))
    }

    fn operation(self, session: &Session, time: Time) -> Option<Operation> {
        let (clip, fade_in, fade_out) = match self {
            Self::In(clip) => (clip, time, session.clip(clip)?.fades()?.1),
            Self::Out(clip) => (clip, session.clip(clip)?.fades()?.0, time),
            Self::Crossfade(left, right) => {
                return Some(Operation::SetCrossfade {
                    left,
                    right,
                    duration: time,
                });
            }
        };
        Some(Operation::SetFades {
            clip,
            fade_in,
            fade_out,
        })
    }

    pub(crate) fn check(
        self,
        session: &Session,
        revision: u64,
        input: &str,
    ) -> Result<(Command, Vec<ClipId>), EditError> {
        if session.revision() != revision {
            return Err(EditError::StaleClipEdit);
        }
        let ms = input
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|ms| ms.is_finite() && *ms >= 0.)
            .ok_or(EditError::Invalid)?;
        let ticks = (ms * (TICKS_PER_SECOND as f64 / 1_000.))
            .round()
            .min(u64::MAX as f64) as u64;
        let edit = self
            .edit(session, Time::from_ticks(ticks))
            .ok_or(EditError::Invalid)?;
        let preview = session.preview_clips(&edit)?;
        Ok((Command::EditClips(edit), preview.fade_changes().to_vec()))
    }

    fn edit(self, session: &Session, time: Time) -> Option<ClipEdit> {
        Some(ClipEdit::new(session, self.operation(session, time)?))
    }

    fn competes(self, session: &Session) -> bool {
        match self {
            Self::In(id) => session.crossfades().iter().any(|fade| fade.right == id),
            Self::Out(id) => session
                .crossfades()
                .binary_search_by_key(&id, |fade| fade.left)
                .is_ok(),
            Self::Crossfade(left, right) => {
                session
                    .clip(left)
                    .and_then(|clip| clip.fades())
                    .is_some_and(|(_, b)| b != Time::ZERO)
                    || session
                        .clip(right)
                        .and_then(|clip| clip.fades())
                        .is_some_and(|(a, _)| a != Time::ZERO)
            }
        }
    }
}

pub(crate) struct FadeDrag {
    target: FadeTarget,
    origin: u64,
    revision: u64,
    x: Pixels,
    /// The axis the drag started on, with the fade end's position on it.
    axis: TimeAxis,
    end_x: f32,
    pixels_per_unit: f32,
    original: Time,
    maximum: Time,
    value: Time,
    moved: bool,
}

/// Song ticks under `x` on `axis`; before the song start reads as the start.
fn ticks_at(axis: &TimeAxis, x: f32) -> u64 {
    axis.map()
        .time_at(axis.beat_at(x).max(0.))
        .map_or(u64::MAX, Time::ticks)
}

/// Song ticks the fade end at `end_x` travels when it moves `delta` along `axis`.
/// Measured at the end itself: the handle is grabbed beside it, where the tempo may differ.
fn end_travel(axis: &TimeAxis, end_x: f32, delta: f32) -> f64 {
    ticks_at(axis, end_x + delta) as f64 - ticks_at(axis, end_x) as f64
}

fn crossfade_targets(session: &Session, clip: &Clip) -> [Option<FadeTarget>; 2] {
    let Some(time) = clip.time_range() else {
        return [None, None];
    };
    let mut targets = [None, None];
    for peer in session.clips() {
        if peer.channel() != clip.channel() {
            continue;
        }
        let Some(peer_time) = peer.time_range() else {
            continue;
        };
        if peer_time.end == time.start {
            targets[0] = Some(FadeTarget::Crossfade(peer.id(), clip.id()));
        } else if peer_time.start == time.end {
            targets[1] = Some(FadeTarget::Crossfade(clip.id(), peer.id()));
        }
        if targets[0].is_some() && targets[1].is_some() {
            break;
        }
    }
    targets
}

impl FoilApp {
    fn preview_fade(&self, target: FadeTarget, value: Time) -> Time {
        self.adjustments
            .fade_drag
            .as_ref()
            .filter(|drag| drag.target == target)
            .map_or(value, |drag| drag.value)
    }

    fn nudge_fade(
        &mut self,
        target: FadeTarget,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keys = &event.keystroke;
        let mut modifiers = keys.modifiers;
        modifiers.shift = false;
        if modifiers.modified()
            || self.adjustments.editing()
            || self.recording_busy()
            || self.replacing()
        {
            return;
        }
        let Ok((value, maximum)) = target.value(&self.session) else {
            return;
        };
        let step = TICKS_PER_SECOND / if keys.modifiers.shift { 10_000 } else { 1_000 };
        let time = match keys.key.as_str() {
            "left" | "down" => Time::from_ticks(value.ticks().saturating_sub(step)),
            "right" | "up" => Time::from_ticks(value.ticks().saturating_add(step)).min(maximum),
            "home" => Time::ZERO,
            "end" => maximum,
            _ => return,
        };
        if time != value {
            if time != Time::ZERO && target.competes(&self.session) {
                self.open_fade_numeric(target, time, window, cx);
            } else if let Some(edit) = target.edit(&self.session, time) {
                self.execute(Command::EditClips(edit), window, cx);
            }
        }
        cx.stop_propagation();
    }

    pub(crate) fn fade_properties(
        &self,
        clip: &Clip,
        view: &WeakEntity<Self>,
        cx: &App,
    ) -> Option<AnyElement> {
        let (a, b) = clip.fades()?;
        let id = clip.id();
        let controls = [(FadeTarget::In(id), a), (FadeTarget::Out(id), b)];
        let p = palette(cx);
        let value_row = |target: FadeTarget, time: Time, label: String| {
            let view_click = view.clone();
            let view_key = view.clone();
            let display = format!("{:.3} ms", milliseconds(self.preview_fade(target, time)));
            let caption = target
                .caption(&self.session, cx)
                .unwrap_or_else(|| label.clone());
            let accessible = m::edit(Locale::get(cx), &caption, &display);
            row()
                .justify_between()
                .gap_1()
                .child(div().min_w_0().text_color(p.secondary).child(label))
                .child(
                    div()
                        .flex_none()
                        .capture_key_down(move |event, w, cx| {
                            view_key
                                .update(cx, |app, cx| app.nudge_fade(target, event, w, cx))
                                .ok();
                        })
                        .child(
                            button(format!("fade-value-{target:?}"), display)
                                .outline()
                                .font_family(MONO)
                                .disabled(self.recording_busy())
                                .accessibility_label(accessible.clone())
                                .tooltip(accessible)
                                .on_click(move |_, w, cx| {
                                    view_click
                                        .update(cx, |app, cx| {
                                            app.open_fade_numeric(target, time, w, cx)
                                        })
                                        .ok();
                                }),
                        ),
                )
        };
        Some(
            column()
                .gap_1()
                .children(controls.map(|(target, time)| {
                    value_row(target, time, target.label().text(cx).to_owned())
                }))
                .children(
                    crossfade_targets(&self.session, clip)
                        .into_iter()
                        .flatten()
                        .filter_map(|target| {
                            let FadeTarget::Crossfade(left, right) = target else {
                                return None;
                            };
                            let peer = self.session.clip(if left == id { right } else { left })?;
                            let (time, _maximum) = target.value(&self.session).ok()?;
                            Some(value_row(
                                target,
                                time,
                                m::parameter(m::CROSSFADE.text(cx), peer.name()),
                            ))
                        }),
                )
                .into_any_element(),
        )
    }

    fn start_fade_drag(
        &mut self,
        target: FadeTarget,
        axis: TimeAxis,
        end_x: f32,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.music_pointer_allowed(cx) || self.time.gesturing() {
            return;
        }
        let Ok((original, maximum)) = target.value(&self.session) else {
            return;
        };
        if event.click_count == 2 {
            if let Some(edit) = target.edit(&self.session, Time::ZERO) {
                self.execute(Command::EditClips(edit), window, cx);
            }
        } else {
            self.adjustments.fade_drag = Some(FadeDrag {
                target,
                origin: self.session.origin(),
                revision: self.session.revision(),
                x: event.position.x,
                axis,
                end_x,
                pixels_per_unit: f32::from(unit(1.).to_pixels(window.rem_size())),
                original,
                maximum,
                value: original,
                moved: false,
            });
            cx.notify();
        }
    }

    fn update_fade_drag(&mut self, x: Pixels, window: &Window, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.adjustments.fade_drag.as_mut() else {
            return false;
        };
        if drag.revision != self.session.revision()
            || drag.origin != self.session.origin()
            || !window.is_window_active()
        {
            self.adjustments.fade_drag = None;
            cx.notify();
            return false;
        }
        let delta = x - drag.x;
        drag.moved |= delta.abs() >= unit(3.).to_pixels(window.rem_size());
        if drag.moved {
            let direction = if matches!(drag.target, FadeTarget::Out(_)) {
                -1.
            } else {
                1.
            };
            let moved = end_travel(
                &drag.axis,
                drag.end_x,
                f32::from(delta) / drag.pixels_per_unit,
            );
            let ticks = (drag.original.ticks() as f64 + direction * moved)
                .round()
                .clamp(0., drag.maximum.ticks() as f64) as u64;
            let value = Time::from_ticks(ticks);
            if value != drag.value {
                drag.value = value;
                cx.notify();
            }
        }
        true
    }
}

impl FoilApp {
    pub(crate) fn fade_events(&self, cx: &Context<Self>) -> Option<AnyElement> {
        self.adjustments.fade_drag.as_ref()?;
        let view = cx.weak_entity();
        Some(
            canvas(
                |_, _, _| (),
                move |_, _, window, _| monitor_drag(window, view.clone()),
            )
            .absolute()
            .inset_0()
            .into_any_element(),
        )
    }
}

fn monitor_drag(window: &mut Window, view: WeakEntity<FoilApp>) {
    let moving = view.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, w, cx| {
        if phase == DispatchPhase::Capture {
            moving
                .update(cx, |app, cx| {
                    if event.pressed_button == Some(MouseButton::Left) {
                        app.update_fade_drag(event.position.x, w, cx);
                    } else if app.adjustments.fade_drag.take().is_some() {
                        cx.notify();
                    }
                })
                .ok();
        }
    });
    window.on_mouse_event(move |event: &MouseUpEvent, phase, w, cx| {
        if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
            view.update(cx, |app, cx| {
                if !app.update_fade_drag(event.position.x, w, cx) {
                    return;
                }
                let Some(drag) = app.adjustments.fade_drag.take() else {
                    return;
                };
                if drag.moved
                    && drag.value != drag.original
                    && let Some(edit) = drag.target.edit(&app.session, drag.value)
                {
                    app.execute(Command::EditClips(edit), w, cx);
                }
                cx.notify();
                cx.stop_propagation();
            })
            .ok();
        }
    });
}

#[derive(Clone, Copy)]
enum Curve {
    Linear(bool),
    EqualPower(bool),
}

struct CurveSpan {
    time: Range<Time>,
    curve: Curve,
}

impl FoilApp {
    fn fade_curves(&self, clip: &Clip, time: &Range<Time>) -> [Option<CurveSpan>; 4] {
        let Some((fade_in, fade_out)) = clip.fades() else {
            return [None, None, None, None];
        };
        let start = time.start.ticks();
        let end = time.end.ticks();
        let fade_in = self
            .preview_fade(FadeTarget::In(clip.id()), fade_in)
            .ticks();
        let fade_out = self
            .preview_fade(FadeTarget::Out(clip.id()), fade_out)
            .ticks();
        let fade = |a, b, increase| {
            (a != b).then(|| CurveSpan {
                time: Time::from_ticks(a)..Time::from_ticks(b),
                curve: Curve::Linear(increase),
            })
        };
        let cross = |incoming| {
            let fade = if incoming {
                if fade_in != 0 {
                    return None;
                }
                self.session
                    .crossfades()
                    .iter()
                    .find(|fade| fade.right == clip.id())?
            } else {
                if fade_out != 0 {
                    return None;
                }
                let ix = self
                    .session
                    .crossfades()
                    .binary_search_by_key(&clip.id(), |fade| fade.left)
                    .ok()?;
                &self.session.crossfades()[ix]
            };
            let boundary = if incoming { start } else { end };
            Some(CurveSpan {
                time: Time::from_ticks(boundary - fade.before_ticks)
                    ..Time::from_ticks(boundary + fade.after_ticks),
                curve: Curve::EqualPower(incoming),
            })
        };
        [
            fade(start, start + fade_in, true),
            fade(end - fade_out, end, false),
            cross(true),
            cross(false),
        ]
    }

    pub(crate) fn paint_clip_fades(
        &self,
        clip: &Clip,
        axis: &TimeAxis,
        bounds: Bounds<Pixels>,
        p: Palette,
        window: &mut Window,
    ) {
        let Some(time) = clip.time_range() else {
            return;
        };
        let visible = axis.first()..axis.last();
        if bounds.size.width <= Pixels::ZERO || visible.is_empty() {
            return;
        }
        let local = axis.for_bounds(bounds);
        let map = local.map();
        let x = |beat| bounds.left() + px(local.x(beat));
        let pixel = px(1. / window.scale_factor());
        for span in self.fade_curves(clip, &time).into_iter().flatten() {
            let beats = map.beat_at(span.time.start)..map.beat_at(span.time.end);
            let first = beats.start.max(visible.start);
            let end = beats.end.min(visible.end);
            if first >= end {
                continue;
            }
            let left = x(first);
            let right = x(end);
            if matches!(span.curve, Curve::EqualPower(_)) {
                window.paint_quad(fill(
                    Bounds::new(
                        point(left, bounds.top()),
                        size(right - left, bounds.size.height),
                    ),
                    p.selected.opacity(0.6),
                ));
            }
            let height = bounds.size.height * 0.48;
            let mut path = PathBuilder::stroke(pixel);
            let constant = map.is_constant();
            // Gains follow elapsed time, which bends a line across tempo changes.
            let steps = if constant && matches!(span.curve, Curve::Linear(_)) {
                1
            } else {
                16
            };
            for i in 0..=steps {
                let fraction = i as f64 / steps as f64;
                let beat = first + (end - first) * fraction;
                let phase = if constant {
                    (beat - beats.start) / (beats.end - beats.start)
                } else {
                    let at = map.time_at(beat).unwrap_or(span.time.start);
                    (at.ticks() as f64 - span.time.start.ticks() as f64)
                        / (span.time.end.ticks() - span.time.start.ticks()) as f64
                }
                .clamp(0., 1.);
                let weight = match span.curve {
                    Curve::Linear(true) => phase,
                    Curve::Linear(false) => 1. - phase,
                    Curve::EqualPower(true) => (phase * std::f64::consts::FRAC_PI_2).sin(),
                    Curve::EqualPower(false) => (phase * std::f64::consts::FRAC_PI_2).cos(),
                } as f32;
                let point = point(x(beat), bounds.center().y - height * weight);
                if i == 0 {
                    path.move_to(point);
                } else {
                    path.line_to(point);
                }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, p.text);
            }
        }
    }

    pub(crate) fn fade_plot(
        &self,
        clip: &std::sync::Arc<Clip>,
        axis: TimeAxis,
        view: &WeakEntity<Self>,
        p: Palette,
    ) -> impl IntoElement {
        let clip = clip.clone();
        let view = view.clone();
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                if let Some(view) = view.upgrade() {
                    view.read(cx)
                        .paint_clip_fades(&clip, &axis, bounds, p, window);
                }
            },
        )
        .absolute()
        .inset_0()
    }

    pub(crate) fn fade_handles(
        &self,
        clip: &Clip,
        axis: &TimeAxis,
        trim_insets: [f32; 2],
        view: &WeakEntity<Self>,
        cx: &App,
    ) -> Option<AnyElement> {
        let (fade_in, fade_out) = clip.fades()?;
        let time = clip.time_range()?;
        let id = clip.id();
        let p = palette(cx);
        let beats = axis.map();
        let width = axis.width();
        let visible = axis.first()..axis.last();
        // `first + span` can land an ulp short of a clip edge.
        let shown = |at: f64| at > visible.start - 1e-9 && at < visible.end + 1e-9;
        let [left, right] = trim_insets;
        let end = width - right;
        // The edge strip still owns trimming. Keep both fade targets in the
        // clip body, or leave the controls to Edit and the Inspector at this zoom.
        const HIT_WIDTH: f32 = 24.;
        if end - left < 2. * HIT_WIDTH || visible.is_empty() {
            return None;
        }
        let middle = f32::midpoint(left, end);
        // Keep the join control reachable when the Inspector is folded.
        let cross_buttons = crossfade_targets(&self.session, clip)
            .into_iter()
            .zip([time.start, time.end])
            .enumerate()
            .filter_map(|(edge, (target, boundary))| {
                let target = target?;
                let at = beats.beat_at(boundary);
                if !shown(at) {
                    return None;
                }
                let (value, _) = target.value(&self.session).ok()?;
                let caption = target.caption(&self.session, cx)?;
                let label = m::edit(
                    Locale::get(cx),
                    &caption,
                    &format!("{:.3} ms", milliseconds(value)),
                );
                let view = view.clone();
                Some(
                    div()
                        .absolute()
                        .top_0()
                        .when(edge == 0, |d| d.left(unit(left)))
                        .when(edge == 1, |d| d.right(unit(right)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            button(format!("fade-cross-{edge}-{target:?}"), "⋈")
                                .outline()
                                .w_6()
                                .h_6()
                                .disabled(self.recording_busy())
                                .accessibility_label(label.clone())
                                .tooltip(label)
                                .on_click(move |_, w, cx| {
                                    view.update(cx, |app, cx| {
                                        app.open_fade_numeric(target, value, w, cx)
                                    })
                                    .ok();
                                }),
                        ),
                )
            });
        let dragging = self.adjustments.fade_drag.as_ref().filter(|drag| matches!(drag.target, FadeTarget::In(clip) | FadeTarget::Out(clip) if clip == id));
        Some(
            div()
                .absolute()
                .inset_0()
                .children(
                    [
                        (FadeTarget::In(id), fade_in, time.start, "╱"),
                        (FadeTarget::Out(id), fade_out, time.end, "╲"),
                    ]
                    .into_iter()
                    .filter_map(|(target, value, boundary, glyph)| {
                        let at = beats.beat_at(boundary);
                        if !shown(at) {
                            return None;
                        }
                        let proposed = self.preview_fade(target, value);
                        let pivot = if matches!(target, FadeTarget::In(_)) {
                            boundary.ticks() + proposed.ticks()
                        } else {
                            boundary.ticks() - proposed.ticks()
                        };
                        let end_x = axis.x(beats.beat_at(Time::from_ticks(pivot)));
                        // Keep both 24-unit targets available even if the fade endpoints meet.
                        let x = end_x - HIT_WIDTH / 2.;
                        let x = if matches!(target, FadeTarget::In(_)) {
                            x.clamp(left, middle - HIT_WIDTH)
                        } else {
                            x.clamp(middle, end - HIT_WIDTH)
                        };
                        let pointer = view.clone();
                        let keyboard = view.clone();
                        let arrows = view.clone();
                        let drag_axis = axis.clone();
                        let label = m::edit(
                            Locale::get(cx),
                            &target.caption(&self.session, cx)?,
                            &format!("{:.3} ms", milliseconds(proposed)),
                        );
                        Some(
                            div()
                                .absolute()
                                .left(unit(x))
                                .bottom_0()
                                .w_6()
                                .h_6()
                                .on_mouse_down(MouseButton::Left, move |event, w, cx| {
                                    pointer
                                        .update(cx, |app, cx| {
                                            app.start_fade_drag(
                                                target,
                                                drag_axis.clone(),
                                                end_x,
                                                event,
                                                w,
                                                cx,
                                            )
                                        })
                                        .ok();
                                    cx.stop_propagation();
                                })
                                .capture_key_down(move |event, w, cx| {
                                    arrows
                                        .update(cx, |app, cx| app.nudge_fade(target, event, w, cx))
                                        .ok();
                                })
                                .child(
                                    button(format!("fade-handle-{target:?}"), glyph)
                                        .outline()
                                        .h_6()
                                        .w_6()
                                        .disabled(self.recording_busy())
                                        .accessibility_label(label.clone())
                                        .tooltip(label)
                                        .cursor(CursorStyle::ResizeLeftRight)
                                        .on_click(move |event, w, cx| {
                                            if !matches!(event, ClickEvent::Mouse(_)) {
                                                keyboard
                                                    .update(cx, |app, cx| {
                                                        app.open_fade_numeric(target, value, w, cx)
                                                    })
                                                    .ok();
                                            }
                                        }),
                                ),
                        )
                    }),
                )
                .children(cross_buttons)
                .when_some(dragging, |layer, drag| {
                    layer.when(drag.moved, |layer| {
                        layer.child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .px_1()
                                .bg(p.panel)
                                .text_color(p.text)
                                .child(format!("{:.3} ms", milliseconds(drag.value)))
                                .when(
                                    drag.target.competes(&self.session) && drag.value != Time::ZERO,
                                    |hint| hint.child(m::FADE_REMOVAL.text(cx)),
                                ),
                        )
                    })
                })
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use foil_project::time::{TempoMap, TempoPoint, TempoRate, Transition};

    use super::{TICKS_PER_SECOND, TimeAxis, end_travel};
    use crate::timeline::AxisScale;

    #[test]
    fn tempo_map_review_fade_drag_measures_travel_at_the_fade_end() {
        let point =
            |p, bpm| TempoPoint::new(p, TempoRate::from_bpm(bpm).unwrap(), Transition::Hold);
        let map = TempoMap::new(
            vec![point(0, 120.), point(7_680, 60.)],
            TempoMap::audio().meters().to_vec(),
        )
        .unwrap();
        // 100 units per quarter; the tempo halves at x = 800.
        let axis = TimeAxis::new(0., 16., 1_600., &map, AxisScale::Beats);
        let second = TICKS_PER_SECOND as f64;
        assert_eq!(end_travel(&axis, 600., 100.), 0.5 * second);
        assert_eq!(end_travel(&axis, 750., 100.), 0.75 * second);
        assert_eq!(end_travel(&axis, 750., 0.), 0.);
    }
}
