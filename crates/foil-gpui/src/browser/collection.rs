use std::{cmp::Ordering, time::Duration};

use foil_audio::plugin::PluginInfo;
use foil_project::session::{
    ChannelId, ClipId, Material, MediaId, Session, TakeKind, editing::Selection, routing::PluginKey,
};
use gpui_kit::{component::scroll::ScrollableElement, prelude::*, *};

use super::{
    BAR_CAPTION_SIZE, BROWSER_INFO_HEIGHT, BrowserRow, BrowserTab, FoilApp, Group, GroupName,
    InsertInstrument, InstrumentDrag, PIANO_NAME, Sort, StudioIcon, TabState, browser_breadcrumb,
    browser_detail, browser_info, browser_row, browser_tree_item, column, copy, m, palette,
    plugin_id,
    plugins::{format_name, format_tag, formats_mixed, name_with_format, vendor_group},
    row, unit,
};
use crate::{
    clip_edit::{POOL_CLIP, ToggleClipSelection},
    layout::{BROWSER_INSET, BROWSER_POOL_INFO_HEIGHT},
};

const PIANO_ROW: &str = "browser-foil-piano";

struct MediaItem {
    clip: ClipId,
    source: MediaId,
    name: SharedString,
    start: SharedString,
    track: SharedString,
    location: SharedString,
    take: Option<usize>,
    recorded: bool,
    offline: bool,
}

enum Kind {
    Piano,
    Plugin(PluginKey),
    SongDevice(ChannelId),
    Media(MediaItem),
}

struct Item {
    id: SharedString,
    label: SharedString,
    search: String,
    vendor: SharedString,
    /// Set only while the list mixes plug-in formats.
    format: Option<&'static str>,
    kind: Kind,
}

impl Item {
    fn instrument_key(&self) -> Option<Option<&PluginKey>> {
        match &self.kind {
            Kind::Piano => Some(None),
            Kind::Plugin(key) => Some(Some(key)),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Catalogue {
    items: [Vec<Item>; 4],
    rows: [Vec<BrowserRow>; 4],
}

fn elapsed(seconds: f64) -> String {
    m::transport::elapsed_time(Duration::from_secs_f64(seconds))
}

impl Catalogue {
    pub(super) fn reconcile(
        &mut self,
        session: &Session,
        tabs: &mut [TabState; 4],
        instruments: &[PluginInfo],
    ) {
        for items in &mut self.items {
            items.clear();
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
            let path = source.fingerprint().path();
            let label = m::import::file_name(path);
            let location = m::display_path(path).to_string();
            let start = elapsed(time.start.seconds());
            let search = format!(
                "{label} {} {} {location} {start}",
                track.name(),
                clip.name()
            )
            .to_lowercase();
            let take = clip.take_id();
            self.items[BrowserTab::Pool as usize].push(Item {
                id: format!("media-clip-{:?}", clip.id()).into(),
                label: label.into(),
                search,
                vendor: SharedString::default(),
                format: None,
                kind: Kind::Media(MediaItem {
                    clip: clip.id(),
                    source: *media,
                    name: clip.shared_name().into(),
                    start: start.into(),
                    track: track.name().to_owned().into(),
                    location: location.into(),
                    take: take.and_then(|id| session.take_ordinal(id)),
                    recorded: take
                        .and_then(|id| session.take(id))
                        .is_some_and(|take| take.kind() == TakeKind::Recorded),
                    offline: source.is_offline(),
                }),
            });
        }
        if session.is_demo() {
            for channel in session.channels() {
                let mut add = |tab: BrowserTab, name: &str, key: String| {
                    let label = m::device_result(name, channel.name());
                    self.items[tab as usize].push(Item {
                        id: key.into(),
                        search: format!("{label} foil").to_lowercase(),
                        label: label.into(),
                        vendor: "Foil".into(),
                        format: None,
                        kind: Kind::SongDevice(channel.id()),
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
        } else {
            self.reconcile_instruments(&mut tabs[BrowserTab::Instruments as usize], instruments);
        }
        for tab in [
            BrowserTab::Instruments,
            BrowserTab::Effects,
            BrowserTab::Pool,
        ] {
            if tab != BrowserTab::Pool && !session.is_demo() {
                continue;
            }
            let state = &mut tabs[tab as usize];
            if state.selected.as_ref().is_some_and(|id| {
                !id.starts_with("browser-group-")
                    && !self.items[tab as usize].iter().any(|item| &item.id == id)
            }) {
                state.selected = None;
            }
            self.filter(tab, state);
        }
    }

    pub(super) fn reconcile_instruments(&mut self, tab: &mut TabState, entries: &[PluginInfo]) {
        let items = &mut self.items[BrowserTab::Instruments as usize];
        items.clear();
        items.push(Item {
            id: PIANO_ROW.into(),
            label: PIANO_NAME.into(),
            search: PIANO_NAME.to_lowercase(),
            vendor: "Foil".into(),
            format: None,
            kind: Kind::Piano,
        });
        let mixed = formats_mixed(entries.iter().map(|entry| &entry.key));
        items.extend(entries.iter().map(|entry| {
            let key = entry.key.clone();
            Item {
                id: plugin_id(&key),
                label: entry.name.clone().into(),
                search: format!("{} {}", entry.name, entry.maker).to_lowercase(),
                vendor: entry.maker.clone().into(),
                format: mixed.then(|| format_name(&key)),
                kind: Kind::Plugin(key),
            }
        }));
        self.filter(BrowserTab::Instruments, tab);
    }

    fn visible_instruments(&self) -> impl Iterator<Item = &Item> {
        let ix = BrowserTab::Instruments as usize;
        self.rows[ix].iter().filter_map(move |row| match row {
            BrowserRow::Item { index, .. } => Some(&self.items[ix][*index]),
            BrowserRow::Group { .. } => None,
        })
    }

    pub(super) fn instrument_visible(&self, key: Option<&PluginKey>) -> bool {
        self.visible_instruments()
            .any(|item| item.instrument_key() == Some(key))
    }

    pub(super) fn filter(&mut self, tab: BrowserTab, state: &TabState) {
        let items = &self.items[tab as usize];
        let mut entries: Vec<_> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.search.contains(&state.query))
            .collect();
        entries.sort_by(|(_, left), (_, right)| {
            let by_field =
                if let (Kind::Media(left), Kind::Media(right)) = (&left.kind, &right.kind) {
                    match state.sort {
                        Sort::Track => left.track.as_str().cmp(right.track.as_str()),
                        Sort::Location => left.location.as_str().cmp(right.location.as_str()),
                        Sort::Take => left
                            .take
                            .unwrap_or(usize::MAX)
                            .cmp(&right.take.unwrap_or(usize::MAX)),
                        Sort::Recording => right.recorded.cmp(&left.recorded),
                        _ => Ordering::Equal,
                    }
                } else {
                    Ordering::Equal
                };
            matches!(right.kind, Kind::Piano)
                .cmp(&matches!(left.kind, Kind::Piano))
                .then(by_field)
                .then_with(|| left.search.cmp(&right.search))
        });
        self.rows[tab as usize] = state.tree(
            entries.into_iter().map(|(index, item)| {
                let group = match state.sort {
                    Sort::Vendor => Some(Group {
                        id: match &item.kind {
                            Kind::Plugin(_) => vendor_group(&item.vendor),
                            _ => "browser-group-foil".into(),
                        },
                        name: GroupName::Text(item.vendor.clone()),
                    }),
                    Sort::Type => {
                        let (id, name) = match (&item.kind, tab) {
                            (Kind::Piano, _) => ("browser-group-builtin", copy::BUILT_IN),
                            (Kind::Plugin(PluginKey::AudioUnit { .. }), _) => {
                                ("browser-group-type-aumu", copy::AUDIO_UNIT)
                            }
                            (Kind::Plugin(PluginKey::Clap { .. }), _) => {
                                ("browser-group-type-clap", copy::CLAP)
                            }
                            (Kind::Plugin(PluginKey::Vst3 { .. }), _) => {
                                ("browser-group-type-vst3", copy::VST3)
                            }
                            (_, BrowserTab::Instruments) => {
                                ("browser-group-song-instruments", copy::SONG_INSTRUMENTS)
                            }
                            _ => ("browser-group-song-effects", copy::SONG_EFFECTS),
                        };
                        Some(Group {
                            id: id.into(),
                            name: GroupName::Message(name),
                        })
                    }
                    _ => None,
                };
                (index, group)
            }),
            true,
        );
    }
}

impl FoilApp {
    pub(super) fn browser_catalogue(&self, cx: &mut Context<Self>) -> Div {
        let tab = self.browser.active;
        let instruments = tab == BrowserTab::Instruments && !self.session.is_demo();
        if instruments && self.browser.instruments.presets() {
            return self.preset_panel(cx);
        }
        let state = &self.browser.tabs[tab as usize];
        let p = palette(cx);
        let catalogue = &self.browser.catalogue;
        let rows = &catalogue.rows[tab as usize];
        let weak = cx.weak_entity();
        let list = uniform_list("browser-catalogue", rows.len(), move |range, _, cx| {
            let Some(entity) = weak.upgrade() else {
                return Vec::new();
            };
            let app = entity.read(cx);
            let catalogue = &app.browser.catalogue;
            range
                .filter_map(|ix| catalogue.rows[tab as usize].get(ix))
                .map(|entry| match entry {
                    BrowserRow::Group { group, expanded } => app
                        .browser_group_row(tab, group, *expanded, &weak, cx)
                        .into_any_element(),
                    BrowserRow::Item { index, nested } => app.catalogue_row(
                        tab,
                        &catalogue.items[tab as usize][*index],
                        *nested,
                        &weak,
                        cx,
                    ),
                })
                .collect()
        })
        .size_full()
        .track_scroll(&state.scroll);
        let scroll = state.scroll.0.borrow().base_handle.clone();
        let empty = if tab == BrowserTab::Pool {
            if state.query.is_empty() {
                m::import::MEDIA_EMPTY
            } else {
                copy::NO_POOL_MATCH
            }
        } else if tab == BrowserTab::Effects && state.query.is_empty() {
            copy::NO_EFFECTS
        } else {
            m::NO_RESULTS
        };
        column()
            .min_h_0()
            .flex_1()
            .when(tab != BrowserTab::Pool, |panel| {
                panel.child(browser_breadcrumb(tab, cx))
            })
            .children(instruments.then(|| self.instrument_problems(cx)).flatten())
            .child(
                column()
                    .relative()
                    .min_h_0()
                    .flex_1()
                    .bg(if tab == BrowserTab::Pool {
                        p.browser_pool
                    } else {
                        p.browser_tree
                    })
                    .when(rows.is_empty(), |list| {
                        list.child(
                            div()
                                .p(unit(BROWSER_INSET))
                                .text_color(p.secondary)
                                .child(empty.text(cx)),
                        )
                    })
                    .child(list)
                    .vertical_scrollbar(&scroll),
            )
            .child(if instruments {
                let selected = state
                    .selected
                    .as_ref()
                    .map(SharedString::as_str)
                    .or_else(|| self.browser.instruments.adding().then_some(PIANO_ROW));
                let key = selected.and_then(|id| {
                    catalogue
                        .visible_instruments()
                        .find(|item| item.id.as_str() == id)
                        .and_then(Item::instrument_key)
                });
                self.instrument_detail(key, cx)
            } else {
                self.catalogue_detail(tab, cx).into_any_element()
            })
            .when(
                tab == BrowserTab::Pool && !self.session.is_demo(),
                |panel| {
                    panel.child(
                        row()
                            .flex_none()
                            .flex_wrap()
                            .gap_1()
                            .px(unit(BROWSER_INSET))
                            .pb_2()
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
    }

    fn catalogue_detail(&self, tab: BrowserTab, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.browser.tabs[tab as usize].selected.as_ref();
        let items = &self.browser.catalogue.items[tab as usize];
        let rows = &self.browser.catalogue.rows[tab as usize];
        let mut detail = browser_detail(
            "browser-catalogue-detail",
            if tab == BrowserTab::Pool {
                BROWSER_POOL_INFO_HEIGHT
            } else {
                BROWSER_INFO_HEIGHT
            },
            cx,
        );
        let editing = self.clip_edit.as_ref().filter(|_| tab == BrowserTab::Pool);
        let item = if editing.is_some() {
            let primary = self.clip_id();
            items.iter().find(
                |item| matches!(&item.kind, Kind::Media(media) if Some(media.clip) == primary),
            )
        } else {
            selected.and_then(|id| items.iter().find(|item| item.id == *id))
        };
        if let Some(Selection::Clips(ids)) = editing.and_then(|editing| editing.selection.as_ref())
            && ids.len() > 1
        {
            let label: SharedString = m::mixer::primary_clip(m::Locale::get(cx), ids.len()).into();
            detail = detail.child(
                div()
                    .id("browser-pool-selection")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(label.clone())
                    .flex_none()
                    .text_size(BAR_CAPTION_SIZE)
                    .text_color(palette(cx).secondary)
                    .child(label),
            );
        }
        if let Some(item) = item {
            let (title, details) = match &item.kind {
                Kind::Media(media) => {
                    let locale = m::Locale::get(cx);
                    let mut lines = vec![
                        m::device_result(&media.name, &media.track).into(),
                        media.location.clone(),
                    ];
                    if let Some(source) = self.session.media(media.source) {
                        let source = source.fingerprint();
                        lines.push(
                            copy::format(
                                locale,
                                source.channels(),
                                source.rate_hz(),
                                &elapsed(
                                    source.total_frames() as f64 / f64::from(source.rate_hz()),
                                ),
                            )
                            .into(),
                        );
                    }
                    if let Some(take) = media.take {
                        lines.push(copy::take(locale, take).into());
                    }
                    (media_label(item, media, cx), lines)
                }
                _ => (item.label.clone(), Vec::new()),
            };
            detail = detail.child(browser_info(tab.icon(), title, details, cx));
        } else if tab != BrowserTab::Pool {
            let group = selected.and_then(|id| {
                rows.iter().find_map(|row| match row {
                    BrowserRow::Group { group, .. } if group.id == *id => Some(group),
                    _ => None,
                })
            });
            let label = tab.label().text(cx);
            let title = group.map_or_else(|| label.into(), |group| group.label(cx));
            let path = group.map_or_else(|| format!("/{label}"), |_| format!("/{label}/{title}"));
            detail = detail.child(browser_info(StudioIcon::Folder, title, [path.into()], cx));
        }
        detail
    }

    fn catalogue_row(
        &self,
        tab: BrowserTab,
        item: &Item,
        nested: bool,
        view: &WeakEntity<Self>,
        cx: &App,
    ) -> AnyElement {
        let id = item.id.clone();
        let selected = self.browser.tabs[tab as usize].selected.as_ref() == Some(&id);
        let media = match &item.kind {
            Kind::Media(media) => Some(media),
            _ => None,
        };
        let label = media.map_or_else(|| item.label.clone(), |media| media_label(item, media, cx));
        let accessible: SharedString = media.map_or_else(
            || name_with_format(&label, item.format),
            |media| {
                m::import::media_clip(
                    m::Locale::get(cx),
                    &m::device_result(&label, &media.track),
                    &media.name,
                    &media.start,
                )
                .into()
            },
        );
        let clip_selected = media.is_some_and(|media| self.clip_selected(media.clip));
        let highlighted =
            clip_selected || selected && (media.is_none() || self.clip_edit.is_none());
        let content = browser_tree_item(usize::from(nested), None, tab.icon(), label, cx)
            .children(item.format.map(|name| format_tag(name, cx)))
            .when_some(media, |row, media| {
                row.child(
                    div()
                        .flex_none()
                        .text_color(palette(cx).secondary)
                        .child(media.start.clone()),
                )
            });
        let action = browser_row(id.clone(), highlighted, cx)
            .when(media.is_some(), |row| row.toggled(clip_selected))
            .accessibility_label(accessible.clone())
            .tooltip(accessible)
            .child(content);
        let view = view.clone();
        if let Some(key) = item.instrument_key() {
            let key = key.cloned();
            let focus = self.browser.instruments.focus[&key].clone();
            return div()
                .id((id.clone(), 2))
                .key_context("FoilBrowserInstrument")
                .on_action({
                    let view = view.clone();
                    let id = id.clone();
                    let key = key.clone();
                    move |_: &InsertInstrument, window, cx| {
                        view.update(cx, |app, cx| {
                            app.browser.tabs[tab as usize].selected = Some(id.clone());
                            app.apply_instrument(key.clone(), None, window, cx);
                            cx.notify();
                        })
                        .ok();
                    }
                })
                .w_full()
                .when(
                    self.allows_midi_creation() && self.browser.instruments.can_drag(key.as_ref()),
                    |d| {
                        d.on_drag(
                            InstrumentDrag {
                                key: key.clone(),
                                name: item.label.clone(),
                                stamp: (self.session.origin(), self.session.revision()),
                            },
                            |drag, _, _, cx| cx.new(|_| drag.clone()),
                        )
                    },
                )
                .child(
                    action
                        .track_focus(&focus)
                        .on_click(move |event, window, cx| {
                            view.update(cx, |app, cx| {
                                app.browser.tabs[tab as usize].selected = Some(id.clone());
                                if matches!(event, ClickEvent::Keyboard(_))
                                    || event.click_count() == 2
                                {
                                    app.apply_instrument(key.clone(), None, window, cx);
                                } else {
                                    focus.focus(window, cx);
                                }
                                cx.notify();
                            })
                            .ok();
                        }),
                )
                .into_any_element();
        }

        let clip = media.map(|media| media.clip);
        let channel = match item.kind {
            Kind::SongDevice(channel) => Some(channel),
            _ => clip
                .and_then(|clip| self.session.clip(clip))
                .map(|clip| clip.channel()),
        };
        let toggle = view.clone();
        let row_id = id.clone();
        let action = action.on_click(move |event, window, cx| {
            let modifiers = event.modifiers();
            let extend = modifiers.shift || modifiers.secondary(cx);
            view.update(cx, |app, cx| {
                if extend && let Some(clip) = clip {
                    app.toggle_pool_clip(clip, window, cx);
                    return;
                }
                app.browser.tabs[tab as usize].selected = Some(id.clone());
                if let Some(clip) = clip {
                    app.select_clip(clip, window, cx);
                    if let Some(clip) = app.selected_clip() {
                        app.reveal_beat(clip.beat_range(app.session.tempo()).start);
                    }
                } else if let Some(channel) = channel {
                    app.select_channel(channel, window, cx);
                }
                if let Some(channel) = channel {
                    app.reveal_timeline_channel(channel, window);
                }
                app.refresh_waveforms(window);
                cx.notify();
            })
            .ok();
        });
        let Some(clip) = clip else {
            return action.into_any_element();
        };
        div()
            .id((row_id, 2))
            .key_context(POOL_CLIP)
            .on_action(move |_: &ToggleClipSelection, window, cx| {
                toggle
                    .update(cx, |app, cx| app.toggle_pool_clip(clip, window, cx))
                    .ok();
            })
            .w_full()
            .child(action)
            .into_any_element()
    }

    /// Leaves focus on the Pool row, unlike the timeline's toggle.
    fn toggle_pool_clip(&mut self, id: ClipId, window: &mut Window, cx: &mut Context<Self>) {
        if !self.music_pointer_allowed(cx) || !self.toggle_clip(id, window, cx) {
            return;
        }
        if self.clip_selected(id)
            && let Some(clip) = self.time.clip(id)
        {
            let channel = clip.channel();
            self.reveal_beat(clip.beat_range(self.session.tempo()).start);
            self.reveal_timeline_channel(channel, window);
        }
        self.refresh_waveforms(window);
        cx.notify();
    }
}

fn media_label(item: &Item, media: &MediaItem, cx: &App) -> SharedString {
    if media.offline {
        m::project::missing_label(m::Locale::get(cx), &item.label).into()
    } else {
        item.label.clone()
    }
}
