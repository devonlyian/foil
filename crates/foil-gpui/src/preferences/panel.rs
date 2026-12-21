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

use super::{AudioTab, Draft, GeneralTab, Language, Page, Preferences, ThemeMode};
use crate::{
    app_assets::StudioIcon,
    arrange::{FoilApp, button, column, row},
    import::import_backdrop,
    messages::{Message, connections, import, output, preferences as m},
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

fn choices<T: Copy + PartialEq, const N: usize>(
    values: [(T, Message); N],
    selected: T,
    cx: &App,
) -> (String, Vec<(String, bool, Option<T>)>) {
    let mut label = String::new();
    let entries = values
        .into_iter()
        .map(|(choice, message)| {
            let text = message.text(cx);
            let checked = choice == selected;
            if checked {
                label = text.to_owned();
            }
            (text.to_owned(), checked, Some(choice))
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
                let (value, languages) = choices(
                    [
                        (Language::System, m::SYSTEM),
                        (Language::Ko, m::KOREAN),
                        (Language::En, m::ENGLISH),
                    ],
                    draft.settings.language,
                    cx,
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
                            row().child(
                                button("settings-connections", connections::OPEN.text(cx))
                                    .outline()
                                    .track_focus(&self.settings.connections_trigger)
                                    .disabled(saving)
                                    .on_click(cx.listener(|app, _, window, cx| {
                                        app.open_connections(window, cx)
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
                    ],
                    draft.settings.theme,
                    cx,
                );
                column()
                    .gap_3()
                    .child(settings_group(p).child(settings_choice(
                        "settings-theme",
                        m::THEME.text(cx),
                        value,
                        themes,
                        saving,
                        theme,
                        cx,
                    )))
            }
        };
        content.when_some(Preferences::problem_label(cx), |body, text| {
            body.child(
                div()
                    .id("settings-problem")
                    .role(Role::Alert)
                    .test_support()
                    .aria_label(text.clone())
                    .text_color(p.secondary)
                    .child(text),
            )
        })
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
        let title = if self.settings.connections.is_some() {
            connections::TITLE
        } else {
            m::TITLE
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
        let card = if let Some(selector) = &self.settings.connections {
            card.child(div().flex_1().min_h_0().px(INSET).child(selector.clone()))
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
                                    app.back_from_connections(window, cx)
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
                                .child(body.p_3())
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
