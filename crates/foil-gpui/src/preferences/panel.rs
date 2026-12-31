use gpui_kit::{
    base::{FocusTrapElement as _, Tab, Tabs},
    component::{
        Disableable as _,
        button::{Button, ButtonVariants as _},
        label::Label,
        scroll::ScrollableElement as _,
    },
    prelude::*,
    *,
};

use super::{
    AudioTab, Draft, GeneralTab, Language, Page, Preferences, Subpage, ThemeMode,
    packs::pack_notice,
};
use crate::{
    app_assets::StudioIcon,
    arrange::{FoilApp, button, column, row},
    import::import_backdrop,
    messages::{connections, extensions, external, import, output, preferences as m},
    output::choice_button,
    theme::{Palette, palette, unit},
};

// Studio's 756 × 896 pt preferences window, fitted inside Foil's host window.
const WIDTH: Rems = unit(756.);
const HEIGHT: Rems = unit(896.);
const CATEGORY_WIDTH: Rems = unit(151.);
const CATEGORY_HEIGHT: Rems = unit(112.);
const CATEGORY_ICON: Rems = unit(54.);
const INSET: Rems = unit(25.);
const LABEL_WIDTH: Rems = unit(164.);
const FOOTER_BUTTON_WIDTH: Rems = unit(100.);
const PREFERENCES_TEXT: Rems = unit(15.);

pub(crate) fn settings_group(p: Palette) -> Div {
    column()
        .gap_3()
        .p_3()
        .rounded_md()
        .border_1()
        .border_color(p.hairline)
        .bg(p.settings_group)
}

fn field(label: &'static str, control: impl IntoElement) -> Div {
    row()
        .gap_3()
        .child(div().w(LABEL_WIDTH).flex_none().child(label))
        .child(div().min_w_0().flex_1().child(control))
}

pub(crate) fn settings_choice<T: Clone + 'static>(
    id: &'static str,
    label: &'static str,
    value: String,
    choices: Vec<(String, bool, Option<T>)>,
    disabled: bool,
    pick: fn(&mut FoilApp, T, &mut Window, &mut Context<FoilApp>),
    cx: &Context<FoilApp>,
) -> Div {
    let p = palette(cx);
    let accessible = format!("{label}: {value}");
    let trigger = button(id, "")
        .w_full()
        .h_8()
        .px_2()
        .text_size(PREFERENCES_TEXT)
        .bg(p.settings_field)
        .child(
            row()
                .w_full()
                .gap_2()
                .child(div().size_3().flex_none())
                .child(div().flex_1().truncate().text_center().child(value))
                .child(
                    StudioIcon::Caret
                        .icon()
                        .size_3()
                        .text_color(p.toolbar_caret),
                ),
        );
    field(
        label,
        choice_button(trigger, accessible, choices, disabled, pick, cx),
    )
}

pub(crate) fn settings_readout(
    id: &'static str,
    label: &'static str,
    value: String,
    p: Palette,
) -> Div {
    field(
        label,
        div()
            .id(id)
            .role(Role::Label)
            .test_support()
            .aria_label(label)
            .aria_value(value.clone())
            .min_h_6()
            .py_1()
            .px_2()
            .rounded_md()
            .bg(p.settings_readout)
            .text_center()
            .child(value),
    )
}

fn tab(id: &'static str, label: &'static str, selected: bool, disabled: bool, p: Palette) -> Tab {
    Tab::new(id)
        .accessibility_label(label)
        .selected(selected)
        .disabled(disabled)
        .rounded_md()
        .border_1()
        .border_color(p.settings_page)
        .text_color(p.text)
        .when(!disabled, |tab| {
            tab.focus_visible(move |style| style.border_color(p.accent))
                .when(!selected, |tab| tab.hover(move |style| style.bg(p.hover)))
        })
        .styles(move |s| {
            s.selected(|s| {
                s.bg(p.settings_selection)
                    .text_color(p.settings_selection_text)
            })
            .disabled(|s| s.text_color(p.faint))
        })
}

fn page_tab(
    id: &'static str,
    label: &'static str,
    selected: bool,
    disabled: bool,
    p: Palette,
) -> Tab {
    let ink = if disabled {
        p.faint
    } else if selected {
        p.settings_selection_text
    } else {
        p.text
    };
    tab(id, label, selected, disabled, p)
        .h_8()
        .px_3()
        .bg(p.settings_page)
        .child(Label::new(label).id("caption").text_color(ink))
}

fn category(
    id: &'static str,
    label: &'static str,
    icon: StudioIcon,
    selected: bool,
    disabled: bool,
    p: Palette,
) -> Tab {
    tab(id, label, selected, disabled, p)
        .w(CATEGORY_WIDTH)
        .h(CATEGORY_HEIGHT)
        .child(
            column()
                .items_center()
                .gap_2()
                .child(icon.icon().size(CATEGORY_ICON))
                .child(label),
        )
}

fn footer_button(id: &'static str, label: &'static str, disabled: bool, p: Palette) -> Button {
    button(id, label)
        .secondary()
        .w(FOOTER_BUTTON_WIDTH)
        .h_8()
        .rounded_md()
        .text_size(PREFERENCES_TEXT)
        .bg(if disabled {
            p.settings_button_disabled
        } else {
            p.settings_button
        })
        .text_color(if disabled { p.faint } else { p.text })
        .tab_stop(true)
        .disabled(disabled)
}

fn language(app: &mut FoilApp, choice: Language, _: &mut Window, cx: &mut Context<FoilApp>) {
    app.preview_preferences(cx, |settings| settings.language = choice);
}

fn theme(app: &mut FoilApp, choice: ThemeMode, _: &mut Window, cx: &mut Context<FoilApp>) {
    app.preview_preferences(cx, |settings| settings.theme = choice);
}

fn dark_theme(
    app: &mut FoilApp,
    choice: Option<String>,
    _: &mut Window,
    cx: &mut Context<FoilApp>,
) {
    app.preview_preferences(cx, |settings| settings.dark = choice);
}

fn light_theme(
    app: &mut FoilApp,
    choice: Option<String>,
    _: &mut Window,
    cx: &mut Context<FoilApp>,
) {
    app.preview_preferences(cx, |settings| settings.light = choice);
}

/// The selected label and the menu entries. `missing` names a selection that isn't in the list.
fn choices<T: Clone + PartialEq>(
    values: impl IntoIterator<Item = (T, String)>,
    selected: &T,
    missing: String,
) -> (String, Vec<(String, bool, Option<T>)>) {
    let mut label = missing;
    let entries = values
        .into_iter()
        .map(|(choice, text)| {
            let checked = choice == *selected;
            if checked {
                label.clone_from(&text);
            }
            (text, checked, Some(choice))
        })
        .collect();
    (label, entries)
}

impl FoilApp {
    fn general_preferences_tabs(
        &self,
        selected: GeneralTab,
        blocked: bool,
        cx: &Context<Self>,
    ) -> Tabs {
        let p = palette(cx);
        Tabs::new("settings-general-tabs")
            .flex()
            .flex_none()
            .gap_0p5()
            .children(
                [
                    (GeneralTab::General, "settings-general-main", m::GENERAL),
                    (GeneralTab::Display, "settings-display", m::DISPLAY),
                ]
                .map(|(page, id, label)| {
                    page_tab(id, label.text(cx), selected == page, blocked, p).on_click(
                        cx.listener(move |app, _, _, cx| {
                            if let Some(draft) = &mut app.settings.draft {
                                draft.general_tab = page;
                                cx.notify();
                            }
                        }),
                    )
                }),
            )
    }

    fn general_preferences_content(&self, draft: &Draft, cx: &Context<Self>) -> Div {
        let p = palette(cx);
        let saving = draft.request.is_some();
        let content = match draft.general_tab {
            GeneralTab::General => {
                let packs = &cx.global::<Preferences>().packs;
                let missing = match &draft.settings.language {
                    Language::Pack(choice) => {
                        format!("{} · {}", choice.locale, packs.name(&choice.pack))
                    }
                    _ => String::new(),
                };
                let (value, languages) = choices(
                    [
                        (Language::System, m::SYSTEM),
                        (Language::Ko, m::KOREAN),
                        (Language::En, m::ENGLISH),
                    ]
                    .map(|(choice, label)| (choice, label.text(cx).to_owned()))
                    .into_iter()
                    .chain(packs.languages()),
                    &draft.settings.language,
                    missing,
                );
                column()
                    .gap_3()
                    .child(settings_group(p).child(settings_choice(
                        "settings-language",
                        m::LANGUAGE.text(cx),
                        value,
                        languages,
                        saving,
                        language,
                        cx,
                    )))
                    .child(
                        settings_group(p).child(
                            row()
                                .gap_3()
                                .flex_wrap()
                                .child(
                                    button("settings-connections", connections::OPEN.text(cx))
                                        .outline()
                                        .track_focus(&self.settings.connections_trigger)
                                        .disabled(saving)
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.open_connections(window, cx)
                                        })),
                                )
                                .child(
                                    button("settings-extensions", extensions::OPEN.text(cx))
                                        .outline()
                                        .track_focus(&self.settings.extensions_trigger)
                                        .disabled(saving)
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.open_extensions(window, cx)
                                        })),
                                )
                                .child(
                                    button("settings-external", external::OPEN.text(cx))
                                        .outline()
                                        .track_focus(&self.settings.external_trigger)
                                        .disabled(saving)
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.open_external(window, cx)
                                        })),
                                ),
                        ),
                    )
            }
            GeneralTab::Display => {
                let (value, themes) = choices(
                    [
                        (ThemeMode::Dark, m::DARK),
                        (ThemeMode::Light, m::LIGHT),
                        (ThemeMode::System, m::SYSTEM),
                    ]
                    .map(|(choice, label)| (choice, label.text(cx).to_owned())),
                    &draft.settings.theme,
                    String::new(),
                );
                let slots = [
                    (
                        true,
                        "settings-theme-dark",
                        extensions::DARK_THEME,
                        dark_theme as fn(&mut FoilApp, _, &mut Window, &mut Context<FoilApp>),
                    ),
                    (
                        false,
                        "settings-theme-light",
                        extensions::LIGHT_THEME,
                        light_theme,
                    ),
                ]
                .map(|(dark, id, label, pick)| {
                    self.theme_slot(draft, dark, id, label.text(cx), pick, cx)
                });
                column().gap_3().child(
                    settings_group(p)
                        .child(settings_choice(
                            "settings-theme",
                            m::THEME.text(cx),
                            value,
                            themes,
                            saving,
                            theme,
                            cx,
                        ))
                        .children(slots.into_iter().flatten()),
                )
            }
        };
        content.children(pack_notice(p, cx)).when_some(
            Preferences::problem_label(cx),
            |body, text| {
                body.child(
                    div()
                        .id("settings-problem")
                        .role(Role::Alert)
                        .test_support()
                        .aria_label(text.clone())
                        .text_color(p.secondary)
                        .child(text),
                )
            },
        )
    }

    /// A picker for one family's theme, once there is something to pick.
    fn theme_slot(
        &self,
        draft: &Draft,
        dark: bool,
        id: &'static str,
        label: &'static str,
        pick: fn(&mut Self, Option<String>, &mut Window, &mut Context<Self>),
        cx: &Context<Self>,
    ) -> Option<Div> {
        let packs = &cx.global::<Preferences>().packs;
        let mut themes = packs.themes(dark).peekable();
        let selected = draft.settings.slot(dark).map(str::to_owned);
        if themes.peek().is_none() && selected.is_none() {
            return None;
        }
        let missing = selected.clone().unwrap_or_default();
        let (value, themes) = choices(
            [(None, extensions::BUILT_IN_THEME.text(cx).to_owned())]
                .into_iter()
                .chain(themes.map(|(id, label, _)| (Some(id), label))),
            &selected,
            missing,
        );
        let saving = draft.request.is_some();
        Some(settings_choice(id, label, value, themes, saving, pick, cx))
    }

    fn audio_preferences_tabs(&self, processing: bool, blocked: bool, cx: &Context<Self>) -> Div {
        let p = palette(cx);
        let tabs = Tabs::new("settings-audio-tabs").flex().gap_0p5().children(
            [
                (AudioTab::Device, "settings-audio-device", m::AUDIO_DEVICE),
                (
                    AudioTab::Processing,
                    "settings-audio-processing",
                    output::PROCESSING,
                ),
            ]
            .map(|(page, id, label)| {
                let selected = (page == AudioTab::Processing) == processing;
                page_tab(id, label.text(cx), selected, blocked, p).on_click(cx.listener(
                    move |app, _, _, cx| {
                        if let Some(draft) = &mut app.settings.draft {
                            draft.audio_tab = page;
                            cx.notify();
                        }
                    },
                ))
            }),
        );
        row()
            .flex_none()
            .justify_between()
            .child(tabs)
            .when(!processing, |band| {
                band.children(self.audio_preferences_refresh(blocked, cx))
            })
    }

    pub(crate) fn preferences_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let draft = self.settings.draft.as_ref()?;
        let p = palette(cx);
        let title = match &self.settings.subpage {
            Some(Subpage::Connections(_)) => connections::TITLE,
            Some(Subpage::Extensions(_)) => extensions::TITLE,
            Some(Subpage::External) => external::TITLE,
            None => m::TITLE,
        }
        .text(cx);
        let card = column()
            .w(WIDTH)
            .h(HEIGHT)
            .max_w_full()
            .max_h_full()
            .rounded_lg()
            .border_1()
            .border_color(p.outline)
            .shadow_lg()
            .bg(p.settings_chrome)
            .text_size(PREFERENCES_TEXT)
            .focus_trap("settings-focus", &self.settings.trap)
            .child(
                div()
                    .flex_none()
                    .px(INSET)
                    .py_3()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            );
        let card = if let Some(subpage) = &self.settings.subpage {
            let content = match subpage {
                Subpage::Connections(selector) => selector.clone().into_any_element(),
                Subpage::Extensions(page) => self.extensions_content(page, cx).into_any_element(),
                Subpage::External => self.external_content(cx).into_any_element(),
            };
            card.child(div().flex_1().min_h_0().px(INSET).child(content))
                .child(
                    row()
                        .flex_none()
                        .px(INSET)
                        .py_4()
                        .gap_3()
                        .justify_end()
                        .child(
                            button("connections-back", connections::BACK.text(cx))
                                .outline()
                                .tab_stop(true)
                                .on_click(cx.listener(|app, _, window, cx| {
                                    // Extensions leaves one step at a time, like Escape.
                                    if matches!(app.settings.subpage, Some(Subpage::Extensions(_)))
                                    {
                                        app.dismiss_preferences(window, cx);
                                    } else {
                                        app.back_from_subpage(window, cx);
                                    }
                                })),
                        )
                        .child(
                            button("settings-cancel", import::CLOSE.text(cx))
                                .outline()
                                .tab_stop(true)
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.close_preferences(window, cx);
                                })),
                        ),
                )
        } else {
            let audio_page = draft.page == Page::Audio;
            let processing = draft.audio_tab == AudioTab::Processing;
            let saving = draft.request.is_some();
            let applying = self.output_applying();
            let blocked = saving || applying;
            let changed =
                self.general_preferences_changed(draft, cx) || self.output_draft_changed();
            let commit_disabled = blocked || !self.output_commit_ready(audio_page);
            let notice = if saving {
                Some(m::SAVING.text(cx))
            } else if audio_page || applying || self.output_draft_changed() {
                Some(self.audio_preferences_notice(cx))
            } else {
                None
            };
            let body = if audio_page {
                self.audio_preferences_content(processing, blocked, cx)?
            } else {
                self.general_preferences_content(draft, cx)
            };
            card.key_context("FoilSettings")
                .child(
                    Tabs::new("settings-categories")
                        .flex()
                        .flex_none()
                        .bg(p.settings_page)
                        .child(
                            category(
                                "settings-general",
                                m::GENERAL.text(cx),
                                StudioIcon::Settings,
                                !audio_page,
                                blocked,
                                p,
                            )
                            .on_click(cx.listener(|app, _, _, cx| {
                                if let Some(draft) = &mut app.settings.draft {
                                    draft.page = Page::General;
                                    cx.notify();
                                }
                            })),
                        )
                        .when(self.audio.is_some(), |tabs| {
                            tabs.child(
                                category(
                                    "settings-audio",
                                    m::AUDIO.text(cx),
                                    StudioIcon::Speaker,
                                    audio_page,
                                    blocked || !self.may_configure_output(),
                                    p,
                                )
                                .on_click(cx.listener(
                                    |app, _, window, cx| {
                                        app.ensure_output_draft(window, cx);
                                        if let Some(draft) = &mut app.settings.draft {
                                            draft.page = Page::Audio;
                                            cx.notify();
                                        }
                                    },
                                )),
                            )
                        }),
                )
                .child(
                    column()
                        .flex_1()
                        .min_h_0()
                        .px(INSET)
                        .pt(INSET)
                        .child(if audio_page {
                            self.audio_preferences_tabs(processing, blocked, cx)
                                .into_any_element()
                        } else {
                            self.general_preferences_tabs(draft.general_tab, blocked, cx)
                                .into_any_element()
                        })
                        .child(
                            div()
                                .id(match (audio_page, processing) {
                                    (false, _) => "settings-general-body",
                                    (true, false) => "settings-device-body",
                                    (true, true) => "settings-processing-body",
                                })
                                .flex_1()
                                .min_h_0()
                                .rounded_sm()
                                .bg(p.settings_page)
                                // As wide on the right as the scrollbar, so that it covers nothing.
                                .child(body.pl_3().pr_4().py_3())
                                .overflow_y_scrollbar(),
                        ),
                )
                .child(
                    column()
                        .flex_none()
                        .px(INSET)
                        .pt_2()
                        .pb_4()
                        .gap_2()
                        .when_some(notice, |footer, notice| {
                            footer.child(
                                div()
                                    .id("settings-notice")
                                    .role(Role::Status)
                                    .aria_label(notice)
                                    .text_color(p.secondary)
                                    .child(notice),
                            )
                        })
                        .child(
                            row()
                                .gap_3()
                                .child(
                                    div()
                                        .w(FOOTER_BUTTON_WIDTH)
                                        .h_8()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded_md()
                                        .bg(p.settings_selection)
                                        .text_color(p.settings_selection_text)
                                        .child(m::TITLE.text(cx)),
                                )
                                .child(div().flex_1())
                                .child(
                                    footer_button(
                                        "settings-apply",
                                        m::APPLY.text(cx),
                                        commit_disabled || !changed,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |app, _, window, cx| {
                                            app.submit_preferences(false, window, cx)
                                        },
                                    )),
                                )
                                .child(
                                    footer_button(
                                        "settings-cancel",
                                        if saving { import::CLOSE } else { m::CANCEL }.text(cx),
                                        applying,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |app, _, window, cx| {
                                            app.close_preferences(window, cx);
                                        },
                                    )),
                                )
                                .child(
                                    footer_button(
                                        "settings-confirm",
                                        m::CONFIRM.text(cx),
                                        commit_disabled,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |app, _, window, cx| app.apply_preferences(window, cx),
                                    )),
                                ),
                        ),
                )
        };
        Some(
            import_backdrop(p)
                .p_3()
                .id("settings-dialog")
                .role(Role::Dialog)
                .test_support()
                .aria_label(title)
                .child(card)
                .into_any_element(),
        )
    }
}
