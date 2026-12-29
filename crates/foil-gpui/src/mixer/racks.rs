use super::*;
use crate::browser::{EffectDestination, EffectDrag};
use crate::effects::Sidechain;
use foil_audio::{EffectFailureKind, EffectSlotState, EffectSlotStatus, plugin};
use foil_project::session::routing::RoutingOp;
use gpui_kit::component::menu::PopupMenu;

const SLOT_MENU: &str = "FoilAuSlot";
actions!(foil_mixer, [OpenAuSlot]);

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("f11", OpenAuSlot, Some(SLOT_MENU))]);
}

#[derive(Clone)]
struct MoveInsert {
    channel: ChannelId,
    device: DeviceId,
    stamp: (u64, u64),
    name: SharedString,
}

impl Render for MoveInsert {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        div()
            .h_6()
            .px_2()
            .bg(colors.control)
            .text_color(colors.text)
            .child(self.name.clone())
    }
}

#[derive(Clone, Copy)]
enum SendToggle {
    Enable,
    PreFader,
    FollowPan,
}

#[derive(Clone, Copy)]
enum InstrumentCommand {
    OpenEditor(DeviceId),
    CloseEditor(DeviceId),
    Presets,
    Replace,
    Retry,
}

/// A plug-in may leave its version out, which says nothing about a change.
fn differ(saved: &str, installed: &str) -> bool {
    saved != installed && !saved.is_empty() && !installed.is_empty()
}

impl FoilApp {
    pub(super) fn effect_drop_region<E: InteractiveElement>(
        &self,
        region: E,
        destination: EffectDestination,
        cx: &Context<Self>,
    ) -> E {
        let colors = palette(cx);
        if self.session.is_demo() {
            return region;
        }
        region
            .drag_over::<EffectDrag>(move |style, _, _, _| style.bg(colors.selected))
            .on_drop::<EffectDrag>(cx.listener(move |app, effect, window, cx| {
                app.drop_effect(effect, destination, window, cx)
            }))
    }

    pub(super) fn output_name<'a>(&'a self, channel: &Channel, cx: &App) -> &'a str {
        match channel.output() {
            ChannelId::Master => m::MASTER.text(cx),
            output => self.session.channel(output).map_or("", Channel::name),
        }
    }

    /// Master has no output to choose, and the demo's routing is fixed.
    pub(super) fn channel_output_button(
        &self,
        site: DeviceSite,
        channel: &Channel,
        fallback: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let id = channel.id();
        if id == ChannelId::Master || self.session.is_demo() {
            return None;
        }
        let button_id: SharedString = format!("{}-output-{id:?}", site.prefix()).into();
        let focus = keyed_focus(button_id.clone(), true, window, cx);
        let name = self.output_name(channel, cx);
        let description = m::channel_output(messages::Locale::get(cx), channel.name(), name);
        let view = cx.weak_entity();
        let trigger = focus.clone();
        let fallback = fallback.clone();
        let button = button(button_id, "")
            .h_5()
            .w_full()
            .min_w_0()
            .tab_stop(true)
            .track_focus(&focus)
            .accessibility_label(description.clone())
            .tooltip(description)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(SharedString::from(name.to_owned())),
            )
            .dropdown_menu(move |mut menu, _, cx| {
                let Some(app) = view.upgrade() else {
                    return menu;
                };
                let app = app.read(cx);
                let Some(current) = app.session.channel(id).map(Channel::output) else {
                    return menu;
                };
                let master = (ChannelId::Master, SharedString::from(m::MASTER.text(cx)));
                let groups = app
                    .session
                    .channels()
                    .iter()
                    .filter(|group| group.id().is_group() && app.session.can_route(id, group.id()))
                    .map(|group| (group.id(), SharedString::from(group.shared_name())));
                for (output, name) in std::iter::once(master).chain(groups) {
                    let view = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(name)
                            .checked(output == current)
                            .on_click(move |_, window, cx| {
                                if output == current {
                                    return;
                                }
                                view.update(cx, |app, cx| {
                                    app.routing_edit(
                                        RoutingOp::SetOutput {
                                            channel: id,
                                            output,
                                        },
                                        window,
                                        cx,
                                    )
                                })
                                .ok();
                            }),
                    );
                }
                let view = view.clone();
                let trigger = trigger.clone();
                let fallback = fallback.clone();
                menu.separator()
                    .item(PopupMenuItem::new(m::NEW_GROUP.text(cx)).on_click(
                        move |_, window, cx| {
                            let view = view.clone();
                            let trigger = trigger.clone();
                            let fallback = fallback.clone();
                            // The closing menu would otherwise take focus back from the popover.
                            window.defer(cx, move |window, cx| {
                                view.update(cx, |app, cx| {
                                    app.open_new_group(id, trigger, fallback, window, cx)
                                })
                                .ok();
                            });
                        },
                    ))
                    .scrollable(true)
            });
        // The menu's trigger takes the width of its text unless its row bounds it.
        Some(div().flex_1().min_w_0().child(button))
    }

    pub(super) fn rack_add(
        &self,
        site: DeviceSite,
        channel: ChannelId,
        sends: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let prefix = if sends { "add-send" } else { "add-insert" };
        let destination = if sends {
            EffectDestination::Send(channel)
        } else {
            EffectDestination::Insert(channel)
        };
        self.effect_chooser(
            format!("{}-{prefix}-{channel:?}", site.prefix()).into(),
            destination,
            cx,
        )
    }

    pub(super) fn rack_count(
        &self,
        site: DeviceSite,
        channel: &Channel,
        sends: bool,
        owner: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let channel_id = channel.id();
        let (rack, count, target) = if sends {
            (
                m::SENDS,
                channel.sends().len(),
                EffectDestination::Send(channel_id),
            )
        } else {
            (
                m::INSERTS,
                channel.inserts().len(),
                EffectDestination::Insert(channel_id),
            )
        };
        // A group's remove and rename controls live in its insert list, even while empty.
        let trigger = if count == 0 && (sends || !channel_id.is_group()) {
            self.rack_add(site, channel_id, sends, cx)
                .into_any_element()
        } else {
            self.rack_list_button(site, channel, sends, owner, window, cx)
                .into_any_element()
        };
        self.effect_drop_region(
            row()
                .id(format!(
                    "{}-{}-rack-{channel_id:?}",
                    site.prefix(),
                    if sends { "send" } else { "insert" }
                ))
                .test_support()
                .role(Role::Group)
                .aria_label(rack.text(cx))
                .h_6()
                .flex_none()
                .child(trigger),
            target,
            cx,
        )
    }

    pub(super) fn rack_list_button(
        &self,
        site: DeviceSite,
        channel: &Channel,
        sends: bool,
        owner: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Button {
        let channel_id = channel.id();
        let (rack, count, kind) = if sends {
            (m::SENDS, channel.sends().len(), OverlayKind::Sends)
        } else {
            (m::INSERTS, channel.inserts().len(), OverlayKind::Inserts)
        };
        let id: SharedString = format!(
            "{}-{}-{channel_id:?}",
            site.prefix(),
            if sends { "sends" } else { "inserts" }
        )
        .into();
        let focus = keyed_focus(id.clone(), true, window, cx);
        let fallback = owner.clone();
        let label = if site == DeviceSite::Strip {
            format!("{}{count}", if sends { 'S' } else { 'I' })
        } else {
            format!("{} {count}", rack.text(cx))
        };
        let description =
            m::slot_list_name(messages::Locale::get(cx), channel.name(), !sends, count);
        let active = self.mixer.shows(channel_id, kind);
        button(id, label)
            .xsmall()
            .h_6()
            .px_1()
            .track_focus(&focus)
            .accessibility_label(description.clone())
            .tooltip(description)
            .aria_expanded(active)
            .open(active)
            .on_click(cx.listener(move |app, _, window, cx| {
                app.open_mixer(
                    channel_id,
                    kind,
                    focus.clone(),
                    Some(fallback.clone()),
                    window,
                    cx,
                );
            }))
    }

    fn plugin_supported(&self, device: DeviceId) -> bool {
        self.session
            .plugin_state(device)
            .is_some_and(|unit| plugin::supported(unit.key()))
    }

    /// The sound may differ from when the song was saved.
    fn describe_version(&self, detail: &mut String, slot: &EffectSlotStatus, cx: &App) {
        let unit = self.session.plugin_state(slot.device);
        if let Some(version) = unit.and_then(|unit| unit.key().saved_version())
            && let Some(installed) = &slot.installed_version
            && differ(version, installed)
        {
            detail.push_str(" · ");
            detail.push_str(&m::version_changed(
                messages::Locale::get(cx),
                version,
                installed,
            ));
        }
    }

    pub(crate) fn instrument_slot_detail(
        &self,
        channel: &Channel,
        name: &str,
        cx: &App,
    ) -> (SharedString, bool) {
        let Some(device) = channel.instrument_device() else {
            return (SharedString::from(name.to_owned()), false);
        };
        if !self.plugin_supported(device) {
            return (
                m::panel_title(name, m::INSTRUMENT_UNSUPPORTED.text(cx)).into(),
                true,
            );
        }
        let slot = self
            .audio
            .as_ref()
            .and_then(|audio| audio.plugin_slot(device));
        let (summary, failed) = match slot.map(|slot| slot.state) {
            Some(EffectSlotState::Preparing) => (m::PREPARING, false),
            Some(EffectSlotState::Prepared) => (m::PREPARED, false),
            Some(EffectSlotState::Failed | EffectSlotState::AutoBypassed) => {
                (m::INSTRUMENT_FAILED, true)
            }
            Some(EffectSlotState::Bypassed) | None => (m::INSTRUMENT_UNCHECKED, false),
        };
        let mut detail = m::panel_title(name, summary.text(cx));
        if let Some(slot) = slot {
            if let Some(kind) = slot
                .failure
                .filter(|kind| *kind != EffectFailureKind::Render)
            {
                detail.push_str(" · ");
                detail.push_str(m::effect_failure(kind).text(cx));
            }
            if let Some(reason) = &slot.reason {
                detail.push_str(": ");
                detail.push_str(reason);
            }
            self.describe_version(&mut detail, slot, cx);
        }
        (detail.into(), failed)
    }

    pub(super) fn instrument_slot_button(
        &self,
        site: DeviceSite,
        channel: &Channel,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let track = channel.id();
        let key = channel_id(
            match site {
                DeviceSite::Inspector => "inspector-instrument",
                _ => "overview-instrument",
            },
            track,
        );
        let id = if site == DeviceSite::Inspector {
            SharedString::from("inspector-instrument")
        } else {
            key.clone()
        };
        let focus = keyed_focus(key, true, window, cx);
        let view = cx.weak_entity();
        let colors = palette(cx);
        let (detail, failed) = self.instrument_slot_detail(channel, name, cx);
        let device = channel
            .instrument_device()
            .filter(|&device| self.plugin_supported(device));
        let tooltip = if device.is_some() {
            SharedString::from(format!("{detail} · {} F11", m::OPEN_EDITOR.text(cx)))
        } else {
            detail.clone()
        };
        column()
            .id(channel_id("instrument-slot", track))
            .min_w_0()
            .when(site == DeviceSite::Inspector, |row| row.flex_1())
            .when(site == DeviceSite::Overview, |row| {
                row.max_w_40().flex_none()
            })
            .key_context(SLOT_MENU)
            .on_action(cx.listener(move |app, _: &OpenAuSlot, window, cx| {
                if let Some(device) = device
                    && !app.composing(cx)
                    && !app.typing(window, cx)
                {
                    app.open_plugin_editor(device, cx);
                }
            }))
            .child(
                button(id, "")
                    .small()
                    .h_6()
                    .px_1()
                    .w_full()
                    .min_w_0()
                    .track_focus(&focus)
                    .accessibility_label(detail)
                    .tooltip(tooltip)
                    .child(div().flex_1().min_w_0().truncate().child(name.to_owned()))
                    .when(failed, |button| {
                        button.child(div().flex_none().text_color(colors.danger).child("!"))
                    })
                    .child(
                        div()
                            .flex_none()
                            .child(StudioIcon::Caret.icon().size(unit(10.))),
                    )
                    .dropdown_menu(move |menu, _, cx| {
                        let Some(app) = view.upgrade() else {
                            return menu;
                        };
                        app.read(cx)
                            .instrument_slot_menu(menu, track, &focus, &view, cx)
                    }),
            )
    }

    pub(crate) fn instrument_slot_menu(
        &self,
        mut menu: PopupMenu,
        track: ChannelId,
        focus: &FocusHandle,
        view: &WeakEntity<Self>,
        cx: &App,
    ) -> PopupMenu {
        let Some(channel) = self
            .session
            .channel(track)
            .filter(|_| !self.session.is_demo())
        else {
            return menu;
        };
        let Some(name) = channel.instrument() else {
            return menu;
        };
        let (detail, failed) = self.instrument_slot_detail(channel, name, cx);
        menu = menu.label(detail).action_context(focus.clone());

        use InstrumentCommand::*;
        let device = channel
            .instrument_device()
            .filter(|&device| self.plugin_supported(device));
        let (editor, presets, retry) = if let Some(device) = device {
            let editor = if self.editor_open(device) {
                (m::CLOSE_EDITOR, CloseEditor(device))
            } else {
                (m::OPEN_EDITOR, OpenEditor(device))
            };
            (
                Some(editor),
                self.has_factory_presets(device)
                    .then_some((m::FACTORY_PRESETS, Presets)),
                failed.then_some((m::RETRY, Retry)),
            )
        } else {
            (None, None, None)
        };
        let origin = self.session.origin();
        let expected = channel.instrument_device();
        for (label, command) in [
            editor,
            presets,
            Some((m::REPLACE_INSTRUMENT, Replace)),
            retry,
        ]
        .into_iter()
        .flatten()
        {
            let view = view.clone();
            let focus = focus.clone();
            menu = menu.item(
                PopupMenuItem::new(label.text(cx)).on_click(move |_, window, cx| {
                    let view = view.clone();
                    let focus = focus.clone();
                    window.defer(cx, move |window, cx| {
                        view.update(cx, |app, cx| {
                            if app.session.origin() != origin
                                || !app.session.channel(track).is_some_and(|channel| {
                                    channel.is_instrument()
                                        && channel.instrument_device() == expected
                                })
                            {
                                return;
                            }
                            match command {
                                OpenEditor(device) => app.open_plugin_editor(device, cx),
                                CloseEditor(device) => app.close_plugin_editor(device, window, cx),
                                Presets | Replace => {
                                    app.choose_instrument(
                                        track,
                                        matches!(command, Presets),
                                        focus,
                                        window,
                                        cx,
                                    );
                                }
                                Retry => app.retry_plugin(window, cx),
                            }
                        })
                        .ok();
                    });
                }),
            );
        }
        menu
    }

    pub(super) fn plugin_insert_row(
        &self,
        site: DeviceSite,
        channel: &Channel,
        device: DeviceId,
        owner: Option<&FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = channel.id();
        let name = self
            .session
            .device_name(device)
            .unwrap_or_else(|| m::MISSING_DEVICE.text(cx));
        let drag = MoveInsert {
            channel: id,
            device,
            stamp: (self.session.origin(), self.session.revision()),
            name: name.into(),
        };
        let mut content = row()
            .id(device_id(site, "insert-slot", id, device))
            .test_support()
            .role(Role::Group)
            .aria_label(drag.name.clone())
            .min_w_0()
            .h_6()
            .key_context(SLOT_MENU)
            .when(site == DeviceSite::Strip, |row| row.flex_1())
            .when(site != DeviceSite::Strip, |row| row.flex_none())
            .on_action(cx.listener(move |app, _: &OpenAuSlot, window, cx| {
                if !app.composing(cx) && !app.typing(window, cx) {
                    app.open_plugin_editor(device, cx);
                }
            }))
            .on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone()))
            .on_drop::<MoveInsert>(cx.listener(move |app, drag: &MoveInsert, window, cx| {
                if drag.stamp == (app.session.origin(), app.session.revision())
                    && drag.channel == id
                {
                    let target = app.session.channel(id).and_then(|channel| {
                        channel
                            .inserts()
                            .iter()
                            .position(|insert| *insert == device)
                    });
                    if let Some(index) = target {
                        app.move_insert(id, drag.device, index, window, cx);
                    }
                }
            }))
            .child(self.device_button(
                DeviceSlot {
                    site,
                    channel,
                    device,
                    eq: None,
                    room_for_value: true,
                },
                owner,
                window,
                cx,
            ))
            .child(self.plugin_insert_menu(site, channel, device, cx));
        if site != DeviceSite::Strip {
            content = content.child(self.bypass_button(site, channel, device, cx));
        }
        content
    }

    fn move_insert(
        &mut self,
        channel: ChannelId,
        device: DeviceId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.routing_edit(
            RoutingOp::Move {
                channel,
                device,
                index,
            },
            window,
            cx,
        );
    }

    fn plugin_insert_menu(
        &self,
        site: DeviceSite,
        channel: &Channel,
        device: DeviceId,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = channel.id();
        let bypassed = self.session.bypassed(id, device);
        let colors = palette(cx);
        let locale = messages::Locale::get(cx);
        let name = self
            .session
            .device_name(device)
            .unwrap_or_else(|| m::MISSING_DEVICE.text(cx));
        let slot = self
            .audio
            .as_ref()
            .and_then(|audio| audio.plugin_slot(device));
        let engine_available = self
            .audio
            .as_ref()
            .is_some_and(|audio| audio.engine.is_some());
        // Foil processes a built-in effect itself: there is no host to prepare, fail or retry.
        let built_in = self
            .session
            .plugin_state(device)
            .is_some_and(|unit| unit.key().built_in().is_some());
        let state = if bypassed {
            EffectSlotState::Bypassed
        } else if built_in {
            EffectSlotState::Prepared
        } else if !engine_available {
            EffectSlotState::Failed
        } else {
            slot.map_or(EffectSlotState::Preparing, |slot| slot.state)
        };
        let summary = match state {
            EffectSlotState::Preparing => m::PREPARING,
            EffectSlotState::Prepared => m::PREPARED,
            EffectSlotState::Bypassed => m::BYPASSED,
            EffectSlotState::AutoBypassed => m::AUTO_BYPASSED,
            EffectSlotState::Failed => m::EFFECT_FAILED,
        };
        let mut detail = m::panel_title(name, summary.text(cx));
        if !engine_available && !bypassed && !built_in {
            detail.push_str(" · ");
            detail.push_str(m::NO_EDITOR.text(cx));
        }
        let failed = matches!(
            state,
            EffectSlotState::AutoBypassed | EffectSlotState::Failed
        );
        if !bypassed && let Some(slot) = slot {
            if let Some(kind) = slot.failure {
                detail.push_str(" · ");
                detail.push_str(m::effect_failure(kind).text(cx));
            }
            if let Some(reason) = &slot.reason {
                detail.push_str(": ");
                detail.push_str(reason);
            }
            if slot.dropouts > 0 {
                detail.push_str(" · ");
                detail.push_str(&m::dropout_count(locale, slot.dropouts));
            }
            self.describe_version(&mut detail, slot, cx);
        }
        let label = if site == DeviceSite::Strip {
            match state {
                EffectSlotState::Preparing => "…",
                EffectSlotState::Prepared => "⋯",
                EffectSlotState::Bypassed => "○",
                EffectSlotState::AutoBypassed | EffectSlotState::Failed => "!",
            }
        } else {
            summary.text(cx)
        };
        let view = cx.weak_entity();
        button(device_id(site, "insert-commands", id, device), label)
            .xsmall()
            .h_6()
            .px_1()
            .flex_none()
            .tab_stop(true)
            .accessibility_label(detail.clone())
            .tooltip(detail)
            .when(failed, |button| button.text_color(colors.danger))
            .when(bypassed, |button| button.text_color(colors.warn))
            .dropdown_menu(move |mut menu, window, cx| {
                let Some(app) = view.upgrade() else {
                    return menu;
                };
                let app = app.read(cx);
                let Some(channel) = app.session.channel(id) else {
                    return menu;
                };
                let Some(index) = channel
                    .inserts()
                    .iter()
                    .position(|insert| *insert == device)
                else {
                    return menu;
                };
                // A built-in effect shows its sidechain in its own window. One that is connected can
                // be disconnected even if its plug-in is bypassed or did not load.
                let sidechain = Sidechain::new(&app.session, id, device)
                    .filter(|_| !built_in)
                    .filter(|sidechain| {
                        let slot = app
                            .audio
                            .as_ref()
                            .and_then(|audio| audio.plugin_slot(device));
                        sidechain.is_connected() || slot.is_some_and(|slot| slot.sidechain)
                    });
                let open = view.clone();
                menu = menu.item(
                    PopupMenuItem::new(m::OPEN_EDITOR.text(cx))
                        // A built-in effect's window can re-enable it.
                        .disabled(bypassed && !built_in)
                        .on_click(move |_, _, cx| {
                            open.update(cx, |app, cx| app.open_plugin_editor(device, cx))
                                .ok();
                        }),
                );
                if app.editor_open(device) {
                    let close = view.clone();
                    menu = menu.item(PopupMenuItem::new(m::CLOSE_EDITOR.text(cx)).on_click(
                        move |_, window, cx| {
                            close
                                .update(cx, |app, cx| app.close_plugin_editor(device, window, cx))
                                .ok();
                        },
                    ));
                }
                let bypass = view.clone();
                menu = menu.item(
                    PopupMenuItem::new(if bypassed { m::ENABLE } else { m::BYPASS }.text(cx))
                        .on_click(move |_, window, cx| {
                            bypass
                                .update(cx, |app, cx| {
                                    app.execute(Command::Bypass(id, device), window, cx)
                                })
                                .ok();
                        }),
                );
                // The limiter keeps the end of the mastering chain.
                let movable = channel.inserts().len() - usize::from(id == ChannelId::Mastering);
                for (label, target) in [
                    (m::MOVE_UP, index.checked_sub(1)),
                    (m::MOVE_DOWN, (index + 1 < movable).then_some(index + 1)),
                ] {
                    if let Some(target) = target {
                        let view = view.clone();
                        menu = menu.item(PopupMenuItem::new(label.text(cx)).on_click(
                            move |_, window, cx| {
                                view.update(cx, |app, cx| {
                                    app.move_insert(id, device, target, window, cx)
                                })
                                .ok();
                            },
                        ));
                    }
                }
                if failed {
                    let retry = view.clone();
                    menu = menu.item(PopupMenuItem::new(m::RETRY.text(cx)).on_click(
                        move |_, window, cx| {
                            retry
                                .update(cx, |app, cx| app.retry_plugin(window, cx))
                                .ok();
                        },
                    ));
                }
                if let Some(sidechain) = sidechain {
                    let app = view.clone();
                    let label = m::SIDECHAIN.in_locale(locale);
                    menu = menu.submenu(label, window, cx, move |menu, window, _| {
                        sidechain.items(menu, &app, locale, window)
                    });
                }
                let remove = view.clone();
                menu.separator()
                    .item(PopupMenuItem::new(m::REMOVE_INSERT.text(cx)).on_click(
                        move |_, window, cx| {
                            remove
                                .update(cx, |app, cx| {
                                    app.routing_edit(
                                        RoutingOp::Remove {
                                            channel: id,
                                            device,
                                        },
                                        window,
                                        cx,
                                    )
                                })
                                .ok();
                        },
                    ))
            })
    }

    pub(super) fn plugin_send_row(
        &self,
        site: DeviceSite,
        source: ChannelId,
        destination: &Channel,
        owner: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let target = destination.id();
        let adjustment = site.adjustment();
        let id = format!("{}-send-detail-{source:?}-{target:?}", site.prefix());
        let focus = keyed_focus(id.clone().into(), true, window, cx);
        let fallback = owner.clone();
        let name = if site == DeviceSite::Strip {
            m::send_short(destination)
        } else {
            destination.name()
        };
        let tooltip = m::panel_title(destination.name(), m::SEND_DETAILS.text(cx));
        let param = Param::Send(source, target);
        let label = button(id, name.to_owned())
            .xsmall()
            .h_6()
            .px_1()
            .min_w_0()
            .track_focus(&focus)
            .accessibility_label(tooltip.clone())
            .tooltip(tooltip)
            .on_click(cx.listener(move |app, _, window, cx| {
                app.open_send_details(source, target, focus.clone(), fallback.clone(), window, cx);
            }));
        let value = self
            .value(param)
            .and_then(|value| self.readout(adjustment, param, value, cx))
            .map(|button| button.px_0());
        if site == DeviceSite::Inspector {
            return column().flex_none().min_w_0().child(label).child(
                row()
                    .flex_none()
                    .min_w_0()
                    .px_1()
                    .gap_1()
                    .child(self.inline_slider(adjustment, param, cx))
                    .children(value),
            );
        }
        row()
            .min_w_0()
            .h_6()
            .when(site == DeviceSite::Strip, |row| row.flex_1())
            .when(site != DeviceSite::Strip, |row| row.flex_none())
            .gap_1()
            .child(label.flex_shrink_1())
            // The thumb has a fixed size; without room it paints over the readout.
            .child(
                self.inline_slider(adjustment, param, cx)
                    .flex_none()
                    .w(unit(28.)),
            )
            .children(value)
    }

    fn open_send_details(
        &mut self,
        source: ChannelId,
        target: ChannelId,
        trigger: FocusHandle,
        fallback: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.send_mode(source, target).is_none() {
            return;
        }
        if let Some(overlay) = &mut self.mixer.overlay
            && overlay.kind == OverlayKind::Sends
            && overlay.channel == source
        {
            overlay.kind = OverlayKind::Send(target);
            overlay.return_send = Some(trigger);
            overlay.focus.focus(window, cx);
            cx.notify();
        } else {
            self.open_mixer(
                source,
                OverlayKind::Send(target),
                trigger,
                Some(fallback),
                window,
                cx,
            );
        }
    }

    fn toggle_send(
        &mut self,
        source: ChannelId,
        target: ChannelId,
        toggle: SendToggle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut mode) = self.session.send_mode(source, target) else {
            return;
        };
        match toggle {
            SendToggle::Enable => mode.enabled = !mode.enabled,
            SendToggle::PreFader => mode.pre_fader = !mode.pre_fader,
            SendToggle::FollowPan => mode.pan_locked = !mode.pan_locked,
        }
        self.routing_edit(
            RoutingOp::SendMode {
                source,
                target,
                enabled: mode.enabled,
                pre_fader: mode.pre_fader,
                pan_locked: mode.pan_locked,
            },
            window,
            cx,
        );
    }

    pub(super) fn send_detail(
        &self,
        source: ChannelId,
        target: ChannelId,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let mode = self.session.send_mode(source, target)?;
        let controls = [
            (
                "send-enable",
                m::SEND_ENABLED,
                mode.enabled,
                SendToggle::Enable,
            ),
            (
                "send-pre-post",
                if mode.pre_fader {
                    m::PRE_FADER
                } else {
                    m::POST_FADER
                },
                mode.pre_fader,
                SendToggle::PreFader,
            ),
            (
                "send-pan-lock",
                m::PAN_LOCK,
                mode.pan_locked,
                SendToggle::FollowPan,
            ),
        ];
        Some(
            column()
                .gap_1()
                .child(
                    row()
                        .gap_1()
                        .children(controls.map(|(id, label, selected, toggle)| {
                            button(id, label.text(cx))
                                .tab_stop(true)
                                .toggled(selected)
                                .selected(selected)
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.toggle_send(source, target, toggle, window, cx)
                                }))
                        })),
                )
                .child(self.parameter_row(
                    Site::Slots,
                    Param::Send(source, target),
                    m::GAIN.text(cx),
                    cx,
                ))
                .when(!mode.pan_locked, |detail| {
                    detail.child(self.parameter_row(
                        Site::Slots,
                        Param::SendPan(source, target),
                        m::PAN.text(cx),
                        cx,
                    ))
                })
                .child(
                    button("send-disconnect", m::DISCONNECT_SEND.text(cx))
                        .tab_stop(true)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            app.dismiss_mixer(window, cx);
                            app.routing_edit(RoutingOp::Disconnect { source, target }, window, cx);
                        })),
                ),
        )
    }

    pub(super) fn remove_return(
        &self,
        site: DeviceSite,
        channel: ChannelId,
        cx: &mut Context<Self>,
    ) -> Button {
        button(
            format!("{}-remove-return-{channel:?}", site.prefix()),
            m::REMOVE_FX.text(cx),
        )
        .tab_stop(true)
        .on_click(cx.listener(move |app, _, window, cx| {
            app.dismiss_mixer(window, cx);
            app.routing_edit(RoutingOp::RemoveReturn(channel), window, cx);
        }))
    }
}
