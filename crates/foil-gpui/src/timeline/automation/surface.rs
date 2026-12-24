use super::*;

use crate::{
    layout::AUTOMATION_LANE_HEIGHT,
    messages::{Locale, Message, transport::musical_position},
    theme::{BODY_SIZE, numeric_font},
};
use gpui_kit::component::{Sizable, checkbox::Checkbox, tooltip::Tooltip};

impl FoilApp {
    #[cfg_attr(debug_assertions, inline(never))]
    pub(in crate::timeline) fn automation_lane(
        &self,
        l: Layout,
        axis: TimeAxis,
        id: ChannelId,
        track: &TrackView,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let location = self
            .time
            .automation
            .location
            .expect("opened automation lane");
        let channel = self.session.channel(id).expect("automation lane track");
        let param = location.param;
        let parameter = self.time.automation.parameter(&self.session, param);
        let p = palette(cx);
        let envelope = self.session.envelope(param);
        let points = self.automation_points(param);
        let selected = point_index(points, location.selected);
        let point = selected.map(|ix| points[ix]);
        let segment = segment_at(points, selected);
        let reading = envelope.is_some_and(Envelope::enabled);
        let amount = point
            .map(|point| point.value())
            .or_else(|| self.automation_base(param))
            .map(|value| automation_amount(param, parameter.map(Arc::as_ref), value));
        let missing = self.parameter_missing(param);
        let position: String = point.map_or_else(
            || m::AUTOMATION_BASE.text(cx).into(),
            |point| {
                musical_position(
                    *self.session.tempo(),
                    point.pulse() as f64 / MIDI_PPQ as f64,
                )
                .unwrap_or_else(|| m::automation_pulse(Locale::get(cx), point.pulse()))
            },
        );
        let shape = point
            .filter(|_| parameter.is_none_or(|parameter| !parameter.stepped()))
            .map(|point| shape_label(point.interpolation()).text(cx));
        let detail = [
            missing.then(|| m::PARAMETER_MISSING.text(cx)),
            Some(position.as_str()),
            amount.as_deref(),
            shape,
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        let label = format!("{} · {}", channel.name(), self.automation_label(param, cx));
        let state = format!("{} · {detail}", read_status(reading).text(cx));
        let value = SharedString::from(detail);
        let compact_position = position.trim_start_matches('0');
        let compact_position = compact_position
            .strip_suffix(".00")
            .unwrap_or(compact_position);
        let readout = row()
            .id(timeline_id("automation-value", id))
            .test_support()
            .h(unit(24.))
            .gap_1()
            .role(Role::Label)
            .aria_label(value.clone())
            .tooltip(move |window, cx| {
                let text = if missing {
                    m::PARAMETER_MISSING_HELP.text(cx).into()
                } else {
                    value.clone()
                };
                Tooltip::new(text).build(window, cx)
            })
            .font(numeric_font())
            .text_size(BODY_SIZE)
            .text_color(p.secondary)
            .child(div().flex_1().min_w_0().truncate().map(|readout| {
                match missing && point.is_none() {
                    true => readout
                        .text_color(p.warn)
                        .child(m::PARAMETER_MISSING.text(cx)),
                    false => readout.child(compact_position.to_owned()),
                }
            }))
            .children(amount.map(|amount| div().flex_none().text_color(p.text).child(amount)));
        let parameter_row = self.automation_parameter_controls(id, param, track, cx);
        let edit_row = self.automation_edit_controls(
            (id, param),
            track,
            (envelope, segment),
            l.header < 160.,
            window,
            cx,
        );
        let app = cx.weak_entity();
        let focus = track.automation_focus.clone();
        let canvas = div().id(timeline_id("automation-lane", id));
        let canvas = self
            .automation_keys(canvas, cx)
            .test_support()
            .relative()
            .w(unit(l.timeline))
            .h_full()
            .flex_none()
            .overflow_hidden()
            .track_focus(&focus)
            .role(Role::Group)
            .aria_label(label)
            .aria_value(state)
            .aria_description(m::AUTOMATION_KEYS.text(cx))
            .tooltip(|window, cx| Tooltip::new(m::AUTOMATION_KEYS.text(cx)).build(window, cx))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::begin_point_drag))
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .border_b_1()
                    .border_color(p.hairline),
            )
            .child(self.automation_canvas(axis, cx))
            .context_menu(move |menu, window, cx| {
                let Some(view) = app.upgrade() else {
                    return menu;
                };
                let view = view.read(cx);
                view.automation_point_menu(
                    menu.action_context(focus.clone()),
                    param,
                    window,
                    cx,
                    &app,
                )
            })
            .into_any_element();
        row()
            .items_stretch()
            .w_full()
            .h(unit(AUTOMATION_LANE_HEIGHT))
            .flex_none()
            .track_focus(&track.automation_group)
            .child(
                column()
                    .w(unit(l.header))
                    .flex_none()
                    .justify_center()
                    .px_2()
                    .border_r_1()
                    .border_b_1()
                    .border_color(p.hairline)
                    .bg(p.track_header)
                    .gap_1()
                    .child(parameter_row)
                    .child(edit_row)
                    .child(readout),
            )
            .child(canvas)
            .into_any_element()
    }

    fn automation_parameter_controls(
        &self,
        id: ChannelId,
        param: Param,
        track: &TrackView,
        cx: &Context<Self>,
    ) -> AnyElement {
        let name = self.axis_label(param, cx);
        let short = match (param, self.time.automation.parameter(&self.session, param)) {
            (Param::Plugin { .. }, Some(parameter)) => {
                SharedString::from(parameter.name().to_owned())
            }
            _ => name.clone(),
        };
        let view = cx.weak_entity();
        let param_focus = track.automation_focus.clone();
        let parameter = button(timeline_id("automation-param", id), short)
            .flex_shrink_1()
            .max_w_full()
            .tab_stop(true)
            .dropdown_caret(true)
            .accessibility_label(format!("{}: {name}", m::AUTOMATION_PARAM.text(cx)))
            .tooltip(name)
            .dropdown_menu(move |menu, _, cx| {
                let Some(app) = view.upgrade() else {
                    return menu;
                };
                let app = app.read(cx);
                let Some(location) = app
                    .time
                    .automation
                    .location
                    .filter(|lane| lane.param == param)
                else {
                    return menu;
                };
                let identity = (app.session.origin(), app.session.revision());
                let menu = app.automation_params(id).into_iter().fold(
                    menu.action_context(param_focus.clone())
                        .accessibility_label(m::AUTOMATION_PARAM.text(cx)),
                    |menu, choice| {
                        let view = view.clone();
                        menu.item(
                            PopupMenuItem::new(app.axis_label(choice, cx))
                                .checked(choice == param)
                                .on_click(move |_, window, cx| {
                                    let view = view.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = view.update(cx, |app, cx| {
                                            if choice != param
                                                && identity
                                                    == (
                                                        app.session.origin(),
                                                        app.session.revision(),
                                                    )
                                                && app.time.automation.location.is_some_and(
                                                    |lane| lane.param == location.param,
                                                )
                                            {
                                                app.show_automation_lane(Some(choice), window, cx);
                                            }
                                        });
                                    });
                                }),
                        )
                    },
                );
                menu.separator()
                    .item(app.parameter_picker_item(id, &param_focus, &view, cx))
                    .scrollable(true)
            });
        let close_label = m::AUTOMATION_CLOSE.text(cx);
        let close = button(timeline_id("automation-close", id), "")
            .tab_stop(true)
            .child(StudioIcon::Close.icon().size(unit(14.)))
            .accessibility_label(close_label)
            .tooltip(close_label)
            .on_click(cx.listener(move |app, _, window, cx| {
                if app
                    .time
                    .automation
                    .location
                    .is_some_and(|lane| lane.param == param)
                {
                    app.show_automation_lane(None, window, cx);
                }
            }));
        row()
            .gap_1()
            .justify_between()
            .child(div().flex_1().min_w_0().child(parameter))
            .child(close)
            .into_any_element()
    }

    fn automation_edit_controls(
        &self,
        (id, param): (ChannelId, Param),
        track: &TrackView,
        (envelope, segment): (Option<&Envelope>, Option<AutomationPoint>),
        narrow: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let blocked = (!self.automation_allowed(window, cx)).then_some(m::AUTOMATION_UNAVAILABLE);
        let read_reason = blocked.or_else(|| envelope.is_none().then_some(m::AUTOMATION_EMPTY));
        let reading = envelope.is_some_and(Envelope::enabled);
        let edit = read_reason
            .is_none()
            .then(|| AutomationEdit::new(&self.session, param, AutomationOp::SetEnabled(!reading)));
        let read_label = if envelope.is_some() && !reading {
            m::AUTOMATION_READ_OFF.text(cx)
        } else {
            m::AUTOMATION_READ.text(cx)
        };
        let read = Checkbox::new(timeline_id("automation-read", id))
            .small()
            .h(unit(24.))
            .min_w(unit(24.))
            .tab_stop(true)
            .label(read_label)
            .checked(reading)
            .disabled(read_reason.is_some())
            .accessibility_label(with_reason(read_label, read_reason, cx))
            .tooltip(read_reason.unwrap_or(read_status(reading)).text(cx))
            .on_change(cx.listener(move |app, _, window, cx| {
                if let Some(edit) = &edit {
                    app.edit_automation(edit.clone(), window, cx);
                }
            }));
        let stepped = self.automation_stepped(param);
        let shape_reason =
            blocked.or_else(|| segment.is_none().then_some(m::AUTOMATION_NO_SEGMENT));
        let current = segment.map(|point| shape_label(point.interpolation()).text(cx));
        let shape_label = m::AUTOMATION_SHAPE.text(cx);
        let view = cx.weak_entity();
        let shape_focus = track.automation_focus.clone();
        let shape = button(
            timeline_id("automation-shape", id),
            if narrow {
                "…"
            } else {
                current.unwrap_or(m::AUTOMATION_SHAPE_SHORT.text(cx))
            },
        )
        .tab_stop(true)
        .dropdown_caret(!narrow)
        .disabled(shape_reason.is_some())
        .accessibility_label(match current {
            Some(current) if shape_reason.is_none() => format!("{shape_label}: {current}"),
            _ => with_reason(shape_label, shape_reason, cx),
        })
        .tooltip(shape_reason.map_or(shape_label, |reason| reason.text(cx)))
        .dropdown_menu(move |menu, window, cx| {
            let Some(app) = view.upgrade() else {
                return menu;
            };
            let app = app.read(cx);
            let menu = menu
                .action_context(shape_focus.clone())
                .accessibility_label(shape_label);
            let Some(location) = app
                .time
                .automation
                .location
                .filter(|lane| lane.param == param)
            else {
                return menu;
            };
            if !app.automation_allowed(window, cx) {
                return menu.label(m::AUTOMATION_UNAVAILABLE.text(cx));
            }
            let points = app.automation_points(param);
            let segment = segment_at(points, point_index(points, location.selected));
            if segment.is_none() {
                return menu.label(m::AUTOMATION_NO_SEGMENT.text(cx));
            }
            shape_menu(menu, &app.session, param, segment, &view, cx)
        });
        row()
            .gap_1()
            .justify_between()
            .child(read)
            .when(!stepped, |row| row.child(shape))
            .into_any_element()
    }

    fn automation_point_menu(
        &self,
        menu: PopupMenu,
        param: Param,
        window: &Window,
        cx: &App,
        app: &WeakEntity<Self>,
    ) -> PopupMenu {
        let Some(location) = self
            .time
            .automation
            .location
            .filter(|lane| lane.param == param)
        else {
            return menu;
        };
        let menu = menu.accessibility_label(self.automation_label(param, cx));
        if !self.automation_allowed(window, cx) {
            return menu.label(m::AUTOMATION_UNAVAILABLE.text(cx));
        }
        let envelope = self.session.envelope(param);
        let points = self.automation_points(param);
        let (target, insertion) = if window.last_input_was_keyboard() {
            (location.selected, self.automation_at_cursor(param))
        } else if let Some((hit, candidate)) = self.automation_hit(window.mouse_position(), window)
        {
            (
                hit.map(|point| point.pulse()),
                hit.is_none().then_some(candidate),
            )
        } else {
            (None, None)
        };
        let target = point_index(points, target);
        let insertion =
            insertion.filter(|point| point_index(points, Some(point.pulse())).is_none());
        let edit = |op| self.automation_edit(param, op);
        let add = edit_item(
            m::AUTOMATION_ADD_POINT,
            insertion.map(|point| edit(AutomationOp::Insert(point))),
            app,
            cx,
        );
        let delete = edit_item(
            m::AUTOMATION_DELETE_POINT,
            target.map(|ix| {
                edit(AutomationOp::Remove {
                    pulse: points[ix].pulse(),
                })
            }),
            app,
            cx,
        )
        .danger();
        let mut menu = menu.item(add).item(delete);
        if !self.automation_stepped(param) {
            menu = shape_menu(
                menu.separator(),
                &self.session,
                param,
                segment_at(points, target),
                app,
                cx,
            );
        }
        menu.separator().item(
            edit_item(
                m::AUTOMATION_READ,
                envelope.map(|env| edit(AutomationOp::SetEnabled(!env.enabled()))),
                app,
                cx,
            )
            .checked(envelope.is_some_and(Envelope::enabled)),
        )
    }

    /// Volume, pan and the plug-in parameters that already have a curve, in signal order.
    fn automation_params(&self, id: ChannelId) -> Vec<Param> {
        let mut params = vec![Param::Gain(id), Param::Pan(id)];
        if let Some(channel) = self.session.channel(id) {
            params.extend(channel.plugins().flat_map(|device| {
                self.session
                    .device_curves(device)
                    .map(move |(address, _)| Param::Plugin { device, address })
            }));
        }
        params
    }

    pub(in crate::timeline) fn parameter_picker_item(
        &self,
        id: ChannelId,
        caller: &FocusHandle,
        app: &WeakEntity<Self>,
        cx: &App,
    ) -> PopupMenuItem {
        if self
            .session
            .channel(id)
            .is_none_or(|channel| channel.plugins().next().is_none())
        {
            return PopupMenuItem::new(m::NO_PLUGINS.text(cx)).disabled(true);
        }
        let (app, caller, origin) = (app.clone(), caller.clone(), self.session.origin());
        PopupMenuItem::new(m::PLUGIN_PARAMETERS.text(cx)).on_click(move |_, window, cx| {
            let (app, caller) = (app.clone(), caller.clone());
            window.defer(cx, move |window, cx| {
                app.update(cx, |app, cx| {
                    if app.session.origin() == origin {
                        app.open_parameter_picker(id, caller, window, cx);
                    }
                })
                .ok();
            });
        })
    }

    fn automation_stepped(&self, param: Param) -> bool {
        self.time
            .automation
            .parameter(&self.session, param)
            .is_some_and(|parameter| parameter.stepped())
    }

    fn parameter_missing(&self, param: Param) -> bool {
        let Param::Plugin { device, address } = param else {
            return false;
        };
        self.audio
            .as_ref()
            .and_then(|audio| audio.plugin_slot(DeviceId::Plugin(device)))
            .is_some_and(|slot| slot.missing_parameters.contains(&address))
    }

    fn axis_label(&self, param: Param, cx: &App) -> SharedString {
        match param {
            Param::Gain(_) => messages::editor::VOLUME.text(cx).into(),
            Param::Pan(_) => messages::adjustment::PAN.text(cx).into(),
            Param::Plugin { device, .. } => {
                let (device, parameter) = self.plugin_parameter_names(device, param);
                format!("{device} · {parameter}").into()
            }
            _ => unreachable!("automation axis"),
        }
    }

    fn automation_label(&self, param: Param, cx: &App) -> SharedString {
        match param {
            Param::Gain(_) => m::VOLUME_AUTOMATION.text(cx).into(),
            Param::Pan(_) => m::PAN_AUTOMATION.text(cx).into(),
            Param::Plugin { device, .. } => {
                let (device, parameter) = self.plugin_parameter_names(device, param);
                messages::history::plugin_automation(Locale::get(cx), device, parameter).into()
            }
            _ => unreachable!("automation axis"),
        }
    }

    fn plugin_parameter_names(&self, device: uuid::Uuid, param: Param) -> (&str, &str) {
        (
            self.session
                .device_name(DeviceId::Plugin(device))
                .unwrap_or_default(),
            self.time
                .automation
                .parameter(&self.session, param)
                .map_or("", |parameter| parameter.name()),
        )
    }
}

fn point_index(points: &[AutomationPoint], pulse: Option<u64>) -> Option<usize> {
    points
        .binary_search_by_key(&pulse?, AutomationPoint::pulse)
        .ok()
}

fn segment_at(points: &[AutomationPoint], selected: Option<usize>) -> Option<AutomationPoint> {
    selected
        .filter(|ix| ix + 1 < points.len())
        .map(|ix| points[ix])
}

fn read_status(reading: bool) -> Message {
    if reading {
        m::AUTOMATION_READ_ON
    } else {
        m::AUTOMATION_READ_OFF
    }
}

fn shape_label(interpolation: Interpolation) -> Message {
    match interpolation {
        Interpolation::Linear => m::AUTOMATION_LINEAR,
        Interpolation::Smooth => m::AUTOMATION_SMOOTH,
    }
}

fn automation_amount(param: Param, parameter: Option<&PluginParameter>, value: f32) -> String {
    if let Some(parameter) = parameter {
        return m::plugin_amount(parameter, value);
    }
    match param {
        Param::Gain(_) => m::db(value),
        Param::Pan(_) => match value.round() as i32 {
            0 => "C".into(),
            pan if pan < 0 => format!("L{}", -pan),
            pan => format!("R{pan}"),
        },
        _ => unreachable!("automation axis"),
    }
}

fn with_reason(label: &str, reason: Option<Message>, cx: &App) -> String {
    reason.map_or_else(
        || label.to_owned(),
        |reason| format!("{label} · {}", reason.text(cx)),
    )
}

fn edit_item(
    label: Message,
    edit: Option<AutomationEdit>,
    app: &WeakEntity<FoilApp>,
    cx: &App,
) -> PopupMenuItem {
    let item = PopupMenuItem::new(label.text(cx));
    let Some(edit) = edit else {
        return item.disabled(true);
    };
    let app = app.clone();
    item.on_click(move |_, window, cx| {
        let (app, edit) = (app.clone(), edit.clone());
        window.defer(cx, move |window, cx| {
            let _ = app.update(cx, |app, cx| app.edit_automation(edit, window, cx));
        });
    })
}

fn shape_menu(
    menu: PopupMenu,
    session: &Session,
    param: Param,
    segment: Option<AutomationPoint>,
    app: &WeakEntity<FoilApp>,
    cx: &App,
) -> PopupMenu {
    [Interpolation::Linear, Interpolation::Smooth]
        .into_iter()
        .fold(menu, |menu, shape| {
            let edit = segment.map(|point| {
                AutomationEdit::new(
                    session,
                    param,
                    AutomationOp::Replace {
                        pulse: point.pulse(),
                        point: AutomationPoint::new(point.pulse(), point.value(), shape),
                    },
                )
            });
            menu.item(
                edit_item(shape_label(shape), edit, app, cx)
                    .checked(segment.is_some_and(|point| point.interpolation() == shape)),
            )
        })
}
