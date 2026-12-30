use std::{cell::Cell, sync::Arc};

use foil_project::session::{Channel, Clip, Command, Material};
use gpui_kit::{
    component::{Disableable as _, Selectable as _, menu::DropdownMenu as _},
    prelude::*,
    *,
};

use super::{Painter, clip_material, data_lane_height, gain_amplitude, wav_material};
use crate::{
    adjustment::Site,
    app_assets::StudioIcon,
    arrange::{FoilApp, button, chrome_group, column, row, toolbar_button, toolbar_icon_button},
    clip_edit::{SetGrid, menu::grid_button},
    layout::{
        Dock, EDITOR_BEAT_WIDTH, EDITOR_LEVEL_WIDTH, EDITOR_TRACK_MARK_WIDTH,
        EDITOR_TRACK_MIN_WIDTH, EDITOR_TRACK_WIDTH, Layout, PANEL_HEADER_HEIGHT, TOOLBAR_GROUP_GAP,
        TOOLBAR_MARGIN,
    },
    messages::{clip_edit as edit, editor as m},
    theme::{CAPTION_SIZE, LABEL_SIZE, MONO, Palette, palette, unit},
    timeline::{TimeAxis, source_track_menu},
    waveforms::WaveSpan,
};

fn track_width(width: f32) -> f32 {
    (width / 4.).clamp(EDITOR_TRACK_MIN_WIDTH, EDITOR_TRACK_WIDTH)
}

/// The same inset is used when requesting editor waveform peaks and placing the audio plot.
pub(crate) fn gutter(width: f32) -> f32 {
    track_width(width) + EDITOR_LEVEL_WIDTH
}

struct Ruler {
    bounds: Cell<Bounds<Pixels>>,
    focus: FocusHandle,
}

impl FoilApp {
    pub(crate) fn editor(
        &self,
        l: Layout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let dock = column()
            .id("clip-editor")
            .w(unit(l.dock_width))
            .h(unit(l.dock))
            .flex_none()
            .overflow_hidden()
            .bg(p.panel);
        let tabs = self
            .has_selected_takes()
            .then(|| self.editor_tabs(cx).into_any_element());
        if self.showing_takes() {
            return dock
                .child(self.editor_toolbar(tabs, cx))
                .child(self.takes_editor(l, window, cx))
                .into_any_element();
        }

        let track = self
            .session
            .channel(self.selected)
            .filter(|track| track.id().is_source());
        let clip = self.selected_clip();
        let adjust = clip.and_then(|clip| self.value(clip.param()).map(|value| (clip, value)));
        let body = row().items_stretch().min_h_0().flex_1();
        if let Some((clip, value)) =
            adjust.filter(|(clip, _)| matches!(clip.material(), Material::Midi(_)))
        {
            let tools = self.piano_toolbar(cx);
            let properties_scroll = window
                .use_keyed_state("piano-properties-scroll", cx, |_, _| ScrollHandle::new())
                .read(cx)
                .clone();
            let rail = self
                .editor_track(track, Some(clip), None, l.dock_width, window, cx)
                .child(
                    column()
                        .id("piano-properties")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&properties_scroll)
                        .child(self.editor_adjustment(clip, value, cx).flex_none())
                        .child(self.piano_draw_settings(properties_scroll, window, cx)),
                );
            return dock
                .child(self.editor_toolbar(tabs.into_iter().chain(tools), cx))
                .child(
                    // Enter the roll first, then visit its properties before
                    // leaving the editor. Keep the properties on the left.
                    body.tab_group()
                        .flex_row_reverse()
                        .child(
                            column()
                                .id("edit-material")
                                .flex_1()
                                .min_w_0()
                                .min_h_0()
                                .child(self.piano_roll(
                                    clip,
                                    value,
                                    l.dock_width - track_width(l.dock_width),
                                    window,
                                    cx,
                                )),
                        )
                        .child(rail),
                )
                .into_any_element();
        }

        let ruler_focus = self.audio_editor_ruler_focus();
        let ruler = window.use_keyed_state("edit-ruler", cx, move |_, _| Ruler {
            bounds: Cell::default(),
            focus: ruler_focus,
        });
        let has_level = track.is_some_and(|track| !track.is_instrument());
        let width = l.dock_width
            - if has_level {
                gutter(l.dock_width)
            } else {
                track_width(l.dock_width)
            };
        let viewport = self.time.viewport();
        let full = clip.map_or_else(
            || viewport.first..viewport.first + f64::from(width / EDITOR_BEAT_WIDTH),
            |clip| clip.beat_range(self.session.tempo()),
        );
        let audio = clip.filter(|clip| matches!(clip.material(), Material::Wav(_)));
        let beats = audio.map_or_else(
            || full.clone(),
            |clip| self.audio_view.visible(clip.id(), full.clone()),
        );
        let axis = TimeAxis::new(
            beats.start,
            beats.end - beats.start,
            width,
            self.session.tempo(),
            viewport.scale,
        );
        let span = audio.and_then(|clip| {
            let device_width = f64::from(unit(width).to_pixels(window.rem_size()))
                * f64::from(window.scale_factor());
            WaveSpan::new(clip, &axis, beats.clone(), device_width)
        });
        let status = span
            .as_ref()
            .and_then(|span| self.waveform_feedback(span, cx));
        let rail = self.editor_track(track, clip, status, l.dock_width, window, cx);
        let focus = ruler.read(cx).focus.clone();
        let settings = chrome_group(p)
            .child(grid_button(
                "edit-grid-size",
                viewport.grid,
                false,
                move |_, _| Some(focus.clone()),
                cx,
            ))
            .child(
                toolbar_icon_button("edit-snap", StudioIcon::Snap, edit::SNAP.text(cx), cx)
                    .selected(viewport.snap_enabled)
                    .toggled(viewport.snap_enabled)
                    .when(viewport.snap_enabled, |b| {
                        b.bg(p.tool_selected).text_color(p.tool_selected_icon)
                    })
                    .on_click(cx.listener(|app, _, _, cx| {
                        if app.music_pointer_allowed(cx) {
                            app.toggle_snap(cx);
                        }
                    })),
            );
        let material = if let Some((clip, value)) = adjust.filter(|_| !beats.is_empty()) {
            let playhead = Some(self.transport.beat);
            let wave = match span {
                Some(span) => wav_material(
                    Arc::clone(clip),
                    axis.clone(),
                    value,
                    span,
                    self.time.waveform_zoom_db(),
                    playhead,
                    cx,
                ),
                None => clip_material(Arc::clone(clip), axis.clone(), value, playhead, p, None),
            };
            let kind = if clip.is_audio() {
                m::WAVEFORM
            } else {
                m::PIANO_ROLL
            };
            let handles = self.fade_handles(clip, &axis, [0.; 2], &cx.weak_entity(), cx);
            Some(
                div()
                    .id("edit-material")
                    .role(Role::Image)
                    .aria_label(m::material_name(clip.name(), kind.text(cx)))
                    .absolute()
                    .inset_0()
                    .child(wave)
                    .children(handles.map(|handles| div().absolute().inset_0().child(handles))),
            )
        } else {
            None
        };
        let adjustment = adjust.map(|(clip, value)| self.editor_adjustment(clip, value, cx));
        let transport = self.transport.beat;
        let clip_is_empty = material.is_none();
        let ruler_element = self.editor_ruler(ruler, axis.clone(), cx);
        let navigation = (audio.is_some() && !beats.is_empty())
            .then(|| self.audio_navigation(full, beats.clone(), l.dock_width - width, window, cx));
        let strip_monitor = (audio.is_some() && !l.show_arrange).then(|| cx.weak_entity());
        let surface = column().flex_1().min_w_0().child(ruler_element).child(
            div()
                .id("edit-lane")
                .test_support()
                .role(Role::Group)
                .aria_label(m::EDITOR_LANE.text(cx))
                .relative()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .bg(p.lane)
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, cx| {
                            if let Some(view) = &strip_monitor {
                                Self::monitor_arrange_strip(window, view.clone());
                            }
                            let axis = axis.for_bounds(bounds);
                            let mut painter = painter(window, cx, p);
                            painter.time_grid(bounds, &axis, viewport.grid);
                            if clip_is_empty && beats.contains(&transport) {
                                painter.rect(
                                    point(bounds.left() + px(axis.x(transport)), bounds.top()),
                                    size(painter.pixel, bounds.size.height),
                                    p.playhead,
                                );
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
                .children(material),
        );
        let level = has_level
            .then(|| self.editor_level(clip.is_some_and(|clip| !clip.volume().is_empty()), p, cx));
        dock.child(
            self.editor_toolbar(
                tabs.into_iter()
                    .chain([settings.into_any_element()])
                    .chain(
                        (!self.session.is_demo()
                            && track.is_none_or(|track| !track.is_instrument()))
                        .then(|| self.audio_edit_tools(window, cx)),
                    )
                    .chain(adjustment.map(IntoElement::into_any_element)),
                cx,
            ),
        )
        .child(body.child(rail).children(level).child(surface))
        .children(navigation)
        .into_any_element()
    }

    fn editor_toolbar(
        &self,
        children: impl IntoIterator<Item = AnyElement>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = palette(cx);
        row()
            .id("editor-toolbar")
            .test_support()
            .role(Role::Toolbar)
            .aria_label(m::EDITOR_TOOLS.text(cx))
            .items_start()
            .flex_none()
            .gap_1()
            .px(unit(TOOLBAR_MARGIN))
            .py_1()
            .border_b_1()
            .border_color(p.hairline)
            .child(
                row()
                    .flex_1()
                    .min_w_0()
                    .flex_wrap()
                    .gap(unit(TOOLBAR_GROUP_GAP))
                    .children(children),
            )
            .child(
                toolbar_icon_button(
                    "edit-close",
                    StudioIcon::Close,
                    m::CLOSE_EDITOR.text(cx),
                    cx,
                )
                .flex_none()
                .mt(unit(3.))
                .on_click(
                    cx.listener(|app, _, window, cx| app.toggle_dock(Dock::Edit, window, cx)),
                ),
            )
    }

    fn editor_track(
        &self,
        track: Option<&Channel>,
        clip: Option<&Arc<Clip>>,
        status: Option<AnyElement>,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = palette(cx);
        let name = track.map_or_else(
            || SharedString::from(crate::messages::EDIT.text(cx)),
            |track| SharedString::from(track.shared_name()),
        );
        let view = cx.weak_entity();
        let picker = window
            .use_keyed_state("edit-track-select-focus", cx, |_, cx| {
                cx.focus_handle().tab_stop(true)
            })
            .read(cx)
            .clone();
        let track_choice = button("edit-track-select", SharedString::default())
            .w_full()
            .h_full()
            .track_focus(&picker)
            .dropdown_caret(true)
            .accessibility_label(name.clone())
            .tooltip(m::SELECT_EDITOR_TRACK.text(cx))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(LABEL_SIZE)
                    .child(name.clone()),
            )
            .dropdown_menu(move |menu, _, cx| {
                source_track_menu(menu.action_context(picker.clone()), view.clone(), cx)
            });
        let rail = column()
            .w(unit(track_width(width)))
            .flex_none()
            .overflow_hidden()
            .bg(p.panel)
            .child(
                row()
                    .id("edit-track-heading")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(name.clone())
                    .h(unit(PANEL_HEADER_HEIGHT))
                    .flex_none()
                    .gap_2()
                    .pr_2()
                    .bg(p.editor_track_header)
                    .children(track.map(|track| {
                        div()
                            .h_full()
                            .w(unit(EDITOR_TRACK_MARK_WIDTH))
                            .flex_none()
                            .bg(p.track(track.id()).0)
                    }))
                    .child(if track.is_some() {
                        div().flex_1().min_w_0().h_full().child(track_choice)
                    } else {
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_center()
                            .text_size(LABEL_SIZE)
                            .text_color(p.text)
                            .child(name)
                    }),
            );
        let Some(track) = track else {
            return rail.child(
                div()
                    .id("edit-empty")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(m::SELECT_TRACK.text(cx))
                    .p_2()
                    .text_size(LABEL_SIZE)
                    .text_color(p.secondary)
                    .child(m::SELECT_TRACK.text(cx)),
            );
        };
        let (icon, kind) = if track.is_instrument() {
            (StudioIcon::Instruments, m::INSTRUMENT.text(cx))
        } else {
            (
                StudioIcon::AudioTrack,
                crate::messages::timeline::AUDIO_TRACK.text(cx),
            )
        };
        rail.child(
            row()
                .h(unit(PANEL_HEADER_HEIGHT))
                .flex_none()
                .pl_3()
                .pr_1()
                .gap_1()
                .child(icon.icon().size(unit(14.)).text_color(p.caption))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(LABEL_SIZE)
                        .child(kind),
                )
                .child(self.channel_toggle("editor", track, false, cx))
                .child(self.channel_toggle("editor", track, true, cx)),
        )
        .children(clip.map(|clip| {
            column()
                .gap_1()
                .min_w_0()
                .px_2()
                .py_1()
                .border_t_1()
                .border_color(p.hairline)
                .text_size(LABEL_SIZE)
                .child(
                    div()
                        .truncate()
                        .child(SharedString::from(clip.shared_name())),
                )
                .children(status)
        }))
    }

    fn editor_adjustment(&self, clip: &Clip, value: f32, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let param = clip.param();
        let (min, max) = param.bounds();
        let (label, formatted, lower, higher) = if clip.is_audio() {
            (
                m::CLIP_GAIN,
                m::clip_gain(value),
                m::LOWER_GAIN,
                m::RAISE_GAIN,
            )
        } else {
            (
                m::VELOCITY_SCALE,
                m::velocity_scale(value),
                m::LOWER_VELOCITY,
                m::RAISE_VELOCITY,
            )
        };
        let step = |id, glyph, label: crate::messages::Message, direction: f32, disabled| {
            let label = label.text(cx);
            let control = button(id, glyph);
            let control = if clip.is_audio() {
                toolbar_button(control)
            } else {
                control
            };
            control
                .accessibility_label(label)
                .tooltip(label)
                .disabled(disabled)
                .on_click(cx.listener(move |app, event: &ClickEvent, window, cx| {
                    let step = if event.modifiers().shift && !param.integral() {
                        0.1
                    } else {
                        1.
                    };
                    if let Some(value) = app.value(param) {
                        let next = (value + direction * step).clamp(min, max);
                        app.execute(Command::Set(param, next), window, cx);
                    }
                }))
        };
        let decrease = step("edit-decrease", "−", lower, -1., value <= min);
        let increase = step("edit-increase", "+", higher, 1., value >= max);
        let measure = div()
            .id("edit-value")
            .role(Role::Status)
            .aria_label(formatted)
            .font_family(MONO)
            .w(unit(72.))
            .text_center()
            .children(
                self.readout(Site::Editor, param, value, cx)
                    .map(|button| button.w_full()),
            );
        #[cfg(test)]
        let measure = gpui_kit::test::TestSupportExt::test_support(measure);
        if !clip.is_audio() {
            return column()
                .px_2()
                .py_1()
                .border_t_1()
                .border_color(p.hairline)
                .child(
                    row()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(p.caption)
                                .text_size(CAPTION_SIZE)
                                .child(label.text(cx)),
                        )
                        .child(measure.w(unit(58.))),
                )
                .child(
                    row()
                        .child(decrease)
                        .child(div().flex_1().min_w_0().h_6().child(self.slider(
                            Site::Editor,
                            param,
                            false,
                            cx,
                        )))
                        .child(increase),
                );
        }
        chrome_group(p)
            .child(
                div()
                    .pl_1()
                    .text_color(p.secondary)
                    .text_size(CAPTION_SIZE)
                    .child(label.text(cx)),
            )
            .child(decrease)
            .child(
                div()
                    .w_16()
                    .h_6()
                    .child(self.slider(Site::Editor, param, false, cx)),
            )
            .child(measure)
            .child(increase)
    }

    fn editor_ruler(
        &self,
        ruler: Entity<Ruler>,
        axis: TimeAxis,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let beat = self.transport.beat;
        let grid = self.time.viewport().grid;
        let focus = ruler.read(cx).focus.clone();
        let measured = ruler.clone();
        let on_press_focus = focus.clone();
        let visible = axis.clone();
        div()
            .id("edit-ruler")
            .test_support()
            .role(Role::Slider)
            .aria_label(m::EDITOR_RULER.text(cx))
            .aria_value(
                crate::messages::transport::musical_position(self.session.tempo(), beat)
                    .map_or_else(|| "—".into(), SharedString::from),
            )
            .track_focus(&focus)
            .focus_visible(|d| d.bg(p.selected))
            .h(unit(PANEL_HEADER_HEIGHT))
            .flex_none()
            .overflow_hidden()
            .bg(p.ruler)
            .on_action(cx.listener(|app, action: &SetGrid, window, cx| {
                if app.music_pointer_allowed(cx) {
                    app.set_grid(action.grid, window, cx);
                }
                cx.stop_propagation();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |app, event: &MouseDownEvent, window, cx| {
                    if app.music_pointer_allowed(cx) {
                        let bounds = ruler.read(cx).bounds.get();
                        let at = visible
                            .for_bounds(bounds)
                            .beat_at(f32::from(event.position.x - bounds.left()));
                        let view = app.time.viewport();
                        let at = if view.snap_enabled && !event.modifiers.alt {
                            view.grid.snap_beat(at, app.session.tempo())
                        } else {
                            at
                        };
                        on_press_focus.focus(window, cx);
                        app.seek(at, cx);
                    }
                }),
            )
            .on_key_down(cx.listener(|app, event: &KeyDownEvent, _, cx| {
                if !app.music_pointer_allowed(cx)
                    || event.keystroke.modifiers.number_of_modifiers() != 0
                {
                    return;
                }
                let later = match event.keystroke.key.as_str() {
                    "left" => false,
                    "right" => true,
                    _ => return,
                };
                let view = app.time.viewport();
                let beat = app.transport.beat;
                let next = if view.snap_enabled {
                    view.grid.next_beat(beat, later, app.session.tempo())
                } else {
                    beat + if later { 1. } else { -1. } / foil_project::time::MIDI_PPQ as f64
                };
                app.seek(next.clamp(0., view.pan_end()), cx);
                cx.stop_propagation();
            }))
            .child(
                canvas(
                    move |bounds, _, cx| measured.read(cx).bounds.set(bounds),
                    move |bounds, _, window, cx| {
                        let axis = axis.for_bounds(bounds);
                        let mut painter = painter(window, cx, p);
                        painter.ruler_ticks(bounds, &axis, grid);
                        if (axis.first()..axis.last()).contains(&beat) {
                            painter.rect(
                                point(bounds.left() + px(axis.x(beat)), bounds.top()),
                                size(painter.pixel, bounds.size.height),
                                p.playhead,
                            );
                        }
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }

    fn editor_level(&self, has_volume: bool, p: Palette, cx: &App) -> Div {
        column()
            .w(unit(EDITOR_LEVEL_WIDTH))
            .flex_none()
            .child(
                div()
                    .h(unit(PANEL_HEADER_HEIGHT))
                    .flex_none()
                    .bg(p.editor_track_header),
            )
            .child(
                div()
                    .id("edit-level")
                    .test_support()
                    .role(Role::Image)
                    .aria_label(m::WAVEFORM_LEVEL.text(cx))
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .bg(p.editor_scale)
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, cx| {
                                let mut painter = painter(window, cx, p);
                                let mut wave = bounds;
                                if has_volume {
                                    wave.size.height -=
                                        data_lane_height(bounds.size.height, painter.rem);
                                }
                                paint_level(&mut painter, wave);
                            },
                        )
                        .size_full(),
                    ),
            )
    }
}

fn painter<'a>(window: &'a mut Window, cx: &'a mut App, colors: Palette) -> Painter<'a> {
    Painter {
        rem: window.rem_size(),
        pixel: px(1. / window.scale_factor()),
        window,
        cx,
        colors,
    }
}

fn paint_level(painter: &mut Painter<'_>, bounds: Bounds<Pixels>) {
    let line = unit(12.).to_pixels(painter.rem);
    let center = bounds.center().y;
    let radius = bounds.size.height / 2.;
    for side in [-1., 1.] {
        let mut previous = None;
        for (db, text) in [
            (0., "0 dB"),
            (-3., "−3"),
            (-6., "−6"),
            (-9., "−9"),
            (-12., "−12"),
            (-24., "−24"),
        ] {
            let y = center + radius * gain_amplitude(db) * side;
            let top = (y - line / 2.)
                .max(bounds.top())
                .min(bounds.bottom() - line);
            if previous.is_some_and(|old: Pixels| (old - top).abs() < line)
                || (y - center).abs() < line / 2.
            {
                continue;
            }
            previous = Some(top);
            let tick = unit(4.).to_pixels(painter.rem);
            painter.rect(
                point(
                    bounds.right() - tick,
                    y.min(bounds.bottom() - painter.pixel),
                ),
                size(tick, painter.pixel),
                painter.colors.secondary,
            );
            painter.paint_label(
                text,
                point(bounds.left() + unit(2.).to_pixels(painter.rem), top),
                line,
                CAPTION_SIZE,
            );
        }
    }
    painter.rect(
        point(bounds.left(), center),
        size(bounds.size.width, painter.pixel),
        painter.colors.grid_beat,
    );
}
