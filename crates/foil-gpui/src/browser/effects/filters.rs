use super::{EffectCollection, EffectType, FoilApp, PluginKey, m};
use crate::{
    app_assets::StudioIcon,
    browser::{BrowserTab, browser_bar, button, column},
    layout::BROWSER_INSET,
    theme::{palette, unit},
};
use gpui_kit::{
    base::TestSupportExt,
    component::{
        Disableable, Sizable,
        checkbox::Checkbox,
        menu::{DropdownMenu, PopupMenuItem},
        scroll::ScrollableElement,
    },
    prelude::*,
    *,
};

#[derive(Clone)]
enum Filter {
    Type(EffectType),
    Manufacturer(SharedString),
}

impl Filter {
    fn id(&self) -> ElementId {
        match self {
            Self::Type(kind) => ("effects-type", *kind as u64).into(),
            Self::Manufacturer(vendor) => {
                SharedString::from(format!("effects-vendor-{vendor}")).into()
            }
        }
    }
}

impl FoilApp {
    fn toggle_effect_filter(
        &mut self,
        filter: &Filter,
        checked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let effects = &mut self.browser.effects;
        match filter {
            Filter::Type(id) if effects.type_options.contains(id) => {
                if checked {
                    effects.types.insert(*id);
                } else {
                    effects.types.remove(id);
                }
            }
            Filter::Manufacturer(id)
                if effects
                    .vendor_options
                    .iter()
                    .any(|(vendor, _)| vendor == id) =>
            {
                if checked {
                    effects.vendors.insert(id.clone());
                } else {
                    effects.vendors.remove(id);
                }
            }
            _ => return,
        }
        self.effect_conditions_changed(cx);
        if self.browser.tabs[BrowserTab::Effects as usize]
            .selected
            .is_none()
            && self.browser.effect_focus.is_focused(window)
        {
            self.browser.effects.filter_focus.focus(window, cx);
        }
    }

    fn clear_effect_filters(&mut self) {
        self.browser.effects.types.clear();
        self.browser.effects.vendors.clear();
    }

    fn effect_conditions_changed(&mut self, cx: &mut Context<Self>) {
        self.refresh_effect_results();
        if !self.browser.effects.visible.is_empty() {
            self.browser.tabs[BrowserTab::Effects as usize]
                .scroll
                .scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    pub(super) fn effect_conditions(&self) -> bool {
        let effects = &self.browser.effects;
        !self.browser.tabs[BrowserTab::Effects as usize]
            .query
            .is_empty()
            || effects.collection != EffectCollection::All
            || !effects.types.is_empty()
            || !effects.vendors.is_empty()
    }

    pub(super) fn reset_effect_conditions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_effect_filters();
        self.browser.effects.collection = EffectCollection::All;
        let tab = &self.browser.tabs[BrowserTab::Effects as usize];
        tab.input.focus_handle(cx).focus(window, cx);
        tab.input.update(cx, |input, cx| input.clean(window, cx));
        self.effect_conditions_changed(cx);
    }

    pub(super) fn toggle_effect_favorite(
        &mut self,
        key: PluginKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.effects_shown(window) || self.browser.effects.visible_entry(&key).is_none() {
            return;
        }
        let effects = &mut self.browser.effects;
        if !effects.favorites.remove(&key) {
            effects.favorites.insert(key);
        }
        if effects.collection == EffectCollection::Favorites {
            self.refresh_effect_results();
            // The menu's trigger disappears when this favorite is removed.
            self.browser.effects.filter_focus.focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn effect_filter_bar(&self, cx: &mut Context<Self>) -> Div {
        let effects = &self.browser.effects;
        let count = effects.types.len() + effects.vendors.len();
        let label = m::EFFECT_FILTERS.text(cx);
        let title = if count == 0 {
            SharedString::from(label)
        } else {
            format!("{label} ({count})").into()
        };
        let unavailable = effects.type_options.is_empty();
        let open = effects.filters_open && !unavailable;
        let disclosure = if open {
            StudioIcon::ScrollDown
        } else {
            StudioIcon::ScrollRight
        };
        browser_bar(cx)
            .child(
                button("effects-filters", title.clone())
                    .xsmall()
                    .track_focus(&effects.filter_focus)
                    .aria_expanded(open)
                    .accessibility_label(title)
                    .disabled(unavailable)
                    .when(unavailable, |button| {
                        button.tooltip(m::NO_EFFECT_FILTERS.text(cx))
                    })
                    .child(
                        disclosure
                            .icon()
                            .size(unit(10.))
                            .text_color(palette(cx).secondary),
                    )
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.browser.effects.filters_open = !app.browser.effects.filters_open;
                        cx.notify();
                    })),
            )
            .when(count != 0, |bar| {
                bar.child(div().flex_1().min_w_0()).child(
                    button("effects-clear-filters", m::CLEAR_EFFECT_FILTERS.text(cx))
                        .xsmall()
                        .on_click(cx.listener(|app, _, window, cx| {
                            app.clear_effect_filters();
                            app.effect_conditions_changed(cx);
                            app.browser.effects.filter_focus.focus(window, cx);
                        })),
                )
            })
    }

    pub(super) fn effect_filter_options(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let effects = &self.browser.effects;
        let colors = palette(cx);
        let section = |title| {
            div()
                .flex_none()
                .pt_1()
                .text_color(colors.secondary)
                .child(title)
        };
        column()
            .id("effects-filter-options")
            .test_support()
            .max_h(relative(1. / 3.))
            .flex_none()
            .overflow_y_scroll()
            .track_scroll(&effects.filter_scroll)
            .border_b_1()
            .border_color(colors.hairline)
            .child(
                column()
                    .flex_none()
                    .px(unit(BROWSER_INSET))
                    .pb_1()
                    .child(section(m::EFFECT_TYPE.text(cx)))
                    .children(effects.type_options.iter().map(|&kind| {
                        self.effect_filter_choice(
                            Filter::Type(kind),
                            kind.label().text(cx).into(),
                            cx,
                        )
                    }))
                    .child(section(m::EFFECT_MANUFACTURER.text(cx)))
                    .children(effects.vendor_options.iter().map(|(vendor, name)| {
                        self.effect_filter_choice(
                            Filter::Manufacturer(vendor.clone()),
                            name.clone(),
                            cx,
                        )
                    })),
            )
            .vertical_scrollbar(&effects.filter_scroll)
    }

    fn effect_filter_choice(
        &self,
        filter: Filter,
        label: SharedString,
        cx: &Context<Self>,
    ) -> Checkbox {
        let effects = &self.browser.effects;
        let checked = match &filter {
            Filter::Type(kind) => effects.types.contains(kind),
            Filter::Manufacturer(vendor) => effects.vendors.contains(vendor),
        };
        Checkbox::new(filter.id())
            .small()
            .flex_none()
            .h_6()
            .tooltip(label.clone())
            .accessibility_label(label.clone())
            .child(div().truncate().child(label))
            .checked(checked)
            .on_click(cx.listener(move |app, checked, window, cx| {
                app.toggle_effect_filter(&filter, *checked, window, cx);
            }))
    }

    pub(super) fn effect_collection_menu(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let label = m::EFFECT_COLLECTION.text(cx);
        let collection = self.browser.effects.collection;
        let title = collection.label().text(cx);
        let view = cx.weak_entity();
        button("effects-collection", title)
            .xsmall()
            .accessibility_label(format!("{label}: {title}"))
            .tooltip(m::EFFECT_COLLECTION_SCOPE.text(cx))
            .child(
                StudioIcon::ScrollDown
                    .icon()
                    .size(unit(10.))
                    .text_color(palette(cx).secondary),
            )
            .dropdown_menu(move |mut menu, _, cx| {
                let Some(app) = view.upgrade() else {
                    return menu;
                };
                let current = app.read(cx).browser.effects.collection;
                menu = menu.accessibility_label(label);
                for choice in EffectCollection::ALL {
                    let view = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(choice.label().text(cx))
                            .checked(choice == current)
                            .on_click(move |_, _, cx| {
                                view.update(cx, |app, cx| {
                                    if app.browser.effects.collection != choice {
                                        app.browser.effects.collection = choice;
                                        app.effect_conditions_changed(cx);
                                    }
                                })
                                .ok();
                            }),
                    );
                }
                menu = menu.separator().label(m::EFFECT_COLLECTION_SCOPE.text(cx));
                if current == EffectCollection::Recent {
                    menu = menu.label(m::EFFECT_RECENT_ORDER.text(cx));
                }
                menu
            })
    }
}
