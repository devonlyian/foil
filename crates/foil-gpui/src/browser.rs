use crate::{
    app_assets::StudioIcon,
    arrange::{FoilApp, button, column, row, text_input},
    layout::{
        BROWSER_DETAIL_ROW_HEIGHT, BROWSER_INSET, BROWSER_ROW_HEIGHT, BROWSER_SEARCH_HEIGHT,
        BROWSER_TAB_GAP, BROWSER_TAB_WIDTH, Side,
    },
    messages::{self as m, browser as copy},
    theme::{BAR_CAPTION_SIZE, BODY_SIZE, MONO, palette, unit},
};
use foil_project::session::{ChannelId, ClipId, Material, Session, midi::PIANO_NAME};
use gpui_kit::{
    component::{
        Disableable, Selectable, Sizable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        input::{InputEvent, InputState},
        scroll::ScrollableElement,
    },
    prelude::*,
    *,
};
use std::time::Duration;

mod effects;
mod files;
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
}

impl BrowserTab {
    const ALL: [Self; 4] = [Self::Instruments, Self::Effects, Self::Files, Self::Pool];

    const fn id(self) -> &'static str {
        match self {
            Self::Instruments => "browser-tab-instruments",
            Self::Effects => "browser-tab-effects",
            Self::Files => "browser-tab-files",
            Self::Pool => "browser-tab-pool",
        }
    }

    const fn label(self) -> m::Message {
        match self {
            Self::Instruments => copy::INSTRUMENTS,
            Self::Effects => copy::EFFECTS,
            Self::Files => copy::FILES,
            Self::Pool => copy::POOL,
        }
    }

    const fn icon(self) -> StudioIcon {
        match self {
            Self::Instruments => StudioIcon::Instruments,
            Self::Effects => StudioIcon::Effects,
            Self::Files => StudioIcon::Files,
            Self::Pool => StudioIcon::Pool,
        }
    }

    const fn search(self) -> m::Message {
        match self {
            Self::Instruments => copy::SEARCH_INSTRUMENTS,
            Self::Effects => copy::SEARCH_EFFECTS,
            Self::Files => copy::SEARCH_FILES,
            Self::Pool => copy::SEARCH_POOL,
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
    let p = palette(cx);
    let name = name.into();
    Button::new(id)
        .xsmall()
        .relative()
        .w_6()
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
        .child(icon.icon().size(TAB_ICON_SIZE))
        .accessibility_label(name.clone())
        .tooltip(name)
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
        PlaceFile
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
        KeyBinding::new(add, PlaceFile, Some("FoilBrowserFiles")),
    ]);
}

struct MediaItem {
    clip: ClipId,
    name: SharedString,
    start: SharedString,
    offline: bool,
}

struct Item {
    id: SharedString,
    channel: ChannelId,
    label: SharedString,
    search: String,
    media: Option<MediaItem>,
}

struct TabState {
    input: Entity<InputState>,
    items: Vec<Item>,
    visible: Vec<usize>,
    query: String,
    selected: Option<SharedString>,
    scroll: UniformListScrollHandle,
    _subscription: Subscription,
}

impl TabState {
    fn filter(&mut self) {
        self.visible.clear();
        self.visible.extend(
            self.items
                .iter()
                .enumerate()
                .filter_map(|(ix, item)| item.search.contains(&self.query).then_some(ix)),
        );
    }
}

#[derive(Clone, Copy)]
pub(crate) struct InstrumentDrag;

impl Render for InstrumentDrag {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        div()
            .px_2()
            .h_6()
            .bg(p.control)
            .text_color(p.text)
            .child(PIANO_NAME)
    }
}

pub(crate) struct BrowserState {
    pub input: Entity<InputState>,
    active: BrowserTab,
    tabs: [TabState; 4],
    files: Files,
    effects: Effects,
}

impl BrowserState {
    pub fn new(session: &Session, window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        let active = BrowserTab::Instruments;
        let tabs = BrowserTab::ALL.map(|tab| {
            let placeholder = tab.search().text(cx);
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            let subscription = cx.subscribe_in(
                &input,
                window,
                move |app, input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        let query = input.read(cx).value().trim().to_lowercase();
                        let state = &mut app.browser.tabs[tab as usize];
                        if state.query != query {
                            state.query = query;
                            state.filter();
                            if tab == BrowserTab::Effects {
                                app.browser.effects.filter(&state.query);
                            }
                            if tab == BrowserTab::Files && app.browser.active == tab {
                                app.scan_browser_files(window, cx);
                            }
                            cx.notify();
                        }
                    }
                },
            );
            TabState {
                input,
                items: Vec::new(),
                visible: Vec::new(),
                query: String::new(),
                selected: None,
                scroll: UniformListScrollHandle::new(),
                _subscription: subscription,
            }
        });
        let mut browser = Self {
            input: tabs[active as usize].input.clone(),
            active,
            tabs,
            files: Files::new(window, cx),
            effects: Effects::default(),
        };
        browser.reconcile(session);
        browser
    }

    pub(crate) fn relocalize(&self, window: &mut Window, cx: &mut Context<FoilApp>) {
        for tab in BrowserTab::ALL {
            let placeholder = tab.search().text(cx);
            self.tabs[tab as usize].input.update(cx, |state, cx| {
                state.set_placeholder(placeholder, window, cx);
            });
        }
    }

    pub(crate) fn reconcile(&mut self, session: &Session) {
        for tab in &mut self.tabs {
            tab.items.clear();
        }
        for clip in session.clips() {
            let Material::Wav(media) = clip.material() else {
                continue;
            };
            let (Some(source), Some(track), Some(time)) = (
                session.media(*media),
                session.channel(clip.channel()),
                clip.time_range(),
            ) else {
                continue;
            };
            let label = m::device_result(
                &m::import::file_name(source.fingerprint().path()),
                track.name(),
            );
            let start = m::transport::elapsed_time(Duration::from_secs_f64(time.start.seconds()));
            let search = format!("{label} {} {start}", clip.name()).to_lowercase();
            self.tabs[BrowserTab::Pool as usize].items.push(Item {
                id: format!("media-clip-{:?}", clip.id()).into(),
                channel: track.id(),
                search,
                label: label.into(),
                media: Some(MediaItem {
                    clip: clip.id(),
                    name: clip.shared_name().into(),
                    start: start.into(),
                    offline: source.is_offline(),
                }),
            });
        }
        if session.is_demo() {
            for channel in session.channels() {
                let mut add = |tab: BrowserTab, name: &str, key: String| {
                    let label = m::device_result(name, channel.name());
                    self.tabs[tab as usize].items.push(Item {
                        id: key.into(),
                        channel: channel.id(),
                        search: label.to_lowercase(),
                        label: label.into(),
                        media: None,
                    });
                };
                if let Some(name) = channel.instrument() {
                    add(
                        BrowserTab::Instruments,
                        name,
                        format!("instrument-{:?}", channel.id()),
                    );
                }
                for &device in channel.inserts() {
                    if let Some(name) = session.device_name(device) {
                        add(
                            BrowserTab::Effects,
                            name,
                            format!("effect-{:?}-{device:?}", channel.id()),
                        );
                    }
                }
            }
        }
        for tab in &mut self.tabs {
            tab.filter();
            if tab
                .selected
                .as_ref()
                .is_some_and(|id| !tab.items.iter().any(|item| &item.id == id))
            {
                tab.selected = None;
            }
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
            self.browser.active = tab;
            self.browser.input = self.browser.tabs[tab as usize].input.clone();
        }
        self.side(Some(Side::Browser), window, cx);
    }

    fn return_to_timeline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panels.side == Some(Side::Browser) {
            self.hide_browser_files(cx);
            self.hide_effects();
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

    pub(crate) fn browser_tabs(&self, cx: &Context<Self>) -> Div {
        row()
            .h_full()
            .gap(unit(BROWSER_TAB_GAP))
            .children(BrowserTab::ALL.map(|tab| {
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
            BrowserTab::Files => self.browser_files(cx).into_any_element(),
            BrowserTab::Effects if !self.session.is_demo() => {
                self.effects_panel(cx).into_any_element()
            }
            _ => self.browser_catalogue(cx).into_any_element(),
        };
        column()
            .flex_1()
            .min_h_0()
            .pb_1()
            .gap_1()
            .text_color(p.text)
            .text_size(BODY_SIZE)
            .child(
                row()
                    .flex_none()
                    .h(unit(BROWSER_SEARCH_HEIGHT))
                    .px(unit(BROWSER_INSET))
                    .child(
                        text_input(&self.browser.input, cx)
                            .xsmall()
                            .h_6()
                            .bg(p.panel)
                            .border_color(p.panel)
                            .text_size(BODY_SIZE)
                            .suffix(
                                StudioIcon::Search
                                    .icon()
                                    .size(unit(16.))
                                    .text_color(p.caption),
                            )
                            .id("search")
                            .accessibility_id("search")
                            .aria_label(active.search().text(cx)),
                    ),
            )
            .child(contents)
            .child(
                div().px(unit(BROWSER_INSET)).child(
                    button("return-timeline", m::RETURN_TIMELINE.text(cx)).on_click(
                        cx.listener(|app, _, window, cx| app.return_to_timeline(window, cx)),
                    ),
                ),
            )
            .into_any_element()
    }

    fn browser_catalogue(&self, cx: &mut Context<Self>) -> Div {
        let active = self.browser.active;
        let tab = &self.browser.tabs[active as usize];
        let p = palette(cx);
        let piano = active == BrowserTab::Instruments
            && !self.session.is_demo()
            && PIANO_NAME.to_lowercase().contains(&tab.query);
        let results = if tab.visible.is_empty() {
            let message = if active == BrowserTab::Pool {
                if tab.query.is_empty() {
                    m::import::MEDIA_EMPTY
                } else {
                    copy::NO_POOL_MATCH
                }
            } else if active == BrowserTab::Effects && tab.query.is_empty() {
                copy::NO_EFFECTS
            } else {
                m::NO_RESULTS
            };
            div()
                .px(unit(BROWSER_INSET))
                .text_color(p.caption)
                .when(!piano, |div| div.child(message.text(cx)))
        } else {
            let weak = cx.weak_entity();
            let list = uniform_list(
                "browser-catalogue",
                tab.visible.len(),
                move |range, _, cx| {
                    let Some(entity) = weak.upgrade() else {
                        return Vec::new();
                    };
                    let app = entity.read(cx);
                    let tab = &app.browser.tabs[active as usize];
                    range
                        .filter_map(|ix| tab.visible.get(ix))
                        .map(|&ix| app.browser_catalogue_row(active, &tab.items[ix], &weak, cx))
                        .collect()
                },
            )
            .size_full()
            .track_scroll(&tab.scroll);
            let scroll = tab.scroll.0.borrow().base_handle.clone();
            column()
                .relative()
                .min_h_0()
                .flex_1()
                .child(list)
                .vertical_scrollbar(&scroll)
        };
        column()
            .flex_1()
            .min_h_0()
            .gap_1()
            .when(piano, |panel| {
                panel.child(
                    div()
                        .px(unit(BROWSER_INSET))
                        .id("browser-piano-instrument")
                        .when(self.allows_midi_creation(), |d| {
                            d.on_drag(InstrumentDrag, |drag, _, _, cx| cx.new(|_| *drag))
                        })
                        .child(
                            button("browser-foil-piano", "")
                                .w_full()
                                .h(unit(BROWSER_ROW_HEIGHT))
                                .accessibility_label(PIANO_NAME)
                                .child(div().flex_1().text_left().child(PIANO_NAME))
                                .tooltip(m::editor::ADD_INSTRUMENT.text(cx))
                                .disabled(!self.allows_midi_creation())
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.add_instrument_track(None, window, cx)
                                })),
                        ),
                )
            })
            .when(
                matches!(active, BrowserTab::Pool | BrowserTab::Instruments)
                    && !self.session.is_demo(),
                |panel| {
                    panel.child(
                        column()
                            .px(unit(BROWSER_INSET))
                            .items_start()
                            .gap_1()
                            .when(active == BrowserTab::Instruments, |column| {
                                column.child(
                                    button(
                                        "browser-add-instrument",
                                        m::editor::ADD_INSTRUMENT.text(cx),
                                    )
                                    .disabled(!self.allows_midi_creation())
                                    .on_click(cx.listener(
                                        |app, _, window, cx| {
                                            app.add_instrument_track(None, window, cx)
                                        },
                                    )),
                                )
                            })
                            .child(self.import_button(
                                "browser-import-wav",
                                m::import::IMPORT_WAV.text(cx),
                                false,
                            ))
                            .child(self.import_button(
                                "browser-add-to-track",
                                m::import::ADD_TO_TRACK.text(cx),
                                true,
                            )),
                    )
                },
            )
            .child(results)
    }

    fn browser_catalogue_row(
        &self,
        tab: BrowserTab,
        item: &Item,
        view: &WeakEntity<Self>,
        cx: &App,
    ) -> Div {
        let p = palette(cx);
        let channel = item.channel;
        let id = item.id.clone();
        let clip = item.media.as_ref().map(|media| media.clip);
        let selected = self.browser.tabs[tab as usize].selected.as_ref() == Some(&id);
        let element = if let Some(media) = &item.media {
            let locale = m::Locale::get(cx);
            let label: SharedString = if media.offline {
                m::project::missing_label(locale, &item.label).into()
            } else {
                item.label.clone()
            };
            let accessible: SharedString =
                m::import::media_clip(locale, &label, &media.name, &media.start).into();
            Button::new(id.clone())
                .ghost()
                .xsmall()
                .justify_start()
                .h(unit(BROWSER_DETAIL_ROW_HEIGHT))
                .w_full()
                .min_w_0()
                .px_1()
                .accessibility_label(accessible.clone())
                .tooltip(accessible)
                .selected(selected || self.clip_selected(media.clip))
                .toggled(self.clip_selected(media.clip))
                .child(
                    column()
                        .min_w_0()
                        .flex_1()
                        .text_left()
                        .child(div().truncate().child(label))
                        .child(
                            row()
                                .gap_2()
                                .text_size(BAR_CAPTION_SIZE)
                                .text_color(p.caption)
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .truncate()
                                        .child(media.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .font_family(MONO)
                                        .child(media.start.clone()),
                                ),
                        ),
                )
        } else {
            button(id.clone(), "")
                .w_full()
                .h(unit(BROWSER_ROW_HEIGHT))
                .accessibility_label(item.label.clone())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_left()
                        .truncate()
                        .child(item.label.clone()),
                )
                .selected(selected)
        };
        let view = view.clone();
        div()
            .px(unit(BROWSER_INSET))
            .w_full()
            .child(element.on_click(move |_, window, cx| {
                view.update(cx, |app, cx| {
                    app.browser.tabs[tab as usize].selected = Some(id.clone());
                    if let Some(clip) = clip {
                        app.select_clip(clip, window, cx);
                        if let Some(clip) = app.selected_clip() {
                            app.reveal_beat(clip.beat_range(app.session.tempo()).start);
                        }
                    } else {
                        app.select_channel(channel, window, cx);
                    }
                    app.reveal_timeline_channel(channel, window);
                    app.refresh_waveforms(window);
                    cx.notify();
                })
                .ok();
            }))
    }
}
