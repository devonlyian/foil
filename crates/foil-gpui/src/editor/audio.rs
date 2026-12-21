use std::{cell::Cell, ops::Range, rc::Rc};

use foil_project::session::{ClipId, Material};
use gpui_kit::{base::A11yDisabledExt as _, component::Disableable as _, prelude::*, *};

use super::{AudioView, MIN_AUDIO_SPAN, navigation_thumb};
use crate::{
    app_assets::StudioIcon,
    arrange::{FoilApp, button, row, toolbar_button, toolbar_icon_button},
    layout::Dock,
    messages::{clip_edit as edit, editor as m},
    theme::{palette, unit},
};

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct AudioNavigationTarget {
    clip: ClipId,
    origin: u64,
    revision: u64,
    window: Size<Pixels>,
    rem: Pixels,
    scale: f32,
    dock: (f32, f32),
}

#[derive(Clone, Copy)]
enum Rail {
    Scroll,
    Zoom,
}

#[derive(Clone, Copy)]
enum ViewChange {
    Scroll(f64),
    Zoom(f64),
    Fraction(Rail, f64),
    Fit,
}

#[derive(Clone, Copy)]
struct AudioRange {
    first: f64,
    length: f64,
    span: f64,
    start: f64,
}

impl AudioRange {
    fn new(full: Range<f64>, visible: Range<f64>) -> Self {
        Self {
            first: visible.start - full.start,
            length: full.end - full.start,
            span: visible.end - visible.start,
            start: full.start,
        }
    }

    fn min_span(self) -> f64 {
        MIN_AUDIO_SPAN.min(self.length)
    }

    fn max_first(self) -> f64 {
        (self.length - self.span).max(0.)
    }

    fn zoom(self, span: f64, cursor: f64) -> (f64, Option<f64>) {
        let span = span.clamp(self.min_span(), self.length);
        let relative = cursor - self.start - self.first;
        let anchor = if (0. ..self.span).contains(&relative) {
            relative / self.span
        } else {
            0.5
        };
        (self.first + (self.span - span) * anchor, Some(span))
    }
}

impl Rail {
    fn fraction(self, range: AudioRange) -> f64 {
        match self {
            Self::Scroll if range.max_first() > 0. => range.first / range.max_first(),
            Self::Zoom if range.length > range.min_span() => {
                (range.length / range.span).log2() / (range.length / range.min_span()).log2()
            }
            _ => 0.,
        }
    }

    fn geometry(self, bounds: Bounds<Pixels>, range: AudioRange, rem: Pixels) -> RailGeometry {
        let visible = match self {
            Self::Scroll => Some(range.span / range.length),
            Self::Zoom => None,
        };
        let (thumb, inset) = navigation_thumb(bounds.size.width, rem, visible);
        RailGeometry {
            left: bounds.left() + inset,
            travel: (bounds.size.width - inset * 2. - thumb).max(Pixels::ZERO),
            thumb,
        }
    }

    fn step(self, direction: f64) -> ViewChange {
        match self {
            Self::Scroll => ViewChange::Scroll(direction / 4.),
            Self::Zoom => ViewChange::Zoom(direction),
        }
    }

    fn key(self, key: &str) -> Option<ViewChange> {
        match key {
            "left" | "down" => Some(self.step(-1.)),
            "right" | "up" => Some(self.step(1.)),
            "home" => Some(ViewChange::Fraction(self, 0.)),
            "end" => Some(ViewChange::Fraction(self, 1.)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
struct RailGeometry {
    left: Pixels,
    travel: Pixels,
    thumb: Pixels,
}

impl RailGeometry {
    fn fraction(self, x: Pixels) -> f64 {
        f64::from((x - self.left - self.thumb / 2.) / self.travel).clamp(0., 1.)
    }
}

#[derive(Clone, Copy)]
struct Grab {
    target: AudioNavigationTarget,
    bounds: Bounds<Pixels>,
    offset: Pixels,
}

#[derive(Default)]
struct RailPointer {
    bounds: Cell<Bounds<Pixels>>,
    grab: Cell<Option<Grab>>,
}

impl FoilApp {
    pub(crate) fn audio_navigation_target(&self, window: &Window) -> Option<AudioNavigationTarget> {
        let layout = self.layout(window);
        if !layout.show_dock || self.panels.dock != Some(Dock::Edit) || self.showing_takes() {
            return None;
        }
        let clip = self.selected_clip()?;
        matches!(clip.material(), Material::Wav(_)).then(|| AudioNavigationTarget {
            clip: clip.id(),
            origin: self.session.origin(),
            revision: self.session.revision(),
            window: window.viewport_size(),
            scale: window.scale_factor(),
            rem: window.rem_size(),
            dock: (layout.dock_width, layout.dock),
        })
    }

    pub(crate) fn audio_navigation_allowed(&self, cx: &App) -> bool {
        self.music_pointer_allowed(cx) && !self.time.gesturing()
    }

    fn set_audio_view(
        &mut self,
        first: f64,
        span: Option<f64>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let clip = self.selected_clip().unwrap();
        let full = clip.beat_range(self.session.tempo());
        let next = AudioView::new(clip.id(), full.end - full.start, first, span);
        if self.audio_view != next {
            self.audio_view = next;
            self.refresh_waveforms(window);
            cx.notify();
        }
    }

    fn change_audio_view(
        &mut self,
        target: AudioNavigationTarget,
        change: ViewChange,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.audio_navigation_allowed(cx)
            || self.audio_navigation_target(window) != Some(target)
        {
            return false;
        }
        let clip = self.selected_clip().unwrap();
        let full = clip.beat_range(self.session.tempo());
        if full.is_empty() {
            return false;
        }
        let range = AudioRange::new(full.clone(), self.audio_view.visible(clip.id(), full));
        let (first, span) = match change {
            ViewChange::Scroll(fraction) => (range.first + range.span * fraction, Some(range.span)),
            ViewChange::Zoom(step) => {
                range.zoom(range.span * 2_f64.powf(-step), self.transport.beat)
            }
            ViewChange::Fraction(Rail::Scroll, fraction) => {
                (range.max_first() * fraction, Some(range.span))
            }
            ViewChange::Fit => (0., None),
            ViewChange::Fraction(Rail::Zoom, fraction) => {
                let min = range.min_span();
                let span = if fraction == 1. {
                    min
                } else {
                    range.length / (range.length / min).powf(fraction)
                };
                range.zoom(span, self.transport.beat)
            }
        };
        self.set_audio_view(first, span, window, cx);
        true
    }

    pub(super) fn audio_navigation(
        &self,
        full: Range<f64>,
        visible: Range<f64>,
        gutter: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let range = AudioRange::new(full, visible);
        let target = self.audio_navigation_target(window).unwrap();
        let allowed = self.audio_navigation_allowed(cx);
        let scroll = self.audio_rail(Rail::Scroll, target, range, allowed, window, cx);
        let zoom_rail = self.audio_rail(Rail::Zoom, target, range, allowed, window, cx);
        let zoom = |id, label: crate::messages::Message, icon, step, enabled: bool| {
            toolbar_icon_button(id, icon, label.text(cx), cx)
                .h_6()
                .disabled(!allowed || !enabled)
                .on_click(cx.listener(move |app, _, window, cx| {
                    app.change_audio_view(target, ViewChange::Zoom(step), window, cx);
                }))
        };
        row()
            .h_6()
            .flex_none()
            .pl(unit(gutter))
            .bg(palette(cx).arrange_strip)
            .child(scroll)
            .child(zoom(
                "audio-edit-zoom-out",
                edit::ZOOM_OUT,
                StudioIcon::ZoomOut,
                -1.,
                range.max_first() > 0.,
            ))
            .child(zoom_rail)
            .child(zoom(
                "audio-edit-zoom-in",
                edit::ZOOM_IN,
                StudioIcon::ZoomIn,
                1.,
                range.span > range.min_span(),
            ))
            .child(
                toolbar_button(button("audio-edit-fit", m::FIT_AUDIO.text(cx)))
                    .h_6()
                    .flex_none()
                    .disabled(!allowed || range.max_first() == 0.)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.change_audio_view(target, ViewChange::Fit, window, cx);
                    })),
            )
            .child(self.editor_waveform_zoom(target, cx))
            .into_any_element()
    }

    fn audio_rail(
        &self,
        rail: Rail,
        target: AudioNavigationTarget,
        range: AudioRange,
        allowed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let fraction = rail.fraction(range);
        let (id, role, label, value, enabled) = match rail {
            Rail::Scroll => (
                "audio-edit-scroll",
                Role::ScrollBar,
                m::AUDIO_SCROLL,
                format!("{:.0}%", 100. * fraction),
                allowed && range.max_first() > 0.,
            ),
            Rail::Zoom => (
                "audio-edit-zoom",
                Role::Slider,
                m::AUDIO_ZOOM,
                format!("{:.1}×", range.length / range.span),
                allowed && range.length > range.min_span(),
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
        let key = Rc::clone(&pointer);
        let focus_on_press = focus.clone();
        let view = cx.weak_entity();
        let step = |direction| {
            let view = view.clone();
            move |_: Option<&gpui_kit::accesskit::ActionData>, window: &mut Window, cx: &mut App| {
                view.update(cx, |app, cx| {
                    app.change_audio_view(target, rail.step(direction), window, cx);
                })
                .ok();
            }
        };
        div()
            .id(id)
            .test_support()
            .role(role)
            .aria_label(label.text(cx))
            .aria_value(value)
            .aria_orientation(Orientation::Horizontal)
            .h_full()
            .map(|d| match rail {
                Rail::Scroll => d.flex_1().min_w_0(),
                Rail::Zoom => d.w(unit(90.)).flex_none(),
            })
            .track_focus(&focus)
            .border_1()
            .border_color(p.arrange_strip)
            .focus_visible(move |d| d.border_color(p.accent))
            .on_key_down(cx.listener(move |app, event: &KeyDownEvent, window, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                if event.keystroke.key == "escape" && key.grab.take().is_some() {
                    cx.stop_propagation();
                } else if enabled
                    && let Some(change) = rail.key(&event.keystroke.key)
                    && app.change_audio_view(target, change, window, cx)
                {
                    cx.stop_propagation();
                }
            }))
            .when(enabled, |d| {
                d.on_a11y_action(AccessibleAction::Increment, step(1.))
                    .on_a11y_action(AccessibleAction::Decrement, step(-1.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |app, event: &MouseDownEvent, window, cx| {
                            if !app.audio_navigation_allowed(cx)
                                || app.audio_navigation_target(window) != Some(target)
                            {
                                return;
                            }
                            focus_on_press.focus(window, cx);
                            let bounds = press.bounds.get();
                            let geometry = rail.geometry(bounds, range, window.rem_size());
                            if geometry.travel <= Pixels::ZERO {
                                return;
                            }
                            let center = geometry.left
                                + geometry.thumb / 2.
                                + geometry.travel * fraction as f32;
                            let offset = event.position.x - center;
                            let on_thumb = offset.abs() <= geometry.thumb / 2.;
                            press.grab.set(Some(Grab {
                                target,
                                bounds,
                                offset: if on_thumb { offset } else { Pixels::ZERO },
                            }));
                            if !on_thumb {
                                let change =
                                    ViewChange::Fraction(rail, geometry.fraction(event.position.x));
                                app.change_audio_view(target, change, window, cx);
                            }
                            window.refresh();
                            cx.stop_propagation();
                        }),
                    )
            })
            .child(
                canvas(
                    move |bounds, _, _| measure.bounds.set(bounds),
                    move |bounds, _, window, _| {
                        let rem = window.rem_size();
                        let geometry = rail.geometry(bounds, range, rem);
                        let bar = |left, width, height, color| {
                            fill(
                                Bounds::new(
                                    point(left, bounds.center().y - height / 2.),
                                    size(width, height),
                                ),
                                color,
                            )
                            .corner_radii(height / 2.)
                        };
                        if matches!(rail, Rail::Zoom) {
                            window.paint_quad(bar(
                                geometry.left,
                                geometry.travel + geometry.thumb,
                                unit(2.).to_pixels(rem),
                                p.arrange_zoom_track,
                            ));
                        }
                        let height = if matches!(rail, Rail::Zoom) { 10. } else { 6. };
                        let color = if enabled && bounds.contains(&window.mouse_position()) {
                            p.secondary
                        } else {
                            p.arrange_scroll_thumb
                        };
                        window.paint_quad(bar(
                            geometry.left + geometry.travel * fraction as f32,
                            geometry.thumb,
                            unit(height).to_pixels(rem),
                            color,
                        ));
                        if pointer.grab.get().is_none() {
                            return;
                        }
                        let drag = Rc::clone(&pointer);
                        let view = view.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase != DispatchPhase::Capture {
                                return;
                            }
                            let Some(grab) = drag.grab.get() else { return };
                            if event.pressed_button != Some(MouseButton::Left)
                                || grab.target != target
                                || grab.bounds != bounds
                                || geometry.travel <= Pixels::ZERO
                            {
                                drag.grab.set(None);
                                return;
                            }
                            let change = ViewChange::Fraction(
                                rail,
                                geometry.fraction(event.position.x - grab.offset),
                            );
                            let applied = view.update(cx, |app, cx| {
                                app.change_audio_view(grab.target, change, window, cx)
                            });
                            if !matches!(applied, Ok(true)) {
                                drag.grab.set(None);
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
}
