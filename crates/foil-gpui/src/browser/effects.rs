use super::{BrowserTab, FoilApp, Side, button, column, row};
use crate::{
    layout::{BROWSER_EFFECT_ROW_HEIGHT, BROWSER_INSET, BROWSER_ROW_HEIGHT},
    messages::{Notice, mixer as m},
    theme::{BAR_CAPTION_SIZE, palette, unit},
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
    name: SharedString,
    manufacturer: String,
    stereo: bool,
    search: String,
}

impl From<ComponentInfo> for Entry {
    fn from(info: ComponentInfo) -> Self {
        Self {
            key: EffectKey(info.description, info.version),
            search: format!("{} {}", info.name, info.manufacturer_name).to_lowercase(),
            name: info.name.into(),
            manufacturer: info.manufacturer_name,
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
    visible: Vec<usize>,
    failures: HashMap<EffectKey, ProbeFailure>,
    scanned: bool,
    scan: Option<Request>,
    scan_error: Option<Notice>,
    probe: Option<Probe>,
}

impl Effects {
    pub(super) fn filter(&mut self, query: &str) {
        self.visible.clear();
        self.visible.extend(
            self.entries
                .iter()
                .enumerate()
                .filter_map(|(ix, item)| item.search.contains(query).then_some(ix)),
        );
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
                        effects.filter(&app.browser.tabs[BrowserTab::Effects as usize].query);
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
        self.browser.tabs[BrowserTab::Effects as usize].selected = Some(key.id());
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
                    .map(|&ix| app.effect_row(&effects.entries[ix], &weak, cx))
                    .collect()
            },
        )
        .size_full()
        .track_scroll(&tab.scroll);
        let scroll = tab.scroll.0.borrow().base_handle.clone();
        column()
            .flex_1()
            .min_h_0()
            .gap_1()
            .child(
                row().px(unit(BROWSER_INSET)).child(
                    button("effects-rescan", m::RESCAN.text(cx))
                        .disabled(effects.scan.is_some())
                        .on_click(cx.listener(|app, _, window, cx| app.scan_effects(window, cx))),
                ),
            )
            .when_some(status, |panel, status| {
                panel.child(
                    div()
                        .px(unit(BROWSER_INSET))
                        .text_color(colors.caption)
                        .child(status),
                )
            })
            .child(
                column()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(list)
                    .vertical_scrollbar(&scroll),
            )
    }

    fn effect_row(
        &self,
        entry: &Entry,
        view: &WeakEntity<Self>,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let colors = palette(cx);
        let key = entry.key;
        let id = key.id();
        let failure = self.browser.effects.failures.get(&key);
        let pending = self
            .browser
            .effects
            .probe
            .as_ref()
            .is_some_and(|probe| probe.key == key);
        let status = if pending {
            m::PROBING.text(cx).into()
        } else if let Some(failure) = failure {
            if failure.skipped {
                m::SKIPPED.text(cx).into()
            } else {
                format!(
                    "{} · {}",
                    m::effect_failure(failure.kind).text(cx),
                    failure.reason
                )
            }
        } else {
            String::new()
        };
        let metadata = format!(
            "{} · {}.{}.{} · {}",
            entry.manufacturer,
            key.1 >> 16,
            (key.1 >> 8) & 255,
            key.1 & 255,
            if entry.stereo {
                m::STEREO
            } else {
                m::STEREO_UNCONFIRMED
            }
            .text(cx)
        );
        let view = view.clone();
        let selected = self.browser.tabs[BrowserTab::Effects as usize]
            .selected
            .as_ref()
            == Some(&id);
        let action = button((id.clone(), 0), entry.name.clone())
            .justify_start()
            .w_full()
            .h(unit(BROWSER_ROW_HEIGHT))
            .tab_stop(true)
            .toggled(selected)
            .tooltip(entry.name.clone())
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
        column()
            .id(id)
            .test_support()
            .role(Role::Group)
            .aria_label(entry.name.clone())
            .h(unit(BROWSER_EFFECT_ROW_HEIGHT))
            .px(unit(BROWSER_INSET))
            .min_w_0()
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
            .child(action)
            .child(
                div()
                    .px_1()
                    .text_size(BAR_CAPTION_SIZE)
                    .truncate()
                    .text_color(colors.caption)
                    .child(metadata),
            )
            .when(!status.is_empty(), |entry| {
                entry.child(
                    div()
                        .px_1()
                        .text_size(BAR_CAPTION_SIZE)
                        .truncate()
                        .text_color(colors.caption)
                        .child(status),
                )
            })
    }
}
