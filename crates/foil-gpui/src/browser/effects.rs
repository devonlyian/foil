use super::{
    BrowserRow, BrowserTab, FoilApp, Group, GroupName, InsertEffect, PluginRequest, Side, Sort,
    StudioIcon, TabState, browser_breadcrumb, browser_detail, browser_info, browser_row,
    browser_tree_item, button, column, copy, plugin_id,
    plugins::{self, Found, format_name, format_tag, formats_mixed, name_with_format},
    row,
};
use crate::{
    document::PrintRequest,
    layout::{BROWSER_INFO_HEIGHT, BROWSER_INSET, BROWSER_ROW_HEIGHT},
    messages::{Message, Notice, mixer as m, print},
    theme::{palette, unit},
};
use foil_audio::{
    EffectFailureKind,
    plugin::{self, BundleProblem, ChainConfig, PluginInfo, PluginKind, ScanMode, UnitSpec},
};
use foil_project::session::{
    ChannelId, Command,
    effects::BuiltInEffect,
    routing::{PluginKey, PluginState, RoutingEdit, RoutingOp},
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
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    sync::Arc,
};

mod filters;
#[cfg(test)]
mod tests;

const RECENT_LIMIT: usize = 16;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum EffectType {
    Audio,
    /// An Audio Unit that also takes MIDI.
    Music,
}

impl EffectType {
    const ALL: [Self; 2] = [Self::Audio, Self::Music];

    fn of(key: &PluginKey) -> Self {
        match key {
            PluginKey::AudioUnit { component, .. }
                if component.component_type.to_be_bytes() == *b"aumf" =>
            {
                Self::Music
            }
            _ => Self::Audio,
        }
    }

    fn label(self) -> Message {
        match self {
            Self::Audio => copy::AUDIO_EFFECT,
            Self::Music => copy::MUSIC_EFFECT,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum EffectCollection {
    #[default]
    All,
    Favorites,
    Recent,
}

impl EffectCollection {
    const ALL: [Self; 3] = [Self::All, Self::Favorites, Self::Recent];

    fn label(self) -> Message {
        match self {
            Self::All => copy::ALL,
            Self::Favorites => m::EFFECT_FAVORITES,
            Self::Recent => m::EFFECT_RECENT,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EffectDestination {
    Insert(ChannelId),
    Send(ChannelId),
    Return,
}

#[derive(Clone)]
pub(crate) struct EffectDrag {
    key: PluginKey,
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
    key: PluginKey,
    kind: EffectType,
    vendor: SharedString,
    id: SharedString,
    name: SharedString,
    manufacturer: SharedString,
    stereo: bool,
    search: String,
}

impl From<PluginInfo> for Entry {
    fn from(info: PluginInfo) -> Self {
        Self {
            id: plugin_id(&info.key),
            kind: EffectType::of(&info.key),
            key: info.key,
            vendor: plugins::vendor_key(&info.maker),
            search: info.name.to_lowercase(),
            name: info.name.into(),
            manufacturer: info.maker.into(),
            stereo: info.stereo,
        }
    }
}

impl From<BuiltInEffect> for Entry {
    fn from(effect: BuiltInEffect) -> Self {
        Self::from(PluginInfo {
            key: PluginKey::BuiltIn(effect),
            name: effect.name().into(),
            maker: "Foil".into(),
            stereo: true,
        })
    }
}

struct ProbeFailure {
    kind: EffectFailureKind,
    reason: String,
    destination: EffectDestination,
    skipped: bool,
}

struct Probe {
    key: PluginKey,
    browser_scoped: bool,
    request: PluginRequest,
}

pub(super) struct Effects {
    serial: u64,
    entries: Vec<Entry>,
    formats_mixed: bool,
    problems: Vec<BundleProblem>,
    visible: Vec<BrowserRow>,
    failures: HashMap<PluginKey, ProbeFailure>,
    scanned: bool,
    scan: Option<PluginRequest>,
    scan_error: Option<Notice>,
    probe: Option<Probe>,
    types: BTreeSet<EffectType>,
    vendors: BTreeSet<SharedString>,
    type_options: Vec<EffectType>,
    vendor_options: Vec<(SharedString, SharedString)>,
    filters_open: bool,
    filter_focus: FocusHandle,
    filter_scroll: ScrollHandle,
    favorites: HashSet<PluginKey>,
    recent: VecDeque<PluginKey>,
    collection: EffectCollection,
}

impl Effects {
    pub(super) fn new(cx: &App) -> Self {
        let mut effects = Self {
            serial: 0,
            entries: Vec::new(),
            formats_mixed: false,
            problems: Vec::new(),
            visible: Vec::new(),
            failures: HashMap::new(),
            scanned: false,
            scan: None,
            scan_error: None,
            probe: None,
            types: BTreeSet::new(),
            vendors: BTreeSet::new(),
            type_options: Vec::new(),
            vendor_options: Vec::new(),
            filters_open: false,
            filter_focus: cx.focus_handle().tab_stop(true),
            filter_scroll: ScrollHandle::new(),
            favorites: HashSet::new(),
            recent: VecDeque::new(),
            collection: EffectCollection::default(),
        };
        effects.install_catalog(Vec::new());
        effects
    }

    pub(super) fn recent_first(&self) -> bool {
        self.collection == EffectCollection::Recent
    }

    /// Lists Foil's own effects ahead of the `installed` plug-ins.
    fn install_catalog(&mut self, installed: Vec<Entry>) {
        let entries: Vec<Entry> = BuiltInEffect::ALL
            .iter()
            .map(|&effect| Entry::from(effect))
            .chain(installed)
            .collect();
        let mut vendors = BTreeMap::new();
        let mut types = BTreeSet::new();
        let keys: HashSet<_> = entries
            .iter()
            .map(|entry| {
                types.insert(entry.kind);
                vendors
                    .entry(entry.vendor.clone())
                    .or_insert_with(|| entry.manufacturer.clone());
                entry.key.clone()
            })
            .collect();
        self.types.retain(|kind| types.contains(kind));
        self.vendors.retain(|vendor| vendors.contains_key(vendor));
        self.type_options = EffectType::ALL
            .into_iter()
            .filter(|kind| types.contains(kind))
            .collect();
        self.vendor_options = vendors.into_iter().collect();
        self.favorites.retain(|key| keys.contains(key));
        self.recent.retain(|key| keys.contains(key));
        self.failures.retain(|key, _| keys.contains(key));
        self.formats_mixed = formats_mixed(keys.iter().filter(|key| key.built_in().is_none()));
        self.entries = entries;
    }

    fn install_search(&mut self, mut found: Found) {
        let listed = std::mem::take(&mut self.entries);
        found.keep_listed_units(listed.into_iter().map(Entry::into_info));
        self.problems = found.problems;
        self.scan_error = found
            .au_error
            .map(|error| Notice::detail(m::SCAN_FAILED, error));
        self.install_catalog(found.plugins.into_iter().map(Entry::from).collect());
    }

    fn matches(&self, entry: &Entry, query: &str) -> bool {
        entry.search.contains(query)
            && (self.types.is_empty() || self.types.contains(&entry.kind))
            && (self.vendors.is_empty() || self.vendors.contains(&entry.vendor))
            && (self.collection != EffectCollection::Favorites
                || self.favorites.contains(&entry.key))
    }

    /// The format to name beside a plug-in. Foil's own effects have none.
    fn format_of(&self, key: &PluginKey) -> Option<&'static str> {
        (self.formats_mixed && key.built_in().is_none()).then(|| format_name(key))
    }

    pub(super) fn filter(&mut self, tab: &TabState) {
        self.visible = if self.recent_first() {
            tab.tree(
                self.recent.iter().filter_map(|key| {
                    let ix = self.entries.iter().position(|entry| entry.key == *key)?;
                    self.matches(&self.entries[ix], &tab.query)
                        .then_some((ix, None))
                }),
                false,
            )
        } else {
            let expand = self.collection == EffectCollection::Favorites
                || !self.types.is_empty()
                || !self.vendors.is_empty();
            tab.tree(
                self.entries
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| self.matches(entry, &tab.query))
                    .map(|(ix, entry)| (ix, entry.group(tab.sort))),
                expand,
            )
        };
    }

    fn visible_entry(&self, key: &PluginKey) -> Option<&Entry> {
        self.visible.iter().find_map(|row| match row {
            BrowserRow::Item { index, .. } if self.entries[*index].key == *key => {
                Some(&self.entries[*index])
            }
            _ => None,
        })
    }

    fn remember_insertion(&mut self, key: PluginKey) {
        self.recent.retain(|old| *old != key);
        self.recent.push_front(key);
        self.recent.truncate(RECENT_LIMIT);
    }
}

impl Entry {
    fn into_info(self) -> PluginInfo {
        PluginInfo {
            key: self.key,
            name: self.name.into(),
            maker: self.manufacturer.into(),
            stereo: self.stereo,
        }
    }

    fn group(&self, sort: Sort) -> Option<Group> {
        // Ungrouped rows lead the tree, so Foil's own effects show without opening a group.
        if self.key.built_in().is_some() {
            return None;
        }
        match sort {
            Sort::Vendor => Some(Group {
                id: plugins::vendor_group(&self.manufacturer),
                name: GroupName::Text(self.manufacturer.clone()),
            }),
            Sort::Type => Some(Group {
                id: match self.kind {
                    EffectType::Audio => "browser-group-type-audio",
                    EffectType::Music => "browser-group-type-music",
                }
                .into(),
                name: GroupName::Message(self.kind.label()),
            }),
            _ => None,
        }
    }

    fn metadata(&self, cx: &App) -> SharedString {
        let version = match &self.key {
            PluginKey::AudioUnit { version, .. } => format!(
                "{}.{}.{}",
                version >> 16,
                (version >> 8) & 255,
                version & 255
            ),
            PluginKey::Clap { version, .. } | PluginKey::Vst3 { version, .. } => {
                version.as_ref().to_owned()
            }
            PluginKey::BuiltIn(_) => String::new(),
        };
        let stereo = if self.stereo {
            m::STEREO
        } else {
            m::STEREO_UNCONFIRMED
        };
        // CLAP and VST3 plug-ins may leave their maker or version out.
        [
            self.manufacturer.as_str(),
            version.as_str(),
            stereo.text(cx),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
        .into()
    }
}

impl FoilApp {
    pub(super) fn refresh_effect_results(&mut self) {
        let tab = &mut self.browser.tabs[BrowserTab::Effects as usize];
        let effects = &mut self.browser.effects;
        effects.filter(tab);
        if tab.selected.as_ref().is_some_and(|id| {
            !effects.visible.iter().any(|row| match row {
                BrowserRow::Group { group, .. } => group.id == *id,
                BrowserRow::Item { index, .. } => effects.entries[*index].id == *id,
            })
        }) {
            tab.selected = None;
        }
    }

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
                self.scan_effects(ScanMode::Changed, window, cx);
            }
        } else {
            self.hide_effects();
        }
    }

    pub(crate) fn show_effects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_browser_tab(BrowserTab::Effects, window, cx);
    }

    fn rescan_effects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.scan_effects(ScanMode::RetryFailed, window, cx);
    }

    fn scan_effects(&mut self, mode: ScanMode, window: &mut Window, cx: &mut Context<Self>) {
        if !self.effects_shown(window) || self.browser.effects.scan.is_some() {
            return;
        }
        let stamp = self.effect_stamp();
        self.browser.effects.serial += 1;
        let serial = self.browser.effects.serial;
        let cancel = plugin::Cancellation::default();
        let request = cancel.clone();
        let work =
            cx.background_spawn(async move { plugins::find(PluginKind::Effect, mode, &request) });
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
                    app.scan_effects(mode, window, cx);
                    return;
                }
                match result {
                    Ok(found) => {
                        let was_focused = app.browser.effect_focus.is_focused(window);
                        app.accept_effects(found);
                        if was_focused
                            && app.browser.tabs[BrowserTab::Effects as usize]
                                .selected
                                .is_none()
                        {
                            app.browser.effects.filter_focus.focus(window, cx);
                        }
                    }
                    Err(error) => {
                        app.browser.effects.scanned = true;
                        app.browser.effects.scan_error = Some(Notice::detail(m::SCAN_FAILED, error))
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.browser.effects.scan_error = None;
        self.browser.effects.scan = Some(PluginRequest {
            serial,
            cancel,
            _task: task,
        });
        cx.notify();
    }

    pub(super) fn accept_effects(&mut self, found: Found) {
        self.browser.effects.scan = None;
        self.browser.effects.scanned = true;
        self.browser.effects.install_search(found);
        self.refresh_effect_results();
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
                EffectDestination::Insert(channel) => {
                    self.session.channel(channel).is_some() && !self.session.is_frozen(channel)
                }
                EffectDestination::Send(source) => {
                    source.can_send() && self.session.channel(source).is_some()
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
        if self.effect_stamp() == drag.stamp {
            self.probe_visible_effect(drag.key.clone(), destination, window, cx);
        }
    }

    fn probe_visible_effect(
        &mut self,
        key: PluginKey,
        destination: EffectDestination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.effects_shown(window) && self.browser.effects.visible_entry(&key).is_some() {
            self.probe_effect(key, destination, window, cx);
        }
    }

    fn probe_effect(
        &mut self,
        key: PluginKey,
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
        if self.browser.effects.visible_entry(&key).is_some() {
            self.browser.tabs[BrowserTab::Effects as usize].selected = Some(entry.id.clone());
        }
        // Foil runs its own effects, so there is nothing to probe.
        if let Some(effect) = key.built_in() {
            let unit = match destination {
                EffectDestination::Insert(channel) => effect.unit_on(channel),
                EffectDestination::Send(_) | EffectDestination::Return => effect.unit(),
            };
            self.insert_effect(key, unit, destination, window, cx);
            return;
        }
        let stamp = self.effect_stamp();
        let browser_scoped = self.effects_shown(window);
        self.browser.effects.serial += 1;
        let serial = self.browser.effects.serial;
        let (rate_hz, frames) = self
            .audio
            .as_ref()
            .map_or((48_000, 512), |audio| audio.plugin_probe_format());
        let cancel = plugin::Cancellation::default();
        let request = cancel.clone();
        let probed = key.clone();
        let probing = key.clone();
        let work = cx.background_spawn(async move {
            let unit = UnitSpec::new(probed, Arc::from([]));
            plugin::probe_cancellable(&unit, ChainConfig::new(rate_hz, frames, false), &request)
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
                if app.effect_stamp() != stamp
                    || !app.allows_effect_destination(destination)
                    || !app
                        .browser
                        .effects
                        .entries
                        .iter()
                        .any(|entry| entry.key == key)
                {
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
                let unit = PluginState::new(key.clone(), name.as_ref(), Arc::from([]));
                app.insert_effect(key, unit, destination, window, cx);
            })
            .ok();
        });
        self.browser.effects.probe = Some(Probe {
            key: probing,
            browser_scoped,
            request: PluginRequest {
                serial,
                cancel,
                _task: task,
            },
        });
        cx.notify();
    }

    fn insert_effect(
        &mut self,
        key: PluginKey,
        unit: PluginState,
        destination: EffectDestination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let op = match destination {
            EffectDestination::Insert(channel) => {
                let Some(target) = self.session.channel(channel) else {
                    return;
                };
                // Mastering ends in its limiter, so a new effect goes before it.
                let limiter = usize::from(channel == ChannelId::Mastering);
                RoutingOp::Insert {
                    channel,
                    index: target.inserts().len() - limiter,
                    unit,
                }
            }
            EffectDestination::Send(source) => RoutingOp::AddReturn {
                source: Some(source),
                unit,
            },
            EffectDestination::Return => RoutingOp::AddReturn { source: None, unit },
        };
        let (origin, revision) = self.effect_stamp();
        self.routing_edit(op, window, cx);
        let (next_origin, next_revision) = self.effect_stamp();
        if next_origin == origin && next_revision > revision {
            self.browser.effects.remember_insertion(key);
            if self.browser.effects.recent_first() {
                self.refresh_effect_results();
            }
        }
        cx.notify();
    }

    pub(crate) fn effect_chooser(
        &self,
        id: SharedString,
        destination: EffectDestination,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let EffectDestination::Insert(channel) = destination
            && self.session.is_frozen(channel)
        {
            let label = print::UNFREEZE_TO_EDIT.text(cx);
            return button(id, "+")
                .xsmall()
                .px_1()
                .h_6()
                .flex_none()
                .tab_stop(true)
                .accessibility_label(label)
                .tooltip(label)
                .on_click(cx.listener(move |app, _, window, cx| {
                    app.open_print(PrintRequest::Unfreeze, channel, None, window, cx);
                }))
                .into_any_element();
        }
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
            .into_any_element()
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
            let key = entry.key.clone();
            let mut name = format!("{} · {}", entry.name, entry.manufacturer);
            if let Some(format) = self.browser.effects.format_of(&entry.key) {
                name.push_str(" · ");
                name.push_str(format);
            }
            let view = view.clone();
            menu = menu.item(PopupMenuItem::new(name).on_click(move |_, window, cx| {
                view.update(cx, |app, cx| {
                    app.probe_effect(key.clone(), destination, window, cx)
                })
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
                if effects.collection == EffectCollection::Favorites
                    && effects.favorites.is_empty()
                {
                    m::NO_EFFECT_FAVORITES
                } else if effects.recent_first() && effects.recent.is_empty() {
                    m::NO_RECENT_EFFECTS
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
            .child(self.effect_filter_bar(cx))
            .when(effects.filters_open, |panel| {
                panel.child(self.effect_filter_options(cx))
            })
            .child(
                browser_breadcrumb(BrowserTab::Effects, cx)
                    .child(self.effect_collection_menu(cx))
                    .child(div().flex_1().min_w_0())
                    .child(
                        button("effects-rescan", m::RESCAN_SHORT.text(cx))
                            .h_5()
                            .accessibility_label(m::RESCAN.text(cx))
                            .tooltip(m::RESCAN.text(cx))
                            .disabled(effects.scan.is_some())
                            .on_click(
                                cx.listener(|app, _, window, cx| app.rescan_effects(window, cx)),
                            ),
                    ),
            )
            .children(Self::plugin_problems(
                "effects-problems",
                &effects.problems,
                effects.scan.is_some(),
                Self::rescan_effects,
                cx,
            ))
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
                    .when(
                        effects.visible.is_empty() && self.effect_conditions(),
                        |panel| {
                            panel.child(
                                div().px(unit(BROWSER_INSET)).child(
                                    button(
                                        "effects-reset-conditions",
                                        m::RESET_EFFECT_SEARCH.text(cx),
                                    )
                                    .xsmall()
                                    .on_click(cx.listener(
                                        |app, _, window, cx| {
                                            app.reset_effect_conditions(window, cx);
                                        },
                                    )),
                                ),
                            )
                        },
                    )
                    .child(list)
                    .vertical_scrollbar(&scroll),
            )
            .child(self.effects_detail(cx))
    }

    fn effect_status(&self, key: &PluginKey, cx: &App) -> Option<SharedString> {
        let failure = self.browser.effects.failures.get(key);
        let pending = self
            .browser
            .effects
            .probe
            .as_ref()
            .is_some_and(|probe| probe.key == *key);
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
                std::iter::once(entry.metadata(cx)).chain(self.effect_status(&entry.key, cx)),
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
        let key = entry.key.clone();
        let id = entry.id.clone();
        let failure = self.browser.effects.failures.get(&key);
        let selected = self.browser.tabs[BrowserTab::Effects as usize]
            .selected
            .as_ref()
            == Some(&id);
        let view = view.clone();
        let select_view = view.clone();
        let selected_id = id.clone();
        let label = m::EFFECT_OPTIONS.text(cx);
        let format = self.browser.effects.format_of(&key);
        let name = name_with_format(&entry.name, format);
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
            .accessibility_label(format!("{name} · {label}"))
            .tooltip(label)
            .disabled(self.browser.effects.probe.is_some())
            .dropdown_menu({
                let key = key.clone();
                move |mut menu, _, cx| {
                    let Some(app) = view.upgrade() else {
                        return menu;
                    };
                    let app = app.read(cx);
                    let channel = app.selected;
                    let favorite = app.browser.effects.favorites.contains(&key);
                    menu = menu
                        .item(
                            PopupMenuItem::new(
                                if favorite {
                                    m::UNFAVORITE_EFFECT
                                } else {
                                    m::FAVORITE_EFFECT
                                }
                                .text(cx),
                            )
                            .on_click({
                                let view = view.clone();
                                let key = key.clone();
                                move |_, window, cx| {
                                    view.update(cx, |app, cx| {
                                        app.toggle_effect_favorite(key.clone(), window, cx)
                                    })
                                    .ok();
                                }
                            }),
                        )
                        .separator();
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
                        let key = key.clone();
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
                        menu =
                            menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                                view.update(cx, |app, cx| {
                                    app.probe_visible_effect(key.clone(), destination, window, cx)
                                })
                                .ok();
                            }));
                    }
                    if let Some(failure) = app.browser.effects.failures.get(&key) {
                        let destination = failure.destination;
                        let retry = view.clone();
                        let retry_key = key.clone();
                        menu = menu.item(PopupMenuItem::new(m::RETRY.text(cx)).on_click(
                            move |_, window, cx| {
                                retry
                                    .update(cx, |app, cx| {
                                        app.probe_visible_effect(
                                            retry_key.clone(),
                                            destination,
                                            window,
                                            cx,
                                        )
                                    })
                                    .ok();
                            },
                        ));
                        let skip = view.clone();
                        let key = key.clone();
                        menu = menu.item(
                            PopupMenuItem::new(
                                if failure.skipped { m::UNSKIP } else { m::SKIP }.text(cx),
                            )
                            .on_click(move |_, _, cx| {
                                skip.update(cx, |app, cx| {
                                    if let Some(saved) = app.browser.effects.failures.get_mut(&key)
                                    {
                                        saved.skipped = !saved.skipped;
                                    }
                                    cx.notify();
                                })
                                .ok();
                            }),
                        );
                    }
                    menu
                }
            });
        row()
            .id(id.clone())
            .test_support()
            .role(Role::Group)
            .aria_label(name.clone())
            .h(unit(BROWSER_ROW_HEIGHT))
            .w_full()
            .min_w_0()
            // Leave room for the overlay scrollbar so it never covers the options button.
            .pr_4()
            .when(selected, |row| row.bg(colors.selected))
            .when(
                !failure.is_some_and(|failure| failure.skipped)
                    && self.browser.effects.probe.is_none(),
                |element| {
                    element.on_drag(
                        EffectDrag {
                            key: key.clone(),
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
                        let key = key.clone();
                        move |_: &InsertEffect, window, cx| {
                            view.update(cx, |app, cx| {
                                app.probe_visible_effect(
                                    key.clone(),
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
                            .accessibility_label(name.clone())
                            .tooltip(name)
                            .child(
                                browser_tree_item(
                                    usize::from(nested),
                                    None,
                                    StudioIcon::Effects,
                                    entry.name.clone(),
                                    cx,
                                )
                                .children(format.map(|format| format_tag(format, cx)))
                                .when(
                                    self.effect_status(&entry.key, cx).is_some(),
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
                                        if !app.effects_shown(window)
                                            || app.browser.effects.visible_entry(&key).is_none()
                                        {
                                            return;
                                        }
                                        app.browser.tabs[BrowserTab::Effects as usize].selected =
                                            Some(selected_id.clone());
                                        if matches!(event, ClickEvent::Keyboard(_))
                                            || event.click_count() == 2
                                        {
                                            app.probe_effect(
                                                key.clone(),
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
