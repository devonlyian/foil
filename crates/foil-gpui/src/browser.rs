use crate::{
    arrange::{FoilApp, button, column},
    layout::Side,
    messages as m,
    theme::{palette, unit},
};
use foil_project::session::{ChannelId, ClipId, Material, Session};
use gpui_kit::{
    component::{
        Selectable, Sizable,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement,
    },
    prelude::*,
    *,
};

struct Item {
    id: SharedString,
    channel: ChannelId,
    clip: Option<ClipId>,
    label: SharedString,
    search: String,
}

pub(crate) struct BrowserState {
    pub input: Entity<InputState>,
    items: Vec<Item>,
    query: String,
    _subscription: Subscription,
}

impl BrowserState {
    pub fn new(session: &Session, window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        let placeholder = if session.is_demo() {
            m::SEARCH
        } else {
            m::import::MEDIA_SEARCH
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
            items: Vec::new(),
            query: String::new(),
            _subscription: subscription,
        };
        browser.reconcile(session);
        browser
    }

    pub(crate) fn reconcile(&mut self, session: &Session) {
        self.items.clear();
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
                self.items.push(Item {
                    id: format!("media-clip-{:?}", clip.id()).into(),
                    channel: track.id(),
                    clip: Some(clip.id()),
                    search: label.to_lowercase(),
                    label: label.into(),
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
                    clip: None,
                    search: label.to_lowercase(),
                    label: label.into(),
                });
            };
            if let Some(name) = channel.instrument() {
                add(name, format!("instrument-{:?}", channel.id()));
            }
            for device in channel.inserts() {
                add(
                    device.name(),
                    format!("effect-{:?}-{device:?}", channel.id()),
                );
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
        self.focus_timeline_channel(self.selected, window, cx);
        self.refresh_waveforms(window);
        cx.notify();
    }
    pub fn browser_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let mut results = column().flex_1().min_h_0().px_3().gap_1();
        let mut empty = true;
        for item in self
            .browser
            .items
            .iter()
            .filter(|i| i.search.contains(&self.browser.query))
        {
            empty = false;
            let channel = item.channel;
            let clip = item.clip;
            results = results.child(
                button(item.id.clone(), item.label.clone())
                    .justify_start()
                    .h_8()
                    .selected(channel == self.selected)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if let Some(clip) = clip {
                            app.select_clip(clip, window, cx);
                        } else {
                            app.select_channel(channel, window, cx);
                        }
                        app.reveal_timeline_channel(channel, window);
                        app.refresh_waveforms(window);
                        cx.notify();
                    })),
            );
        }
        if empty {
            let message = if self.session.is_demo() {
                m::NO_RESULTS
            } else if self.browser.items.is_empty() {
                m::import::MEDIA_EMPTY
            } else {
                m::import::MEDIA_NO_RESULTS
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
                    Input::new(&self.browser.input)
                        .small()
                        .bg(p.control)
                        .id("search")
                        .accessibility_id("search")
                        .aria_label(if self.session.is_demo() {
                            m::SEARCH
                        } else {
                            m::import::MEDIA_SEARCH
                        }),
                ),
            )
            .when(!self.session.is_demo(), |panel| {
                panel.child(
                    column()
                        .px_3()
                        .items_start()
                        .gap_1()
                        .child(self.import_button(
                            "browser-import-wav",
                            m::import::IMPORT_WAV,
                            false,
                        ))
                        .child(self.import_button(
                            "browser-add-to-track",
                            m::import::ADD_TO_TRACK,
                            true,
                        )),
                )
            })
            .child(results.overflow_y_scrollbar().id("browser-results"))
            .child(
                div().px_3().child(
                    button("return-timeline", m::RETURN_TIMELINE)
                        .h(unit(32.))
                        .on_click(cx.listener(|app, _, w, cx| app.return_to_timeline(w, cx))),
                ),
            )
            .into_any_element()
    }
}
