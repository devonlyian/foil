use super::{
    BrowserRow, BrowserTab, FoilApp, Group, GroupName, InsertEffect, Side, Sort, StudioIcon,
    TabState, browser_breadcrumb, browser_detail, browser_info, browser_row, browser_tree_item,
    button, column, copy, row,
};
use crate::{
    layout::{BROWSER_INFO_HEIGHT, BROWSER_INSET, BROWSER_ROW_HEIGHT},
    messages::{Notice, mixer as m},
    theme::{palette, unit},
};
use foil_audio::{
    EffectFailureKind,
    au::{self, ChainConfig, ComponentDescription, ComponentInfo, UnitSpec},
};
use foil_project::session::{
    ChannelId, Command,
    routing::{AuKey, AuState, RoutingEdit, RoutingOp},
};
use gpui_kit::{
    base::TestSupportExt,
    component::{
        Disableable, Sizable,
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
        scroll::ScrollableElement,
    },
    prelude::*,
    *,
};
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EffectDestination {
    Insert(ChannelId),
    Send(ChannelId),
    Return,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct EffectKey(ComponentDescription, u32);

impl EffectKey {
    fn id(self) -> SharedString {
        let Self(desc, version) = self;
        format!(
            "au-{:08x}-{:08x}-{:08x}-{version}",
            desc.component_type, desc.subtype, desc.manufacturer
        )
        .into()
    }
}

#[derive(Clone)]
pub(crate) struct EffectDrag {
    key: EffectKey,
    name: SharedString,
    stamp: (u64, u64),
}

impl Render for EffectDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        div()
            .px_2()
            .h_6()
            .bg(colors.control)
            .text_color(colors.text)
            .child(self.name.clone())
    }
}

struct Entry {
    key: EffectKey,
    id: SharedString,
    name: SharedString,
    manufacturer: SharedString,
    stereo: bool,
    search: String,
}

impl From<ComponentInfo> for Entry {
    fn from(info: ComponentInfo) -> Self {
        let key = EffectKey(info.description, info.version);
        Self {
            key,
            id: key.id(),
            search: format!("{} {}", info.name, info.manufacturer_name).to_lowercase(),
            name: info.name.into(),
            manufacturer: info.manufacturer_name.into(),
            stereo: info.stereo,
        }
    }
}

struct ProbeFailure {
    kind: EffectFailureKind,
    reason: String,
    destination: EffectDestination,
    skipped: bool,
}

struct Request {
    serial: u64,
    cancel: au::Cancellation,
    _task: Task<()>,
}

impl Drop for Request {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct Probe {
    key: EffectKey,
    browser_scoped: bool,
    request: Request,
}

#[derive(Default)]
pub(super) struct Effects {
    serial: u64,
    entries: Vec<Entry>,
    visible: Vec<BrowserRow>,
    failures: HashMap<EffectKey, ProbeFailure>,
    scanned: bool,
    scan: Option<Request>,
    scan_error: Option<Notice>,
    probe: Option<Probe>,
}

impl Effects {
    pub(super) fn filter(&mut self, tab: &TabState) {
        self.visible = tab.tree(
            self.entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.search.contains(&tab.query))
                .map(|(ix, entry)| (ix, entry.group(tab.sort))),
            false,
        );
    }
}

impl Entry {
    fn group(&self, sort: Sort) -> Option<Group> {
        let description = self.key.0;
        match sort {
            Sort::Vendor => Some(Group {
                id: format!("browser-group-vendor-{:08x}", description.manufacturer).into(),
                name: GroupName::Text(self.manufacturer.clone()),
            }),
            Sort::Type => Some(Group {
                id: format!("browser-group-type-{:08x}", description.component_type).into(),
                name: GroupName::Message(if description.component_type.to_be_bytes() == *b"aumf" {
                    copy::MUSIC_EFFECT
                } else {
                    copy::AUDIO_EFFECT
                }),
            }),
            _ => None,
        }
    }

    fn metadata(&self, cx: &App) -> SharedString {
        let version = self.key.1;
        format!(
            "{} · {}.{}.{} · {}",
            self.manufacturer,
            version >> 16,
            (version >> 8) & 255,
            version & 255,
            if self.stereo {
                m::STEREO
            } else {
                m::STEREO_UNCONFIRMED
            }
            .text(cx),
        )
        .into()
    }
}

impl FoilApp {
    fn effects_shown(&self, window: &Window) -> bool {
        !self.session.is_demo()
            && self.browser.active == BrowserTab::Effects
            && self.panels.side == Some(Side::Browser)
            && self.layout(window).show_side
    }

    fn effect_stamp(&self) -> (u64, u64) {
        (self.session.origin(), self.session.revision())
    }

    pub(crate) fn hide_effects(&mut self) {
        self.browser.effects.scan = None;
        if self
            .browser
            .effects
            .probe
            .as_ref()
            .is_some_and(|probe| probe.browser_scoped)
        {
            self.browser.effects.probe = None;
        }
    }

    pub(crate) fn reset_effects_project(&mut self) {
        self.browser.effects.scan = None;
        self.browser.effects.probe = None;
        self.browser.effects.failures.clear();
    }

    pub(crate) fn refresh_effects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.effects_shown(window) {
            if !self.browser.effects.scanned && self.browser.effects.scan.is_none() {
                self.scan_effects(window, cx);
            }
        } else {
            self.hide_effects();
        }
    }

    pub(crate) fn show_effects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_browser_tab(BrowserTab::Effects, window, cx);
    }

    fn scan_effects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.effects_shown(window) || self.browser.effects.scan.is_some() {
            return;
        }
        let stamp = self.effect_stamp();
        self.browser.effects.serial += 1;
        let serial = self.browser.effects.serial;
        let cancel = au::Cancellation::default();
        let request = cancel.clone();
        let work = cx.background_spawn(async move {
            let mut entries: Vec<Entry> = au::enumerate_cancellable(&request)?
                .into_iter()
                .map(Entry::from)
                .collect();
            entries.sort_by(|left, right| left.search.cmp(&right.search));
            Ok::<_, au::Error>(entries)
        });
        let task = cx.spawn_in(window, async move |view, cx| {
            let result = work.await;
            view.update_in(cx, |app, window, cx| {
                if !app.effects_shown(window)
                    || !app
                        .browser
                        .effects
                        .scan
                        .as_ref()
                        .is_some_and(|scan| scan.serial == serial)
                {
                    return;
                }
                app.browser.effects.scan = None;
                if app.effect_stamp() != stamp {
                    app.scan_effects(window, cx);
                    return;
                }
                let effects = &mut app.browser.effects;
                effects.scanned = true;
                match result {
                    Ok(entries) => {
                        effects.entries = entries;
                        effects
                            .failures
                            .retain(|key, _| effects.entries.iter().any(|entry| entry.key == *key));
                        effects.filter(&app.browser.tabs[BrowserTab::Effects as usize]);
                    }
                    Err(error) => effects.scan_error = Some(Notice::detail(m::SCAN_FAILED, error)),
                }
                cx.notify();
            })
            .ok();
        });
        self.browser.effects.scan_error = None;
        self.browser.effects.scan = Some(Request {
            serial,
            cancel,
            _task: task,
        });
        cx.notify();
    }

    pub(crate) fn routing_edit(
        &mut self,
        operation: RoutingOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.execute(
            Command::Routing(RoutingEdit::new(&self.session, operation)),
            window,
            cx,
        );
    }

    fn allows_effect_destination(&self, destination: EffectDestination) -> bool {
        !self.session.is_demo()
            && match destination {
                EffectDestination::Insert(channel) => self.session.channel(channel).is_some(),
                EffectDestination::Send(source) => {
                    source.is_source() && self.session.channel(source).is_some()
                }
                EffectDestination::Return => true,
            }
    }

    pub(crate) fn drop_effect(
        &mut self,
        drag: &EffectDrag,
        destination: EffectDestination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.effect_stamp() == drag.stamp && self.effects_shown(window) {
            self.probe_effect(drag.key, destination, window, cx);
        }
    }

    fn probe_effect(
        &mut self,
        key: EffectKey,
        destination: EffectDestination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.allows_effect_destination(destination)
            || self.version_pending()
            || self.version_dialog_open()
            || self.replacing()
            || self.refuse_during_recording(cx)
            || self.browser.effects.probe.is_some()
        {
            return;
        }
        let Some(entry) = self
            .browser
            .effects
            .entries
            .iter()
            .find(|entry| entry.key == key)
        else {
            return;
        };
        let name = entry.name.clone();
        self.browser.tabs[BrowserTab::Effects as usize].selected = Some(entry.id.clone());
        let stamp = self.effect_stamp();
        let browser_scoped = self.effects_shown(window);
        self.browser.effects.serial += 1;
        let serial = self.browser.effects.serial;
        let (rate_hz, frames) = self
            .audio
            .as_ref()
            .map_or((48_000, 512), |audio| audio.au_probe_format());
        let cancel = au::Cancellation::default();
        let request = cancel.clone();
        let work = cx.background_spawn(async move {
            let unit = UnitSpec::new(key.0, key.1, Arc::from([]));
            au::probe_cancellable(&unit, ChainConfig::new(rate_hz, frames, false), &request)
        });
        let task = cx.spawn_in(window, async move |view, cx| {
            let result = work.await;
            view.update_in(cx, |app, window, cx| {
                if !app
                    .browser
                    .effects
                    .probe
                    .as_ref()
                    .is_some_and(|probe| probe.request.serial == serial)
                {
                    return;
                }
                app.browser.effects.probe = None;
                if app.effect_stamp() != stamp || !app.allows_effect_destination(destination) {
                    cx.notify();
                    return;
                }
                if let Err(error) = result {
                    let reason = error.to_string();
                    app.error = Some(Notice::detail(m::PROBE_FAILED, format!("{name}: {reason}")));
                    app.browser.effects.failures.insert(
                        key,
                        ProbeFailure {
                            kind: EffectFailureKind::from(&error),
                            reason,
                            destination,
                            skipped: false,
                        },
                    );
                    cx.notify();
                    return;
                }
                app.browser.effects.failures.remove(&key);
                let desc = key.0;
                let unit = AuState::new(
                    AuKey::new(desc.component_type, desc.subtype, desc.manufacturer),
                    name.as_ref(),
                    key.1,
                    Arc::from([]),
                );
                let op = match destination {
                    EffectDestination::Insert(channel) => {
                        let Some(target) = app.session.channel(channel) else {
                            return;
                        };
                        RoutingOp::Insert {
                            channel,
                            index: target.inserts().len(),
                            unit,
                        }
                    }
                    EffectDestination::Send(source) => RoutingOp::AddReturn {
                        source: Some(source),
                        unit,
                    },
                    EffectDestination::Return => RoutingOp::AddReturn { source: None, unit },
                };
                app.routing_edit(op, window, cx);
            })
            .ok();
        });
        self.browser.effects.probe = Some(Probe {
            key,
            browser_scoped,
            request: Request {
                serial,
                cancel,
                _task: task,
            },
        });
        cx.notify();
    }

    pub(crate) fn effect_chooser(
        &self,
        id: SharedString,
        destination: EffectDestination,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let view = cx.weak_entity();
        let label = match destination {
            EffectDestination::Insert(_) => m::ADD_INSERT,
            EffectDestination::Send(_) => m::ADD_SEND,
            EffectDestination::Return => m::ADD_FX,
        }
        .text(cx);
        button(id, "+")
            .xsmall()
            .px_1()
            .h_6()
            .flex_none()
            .tab_stop(true)
            .accessibility_label(label)
            .tooltip(label)
            .disabled(
                !self.allows_effect_destination(destination)
                    || self.browser.effects.probe.is_some(),
            )
            .dropdown_menu(move |menu, _, cx| {
                let Some(app) = view.upgrade() else {
                    return menu;
                };
                app.read(cx)
                    .effect_chooser_items(menu, destination, &view, cx)
            })
    }

    fn effect_chooser_items(
        &self,
        mut menu: PopupMenu,
        destination: EffectDestination,
        view: &WeakEntity<Self>,
        cx: &App,
    ) -> PopupMenu {
        if let EffectDestination::Send(source) = destination {
            for bus in self
                .session
                .channels()
                .iter()
                .filter(|channel| matches!(channel.id(), ChannelId::Fx(_)))
            {
                let target = bus.id();
                if self.session.send_mode(source, target).is_some() {
                    continue;
                }
                let view = view.clone();
                menu = menu.item(
                    PopupMenuItem::new(SharedString::from(bus.shared_name())).on_click(
                        move |_, window, cx| {
                            view.update(cx, |app, cx| {
                                app.routing_edit(RoutingOp::Connect { source, target }, window, cx)
                            })
                            .ok();
                        },
                    ),
                );
            }
        }
        for entry in &self.browser.effects.entries {
            if self
                .browser
                .effects
                .failures
                .get(&entry.key)
                .is_some_and(|failure| failure.skipped)
            {
                continue;
            }
            let key = entry.key;
            let name = format!("{} · {}", entry.name, entry.manufacturer);
            let view = view.clone();
            menu = menu.item(PopupMenuItem::new(name).on_click(move |_, window, cx| {
                view.update(cx, |app, cx| app.probe_effect(key, destination, window, cx))
                    .ok();
            }));
        }
        let view = view.clone();
        menu.item(
            PopupMenuItem::new(m::BROWSE_EFFECTS.text(cx)).on_click(move |_, window, cx| {
                view.update(cx, |app, cx| {
                    app.dismiss_mixer(window, cx);
                    app.show_effects(window, cx);
                })
                .ok();
            }),
        )
        .scrollable(true)
    }

    pub(super) fn effects_panel(&self, cx: &mut Context<Self>) -> Div {
        let effects = &self.browser.effects;
        let tab = &self.browser.tabs[BrowserTab::Effects as usize];
        let colors = palette(cx);
        let status = if effects.scan.is_some() {
            Some(m::SCANNING.text(cx).into())
        } else if let Some(error) = &effects.scan_error {
            Some(error.render(cx))
        } else if effects.visible.is_empty() {
            Some(
                if effects.entries.is_empty() {
                    m::NO_AUDIO_UNITS
                } else {
                    m::NO_MATCHING_UNITS
                }
                .text(cx)
                .into(),
            )
        } else {
            None
        };
        let weak = cx.weak_entity();
        let list = uniform_list(
            "effects-list",
            effects.visible.len(),
            move |range, _, cx| {
                let Some(view) = weak.upgrade() else {
                    return Vec::new();
                };
                let app = view.read(cx);
                let effects = &app.browser.effects;
                range
                    .filter_map(|ix| effects.visible.get(ix))
                    .map(|entry| match entry {
                        BrowserRow::Group { group, expanded } => app
                            .browser_group_row(BrowserTab::Effects, group, *expanded, &weak, cx)
                            .into_any_element(),
                        BrowserRow::Item { index, nested } => app
                            .effect_row(&effects.entries[*index], *nested, &weak, cx)
                            .into_any_element(),
                    })
                    .collect()
            },
        )
        .size_full()
        .track_scroll(&tab.scroll);
        let scroll = tab.scroll.0.borrow().base_handle.clone();
        column()
            .flex_1()
            .min_h_0()
            .child(
                browser_breadcrumb(BrowserTab::Effects, cx)
                    .child(div().flex_1())
                    .child(
                        button("effects-rescan", m::RESCAN.text(cx))
                            .h_5()
                            .disabled(effects.scan.is_some())
                            .on_click(
                                cx.listener(|app, _, window, cx| app.scan_effects(window, cx)),
                            ),
                    ),
            )
            .child(
                column()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .bg(colors.browser_tree)
                    .when_some(status, |panel, status| {
                        panel.child(
                            div()
                                .p(unit(BROWSER_INSET))
                                .text_color(colors.secondary)
                                .child(status),
                        )
                    })
                    .child(list)
                    .vertical_scrollbar(&scroll),
            )
            .child(self.effects_detail(cx))
    }

    fn effect_status(&self, key: EffectKey, cx: &App) -> Option<SharedString> {
        let failure = self.browser.effects.failures.get(&key);
        let pending = self
            .browser
            .effects
            .probe
            .as_ref()
            .is_some_and(|probe| probe.key == key);
        if pending {
            Some(m::PROBING.text(cx).into())
        } else {
            failure.map(|failure| {
                if failure.skipped {
                    m::SKIPPED.text(cx).into()
                } else {
                    format!(
                        "{} · {}",
                        m::effect_failure(failure.kind).text(cx),
                        failure.reason
                    )
                    .into()
                }
            })
        }
    }

    fn effects_detail(&self, cx: &App) -> impl IntoElement {
        let effects = &self.browser.effects;
        let selected = self.browser.tabs[BrowserTab::Effects as usize]
            .selected
            .as_ref();
        let entry = selected.and_then(|id| effects.entries.iter().find(|entry| entry.id == *id));
        let info = if let Some(entry) = entry {
            browser_info(
                StudioIcon::Effects,
                entry.name.clone(),
                std::iter::once(entry.metadata(cx)).chain(self.effect_status(entry.key, cx)),
                cx,
            )
        } else {
            let group = selected.and_then(|id| {
                effects.visible.iter().find_map(|row| match row {
                    BrowserRow::Group { group, .. } if group.id == *id => Some(group),
                    _ => None,
                })
            });
            let label = copy::EFFECTS.text(cx);
            let title = group.map_or_else(|| label.into(), |group| group.label(cx));
            let path = group.map_or_else(|| format!("/{label}"), |_| format!("/{label}/{title}"));
            browser_info(StudioIcon::Folder, title, [path.into()], cx)
        };
        browser_detail("browser-effects-detail", BROWSER_INFO_HEIGHT, cx).child(info)
    }

    fn effect_row(
        &self,
        entry: &Entry,
        nested: bool,
        view: &WeakEntity<Self>,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let colors = palette(cx);
        let key = entry.key;
        let id = entry.id.clone();
        let failure = self.browser.effects.failures.get(&key);
        let selected = self.browser.tabs[BrowserTab::Effects as usize]
            .selected
            .as_ref()
            == Some(&id);
        let view = view.clone();
        let select_view = view.clone();
        let selected_id = id.clone();
        let label = copy::EFFECT_DESTINATION.text(cx);
        let action = button((id.clone(), 0), "")
            .h(unit(BROWSER_ROW_HEIGHT))
            .w_6()
            .flex_none()
            .child(
                StudioIcon::Overflow
                    .icon()
                    .size(unit(14.))
                    .text_color(colors.secondary),
            )
            .accessibility_label(format!("{} · {label}", entry.name))
            .tooltip(label)
            .disabled(self.browser.effects.probe.is_some())
            .dropdown_menu(move |mut menu, _, cx| {
                let Some(app) = view.upgrade() else {
                    return menu;
                };
                let app = app.read(cx);
                let channel = app.selected;
                let destinations = [
                    (EffectDestination::Insert(channel), m::ADD_INSERT),
                    (EffectDestination::Send(channel), m::ADD_SEND),
                    (EffectDestination::Return, m::ADD_FX),
                ];
                for (destination, label) in destinations {
                    if !app.allows_effect_destination(destination) {
                        continue;
                    }
                    let view = view.clone();
                    let label = if destination == EffectDestination::Return {
                        label.text(cx).to_owned()
                    } else {
                        m::panel_title(
                            app.session
                                .channel(channel)
                                .map_or("", |channel| channel.name()),
                            label.text(cx),
                        )
                    };
                    menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        view.update(cx, |app, cx| app.probe_effect(key, destination, window, cx))
                            .ok();
                    }));
                }
                if let Some(failure) = app.browser.effects.failures.get(&key) {
                    let destination = failure.destination;
                    let retry = view.clone();
                    menu = menu.item(PopupMenuItem::new(m::RETRY.text(cx)).on_click(
                        move |_, window, cx| {
                            retry
                                .update(cx, |app, cx| {
                                    app.probe_effect(key, destination, window, cx)
                                })
                                .ok();
                        },
                    ));
                    let skip = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(
                            if failure.skipped { m::UNSKIP } else { m::SKIP }.text(cx),
                        )
                        .on_click(move |_, _, cx| {
                            skip.update(cx, |app, cx| {
                                if let Some(saved) = app.browser.effects.failures.get_mut(&key) {
                                    saved.skipped = !saved.skipped;
                                }
                                cx.notify();
                            })
                            .ok();
                        }),
                    );
                }
                menu
            });
        row()
            .id(id.clone())
            .test_support()
            .role(Role::Group)
            .aria_label(entry.name.clone())
            .h(unit(BROWSER_ROW_HEIGHT))
            .min_w_0()
            .when(selected, |row| row.bg(colors.selected))
            .when(
                !failure.is_some_and(|failure| failure.skipped)
                    && self.browser.effects.probe.is_none(),
                |element| {
                    element.on_drag(
                        EffectDrag {
                            key,
                            name: entry.name.clone(),
                            stamp: self.effect_stamp(),
                        },
                        |drag, _, _, cx| cx.new(|_| drag.clone()),
                    )
                },
            )
            .child(
                div()
                    .id((id.clone(), 2))
                    .key_context("FoilBrowserEffect")
                    .on_action({
                        let view = select_view.clone();
                        move |_: &InsertEffect, window, cx| {
                            view.update(cx, |app, cx| {
                                app.probe_effect(
                                    key,
                                    EffectDestination::Insert(app.selected),
                                    window,
                                    cx,
                                );
                            })
                            .ok();
                        }
                    })
                    .flex_1()
                    .min_w_0()
                    .child(
                        browser_row((id, 1), selected, cx)
                            .when(selected, |row| row.track_focus(&self.browser.effect_focus))
                            .accessibility_label(entry.name.clone())
                            .tooltip(entry.name.clone())
                            .child(
                                browser_tree_item(
                                    usize::from(nested),
                                    None,
                                    StudioIcon::Effects,
                                    entry.name.clone(),
                                    cx,
                                )
                                .when(
                                    self.effect_status(key, cx).is_some(),
                                    |row| {
                                        row.child(
                                            StudioIcon::Alert
                                                .icon()
                                                .size(unit(12.))
                                                .text_color(colors.secondary),
                                        )
                                    },
                                ),
                            )
                            .on_click(move |event, window, cx| {
                                select_view
                                    .update(cx, |app, cx| {
                                        app.browser.tabs[BrowserTab::Effects as usize].selected =
                                            Some(selected_id.clone());
                                        if matches!(event, ClickEvent::Keyboard(_))
                                            || event.click_count() == 2
                                        {
                                            app.probe_effect(
                                                key,
                                                EffectDestination::Insert(app.selected),
                                                window,
                                                cx,
                                            );
                                        } else {
                                            app.browser.effect_focus.focus(window, cx);
                                        }
                                        cx.notify();
                                    })
                                    .ok();
                            }),
                    ),
            )
            .child(action)
    }
}
