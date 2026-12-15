use crate::{
    arrange::{FoilApp, button, column},
    layout::Side,
    messages as m,
    session::{ChannelId, Session},
    theme::{palette, unit},
};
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
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(m::SEARCH));
        let mut items = Vec::new();
        for channel in session.channels() {
            let mut add = |name: &str, key: String| {
                let label = m::device_result(name, channel.id.name());
                items.push(Item {
                    id: key.into(),
                    channel: channel.id,
                    search: label.to_lowercase(),
                    label: label.into(),
                });
            };
            if let Some(name) = channel.instrument {
                add(name, format!("instrument-{:?}", channel.id));
            }
            for device in channel.inserts {
                add(device.name(), format!("effect-{:?}-{device:?}", channel.id));
            }
        }
        let subscription = cx.subscribe(&input, |app, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                app.browser.query = input.read(cx).value().trim().to_lowercase();
                cx.notify();
            }
        });
        Self {
            input,
            items,
            query: String::new(),
            _subscription: subscription,
        }
    }
}

impl FoilApp {
    fn return_to_timeline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panels.side == Some(Side::Browser) {
            self.panels.set_side(self.previous_side);
        }
        self.panels.arrange();
        self.focus_timeline_channel(self.selected, window, cx);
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
            results = results.child(
                button(item.id.clone(), item.label.clone())
                    .justify_start()
                    .h_8()
                    .selected(channel == self.selected)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.select_channel(channel);
                        app.reveal_timeline_channel(channel);
                        cx.notify();
                    })),
            );
        }
        if empty {
            results = results.child(div().text_color(p.secondary).child(m::NO_RESULTS));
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
                        .aria_label(m::SEARCH),
                ),
            )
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
