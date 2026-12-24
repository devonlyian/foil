use gpui_kit::component::input::{InputEvent, InputState};

use super::{music_copy as copy, *};

/// Narrows the listed changes. It never changes what the user picked.
pub(super) struct ChangeFilter {
    input: Entity<InputState>,
    // Marked IME text is not a query until committed.
    value: SharedString,
    _events: Subscription,
}

impl ChangeFilter {
    pub(super) fn new(window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(copy::FILTER_CHANGES.text(cx)));
        let events = cx.subscribe_in(
            &input,
            window,
            |app, input, event, window, cx| match event {
                InputEvent::Change => {
                    app.comparison.filter.value = input.read(cx).value();
                    app.change_filter_changed(cx);
                }
                InputEvent::Blur => {
                    app.comparison.filter.cancel_composition(window, cx);
                }
                _ => {}
            },
        );
        Self {
            input,
            value: SharedString::default(),
            _events: events,
        }
    }

    pub(super) fn query(&self) -> &str {
        self.value.trim()
    }

    pub(super) fn is_typing(&self, window: &Window, cx: &App) -> bool {
        let focus = self.input.focus_handle(cx);
        focus.is_rendered(window) && focus.is_focused(window)
    }

    pub(super) fn is_composing(&self, cx: &App) -> bool {
        self.input.read(cx).is_composing()
    }

    fn cancel_composition(&self, window: &mut Window, cx: &mut Context<FoilApp>) -> bool {
        if !self.is_composing(cx) {
            return false;
        }
        let value = self.value.clone();
        self.input
            .update(cx, |input, cx| input.set_value(value, window, cx));
        true
    }

    pub(super) fn render(&self, p: Palette, cx: &App) -> impl IntoElement {
        div()
            .key_context("FoilChangeFilter")
            .flex_none()
            .w_full()
            .child(
                text_input(&self.input, cx)
                    .id("music-filter")
                    .accessibility_id("music-filter")
                    .aria_label(copy::FILTER_CHANGES.text(cx))
                    .xsmall()
                    .h_6()
                    .w_full()
                    .bg(p.control)
                    .border_color(p.outline)
                    .text_size(BODY_SIZE),
            )
    }
}

impl FoilApp {
    pub(crate) fn change_filter_typing(&self, window: &Window, cx: &App) -> bool {
        self.comparison.filter.is_typing(window, cx)
    }

    #[cfg(test)]
    pub(crate) fn change_filter_input(&self) -> &Entity<InputState> {
        &self.comparison.filter.input
    }

    pub(crate) fn change_filter_composing(&self, cx: &App) -> bool {
        self.comparison.filter.is_composing(cx)
    }

    pub(crate) fn relocalize_change_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = copy::FILTER_CHANGES.text(cx);
        self.comparison.filter.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
        });
        self.refresh_change_filter(cx);
    }

    fn change_filter_changed(&mut self, cx: &mut Context<Self>) {
        self.refresh_change_filter(cx);
        if let Some(music) = &self.comparison.music {
            music.scroll_to_first();
        }
        cx.notify();
    }

    pub(super) fn clear_change_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.comparison.filter.value = SharedString::default();
        self.comparison
            .filter
            .input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.change_filter_changed(cx);
    }

    pub(crate) fn dismiss_change_filter_composition(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.change_filter_typing(window, cx)
            && self.comparison.filter.cancel_composition(window, cx)
    }

    /// Clears a filter used from anywhere in the comparison before Escape closes it.
    pub(crate) fn dismiss_change_filter(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let filter = &self.comparison.filter;
        if filter.value.is_empty()
            || !filter.input.focus_handle(cx).is_rendered(window)
            || !self.comparison.music_focus.contains_focused(window, cx)
        {
            return false;
        }
        self.clear_change_filter(window, cx);
        true
    }
}
