use gpui_kit::base::A11yDisabledExt as _;
use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    popover::Popover,
    scroll::ScrollbarMode,
    slider::Slider,
};

use super::*;
use crate::{
    app_assets::StudioIcon,
    clip_edit::SetLaneHeight,
    editor::AudioNavigationTarget,
    messages::{Locale, clip_edit as edit_copy},
    theme::BODY_SIZE,
};
use foil_project::{history::Switch, session::DeviceId, time::TempoMap};

const ARROW_WIDTH: f32 = 22.;
const ZOOM_WIDTH: f32 = 102.;
const TRACK_SIZE_WIDTH: f32 = 72.;
const TRACK_SLIDER_BUTTON_WIDTH: f32 = 18.;
const GLOBAL_SWITCH_WIDTH: f32 = 48.;
const LANE_ARROW_HEIGHT: f32 = 14.;
const LANE_THUMB_WIDTH: f32 = 5.;
/// Studio Pro's Data Zoom: waveform display gain steps, about ×1 to ×8.
const WAVEFORM_ZOOM_DB: [f32; 7] = [0., 3.5, 6., 9.5, 12., 15.5, 18.];
/// Vertical drag distance per waveform zoom step.
const WAVEFORM_ZOOM_STEP: f32 = 12.;
const MIN_SCROLL_THUMB_WIDTH: f32 = 30.;

/// Signed quarters of a one-bar pan from `first`. The left edge keeps its fraction of the
/// bar, so panning back returns to the same place across signature changes.
pub(super) fn bar_pan_delta(map: &TempoMap, first: f64, later: bool) -> f64 {
    let ppq = MIDI_PPQ as f64;
    let pulse = first.max(0.) * ppq;
    // A bar line reached through floating point may sit a hair before its pulse.
    let bar = map.position((pulse + 1e-6) as u64).bar();
    let start_of = |bar| {
        let start = map.bar_start(bar).ok()?;
        Some((start as f64, map.meter_at(start).bar_pulses() as f64))
    };
    let target = if later {
        bar.checked_add(1)
    } else {
        bar.checked_sub(1).filter(|bar| *bar > 0)
    };
    let (Some((start, length)), Some((target_start, target_length))) =
        (start_of(bar), target.and_then(start_of))
    else {
        // Nothing lies before the first bar; the viewport stops at the song start.
        return if later { 0. } else { -first };
    };
    (target_start + (pulse - start) / length * target_length - pulse) / ppq
}

#[derive(Clone, Copy)]
enum Control {
    Scroll,
    Zoom,
}

struct Rail {
    start: Pixels,
    end: Pixels,
    center: Pixels,
    thumb_width: Pixels,
}

impl Rail {
    fn fraction(&self, center: Pixels) -> f64 {
        if self.start < self.end {
            f64::from(((center - self.start) / (self.end - self.start)).clamp(0., 1.))
        } else {
            0.
        }
    }
}

impl Control {
    fn rail(self, view: Viewport, bounds: Bounds<Pixels>, rem: Pixels) -> Rail {
        let width = bounds.size.width;
        let (start, end, fraction, thumb_width) = match self {
            Self::Scroll => {
                let extent = view.pan_end();
                let maximum = extent - view.span;
                let minimum_thumb = unit(MIN_SCROLL_THUMB_WIDTH).to_pixels(rem).min(width / 2.);
                // An empty song has no horizontal range; keep only an inactive thumb.
                let (thumb_width, fraction) = if maximum > 0. {
                    (
                        (width * (view.span / extent) as f32).max(minimum_thumb),
                        view.first / maximum,
                    )
                } else {
                    (minimum_thumb, 0.)
                };
                (
                    bounds.left() + thumb_width / 2.,
                    bounds.right() - thumb_width / 2.,
                    fraction,
                    thumb_width,
                )
            }
            Self::Zoom => (
                bounds.left() + unit(5.).to_pixels(rem),
                bounds.right() - unit(8.).to_pixels(rem),
                (ZOOM_MAX / view.span).log2() / (ZOOM_MAX / ZOOM_MIN).log2(),
                unit(4.).to_pixels(rem),
            ),
        };
        Rail {
            start,
            end,
            center: start + (end - start) * fraction as f32,
            thumb_width,
        }
    }

    fn enabled(self, app: &FoilApp, window: &Window, cx: &App) -> bool {
        match self {
            Self::Scroll => app.time.viewport.pan_end() > app.time.viewport.span,
            Self::Zoom => app.clip_pointer_allowed(window, cx),
        }
    }

    fn set_fraction(
        self,
        app: &mut FoilApp,
        fraction: f64,
        window: &Window,
        cx: &mut Context<FoilApp>,
    ) {
        let view = app.time.viewport;
        match self {
            Self::Scroll => app.pan_timeline(
                fraction * (view.pan_end() - view.span) - view.first,
                window,
                cx,
            ),
            Self::Zoom => {
                app.zoom_timeline_to(ZOOM_MAX * (ZOOM_MIN / ZOOM_MAX).powf(fraction), window, cx)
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
        let direction: f64 = match key {
            "right" | "up" | "pageup" => 1.,
            "left" | "down" | "pagedown" => -1.,
            "home" | "end" => {
                self.set_fraction(app, if key == "end" { 1. } else { 0. }, window, cx);
                return true;
            }
            _ => return false,
        };
        let page = matches!(key, "pageup" | "pagedown");
        match self {
            Self::Scroll => {
                let delta = match key {
                    "pageup" => -app.time.viewport.span,
                    "pagedown" => app.time.viewport.span,
                    _ => {
                        bar_pan_delta(app.session.tempo(), app.time.viewport.first, direction > 0.)
                    }
                };
                app.pan_timeline(delta, window, cx);
            }
            Self::Zoom if page => {
                app.zoom_timeline_to(
                    app.time.viewport.span * 2_f64.powf(-direction * 2.),
                    window,
                    cx,
                );
            }
            Self::Zoom => app.zoom_timeline(direction as i32, window, cx),
        }
        true
    }
}

struct Track {
    focus: FocusHandle,
    bounds: Rc<Cell<Bounds<Pixels>>>,
}

struct Grab {
    control: Control,
    bounds: Bounds<Pixels>,
    offset: Pixels,
    last_x: Pixels,
}

struct WaveformGrab {
    start_y: Pixels,
    start_index: usize,
    editor: Option<AudioNavigationTarget>,
}

pub(super) struct ArrangeStrip {
    height_menu: FocusHandle,
    scroll: Track,
    zoom: Track,
    grab: Option<Grab>,
    waveform_focus: FocusHandle,
    editor_waveform_focus: FocusHandle,
    editor_ruler_focus: FocusHandle,
    waveform_zoom: usize,
    waveform_grab: Option<WaveformGrab>,
    released_mutes: Vec<ChannelId>,
    released_solos: Vec<ChannelId>,
    suspended_inserts: Vec<(ChannelId, DeviceId)>,
}

impl ArrangeStrip {
    pub(super) fn new(cx: &mut App) -> Self {
        let track = || Track {
            focus: cx.focus_handle().tab_stop(true),
            bounds: Rc::default(),
        };
        Self {
            height_menu: cx.focus_handle().tab_stop(true),
            scroll: track(),
            zoom: track(),
            grab: None,
            waveform_focus: cx.focus_handle().tab_stop(true),
            editor_waveform_focus: cx.focus_handle().tab_stop(true),
            editor_ruler_focus: cx.focus_handle().tab_stop(true),
            waveform_zoom: 0,
            waveform_grab: None,
            released_mutes: Vec::new(),
            released_solos: Vec::new(),
            suspended_inserts: Vec::new(),
        }
    }

    pub(super) fn waveform_zoom_db(&self) -> f32 {
        WAVEFORM_ZOOM_DB[self.waveform_zoom]
    }

    fn track(&self, control: Control) -> &Track {
        match control {
            Control::Scroll => &self.scroll,
            Control::Zoom => &self.zoom,
        }
    }
}

impl FoilApp {
    pub(super) fn arrange_add_track(&self, cx: &mut Context<Self>) -> Button {
        let p = palette(cx);
        let label = rec::ADD_TRACK.text(cx);
        strip_button("add-audio-track", p.toolbar_icon, p, cx)
            .w_7()
            .h_6()
            .child(StudioIcon::AddTrack.icon().size(unit(16.)))
            .tooltip(label)
            .accessibility_label(label)
            .disabled(self.recording_busy())
            .on_click(cx.listener(|app, _, w, cx| app.add_audio_track(w, cx)))
    }

    pub(super) fn arrange_strip(
        &self,
        l: Layout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = palette(cx);
        let view = self.time.viewport;
        let arrow = |later: bool, cx: &Context<Self>| {
            let (id, icon, label, enabled) = if later {
                (
                    "timeline-scroll-right",
                    StudioIcon::ScrollRight,
                    m::PAN_LATER,
                    view.first + view.span < view.pan_end(),
                )
            } else {
                (
                    "timeline-scroll-left",
                    StudioIcon::ScrollLeft,
                    m::PAN_EARLIER,
                    view.first > 0.,
                )
            };
            let delta = bar_pan_delta(self.session.tempo(), view.first, later);
            let label = label.text(cx);
            strip_button(id, p.toolbar_caret, p, cx)
                .w(unit(ARROW_WIDTH))
                .child(icon.icon().size(unit(10.)))
                .tooltip(label)
                .accessibility_label(label)
                .disabled(!enabled)
                .on_click(cx.listener(move |app, _, w, cx| app.pan_timeline(delta, w, cx)))
        };
        row()
            .id("arrange-strip")
            .test_support()
            .w_full()
            .h(unit(ARRANGE_STRIP_HEIGHT))
            .flex_none()
            .items_stretch()
            .bg(p.arrange_strip)
            .child(
                row()
                    .w(unit(l.header))
                    .flex_none()
                    .border_r_1()
                    .border_color(p.gutter_edge)
                    .child(self.global_switch(false, cx))
                    .child(self.global_switch(true, cx))
                    .child(self.inserts_switch(cx))
                    .child(div().flex_1().min_w_0())
                    .when_some(self.clip_edit.as_ref(), |r, editing| {
                        r.child(self.track_height_menu(l, cx))
                            .child(self.track_height_slider(editing, cx))
                    }),
            )
            .child(arrow(false, cx))
            .child(self.arrange_range(Control::Scroll, window, cx))
            .child(arrow(true, cx))
            .child(self.arrange_range(Control::Zoom, window, cx))
            .child(self.waveform_zoom_control(
                "waveform-zoom",
                &self.time.chrome.waveform_focus,
                None,
                cx,
            ))
    }

    pub(crate) fn audio_editor_ruler_focus(&self) -> FocusHandle {
        self.time.chrome.editor_ruler_focus.clone()
    }

    pub(crate) fn editor_waveform_zoom(
        &self,
        target: AudioNavigationTarget,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.waveform_zoom_control(
            "edit-waveform-zoom",
            &self.time.chrome.editor_waveform_focus,
            Some(target),
            cx,
        )
        .into_any_element()
    }

    fn waveform_zoom_allowed(
        &self,
        editor: Option<AudioNavigationTarget>,
        window: &Window,
        cx: &App,
    ) -> bool {
        editor.is_none_or(|target| {
            self.audio_navigation_allowed(cx)
                && self.audio_navigation_target(window) == Some(target)
        })
    }

    /// Studio Pro's Data Zoom: drag vertically to enlarge the drawn waveform.
    fn waveform_zoom_control(
        &self,
        id: &'static str,
        focus: &FocusHandle,
        editor: Option<AudioNavigationTarget>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = palette(cx);
        let index = self.time.chrome.waveform_zoom;
        let zoomed = index > 0;
        let focus = focus.clone();
        let focus_on_press = focus.clone();
        let enabled = editor.is_none() || self.audio_navigation_allowed(cx);
        let label = m::WAVEFORM_ZOOM.text(cx);
        let value = format!("×{:.1}", 10_f32.powf(WAVEFORM_ZOOM_DB[index] / 20.));
        let step = |delta: isize| {
            let view = cx.weak_entity();
            move |_: Option<&gpui_kit::accesskit::ActionData>, window: &mut Window, cx: &mut App| {
                view.update(cx, |app, cx| {
                    if app.waveform_zoom_allowed(editor, window, cx) {
                        app.step_waveform_zoom(delta, cx);
                    }
                })
                .ok();
            }
        };
        div()
            .id(id)
            .test_support()
            .relative()
            .w(unit(LANE_SCROLL_WIDTH))
            .h_full()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .border_l_1()
            .border_color(p.arrange_strip_divider)
            .text_color(if zoomed { p.solo } else { p.toolbar_caret })
            .role(Role::Slider)
            .aria_label(label)
            .aria_value(value.clone())
            .aria_description(m::WAVEFORM_ZOOM_DRAG.text(cx))
            .aria_orientation(Orientation::Vertical)
            .track_focus(&focus)
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(value.clone()).build(window, cx)
            })
            .when(enabled, |d| {
                d.hover(move |d| d.bg(p.hover.opacity(0.35)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |app, event: &MouseDownEvent, w, cx| {
                            if !app.waveform_zoom_allowed(editor, w, cx) {
                                return;
                            }
                            focus_on_press.focus(w, cx);
                            app.time.chrome.waveform_grab = Some(WaveformGrab {
                                start_y: event.position.y,
                                start_index: app.time.chrome.waveform_zoom,
                                editor,
                            });
                            cx.stop_propagation();
                        }),
                    )
                    .on_a11y_action(AccessibleAction::Increment, step(1))
                    .on_a11y_action(AccessibleAction::Decrement, step(-1))
            })
            .on_key_down(cx.listener(move |app, event: &KeyDownEvent, window, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                if event.keystroke.key == "escape" && app.time.chrome.waveform_grab.take().is_some()
                {
                    cx.stop_propagation();
                    return;
                }
                let delta = match event.keystroke.key.as_str() {
                    "up" => 1,
                    "down" => -1,
                    _ => return,
                };
                if app.waveform_zoom_allowed(editor, window, cx) {
                    app.step_waveform_zoom(delta, cx);
                    cx.stop_propagation();
                }
            }))
            .child(StudioIcon::WaveformZoom.icon().size(unit(12.)))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| paint_focus(bounds, &focus, p, window),
                )
                .absolute()
                .inset_0(),
            )
            .a11y_disabled(!enabled)
    }

    fn step_waveform_zoom(&mut self, delta: isize, cx: &mut Context<Self>) {
        let index = self
            .time
            .chrome
            .waveform_zoom
            .saturating_add_signed(delta)
            .min(WAVEFORM_ZOOM_DB.len() - 1);
        self.set_waveform_zoom(index, cx);
    }

    fn set_waveform_zoom(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.time.chrome.waveform_zoom != index {
            self.time.chrome.waveform_zoom = index;
            cx.notify();
        }
    }

    fn move_waveform_grab(&mut self, y: Pixels, window: &Window, cx: &mut Context<Self>) {
        let Some(grab) = &self.time.chrome.waveform_grab else {
            return;
        };
        if !self.waveform_zoom_allowed(grab.editor, window, cx) {
            self.time.chrome.waveform_grab = None;
            return;
        }
        let steps = (f32::from(grab.start_y - y) / WAVEFORM_ZOOM_STEP).trunc() as isize;
        let index = grab
            .start_index
            .saturating_add_signed(steps)
            .min(WAVEFORM_ZOOM_DB.len() - 1);
        self.set_waveform_zoom(index, cx);
    }

    /// Studio Pro's ≡ beside the size menu pops up one slider for every track's height.
    fn track_height_slider(
        &self,
        editing: &crate::clip_edit::ClipEditing,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = palette(cx);
        let slider = editing.lane_slider.clone();
        let label = edit_copy::TRACK_HEIGHT.text(cx);
        Popover::new("track-height-slider")
            .anchor(Anchor::BottomLeft)
            .trigger(
                strip_button("track-height-adjust", p.toolbar_caret, p, cx)
                    .w(unit(TRACK_SLIDER_BUTTON_WIDTH))
                    .h(unit(ARRANGE_STRIP_HEIGHT))
                    .child(StudioIcon::TrackHeight.icon().size(unit(10.)))
                    .tooltip(label)
                    .accessibility_label(label),
            )
            .content(move |_, _, cx| {
                let index =
                    (slider.read(cx).value().end() as usize).min(edit_copy::TRACK_SIZES.len() - 1);
                let value = edit_copy::track_height(
                    Locale::get(cx),
                    edit_copy::TRACK_SIZES[index].text(cx),
                );
                column()
                    .items_center()
                    .gap_2()
                    .child(div().font_family(MONO).text_xs().child(value.clone()))
                    .child(
                        Slider::new(&slider)
                            .vertical()
                            .h_32()
                            .tab_stop(true)
                            .accessibility_label(value),
                    )
            })
    }

    /// Studio Pro's Global Mute/Solo: lit while any track is muted or soloed. A click releases
    /// them all; the next click restores exactly the tracks it released.
    fn global_switch(&self, solo: bool, cx: &mut Context<Self>) -> Button {
        let p = palette(cx);
        let (id, glyph, label, active, fill, ink) = if solo {
            (
                "unsolo-all",
                "S",
                m::GLOBAL_SOLO.text(cx),
                self.session.has_solo(),
                p.solo,
                p.on_signal,
            )
        } else {
            (
                "unmute-all",
                "M",
                m::GLOBAL_MUTE.text(cx),
                self.session.any_source_muted(),
                p.danger,
                p.on_danger,
            )
        };
        strip_button(id, if active { ink } else { p.text }, p, cx)
            .w(unit(GLOBAL_SWITCH_WIDTH))
            .h(unit(ARRANGE_STRIP_HEIGHT))
            .text_size(BODY_SIZE)
            .border_r_1()
            .border_color(p.arrange_strip_divider)
            .when(active, |b| b.bg(fill))
            .label(glyph)
            .tooltip(label)
            .accessibility_label(label)
            .toggled(active)
            .selected(active)
            .disabled(self.recording_busy())
            .on_click(cx.listener(move |app, _, w, cx| app.toggle_global_switch(solo, w, cx)))
    }

    fn toggle_global_switch(&mut self, solo: bool, window: &mut Window, cx: &mut Context<Self>) {
        let active = if solo {
            self.session.has_solo()
        } else {
            self.session.any_source_muted()
        };
        if active {
            let released = if solo {
                self.session.soloed()
            } else {
                self.session.muted_sources()
            };
            let revision = self.session.revision();
            self.execute(
                if solo {
                    Command::ClearSolo
                } else {
                    Command::ClearMute
                },
                window,
                cx,
            );
            if self.session.revision() != revision {
                let memory = if solo {
                    &mut self.time.chrome.released_solos
                } else {
                    &mut self.time.chrome.released_mutes
                };
                *memory = released;
            }
            return;
        }
        let released = std::mem::take(if solo {
            &mut self.time.chrome.released_solos
        } else {
            &mut self.time.chrome.released_mutes
        });
        if released.is_empty() {
            return;
        }
        let switches: Arc<[Switch]> = released
            .into_iter()
            .map(|id| {
                if solo {
                    Switch::Solo(id)
                } else {
                    Switch::Mute(id)
                }
            })
            .collect();
        self.execute(Command::SetSwitches(switches, true), window, cx);
    }

    /// Inserts the last "deactivate all" turned off and that are still off.
    fn suspended_inserts(&self) -> bool {
        self.time
            .chrome
            .suspended_inserts
            .iter()
            .any(|&(channel, device)| self.session.bypassed(channel, device))
    }

    /// Studio Pro's Activate All Inserts: blue while inserts run. A click deactivates every active
    /// insert; the next click reactivates only those, so inserts already off stay off.
    fn inserts_switch(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let suspended = self.suspended_inserts();
        if !suspended && !self.session.has_inserts() {
            return div()
                .w(unit(GLOBAL_SWITCH_WIDTH))
                .flex_none()
                .border_r_1()
                .border_color(p.arrange_strip_divider)
                .into_any_element();
        }
        let label = m::ACTIVATE_ALL_INSERTS.text(cx);
        strip_button(
            "activate-all-inserts",
            if suspended { p.toolbar_caret } else { p.accent },
            p,
            cx,
        )
        .w(unit(GLOBAL_SWITCH_WIDTH))
        .h(unit(ARRANGE_STRIP_HEIGHT))
        .border_r_1()
        .border_color(p.arrange_strip_divider)
        .child(StudioIcon::Power.icon().size(unit(14.)))
        .tooltip(label)
        .accessibility_label(label)
        .toggled(!suspended)
        .selected(!suspended)
        .disabled(self.recording_busy())
        .on_click(cx.listener(|app, _, w, cx| app.toggle_inserts(w, cx)))
        .into_any_element()
    }

    fn toggle_inserts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.suspended_inserts() {
            let switches: Arc<[Switch]> = std::mem::take(&mut self.time.chrome.suspended_inserts)
                .into_iter()
                .map(|(channel, device)| Switch::Bypass(channel, device))
                .collect();
            self.execute(Command::SetSwitches(switches, false), window, cx);
            return;
        }
        let active = self.session.active_inserts();
        let revision = self.session.revision();
        self.execute(Command::BypassAllInserts, window, cx);
        self.time.chrome.suspended_inserts = if self.session.revision() != revision {
            active
        } else {
            Vec::new()
        };
    }

    /// Studio Pro's vertical lane scroller: ▲, a thin thumb, ▼.
    pub(super) fn lane_scroller(
        &self,
        l: Layout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = palette(cx);
        let rem = window.rem_size();
        let rows = self.time.order.len() + usize::from(!self.session.is_demo());
        let content = self.time.row_metrics(l, rem).top(rows);
        let area = unit(l.lane_area()).to_pixels(rem);
        let offset = self.lanes.offset().y;
        let overflow = content > area;
        let arrow = |down: bool, cx: &mut Context<Self>| {
            let (id, icon, label, enabled, rows) = if down {
                (
                    "lanes-scroll-down",
                    StudioIcon::ScrollDown,
                    m::TRACKS_DOWN.text(cx),
                    overflow && offset > area - content,
                    1.,
                )
            } else {
                (
                    "lanes-scroll-up",
                    StudioIcon::ScrollUp,
                    m::TRACKS_UP.text(cx),
                    offset < Pixels::ZERO,
                    -1.,
                )
            };
            strip_button(id, p.toolbar_caret, p, cx)
                .w_full()
                .h(unit(LANE_ARROW_HEIGHT))
                .flex_none()
                .child(icon.icon().size(unit(10.)))
                .tooltip(label)
                .accessibility_label(label)
                .disabled(!enabled)
                .on_click(cx.listener(move |app, _, w, cx| app.scroll_lanes(rows, w, cx)))
        };
        let arrows = unit(2. * LANE_ARROW_HEIGHT).to_pixels(rem);
        let track_width = unit(LANE_SCROLL_WIDTH).to_pixels(rem);
        let thumb = unit(LANE_THUMB_WIDTH).to_pixels(rem);
        let inset = (track_width - thumb) / 2.;
        column()
            .id("lane-scroller")
            .test_support()
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(unit(LANE_SCROLL_WIDTH))
            .bg(p.arrange_strip)
            .border_l_1()
            .border_color(p.arrange_strip_divider)
            .child(arrow(false, cx))
            .child(div().relative().flex_1().min_h_0().when(overflow, |d| {
                // The track excludes both arrows, so shrink the scroll size by the same
                // amount to keep the thumb travel equal to the lanes' scroll range.
                d.child(
                    Scrollbar::vertical(&self.lanes)
                        .id("lane-scrollbar")
                        .mode(ScrollbarMode::Always)
                        .viewport_from_layout()
                        .scroll_size(size(track_width, content - arrows))
                        .styles(|styles| {
                            let thumb_style = |color: Hsla| {
                                move |s: gpui_kit::component::scroll::ScrollbarThumbStyle| {
                                    s.bg(color)
                                        .width(thumb)
                                        .inset(inset)
                                        .radius(thumb / 2.)
                                        .min_length(unit(20.).to_pixels(rem))
                                }
                            };
                            styles
                                .track(|t| t.width(track_width))
                                .thumb(thumb_style(p.arrange_scroll_thumb))
                                .thumb_hover(thumb_style(p.secondary))
                                .thumb_active(thumb_style(p.secondary))
                        }),
                )
            }))
            .child(arrow(true, cx))
    }

    fn scroll_lanes(&mut self, rows: f32, window: &mut Window, cx: &mut Context<Self>) {
        let l = self.layout(window);
        let rem = window.rem_size();
        let count = self.time.order.len() + usize::from(!self.session.is_demo());
        let metrics = self.time.row_metrics(l, rem);
        let content = metrics.top(count);
        let area = unit(l.lane_area()).to_pixels(rem);
        let lowest = (area - content).min(Pixels::ZERO);
        let offset = self.lanes.offset();
        let y = (offset.y - metrics.lane * rows).clamp(lowest, Pixels::ZERO);
        if y != offset.y {
            self.cancel_clip_gesture(cx);
            self.lanes.set_offset(point(offset.x, y));
            self.refresh_waveforms(window);
            cx.notify();
        }
    }

    fn track_height_menu(&self, l: Layout, cx: &App) -> impl IntoElement {
        let p = palette(cx);
        let trigger = self.time.chrome.height_menu.clone();
        let current = Panels::lane_size_index(l.lane);
        let size = edit_copy::TRACK_SIZES[current].text(cx);
        let label = edit_copy::TRACK_HEIGHT.text(cx);
        strip_button("track-height", p.text, p, cx)
            .track_focus(&trigger)
            .w(unit(TRACK_SIZE_WIDTH))
            .h(unit(ARRANGE_STRIP_HEIGHT))
            .text_size(BODY_SIZE)
            .border_l_1()
            .border_color(p.arrange_strip_divider)
            .label(size)
            .child(
                StudioIcon::Caret
                    .icon()
                    .size(unit(8.))
                    .text_color(p.toolbar_caret),
            )
            .tooltip(label)
            .accessibility_label(edit_copy::track_height(Locale::get(cx), size))
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, cx| {
                Panels::LANE_HEIGHTS
                    .into_iter()
                    .zip(edit_copy::TRACK_SIZES)
                    .enumerate()
                    .fold(
                        menu.action_context(trigger.clone()),
                        |menu, (index, (height, name))| {
                            menu.menu_with_check(
                                name.text(cx),
                                index == current,
                                Box::new(SetLaneHeight { height }),
                            )
                        },
                    )
            })
    }

    fn arrange_range(
        &self,
        control: Control,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let p = palette(cx);
        let view = self.time.viewport;
        let track = self.time.chrome.track(control);
        let measured = track.bounds.clone();
        let focus = track.focus.clone();
        let enabled = control.enabled(self, window, cx);
        let a11y_step = |key| {
            let view = cx.weak_entity();
            move |_: Option<&gpui_kit::accesskit::ActionData>, window: &mut Window, cx: &mut App| {
                view.update(cx, |app, cx| control.key(app, key, window, cx))
                    .ok();
            }
        };
        let (id, role, label, value) = match control {
            Control::Scroll => ("timeline-scroll-thumb", Role::ScrollBar, m::SCROLL, {
                let map = self.session.tempo();
                let first = (view.first * MIDI_PPQ as f64) as u64;
                let end = ((view.first + view.span) * MIDI_PPQ as f64).ceil() as u64;
                format!(
                    "{}–{}",
                    map.position(first).bar(),
                    map.position(end.saturating_sub(1)).bar()
                )
            }),
            Control::Zoom => (
                "timeline-zoom-slider",
                Role::Slider,
                m::ZOOM,
                format!("{:.1}×", ZOOM_MAX / view.span),
            ),
        };
        div()
            .id(id)
            .test_support()
            .h_full()
            .role(role)
            .aria_label(label.text(cx))
            .aria_value(value)
            .aria_orientation(Orientation::Horizontal)
            .map(|d| match control {
                Control::Scroll => d.flex_1().min_w_0(),
                Control::Zoom => d.w(unit(ZOOM_WIDTH)).flex_none(),
            })
            .when(enabled || focus.is_focused(window), |d| {
                d.track_focus(&focus.clone().tab_stop(enabled))
            })
            .when(enabled, |d| {
                d.hover(move |d| d.bg(p.hover.opacity(0.35)))
                    .active(move |d| d.bg(p.selected))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |app, event: &MouseDownEvent, w, cx| {
                            let track = app.time.chrome.track(control);
                            track.focus.focus(w, cx);
                            let bounds = track.bounds.get();
                            let rail = control.rail(app.time.viewport, bounds, w.rem_size());
                            let offset = event.position.x - rail.center;
                            let on_thumb = offset.abs() <= rail.thumb_width / 2.;
                            app.time.chrome.grab = Some(Grab {
                                control,
                                bounds,
                                offset: if on_thumb { offset } else { Pixels::ZERO },
                                last_x: event.position.x,
                            });
                            if !on_thumb {
                                control.set_fraction(app, rail.fraction(event.position.x), w, cx);
                            }
                            w.refresh();
                        }),
                    )
                    .on_key_down(cx.listener(move |app, event: &KeyDownEvent, w, cx| {
                        if !event.keystroke.modifiers.modified()
                            && control.key(app, &event.keystroke.key, w, cx)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .on_a11y_action(AccessibleAction::Increment, a11y_step("right"))
                    .on_a11y_action(AccessibleAction::Decrement, a11y_step("left"))
            })
            .child(
                canvas(
                    move |bounds, _, _| measured.set(bounds),
                    move |bounds, _, window, _| {
                        let rem = window.rem_size();
                        let rail = control.rail(view, bounds, rem);
                        let y = bounds.center().y;
                        let u = |value| unit(value).to_pixels(rem);
                        let hovered = enabled && bounds.contains(&window.mouse_position());
                        let ink = if hovered {
                            p.secondary
                        } else {
                            p.arrange_zoom_track
                        };
                        let fill_pill = |center: Pixels, width: Pixels, height: Pixels, color| {
                            fill(
                                Bounds::new(
                                    point(center - width / 2., y - height / 2.),
                                    size(width, height),
                                ),
                                color,
                            )
                            .corner_radii(width.min(height) / 2.)
                        };
                        match control {
                            Control::Scroll => window.paint_quad(fill_pill(
                                rail.center,
                                rail.thumb_width,
                                u(6.),
                                if hovered {
                                    p.secondary
                                } else {
                                    p.arrange_scroll_thumb
                                },
                            )),
                            Control::Zoom => {
                                window.paint_quad(fill_pill(
                                    (rail.start + rail.end) / 2.,
                                    rail.end - rail.start,
                                    u(2.),
                                    ink,
                                ));
                                window.paint_quad(fill_pill(rail.start, u(4.), u(4.), ink));
                                window.paint_quad(fill_pill(rail.end, u(8.), u(8.), ink));
                                window.paint_quad(fill_pill(
                                    rail.center,
                                    u(6.),
                                    u(11.),
                                    p.arrange_strip,
                                ));
                                window.paint_quad(fill_pill(
                                    rail.center,
                                    rail.thumb_width,
                                    u(10.),
                                    ink,
                                ));
                            }
                        }
                        paint_focus(bounds, &focus, p, window);
                    },
                )
                .size_full(),
            )
            .a11y_disabled(!enabled)
    }

    pub(crate) fn monitor_arrange_strip(window: &mut Window, app: WeakEntity<Self>) {
        let moving = app.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, w, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let Some(view) = moving.upgrade() else {
                return;
            };
            let chrome = &view.read(cx).time.chrome;
            let (strip, waveform) = (chrome.grab.is_some(), chrome.waveform_grab.is_some());
            if !strip && !waveform {
                return;
            }
            view.update(cx, |app, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    app.time.chrome.grab = None;
                    app.time.chrome.waveform_grab = None;
                } else if strip {
                    app.move_arrange_grab(event.position.x, w, cx);
                } else {
                    app.move_waveform_grab(event.position.y, w, cx);
                }
            });
        });
        window.on_mouse_event(move |event: &MouseUpEvent, phase, w, cx| {
            if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                return;
            }
            let Some(view) = app.upgrade() else {
                return;
            };
            let chrome = &view.read(cx).time.chrome;
            let (strip, waveform) = (chrome.grab.is_some(), chrome.waveform_grab.is_some());
            if strip {
                view.update(cx, |app, cx| {
                    app.move_arrange_grab(event.position.x, w, cx);
                    app.time.chrome.grab = None;
                });
            } else if waveform {
                view.update(cx, |app, cx| {
                    app.move_waveform_grab(event.position.y, w, cx);
                    app.time.chrome.waveform_grab = None;
                });
            }
        });
    }

    fn move_arrange_grab(&mut self, x: Pixels, window: &Window, cx: &mut Context<Self>) {
        let Some(grab) = &self.time.chrome.grab else {
            return;
        };
        let control = grab.control;
        if grab.bounds != self.time.chrome.track(control).bounds.get()
            || !control.enabled(self, window, cx)
        {
            self.time.chrome.grab = None;
            return;
        }
        if grab.last_x == x {
            return;
        }
        let rail = control.rail(self.time.viewport, grab.bounds, window.rem_size());
        let fraction = rail.fraction(x - grab.offset);
        if let Some(grab) = &mut self.time.chrome.grab {
            grab.last_x = x;
        }
        control.set_fraction(self, fraction, window, cx);
    }
}

fn strip_button(id: &'static str, ink: Hsla, p: Palette, cx: &App) -> Button {
    Button::new(id)
        .custom(
            ButtonCustomVariant::new(cx)
                .foreground(ink)
                .hover(p.hover)
                .active(p.selected),
        )
        .xsmall()
        .compact()
        .h_full()
        .min_w_0()
        .px_0()
        .tab_stop(true)
}

#[cfg(test)]
mod tests {
    use super::{TempoMap, bar_pan_delta};
    use foil_project::time::{MeterChange, TempoPoint, TempoRate, Transition};

    #[test]
    fn tempo_map_bar_pan_steps_the_bar_it_crosses() {
        let map = TempoMap::new(
            vec![TempoPoint::new(
                0,
                TempoRate::from_bpm(120.).unwrap(),
                Transition::Hold,
            )],
            vec![
                MeterChange::new(1, 4, 4).unwrap(),
                MeterChange::new(3, 6, 8).unwrap(),
            ],
        )
        .unwrap();
        assert_eq!(bar_pan_delta(&map, 4., true), 4.);
        assert_eq!(bar_pan_delta(&map, 8., true), 3.);
        assert_eq!(bar_pan_delta(&map, 8., false), -4.);
        assert_eq!(bar_pan_delta(&map, 11., false), -3.);
    }

    #[test]
    fn tempo_map_review_bar_pan_returns_across_a_signature_change() {
        let map = TempoMap::new(
            vec![TempoPoint::new(
                0,
                TempoRate::from_bpm(120.).unwrap(),
                Transition::Hold,
            )],
            vec![
                MeterChange::new(1, 4, 4).unwrap(),
                MeterChange::new(3, 3, 4).unwrap(),
            ],
        )
        .unwrap();
        // Halfway through a 4/4 bar lands halfway through the following 3/4 bar.
        for first in [6., 7.5, 4.] {
            let later = first + bar_pan_delta(&map, first, true);
            let back = later + bar_pan_delta(&map, later, false);
            assert!((back - first).abs() < 1e-9, "{first} -> {later} -> {back}");
        }
        assert_eq!(bar_pan_delta(&map, 6., true), 3.5);
        assert_eq!(bar_pan_delta(&map, 2., false), -2.);
    }
}
