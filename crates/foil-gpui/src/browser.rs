use crate::{
    app_assets::StudioIcon,
    arrange::{FoilApp, button, column, row, text_input},
    layout::{
        BROWSER_BAR_HEIGHT, BROWSER_CARD_GAP, BROWSER_CARD_HEIGHT, BROWSER_INFO_HEIGHT,
        BROWSER_INSET, BROWSER_ROW_HEIGHT, BROWSER_SEARCH_HEIGHT, BROWSER_TAB_GAP,
        BROWSER_TAB_WIDTH, BROWSER_TREE_INDENT, Side,
    },
    messages::{self as m, browser as copy},
    theme::{BAR_CAPTION_SIZE, BODY_SIZE, BROWSER_TITLE_SIZE, LABEL_SIZE, palette, unit},
};
use foil_audio::plugin::Cancellation;
use foil_project::session::{Session, midi::PIANO_NAME, routing::PluginKey};
use gpui_kit::{
    component::{
        Disableable, Selectable, Sizable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        input::{InputEvent, InputState},
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    },
    prelude::*,
    *,
};
use std::collections::{BTreeMap, HashMap};

mod collection;
use collection::Catalogue;

mod effects;
mod files;
mod instruments;
mod plugins;
use effects::Effects;
pub(crate) use effects::{EffectDestination, EffectDrag};
use files::Files;
pub(crate) use files::check_local_file;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BrowserTab {
    Instruments,
    Effects,
    Files,
    Pool,
    Home,
}

impl BrowserTab {
    const CONTENTS: [Self; 4] = [Self::Instruments, Self::Effects, Self::Files, Self::Pool];
    const ALL: [Self; 5] = [
        Self::Home,
        Self::Instruments,
        Self::Effects,
        Self::Files,
        Self::Pool,
    ];

    const fn id(self) -> &'static str {
        match self {
            Self::Instruments => "browser-tab-instruments",
            Self::Effects => "browser-tab-effects",
            Self::Files => "browser-tab-files",
            Self::Pool => "browser-tab-pool",
            Self::Home => "browser-tab-home",
        }
    }

    const fn label(self) -> m::Message {
        match self {
            Self::Instruments => copy::INSTRUMENTS,
            Self::Effects => copy::EFFECTS,
            Self::Files => copy::FILES,
            Self::Pool => copy::POOL,
            Self::Home => copy::HOME,
        }
    }

    const fn icon(self) -> StudioIcon {
        match self {
            Self::Instruments => StudioIcon::Instruments,
            Self::Effects => StudioIcon::Effects,
            Self::Files => StudioIcon::Files,
            Self::Pool => StudioIcon::Pool,
            Self::Home => StudioIcon::BrowserHome,
        }
    }

    const fn search(self) -> m::Message {
        match self {
            Self::Instruments => copy::SEARCH_INSTRUMENTS,
            Self::Effects => copy::SEARCH_EFFECTS,
            Self::Files => copy::SEARCH_FILES,
            Self::Pool => copy::SEARCH_POOL,
            Self::Home => copy::HOME,
        }
    }

    const fn collapsible_search(self) -> bool {
        matches!(self, Self::Instruments | Self::Files | Self::Pool)
    }

    const fn sort_modes(self) -> &'static [Sort] {
        match self {
            Self::Instruments | Self::Effects => &[Sort::All, Sort::Vendor, Sort::Type],
            Self::Pool => &[
                Sort::All,
                Sort::Track,
                Sort::Location,
                Sort::Take,
                Sort::Recording,
            ],
            Self::Home | Self::Files => &[],
        }
    }
}

// The tab glyphs are wider than they are tall; their ink height is about 13 pt.
const TAB_ICON_SIZE: Rems = unit(19.);

pub(crate) fn panel_tab_button(
    id: &'static str,
    name: impl Into<SharedString>,
    icon: StudioIcon,
    selected: bool,
    cx: &App,
) -> Button {
    let name = name.into();
    panel_tab(id, selected, cx)
        .w_6()
        .child(icon.icon().size(TAB_ICON_SIZE))
        .accessibility_label(name.clone())
        .tooltip(name)
}

/// The side panel's tab surface; the caller sets its width, content and name.
pub(crate) fn panel_tab(id: impl Into<ElementId>, selected: bool, cx: &App) -> Button {
    let p = palette(cx);
    Button::new(id)
        .xsmall()
        .relative()
        .h_full()
        .p_0()
        .rounded_none()
        .rounded_t(unit(3.))
        .custom(
            ButtonCustomVariant::new(cx)
                .foreground(if selected {
                    p.tool_selected_icon
                } else {
                    p.secondary
                })
                .hover(p.hover)
                .active(if selected { p.panel } else { p.selected }),
        )
        .selected(selected)
        .when(selected, |tab| {
            tab.border_t_1()
                .border_color(p.browser_tab_highlight)
                .child(
                    div()
                        .absolute()
                        .right_0()
                        .top_0()
                        .bottom_0()
                        .w(px(1.))
                        .bg(p.browser_tab_separator),
                )
        })
}

actions!(
    foil_browser,
    [
        ShowFiles,
        PreviousFile,
        NextFile,
        FirstFile,
        LastFile,
        OpenFile,
        PlaceFile,
        InsertInstrument,
        InsertEffect,
        CloseSearch
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    let add = if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    };
    cx.bind_keys([
        KeyBinding::new("f9", ShowFiles, Some("Foil")),
        KeyBinding::new("up", PreviousFile, Some("FoilFileList")),
        KeyBinding::new("down", NextFile, Some("FoilFileList")),
        KeyBinding::new("home", FirstFile, Some("FoilFileList")),
        KeyBinding::new("end", LastFile, Some("FoilFileList")),
        KeyBinding::new("enter", OpenFile, Some("FoilFileList")),
        KeyBinding::new("enter", InsertInstrument, Some("FoilBrowserInstrument")),
        KeyBinding::new("enter", InsertEffect, Some("FoilBrowserEffect")),
        KeyBinding::new("escape", CloseSearch, Some("FoilBrowserSearch")),
        KeyBinding::new("escape", CloseSearch, Some("FoilBrowserSearch > Input")),
        KeyBinding::new(add, PlaceFile, Some("FoilBrowserFiles")),
    ]);
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Sort {
    All,
    Vendor,
    Type,
    Track,
    Location,
    Take,
    Recording,
}

impl Sort {
    const fn label(self) -> m::Message {
        match self {
            Self::All => copy::ALL,
            Self::Vendor => copy::VENDOR,
            Self::Type => copy::TYPE,
            Self::Track => copy::TRACK,
            Self::Location => copy::LOCATION,
            Self::Take => copy::TAKE,
            Self::Recording => copy::RECORDING_SORT,
        }
    }

    const fn id(self) -> &'static str {
        match self {
            Self::All => "browser-sort-all",
            Self::Vendor => "browser-sort-vendor",
            Self::Type => "browser-sort-type",
            Self::Track => "browser-sort-track",
            Self::Location => "browser-sort-location",
            Self::Take => "browser-sort-take",
            Self::Recording => "browser-sort-recording",
        }
    }
}

enum GroupName {
    Text(SharedString),
    Message(m::Message),
}

struct Group {
    id: SharedString,
    name: GroupName,
}

impl Group {
    fn label(&self, cx: &App) -> SharedString {
        match &self.name {
            GroupName::Text(name) => name.clone(),
            GroupName::Message(message) => message.text(cx).into(),
        }
    }
}

enum BrowserRow {
    Group { group: Group, expanded: bool },
    Item { index: usize, nested: bool },
}

struct TabState {
    input: Entity<InputState>,
    search_open: bool,
    query: String,
    selected: Option<SharedString>,
    sort: Sort,
    group_focus: FocusHandle,
    disclosure: HashMap<SharedString, bool>,
    search_disclosure: HashMap<SharedString, bool>,
    scroll: UniformListScrollHandle,
    _subscription: Subscription,
}

impl TabState {
    fn disclosure(&self) -> &HashMap<SharedString, bool> {
        if self.query.is_empty() {
            &self.disclosure
        } else {
            &self.search_disclosure
        }
    }

    fn toggle_group(&mut self, id: SharedString, expanded: bool) {
        let disclosure = if self.query.is_empty() {
            &mut self.disclosure
        } else {
            &mut self.search_disclosure
        };
        disclosure.insert(id.clone(), !expanded);
        self.selected = Some(id);
    }

    fn tree(
        &self,
        entries: impl Iterator<Item = (usize, Option<Group>)>,
        expand: bool,
    ) -> Vec<BrowserRow> {
        let mut rows = Vec::new();
        let mut groups = BTreeMap::new();
        for (index, group) in entries {
            if let Some(group) = group {
                groups
                    .entry(group.id.clone())
                    .or_insert_with(|| (group, Vec::new()))
                    .1
                    .push(index);
            } else {
                rows.push(BrowserRow::Item {
                    index,
                    nested: false,
                });
            }
        }
        for (group, indices) in groups.into_values() {
            let expanded = self
                .disclosure()
                .get(&group.id)
                .copied()
                .unwrap_or(expand || !self.query.is_empty());
            rows.push(BrowserRow::Group { group, expanded });
            if expanded {
                rows.extend(indices.into_iter().map(|index| BrowserRow::Item {
                    index,
                    nested: true,
                }));
            }
        }
        rows
    }
}

pub(crate) fn plugin_id(key: &PluginKey) -> SharedString {
    match key {
        PluginKey::AudioUnit { component, version } => format!(
            "au-{:08x}-{:08x}-{:08x}-{version}",
            component.component_type, component.subtype, component.manufacturer
        ),
        PluginKey::Clap { id, version, .. } => format!("clap-{id}-{version}"),
        PluginKey::Vst3 { class, version, .. } => format!("vst3-{class}-{version}"),
        PluginKey::BuiltIn(effect) => format!("foil-{}", effect.id()),
    }
    .into()
}

struct PluginRequest {
    serial: u64,
    cancel: Cancellation,
    _task: Task<()>,
}

impl Drop for PluginRequest {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InstrumentDrag {
    pub(crate) key: Option<PluginKey>,
    pub(crate) name: SharedString,
    pub(crate) stamp: (u64, u64),
}

impl Render for InstrumentDrag {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        div()
            .px_2()
            .h_6()
            .bg(p.control)
            .text_color(p.text)
            .child(self.name.clone())
    }
}

pub(crate) struct BrowserState {
    pub input: Entity<InputState>,
    active: BrowserTab,
    tabs: [TabState; 4],
    home_focus: FocusHandle,
    search_focus: FocusHandle,
    instruments: instruments::Instruments,
    effect_focus: FocusHandle,
    catalogue: Catalogue,
    files: Files,
    effects: Effects,
}

impl BrowserState {
    pub fn new(session: &Session, window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        let active = if session.is_demo() {
            BrowserTab::Instruments
        } else {
            BrowserTab::Home
        };
        let tabs = BrowserTab::CONTENTS.map(|tab| {
            let placeholder = tab.search().text(cx);
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            let subscription = cx.subscribe_in(
                &input,
                window,
                move |app, input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        let value = input.read(cx).value();
                        let query = value.trim().to_lowercase();
                        let state = &mut app.browser.tabs[tab as usize];
                        let closed = state.search_open && value.is_empty();
                        if closed {
                            state.search_open = false;
                            if input.focus_handle(cx).is_focused(window) {
                                app.browser.search_focus.focus(window, cx);
                            }
                        }
                        let changed = state.query != query;
                        if changed {
                            state.query = query;
                            state.search_disclosure.clear();
                            app.refresh_browser_contents(tab);
                            if tab == BrowserTab::Files && app.browser.active == tab {
                                app.scan_browser_files(window, cx);
                            }
                        }
                        if closed || changed {
                            cx.notify();
                        }
                    }
                },
            );
            TabState {
                input,
                search_open: false,
                query: String::new(),
                selected: None,
                sort: if matches!(tab, BrowserTab::Instruments | BrowserTab::Effects) {
                    Sort::Vendor
                } else {
                    Sort::All
                },
                group_focus: cx.focus_handle().tab_stop(true),
                disclosure: HashMap::new(),
                search_disclosure: HashMap::new(),
                scroll: UniformListScrollHandle::new(),
                _subscription: subscription,
            }
        });
        let mut browser = Self {
            input: tabs[BrowserTab::Instruments as usize].input.clone(),
            active,
            tabs,
            home_focus: cx.focus_handle().tab_stop(true),
            search_focus: cx.focus_handle().tab_stop(true),
            instruments: instruments::Instruments::new(cx),
            effect_focus: cx.focus_handle().tab_stop(true),
            catalogue: Catalogue::default(),
            files: Files::new(window, cx),
            effects: Effects::new(cx),
        };
        browser.reconcile(session);
        // Foil's own effects are listed before the first search.
        browser
            .effects
            .filter(&browser.tabs[BrowserTab::Effects as usize]);
        browser
    }

    pub(crate) fn relocalize(&self, window: &mut Window, cx: &mut Context<FoilApp>) {
        for tab in BrowserTab::CONTENTS {
            let placeholder = tab.search().text(cx);
            self.tabs[tab as usize].input.update(cx, |state, cx| {
                state.set_placeholder(placeholder, window, cx);
            });
        }
    }

    pub(crate) fn reconcile(&mut self, session: &Session) {
        self.catalogue
            .reconcile(session, &mut self.tabs, &self.instruments.entries);
    }

    fn search_visible(&self, tab: BrowserTab) -> bool {
        tab == BrowserTab::Effects
            || (tab.collapsible_search()
                && self.tabs[tab as usize].search_open
                && (tab != BrowserTab::Files || self.files.folder_search_focus().is_none()))
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut App) {
        if self.active == BrowserTab::Instruments && self.instruments.focus_choice(window, cx) {
            return;
        }
        if self.active == BrowserTab::Home {
            self.home_focus.focus(window, cx);
        } else if self.search_visible(self.active) {
            self.input.focus_handle(cx).focus(window, cx);
        } else if self.active == BrowserTab::Files
            && self.tabs[BrowserTab::Files as usize].search_open
            && let Some(folder) = self.files.folder_search_focus()
        {
            folder.focus(window, cx);
        } else {
            self.search_focus.focus(window, cx);
        }
    }
}

impl FoilApp {
    pub(crate) fn show_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.composing(cx)
            && !self.audio_modal()
            && !self.import.modal()
            && !self.browser_picker_open()
        {
            self.set_browser_tab(BrowserTab::Files, window, cx);
        }
    }

    fn set_browser_tab(&mut self, tab: BrowserTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.browser.active != tab {
            self.hide_browser_files(cx);
            if self.browser.active == BrowserTab::Effects {
                self.hide_effects();
            }
            if self.browser.active == BrowserTab::Instruments {
                self.hide_instruments();
            }
            self.browser.active = tab;
            if tab != BrowserTab::Home {
                self.browser.input = self.browser.tabs[tab as usize].input.clone();
            }
        }
        self.side(Some(Side::Browser), window, cx);
    }

    fn return_to_timeline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panels.side == Some(Side::Browser) {
            self.hide_browser_files(cx);
            self.hide_effects();
            self.hide_instruments();
            self.panels.set_side(self.previous_side);
        }
        self.panels.arrange();
        self.resize_timeline(window);
        if self.session.is_demo() {
            self.focus_timeline_channel(self.selected, window, cx);
        } else if let Some(id) = self.clip_id() {
            self.focus_timeline_clip(id, window, cx);
        } else {
            self.time.focus_ruler(window, cx);
        }
        self.refresh_waveforms(window);
        cx.notify();
    }

    /// The Browser's tabs as menu items, for a header too narrow to show them.
    pub(crate) fn browser_overflow_items(
        &self,
        menu: PopupMenu,
        app: &WeakEntity<Self>,
        cx: &App,
    ) -> PopupMenu {
        BrowserTab::ALL.into_iter().fold(menu, |menu, tab| {
            let app = app.clone();
            menu.item(
                PopupMenuItem::new(tab.label().text(cx))
                    .checked(self.browser.active == tab)
                    .on_click(move |_, window, cx| {
                        let app = app.clone();
                        window.defer(cx, move |window, cx| {
                            app.update(cx, |app, cx| app.set_browser_tab(tab, window, cx))
                                .ok(); // The window closed.
                        });
                    }),
            )
        })
    }

    pub(crate) fn browser_tabs(&self, cx: &Context<Self>) -> Div {
        row()
            .h_full()
            .gap(unit(BROWSER_TAB_GAP))
            .children(BrowserTab::ALL.into_iter().map(|tab| {
                let selected = self.browser.active == tab;
                panel_tab_button(tab.id(), tab.label().text(cx), tab.icon(), selected, cx)
                    .w(unit(BROWSER_TAB_WIDTH))
                    .toggled(selected)
                    .on_click(
                        cx.listener(move |app, _, window, cx| app.set_browser_tab(tab, window, cx)),
                    )
            }))
    }

    pub fn browser_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let active = self.browser.active;
        let contents = match active {
            BrowserTab::Home => self.browser_home(cx).into_any_element(),
            BrowserTab::Files => self.browser_files(cx).into_any_element(),
            BrowserTab::Effects if !self.session.is_demo() => {
                self.effects_panel(cx).into_any_element()
            }
            _ => self.browser_catalogue(cx).into_any_element(),
        };
        let mut panel = column()
            .flex_1()
            .min_h_0()
            .text_color(p.text)
            .text_size(BODY_SIZE);
        let presets = active == BrowserTab::Instruments && self.browser.instruments.presets();
        if active == BrowserTab::Home {
            panel = panel.child(self.browser_home_search(cx));
        } else if !presets && !active.sort_modes().is_empty() {
            panel = panel.child(self.browser_sort_row(active, cx));
        }
        if !presets && active != BrowserTab::Files && self.browser.search_visible(active) {
            panel = panel.child(self.browser_search(active, cx));
        }
        let return_button = button("return-timeline", m::RETURN_TIMELINE.text(cx))
            .xsmall()
            .on_click(cx.listener(|app, _, window, cx| app.return_to_timeline(window, cx)));
        panel
            .child(contents)
            .child(
                div()
                    .flex_none()
                    .px(unit(BROWSER_INSET))
                    .child(return_button),
            )
            .into_any_element()
    }

    fn browser_search_button(&self, tab: BrowserTab, cx: &Context<Self>) -> Button {
        let state = &self.browser.tabs[tab as usize];
        browser_icon_button("browser-search", tab.search().text(cx), cx)
            .track_focus(&self.browser.search_focus)
            .aria_expanded(state.search_open)
            .child(StudioIcon::Search.icon().size(unit(14.)))
            .on_click(cx.listener(move |app, _, window, cx| {
                app.browser.tabs[tab as usize].search_open = true;
                app.browser.focus(window, cx);
                cx.notify();
            }))
    }

    fn close_browser_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = &mut self.browser.tabs[self.browser.active as usize];
        if state.input.read(cx).is_composing() {
            state.input.update(cx, |input, cx| {
                EntityInputHandler::unmark_text(input, window, cx)
            });
            return;
        }
        state.search_open = false;
        state.input.update(cx, |input, cx| input.clean(window, cx));
        self.browser.search_focus.focus(window, cx);
        cx.notify();
    }

    fn browser_search(&self, active: BrowserTab, cx: &Context<Self>) -> Div {
        let p = palette(cx);
        let collapsible = active.collapsible_search();
        let search = text_input(&self.browser.input, cx)
            .xsmall()
            .h_5()
            .bg(p.panel)
            .border_color(p.outline)
            .text_size(BAR_CAPTION_SIZE)
            .cleanable(collapsible)
            .when(!collapsible, |search| {
                search.suffix(
                    StudioIcon::Search
                        .icon()
                        .size(unit(14.))
                        .text_color(p.caption),
                )
            })
            .id("search")
            .accessibility_id("search")
            .aria_label(active.search().text(cx));
        row()
            .flex_none()
            .h(unit(BROWSER_SEARCH_HEIGHT))
            .px(unit(BROWSER_INSET))
            .when(collapsible, |row| {
                row.key_context("FoilBrowserSearch").on_action(cx.listener(
                    |app, _: &CloseSearch, window, cx| app.close_browser_search(window, cx),
                ))
            })
            .child(search)
    }

    fn refresh_browser_contents(&mut self, tab: BrowserTab) {
        if tab == BrowserTab::Effects && !self.session.is_demo() {
            self.refresh_effect_results();
        } else if matches!(
            tab,
            BrowserTab::Instruments | BrowserTab::Effects | BrowserTab::Pool
        ) {
            let state = &self.browser.tabs[tab as usize];
            self.browser.catalogue.filter(tab, state);
        }
    }

    fn browser_sort_row(&self, tab: BrowserTab, cx: &Context<Self>) -> Div {
        let p = palette(cx);
        let active = self.browser.tabs[tab as usize].sort;
        let sort_locked = tab == BrowserTab::Effects
            && !self.session.is_demo()
            && self.browser.effects.recent_first();
        row()
            .min_h(unit(BROWSER_BAR_HEIGHT))
            .flex_none()
            .px(unit(BROWSER_INSET))
            .gap_1()
            .text_size(BAR_CAPTION_SIZE)
            .text_color(p.caption)
            .child(
                row()
                    .flex_1()
                    .min_w_0()
                    .flex_wrap()
                    .gap_1()
                    .child(copy::SORT.text(cx))
                    .children(tab.sort_modes().iter().copied().map(|sort| {
                        let selected = sort == active;
                        button(sort.id(), sort.label().text(cx))
                            .xsmall()
                            .p_1()
                            .toggled(selected)
                            .disabled(sort_locked)
                            .text_color(if selected { p.text } else { p.caption })
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if tab == BrowserTab::Effects
                                    && !app.session.is_demo()
                                    && app.browser.effects.recent_first()
                                {
                                    return;
                                }
                                let state = &mut app.browser.tabs[tab as usize];
                                state.sort = sort;
                                state.scroll.scroll_to_item(0, ScrollStrategy::Nearest);
                                app.refresh_browser_contents(tab);
                                cx.notify();
                            }))
                    })),
            )
            .when(tab.collapsible_search(), |row| {
                row.child(self.browser_search_button(tab, cx))
            })
    }

    fn browser_group_row(
        &self,
        tab: BrowserTab,
        group: &Group,
        expanded: bool,
        view: &WeakEntity<Self>,
        cx: &App,
    ) -> Button {
        let id = group.id.clone();
        let label = group.label(cx);
        let state = &self.browser.tabs[tab as usize];
        let selected = state.selected.as_ref() == Some(&id);
        let view = view.clone();
        browser_row(id.clone(), selected, cx)
            .when(selected, |row| row.track_focus(&state.group_focus))
            .aria_expanded(expanded)
            .accessibility_label(label.clone())
            .child(browser_tree_item(
                0,
                Some(expanded),
                StudioIcon::Folder,
                label,
                cx,
            ))
            .on_click(move |_, window, cx| {
                view.update(cx, |app, cx| {
                    let state = &mut app.browser.tabs[tab as usize];
                    state.toggle_group(id.clone(), expanded);
                    state.group_focus.focus(window, cx);
                    app.refresh_browser_contents(tab);
                    cx.notify();
                })
                .ok();
            })
    }

    fn browser_home_search(&self, cx: &Context<Self>) -> impl IntoElement {
        let app = cx.weak_entity();
        let title = copy::SEARCH_IN.text(cx);
        row().h_8().flex_none().px(unit(BROWSER_CARD_GAP)).child(
            Button::new("browser-home-search")
                .ghost()
                .small()
                .icon(StudioIcon::Search.icon())
                .label(title)
                .dropdown_menu(move |menu, _, cx| {
                    BrowserTab::CONTENTS.into_iter().fold(menu, |menu, tab| {
                        let app = app.clone();
                        menu.item(PopupMenuItem::new(tab.label().text(cx)).on_click(
                            move |_, window, cx| {
                                let app = app.clone();
                                window.defer(cx, move |window, cx| {
                                    app.update(cx, |app, cx| {
                                        if app.browser.active != BrowserTab::Home {
                                            return;
                                        }
                                        if tab.collapsible_search() {
                                            app.browser.tabs[tab as usize].search_open = true;
                                        }
                                        app.set_browser_tab(tab, window, cx);
                                    })
                                    .ok();
                                });
                            },
                        ))
                    })
                }),
        )
    }

    fn browser_home(&self, cx: &Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        column()
            .id("browser-home-cards")
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .px(unit(BROWSER_CARD_GAP))
            .gap(unit(BROWSER_CARD_GAP))
            .children(
                [
                    (
                        BrowserTab::Instruments,
                        "browser-home-instruments",
                        copy::INSTRUMENTS_CARD,
                    ),
                    (
                        BrowserTab::Effects,
                        "browser-home-effects",
                        copy::EFFECTS_CARD,
                    ),
                    (BrowserTab::Files, "browser-home-files", copy::FILES_CARD),
                    (BrowserTab::Pool, "browser-home-pool", copy::POOL_CARD),
                ]
                .into_iter()
                .map(|(tab, id, description)| {
                    let title = tab.label().text(cx);
                    Button::new(id)
                        .ghost()
                        .flex_none()
                        .w_full()
                        .h(unit(BROWSER_CARD_HEIGHT))
                        .px_0()
                        .border_1()
                        .border_color(p.browser_pool)
                        .bg(p.browser_card)
                        .when(tab == BrowserTab::Instruments, |card| {
                            card.track_focus(&self.browser.home_focus)
                        })
                        .accessibility_label(title)
                        .tooltip(description.text(cx))
                        .child(
                            row()
                                .w_full()
                                .pr(unit(BROWSER_INSET))
                                .child(row().justify_center().w(unit(56.)).flex_none().child(
                                    tab.icon().icon().size(unit(26.)).text_color(p.secondary),
                                ))
                                .child(
                                    column()
                                        .flex_1()
                                        .min_w_0()
                                        .text_left()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(BROWSER_TITLE_SIZE)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(title),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(LABEL_SIZE)
                                                .text_color(p.secondary)
                                                .child(description.text(cx)),
                                        ),
                                ),
                        )
                        .on_click(cx.listener(move |app, _, window, cx| {
                            app.set_browser_tab(tab, window, cx)
                        }))
                }),
            )
    }
}

fn browser_icon_button(id: &'static str, label: &'static str, cx: &App) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .size(unit(BROWSER_BAR_HEIGHT))
        .p_0()
        .text_color(palette(cx).secondary)
        .accessibility_label(label)
        .tooltip(label)
}

fn browser_bar(cx: &App) -> Div {
    row()
        .min_h(unit(BROWSER_BAR_HEIGHT))
        .flex_none()
        .px(unit(BROWSER_INSET))
        .gap_1()
        .text_size(BAR_CAPTION_SIZE)
        .border_b_1()
        .border_color(palette(cx).hairline)
}

fn browser_breadcrumb(tab: BrowserTab, cx: &App) -> Div {
    browser_bar(cx).child(tab.label().text(cx)).child(
        StudioIcon::ScrollRight
            .icon()
            .size(unit(10.))
            .text_color(palette(cx).ink),
    )
}

fn browser_detail(id: &'static str, height: f32, cx: &App) -> Stateful<Div> {
    column()
        .id(id)
        .h(unit(height - BROWSER_BAR_HEIGHT))
        .max_h(relative(0.48))
        .flex_none()
        .overflow_y_scroll()
        .px(unit(BROWSER_INSET))
        .py_2()
        .gap_1()
        .border_t_1()
        .border_color(palette(cx).hairline)
}

fn browser_info(
    icon: StudioIcon,
    title: impl Into<SharedString>,
    details: impl IntoIterator<Item = SharedString>,
    cx: &App,
) -> Div {
    let p = palette(cx);
    let title = title.into();
    row()
        .flex_none()
        .items_start()
        .pt_1()
        .gap_2()
        .child(icon.icon().size(unit(32.)).text_color(p.secondary))
        .child(
            column()
                .min_w_0()
                .child(div().truncate().text_size(BROWSER_TITLE_SIZE).child(title))
                .children(details.into_iter().map(|line| {
                    div()
                        .text_size(BAR_CAPTION_SIZE)
                        .text_color(p.secondary)
                        .child(line)
                })),
        )
}

fn browser_tree_item(
    depth: usize,
    expanded: Option<bool>,
    icon: StudioIcon,
    label: SharedString,
    cx: &App,
) -> Div {
    const LEVEL_INDENT: f32 = 20.;
    let color = palette(cx).secondary;
    // Button centres its content independently of the outer button style.
    row()
        .w_full()
        .pl(unit(depth as f32 * LEVEL_INDENT))
        .gap_1()
        .child(
            row()
                .justify_center()
                .w(unit(BROWSER_TREE_INDENT))
                .flex_none()
                .when_some(expanded, |d, expanded| {
                    d.child(
                        (if expanded {
                            StudioIcon::ScrollDown
                        } else {
                            StudioIcon::ScrollRight
                        })
                        .icon()
                        .size(unit(10.))
                        .text_color(color),
                    )
                }),
        )
        .child(icon.icon().size(unit(16.)).text_color(color))
        .child(div().flex_1().min_w_0().text_left().truncate().child(label))
}

fn browser_row(id: impl Into<ElementId>, selected: bool, cx: &App) -> Button {
    let p = palette(cx);
    Button::new(id)
        .xsmall()
        .rounded_none()
        .w_full()
        .h(unit(BROWSER_ROW_HEIGHT))
        .px(unit(BROWSER_INSET))
        .custom(
            ButtonCustomVariant::new(cx)
                .foreground(if selected { p.text } else { p.secondary })
                .hover(p.hover)
                .active(p.selected),
        )
        .when(selected, |row| row.bg(p.selected))
        .selected(selected)
        .toggled(selected)
}
