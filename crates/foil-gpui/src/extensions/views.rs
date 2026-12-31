//! Extension panels: their header tabs, the overflow menu and the body of the Tools panel.
//!
//! Showing a panel never runs anything; only its command button does.

use foil_registry::packs::tools::{ToolId, View, ViewKey};
use gpui_kit::{
    component::{
        Disableable, Selectable,
        button::Button,
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    },
    prelude::*,
    *,
};

use crate::{
    app_assets::StudioIcon,
    arrange::{FoilApp, PanelRegion, button, column},
    browser::panel_tab,
    layout::{
        GUTTER, HeaderFit, PANEL_TAB_WIDTH, Side, TITLE_HEIGHT, TOOL_TAB_WIDTH, TOOLBAR_HEIGHT,
    },
    messages::{
        self as m, Locale,
        extensions::{PANELS, views as copy},
    },
    theme::{LABEL_SIZE, TOOLBAR_ICON_SIZE, palette, unit},
};

impl FoilApp {
    /// The panels of every enabled extension, in key order.
    pub(crate) fn extension_view_entries(&self) -> Vec<(&ToolId, &View)> {
        let mut views: Vec<_> = self
            .extensions
            .catalog
            .iter()
            .filter(|(_, entry)| entry.enabled())
            .filter_map(|(id, entry)| Some((id, entry.active()?)))
            .flat_map(|(id, snapshot)| snapshot.package.views().iter().map(move |view| (id, view)))
            .collect();
        views.sort_unstable_by(|(_, a), (_, b)| a.key().cmp(b.key()));
        views
    }

    /// The panel the header marks as selected. While work is shown, none is implied.
    pub(crate) fn selected_view_ix(&self, views: &[(&ToolId, &View)]) -> Option<usize> {
        self.extensions
            .view
            .as_ref()
            .and_then(|key| views.iter().position(|(_, view)| view.key() == key))
            .or_else(|| (!self.extensions.has_work() && !views.is_empty()).then_some(0))
    }

    fn show_extension_view(&mut self, key: ViewKey, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .extension_view_entries()
            .iter()
            .any(|(_, view)| *view.key() == key)
        {
            self.extensions.view = Some(key);
            self.side(Some(Side::Tools), window, cx);
        }
    }

    /// Drops what no longer exists after extensions changed. Focus moves only if it was in the
    /// side panel whose contents went away.
    pub(crate) fn reconcile_extension_views(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let views = self.extension_view_entries();
        let lost = self
            .extensions
            .view
            .as_ref()
            .is_some_and(|key| views.iter().all(|(_, view)| view.key() != key));
        let next = views.first().map(|(_, view)| view.key().clone());
        let gone = !self.extensions.has_work()
            && next.is_none()
            && (lost
                || !self
                    .extensions
                    .catalog
                    .iter()
                    .any(|(_, entry)| entry.enabled()));
        if lost {
            self.extensions.view = next;
        }
        if gone && self.previous_side == Some(Side::Tools) {
            self.previous_side = None;
        }
        if self.panels.side == Some(Side::Tools) && (lost || gone) {
            if gone {
                // Not `set_side`: a panel the user has stepped away from must not come forward.
                self.panels.side = Some(Side::Browser);
                self.refresh_browser_scope(window, cx);
                self.resize_timeline(window);
                self.refresh_waveforms(window);
            }
            if self.active_panel == PanelRegion::Side
                && !self.settings.is_open()
                && !self.extension_modal()
            {
                self.focus.focus(window, cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn extension_view_tab(
        &self,
        tool: &ToolId,
        view: &View,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let key = view.key().clone();
        let title = view.title(Locale::get(cx).tag()).to_owned();
        let name: SharedString = format!("{title} · {tool}").into();
        panel_tab(
            SharedString::from(format!("extension-view-{key}")),
            selected,
            cx,
        )
        .w(unit(TOOL_TAB_WIDTH))
        .flex_none()
        .px_1()
        .child(
            div()
                .w_full()
                .min_w_0()
                .truncate()
                .text_size(LABEL_SIZE)
                .child(title),
        )
        .accessibility_label(name.clone())
        .tooltip(name)
        .toggled(selected)
        .on_click(
            cx.listener(move |app, _, window, cx| app.show_extension_view(key.clone(), window, cx)),
        )
    }

    /// The tabs `fit` leaves out, and every extension panel.
    pub(crate) fn side_overflow(
        &self,
        fit: HeaderFit,
        folded_active: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let app = cx.weak_entity();
        let name = copy::MORE.text(cx);
        panel_tab("side-overflow", folded_active, cx)
            .w(unit(PANEL_TAB_WIDTH))
            .flex_none()
            .child(StudioIcon::Overflow.icon().size(TOOLBAR_ICON_SIZE))
            .accessibility_label(name)
            .tooltip(name)
            .dropdown_menu(move |menu, window, cx| {
                let menu = menu.scrollable(true).max_h(
                    window.viewport_size().height
                        - unit(TITLE_HEIGHT + TOOLBAR_HEIGHT + GUTTER).to_pixels(window.rem_size()),
                );
                let Some(view) = app.upgrade() else {
                    return menu;
                };
                view.read(cx).side_overflow_items(menu, fit, &app, cx)
            })
    }

    fn side_overflow_items(
        &self,
        mut menu: PopupMenu,
        fit: HeaderFit,
        app: &WeakEntity<Self>,
        cx: &App,
    ) -> PopupMenu {
        if fit.collapse_browser {
            menu = self.browser_overflow_items(menu, app, cx).separator();
        }
        let panels = if self.session.is_demo() { 2 } else { 4 };
        for (ix, (label, side)) in [
            (m::ASSISTANT, Side::Assistant),
            (m::HISTORY, Side::History),
            (m::ANALYSIS, Side::Analysis),
            (m::mastering::MASTERING, Side::Mastering),
        ]
        .into_iter()
        .take(panels)
        .enumerate()
        {
            if fit.shows_panel(ix) {
                continue;
            }
            let app = app.clone();
            menu = menu.item(
                PopupMenuItem::new(label.text(cx))
                    .checked(self.panels.side == Some(side))
                    .on_click(move |_, window, cx| {
                        let app = app.clone();
                        window.defer(cx, move |window, cx| {
                            app.update(cx, |app, cx| app.side(Some(side), window, cx))
                                .ok(); // The window closed.
                        });
                    }),
            );
        }
        menu = menu.separator();
        let views = self.extension_view_entries();
        let selected = (self.panels.side == Some(Side::Tools))
            .then(|| self.selected_view_ix(&views))
            .flatten();
        let locale = Locale::get(cx).tag();
        for (ix, (tool, view)) in views.into_iter().enumerate() {
            let key = view.key().clone();
            let app = app.clone();
            menu = menu.item(
                PopupMenuItem::new(format!("{} · {tool}", view.title(locale)))
                    .checked(selected == Some(ix))
                    .on_click(move |_, window, cx| {
                        let app = app.clone();
                        let key = key.clone();
                        window.defer(cx, move |window, cx| {
                            app.update(cx, |app, cx| app.show_extension_view(key, window, cx))
                                .ok(); // The window closed.
                        });
                    }),
            );
        }
        menu
    }

    /// The selected panel's command, and the other panels to switch to.
    pub(crate) fn extension_views(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let locale = Locale::get(cx).tag();
        let views = self.extension_view_entries();
        let mut body = column().id("extension-views").flex_none().min_w_0().gap_2();
        let selected = self
            .extensions
            .view
            .as_ref()
            .and_then(|key| views.iter().position(|(_, view)| view.key() == key))
            .unwrap_or(0);
        let Some(&(tool, view)) = views.get(selected) else {
            return body.into_any_element();
        };
        let key = view.key().clone();
        let command = view.command().clone();
        let label = self
            .extensions
            .command(&command)
            .and_then(|package| {
                package
                    .commands()
                    .iter()
                    .find(|declared| *declared.key() == command)
            })
            .map_or(command.local(), |declared| declared.title(locale))
            .to_owned();
        let blocked = self.extension_blocked(&command, cx);
        body = body
            .child(div().min_w_0().child(view.title(locale).to_owned()))
            .child(
                div()
                    .min_w_0()
                    .text_size(LABEL_SIZE)
                    .text_color(p.secondary)
                    .child(format!("{} · {tool}", self.extensions.source_name(tool))),
            )
            .child(
                button(SharedString::from(format!("extension-run-{key}")), label)
                    .outline()
                    .disabled(blocked.is_some())
                    .on_click(cx.listener(move |app, _, window, cx| {
                        // The panel may have been replaced since this frame.
                        if app
                            .extension_view_entries()
                            .iter()
                            .any(|(_, view)| *view.key() == key && *view.command() == command)
                        {
                            app.invoke_extension(command.clone(), window, cx);
                        }
                    })),
            )
            .children(blocked.map(|notice| {
                div()
                    .min_w_0()
                    .text_size(LABEL_SIZE)
                    .text_color(p.secondary)
                    .child(notice.render(cx))
            }));
        if views.len() > 1 {
            body = body.child(
                div()
                    .text_size(LABEL_SIZE)
                    .text_color(p.secondary)
                    .child(PANELS.text(cx)),
            );
            for (ix, (tool, view)) in views.iter().enumerate() {
                let key = view.key().clone();
                body = body.child(
                    button(
                        SharedString::from(format!("extension-list-{key}")),
                        format!("{} · {tool}", view.title(locale)),
                    )
                    .justify_start()
                    .min_w_0()
                    .selected(ix == selected)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.show_extension_view(key.clone(), window, cx)
                    })),
                );
            }
        }
        body.into_any_element()
    }
}
