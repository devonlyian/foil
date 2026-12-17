use crate::{
    arrange::{FoilApp, button, column, row, text_input},
    layout::Side,
    messages as m,
    theme::{MONO, palette, unit},
};
use foil_project::session::{ChannelId, ClipId, Material, Session, midi::PIANO_NAME};
use gpui_kit::{
    component::{
        Disableable, Selectable, Sizable,
        button::{Button, ButtonVariants},
        input::{InputEvent, InputState},
        scroll::ScrollableElement,
    },
    prelude::*,
    *,
};
use std::time::Duration;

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
    instrument: Option<&'static str>,
    items: Vec<Item>,
    query: String,
    _subscription: Subscription,
}

impl BrowserState {
    pub fn new(session: &Session, window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        let placeholder = if session.is_demo() {
            m::SEARCH.text(cx)
        } else {
            m::import::MEDIA_SEARCH.text(cx)
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let subscription = cx.subscribe(&input, |app, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                app.browser.query = input.read(cx).value().trim().to_lowercase();
                cx.notify();
            }
        });
        let mut browser = Self {
            input,
            instrument: None,
            items: Vec::new(),
            query: String::new(),
            _subscription: subscription,
        };
        browser.reconcile(session);
        browser
    }

    pub(crate) fn reconcile(&mut self, session: &Session) {
        self.items.clear();
        self.instrument = (!session.is_demo()).then_some(PIANO_NAME);
        if !session.is_demo() {
            for clip in session.clips() {
                let Material::Wav(source) = clip.material() else {
                    continue;
                };
                let (Some(source), Some(track)) =
                    (session.media(*source), session.channel(clip.channel()))
                else {
                    continue;
                };
                let label = m::device_result(
                    &m::import::file_name(source.fingerprint().path()),
                    track.name(),
                );
                let start = m::transport::elapsed_time(Duration::from_secs_f64(
                    clip.time_range().unwrap().start.seconds(),
                ));
                let search = format!("{label} {} {start}", clip.name()).to_lowercase();
                self.items.push(Item {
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
            return;
        }
        for channel in session.channels() {
            let mut add = |name: &str, key: String| {
                let label = m::device_result(name, channel.name());
                self.items.push(Item {
                    id: key.into(),
                    channel: channel.id(),
                    search: label.to_lowercase(),
                    label: label.into(),
                    media: None,
                });
            };
            if let Some(name) = channel.instrument() {
                add(name, format!("instrument-{:?}", channel.id()));
            }
            for &device in channel.inserts() {
                if let Some(name) = session.device_name(device) {
                    add(name, format!("effect-{:?}-{device:?}", channel.id()));
                }
            }
        }
    }
}

impl FoilApp {
    fn return_to_timeline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panels.side == Some(Side::Browser) {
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
    pub fn browser_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let mut results = column().flex_1().min_h_0().px_3().gap_1();
        let instrument = self
            .browser
            .instrument
            .filter(|name| name.to_lowercase().contains(&self.browser.query));
        if let Some(instrument) = instrument {
            results = results.child(
                div()
                    .id("browser-piano-instrument")
                    .when(self.allows_midi_creation(), |d| {
                        d.on_drag(InstrumentDrag, |drag, _, _, cx| cx.new(|_| *drag))
                    })
                    .child(
                        button("browser-foil-piano", instrument)
                            .w_full()
                            .justify_start()
                            .h_8()
                            .tooltip(m::editor::ADD_INSTRUMENT.text(cx))
                            .disabled(!self.allows_midi_creation())
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.add_instrument_track(None, window, cx);
                            })),
                    ),
            );
        }
        let mut empty = instrument.is_none();
        for item in self
            .browser
            .items
            .iter()
            .filter(|i| i.search.contains(&self.browser.query))
        {
            empty = false;
            let channel = item.channel;
            let clip = item.media.as_ref().map(|media| media.clip);
            let row_button = if let Some(media) = &item.media {
                let selected = self.clip_selected(media.clip);
                let locale = crate::messages::Locale::get(cx);
                let label: SharedString = if media.offline {
                    m::project::missing_label(locale, &item.label).into()
                } else {
                    item.label.clone()
                };
                let accessible: SharedString =
                    m::import::media_clip(locale, &label, &media.name, &media.start).into();
                Button::new(item.id.clone())
                    .ghost()
                    .small()
                    .justify_start()
                    .h_10()
                    .w_full()
                    .min_w_0()
                    .px_2()
                    .text_xs()
                    .accessibility_label(accessible.clone())
                    .tooltip(accessible.clone())
                    .selected(selected)
                    .toggled(selected)
                    .child(
                        column()
                            .min_w_0()
                            .flex_1()
                            .text_left()
                            .child(div().truncate().child(label))
                            .child(
                                row()
                                    .gap_2()
                                    .text_color(p.secondary)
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
                button(item.id.clone(), item.label.clone())
                    .justify_start()
                    .h_8()
                    .selected(channel == self.selected)
            };
            results = results.child(row_button.on_click(cx.listener(move |app, _, window, cx| {
                if let Some(clip) = clip {
                    app.select_clip(clip, window, cx);
                    if let Some(clip) = app.selected_clip() {
                        let start = clip.beat_range(app.session.tempo()).start;
                        app.reveal_beat(start);
                    }
                } else {
                    app.select_channel(channel, window, cx);
                }
                app.reveal_timeline_channel(channel, window);
                app.refresh_waveforms(window);
                cx.notify();
            })));
        }
        if empty {
            let message = if self.session.is_demo() {
                m::NO_RESULTS.text(cx)
            } else if self.browser.items.is_empty() && self.browser.query.is_empty() {
                m::import::MEDIA_EMPTY.text(cx)
            } else {
                m::import::MEDIA_NO_RESULTS.text(cx)
            };
            results = results.child(div().text_color(p.secondary).child(message));
        }
        column()
            .flex_1()
            .min_h_0()
            .py_2()
            .gap_2()
            .child(
                div().px_3().child(
                    text_input(&self.browser.input, cx)
                        .small()
                        .bg(p.control)
                        .id("search")
                        .accessibility_id("search")
                        .aria_label(if self.session.is_demo() {
                            m::SEARCH.text(cx)
                        } else {
                            m::import::MEDIA_SEARCH.text(cx)
                        }),
                ),
            )
            .when(!self.session.is_demo(), |panel| {
                panel.child(
                    column()
                        .px_3()
                        .items_start()
                        .gap_1()
                        .child(
                            button("browser-add-instrument", m::editor::ADD_INSTRUMENT.text(cx))
                                .disabled(!self.allows_midi_creation())
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.add_instrument_track(None, window, cx);
                                })),
                        )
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
            })
            .child(results.overflow_y_scrollbar().id("browser-results"))
            .child(
                div().px_3().child(
                    button("return-timeline", m::RETURN_TIMELINE.text(cx))
                        .h(unit(32.))
                        .on_click(cx.listener(|app, _, w, cx| app.return_to_timeline(w, cx))),
                ),
            )
            .into_any_element()
    }
}
