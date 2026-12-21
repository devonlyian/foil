use gpui_kit::{
    component::{
        Disableable as _, Selectable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        input::Input,
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    prelude::*,
};

use crate::{
    arrange::{button, column, row, text_input},
    messages::{Locale, preferences::CANCEL},
    theme,
};

use super::*;

const MODEL_PAGE_ROWS: usize = 8;

fn command(id: &'static str, label: Message, cx: &App) -> Button {
    button(id, label.text(cx)).tab_stop(true)
}

fn field(id: &'static str, label: Message, input: &Entity<InputState>, cx: &App) -> Div {
    column()
        .gap_1()
        .child(label.text(cx))
        .child(text_input(input, cx).id(id).aria_label(label.text(cx)))
}

fn caption(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_xs()
        .text_color(theme::palette(cx).secondary)
        .child(text.into())
}

fn actions_row() -> Div {
    row().gap_2().flex_wrap()
}

impl Render for ConnectionSelector {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let profiles = self.profiles();
        let login = self
            .active
            .as_ref()
            .filter(|op| !op.cancel.is_cancelled())
            .and_then(|op| op.login.as_ref());
        let (body, decision) = match (login, &self.form, &profiles) {
            (Some(LoginPrompt::Device { url, code }), _, _) => (device_prompt(url, code, cx), None),
            (_, Some(form), _) => {
                let (fields, actions) = self.render_form(form, cx);
                (fields, Some(actions))
            }
            (_, _, Ok(profiles)) => (self.render_selector(profiles, cx), None),
            (_, _, Err(error)) => (column().child(caption(m::diagnostic(error, cx), cx)), None),
        };
        let pending = self
            .service
            .backend()
            .and_then(|backend| backend.pending_deletions());
        let feedback = self.feedback.as_ref().map(|result| match result {
            Ok(message) => message.text(cx).to_owned(),
            Err(error) => m::diagnostic(error, cx),
        });
        let scroll = column()
            .id("connections-scroll")
            .min_h_0()
            .overflow_y_scroll()
            .p_1()
            .gap_3()
            .child(body)
            .when_some(feedback, |body, text| {
                body.child(status("connection-feedback", text, cx))
            })
            .children(pending.ok().into_iter().flatten().map(|(id, provider)| {
                actions_row()
                    .id(id.to_string())
                    .child(caption(m::provider(provider).text(cx), cx))
                    .child(
                        command("connection-retry-deletion", m::RETRY_DELETE, cx)
                            .disabled(self.active.is_some())
                            .on_click(cx.listener(move |selector, _, window, cx| {
                                selector.run(
                                    Request::RetryDelete(id),
                                    OperationKind::Remove,
                                    window,
                                    cx,
                                );
                            })),
                    )
            }));
        column()
            .min_h_0()
            .gap_2()
            .child(scroll)
            .children(decision)
            .when_some(self.active.as_ref(), |body, op| {
                let label = if op.cancel.is_cancelled() {
                    m::STOPPING
                } else if op
                    .keychain
                    .as_ref()
                    .is_some_and(|keychain| keychain.is_waiting())
                {
                    m::KEYCHAIN_WAIT
                } else {
                    match op.login {
                        Some(LoginPrompt::Browser) => m::BROWSER_WAIT,
                        Some(LoginPrompt::Device { .. }) => m::DEVICE_WAIT,
                        None => op.kind.label(),
                    }
                }
                .text(cx);
                body.child(
                    actions_row()
                        .flex_none()
                        .child(status("connection-progress", label, cx))
                        .when(op.kind.cancellable(), |row| {
                            row.child(
                                command("connection-stop", CANCEL, cx)
                                    .disabled(op.cancel.is_cancelled())
                                    .on_click(cx.listener(|selector, _, _, cx| selector.stop(cx))),
                            )
                        }),
                )
            })
    }
}

impl ConnectionSelector {
    fn render_selector(&self, profiles: &[Profile], cx: &mut Context<Self>) -> Div {
        let selected = self.service.selected();
        let viewing = profiles
            .iter()
            .find(|profile| Some(profile.value.id) == self.viewing);
        let model = profiles
            .iter()
            .find(|profile| profile.available && Some(profile.value.id) == selected)
            .and_then(|profile| {
                profile.value.model.as_ref().map(|model| {
                    format!(
                        "{} · {} · {model}",
                        m::provider(profile.value.provider).text(cx),
                        profile.value.label
                    )
                })
            });
        let label = model.as_deref().unwrap_or_else(|| m::NONE.text(cx));
        let options = profiles
            .iter()
            .map(|profile| {
                let p = &profile.value;
                let name = format!("{} · {}", m::provider(p.provider).text(cx), p.label);
                (p.id, name, Some(p.id) == selected && profile.available)
            })
            .collect::<Vec<_>>();
        let add = m::ADD.text(cx);
        let busy = self.active.is_some();
        let entity = cx.weak_entity();
        column()
            .gap_2()
            .child(
                actions_row()
                    .child(
                        button("assistant-model-selector", label.to_owned())
                            .outline()
                            .min_w_0()
                            .flex_1()
                            .tab_stop(true)
                            .track_focus(&self.trigger)
                            .accessibility_label(label.to_owned())
                            .disabled(busy)
                            .dropdown_menu(move |mut menu, _, _| {
                                for (id, name, selected) in &options {
                                    let entity = entity.clone();
                                    let id = *id;
                                    menu = menu.item(
                                        PopupMenuItem::new(name.clone())
                                            .checked(*selected)
                                            .on_click(move |_, window, cx| {
                                                entity
                                                    .update(cx, |selector, cx| {
                                                        selector.inspect(id, window, cx)
                                                    })
                                                    .ok();
                                            }),
                                    );
                                }
                                let entity = entity.clone();
                                menu.separator().item(PopupMenuItem::new(add).on_click(
                                    move |_, window, cx| {
                                        entity
                                            .update(cx, |selector, cx| selector.add(window, cx))
                                            .ok();
                                    },
                                ))
                            }),
                    )
                    .child(
                        command("connection-add", m::ADD, cx)
                            .disabled(busy)
                            .on_click(
                                cx.listener(|selector, _, window, cx| selector.add(window, cx)),
                            ),
                    ),
            )
            .when(profiles.is_empty(), |body| {
                body.child(caption(m::EMPTY.text(cx), cx))
            })
            .when_some(viewing, |body, profile| {
                body.child(self.render_profile(profile, cx))
            })
    }

    fn render_profile(&self, profile: &Profile, cx: &mut Context<Self>) -> Div {
        let p = &profile.value;
        let id = p.id;
        let busy = self.active.is_some();
        let mutable = !busy && profile.available;
        let disconnectable = self
            .active
            .as_ref()
            .is_none_or(|op| op.kind.allows_disconnect());
        let disconnect = p.clone();
        let mut body = column()
            .gap_2()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(p.label.clone()),
            )
            .child(caption(m::provider(p.provider).text(cx), cx))
            .when_some(p.base_url.as_deref(), |body, url| {
                body.child(caption(url.to_owned(), cx))
            })
            .when_some(self.codex_plan.as_ref(), |body, plan| {
                body.child(status(
                    "connection-codex-plan",
                    m::codex_plan(Locale::get(cx), plan.as_deref()),
                    cx,
                ))
            })
            .when(!profile.available, |body| {
                body.child(caption(m::NO_ACCESS.text(cx), cx))
            })
            .child(
                actions_row()
                    .when(profile.available, |row| {
                        let codex = p.provider == ProviderId::Codex;
                        row.child(
                            command("connection-status", m::CHECK_STATUS, cx)
                                .disabled(busy)
                                .on_click(cx.listener(move |selector, _, window, cx| {
                                    let (request, kind) = if codex {
                                        (
                                            Request::Account(id),
                                            OperationKind::Account {
                                                report_status: true,
                                            },
                                        )
                                    } else {
                                        (Request::Status(id), OperationKind::Status)
                                    };
                                    selector.run(request, kind, window, cx);
                                })),
                        )
                    })
                    .when(
                        profile.available && p.model.is_some() && p.provider != ProviderId::Codex,
                        |row| {
                            let profile = p.clone();
                            row.child(
                                command("connection-check", m::CHECK_MODEL, cx)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |selector, _, window, cx| {
                                        selector.confirm_probe(profile.clone(), window, cx);
                                    })),
                            )
                        },
                    )
                    .when(
                        profile.available && p.auth_method != AuthMethod::Local,
                        |row| {
                            let profile = p.clone();
                            let label = if p.auth_method == AuthMethod::ApiKey {
                                m::REPLACE_KEY
                            } else {
                                m::SIGN_IN_AGAIN
                            };
                            row.child(
                                command("connection-reauthenticate", label, cx)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |selector, _, window, cx| {
                                        selector.edit(profile.clone(), true, window, cx)
                                    })),
                            )
                        },
                    )
                    .child(
                        command("connection-disconnect", m::DISCONNECT, cx)
                            .disabled(!disconnectable)
                            .on_click(cx.listener(move |selector, _, window, cx| {
                                selector.show_form(
                                    Form::Disconnect(disconnect.clone()),
                                    window,
                                    cx,
                                );
                            })),
                    ),
            );
        if !profile.available {
            return body;
        }
        body = body
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(m::MODEL.text(cx)),
            )
            .child(
                actions_row()
                    .child(
                        command("connection-refresh", m::REFRESH, cx)
                            .disabled(!mutable)
                            .on_click(cx.listener(move |selector, _, window, cx| {
                                selector.models(id, true, window, cx)
                            })),
                    )
                    .when(
                        p.provider == ProviderId::OpenAiCompatible
                            || p.provider.default_local_url().is_some(),
                        |row| {
                            let profile = p.clone();
                            row.child(
                                command("connection-manual-model", m::MANUAL_MODEL, cx)
                                    .disabled(!mutable)
                                    .on_click(cx.listener(move |selector, _, window, cx| {
                                        selector.manual_model(profile.clone(), window, cx)
                                    })),
                            )
                        },
                    ),
            );
        if let Some(model) = &p.model {
            let model = model.clone();
            let selected = self.service.selected() == Some(id);
            body = body.child(
                button("connection-saved-model", model.clone())
                    .tab_stop(true)
                    .selected(selected)
                    .disabled(!mutable)
                    .on_click(cx.listener(move |selector, _, window, cx| {
                        selector.select(id, model.clone(), window, cx)
                    })),
            );
        }
        if let Some(search) = &self.search {
            body = body.child(field("connection-model-search", m::SEARCH, search, cx));
        }
        if self.catalog.loaded || !self.catalog.models.is_empty() {
            body = body.child(self.render_models(p, cx));
        } else {
            body = body.child(caption(m::NO_CATALOG.text(cx), cx));
        }
        body.when(self.catalog.next.is_some(), |body| {
            body.child(
                command("connection-model-more", m::LOAD_MORE, cx)
                    .disabled(!mutable)
                    .on_click(cx.listener(move |selector, _, window, cx| {
                        selector.models(id, false, window, cx)
                    })),
            )
        })
    }

    fn render_models(&self, profile: &ConnectionProfile, cx: &mut Context<Self>) -> Div {
        let query = self
            .search
            .as_ref()
            .map_or_else(String::new, |search| search.read(cx).value().to_lowercase());
        let matches = self.catalog.models.iter().filter(|model| {
            query.is_empty()
                || model.id.to_lowercase().contains(&query)
                || model.display_name.to_lowercase().contains(&query)
        });
        let mut page = matches.skip(self.catalog.offset).peekable();
        let mut body = column().gap_1();
        let id = profile.id;
        let selected = self.service.selected() == Some(id);
        if self.catalog.loaded && page.peek().is_none() {
            body = body.child(caption(m::NO_MATCH.text(cx), cx));
        }
        for model in page.by_ref().take(MODEL_PAGE_ROWS) {
            let model_id = model.id.clone();
            let name = if model.display_name == model.id {
                model.display_name.clone()
            } else {
                format!("{} · {}", model.display_name, model.id)
            };
            let label = format!("{name} · {}", m::capability(model).text(cx));
            body = body.child(
                button(
                    SharedString::from(format!("connection-model:{}", model.id)),
                    label,
                )
                .tab_stop(true)
                .justify_start()
                .selected(selected && profile.model.as_deref() == Some(model.id.as_str()))
                .disabled(model.restriction().is_some() || self.active.is_some())
                .on_click(cx.listener(move |selector, _, window, cx| {
                    selector.select(id, model_id.clone(), window, cx)
                })),
            );
        }
        body.when(self.catalog.offset > 0 || page.peek().is_some(), |body| {
            body.child(
                actions_row()
                    .child(
                        command("connection-model-prev-results", m::PREV_RESULTS, cx)
                            .disabled(self.catalog.offset == 0)
                            .on_click(cx.listener(|selector, _, _, cx| {
                                selector.catalog.offset =
                                    selector.catalog.offset.saturating_sub(MODEL_PAGE_ROWS);
                                cx.notify();
                            })),
                    )
                    .child(
                        command("connection-model-next-results", m::NEXT_RESULTS, cx)
                            .disabled(page.peek().is_none())
                            .on_click(cx.listener(|selector, _, _, cx| {
                                selector.catalog.offset += MODEL_PAGE_ROWS;
                                cx.notify();
                            })),
                    ),
            )
        })
    }

    fn render_form(&self, form: &Form, cx: &mut Context<Self>) -> (Div, Div) {
        let body = column().gap_2().track_focus(&self.form_focus);
        let cancel = command("connection-form-cancel", CANCEL, cx)
            .on_click(cx.listener(|selector, _, window, cx| selector.close_form(window, cx)));
        let controls = actions_row().flex_none().justify_end().child(cancel);
        match form {
            Form::Provider(engines) => {
                let busy = self.active.is_some();
                (
                    body.child(m::PICK_PROVIDER.text(cx))
                        .child(
                            actions_row().child(
                                command("connection-find-local", m::FIND_LOCAL, cx)
                                    .disabled(busy)
                                    .on_click(cx.listener(|selector, _, window, cx| {
                                        selector.discover_local(window, cx)
                                    })),
                            ),
                        )
                        .when_some(engines.as_deref(), |body, engines| {
                            if engines.is_empty() {
                                return body.child(caption(m::NO_LOCAL.text(cx), cx));
                            }
                            body.child(m::RESPONDING_LOCAL.text(cx))
                                .children(engines.iter().map(|engine| {
                                    let provider = engine.provider;
                                    let label = format!(
                                        "{} · {}",
                                        m::provider(provider).text(cx),
                                        engine.base_url
                                    );
                                    button(format!("connection-discovered-{provider}"), label)
                                        .tab_stop(true)
                                        .disabled(busy)
                                        .on_click(cx.listener(move |selector, _, window, cx| {
                                            selector.add_discovered(provider, window, cx)
                                        }))
                                }))
                        })
                        .child(caption(m::MANUAL_PROVIDER.text(cx), cx))
                        .child(actions_row().children(ProviderId::ALL.map(|p| {
                            command(p.as_str(), m::provider(p), cx)
                                .disabled(busy)
                                .on_click(cx.listener(move |selector, _, window, cx| {
                                    selector.choose_provider(p, window, cx)
                                }))
                        }))),
                    controls,
                )
            }
            Form::Auth(provider) => {
                let p = *provider;
                let (alternative, auth) = if p == ProviderId::OpenRouter {
                    (m::LOGIN_AUTH, AuthMethod::OpenRouterPkce)
                } else {
                    (m::LOCAL_AUTH, AuthMethod::Local)
                };
                (
                    body.child(m::provider(p).text(cx))
                        .child(
                            command("connection-auth-alternative", alternative, cx).on_click(
                                cx.listener(move |selector, _, window, cx| {
                                    selector.new_editor(p, auth, window, cx)
                                }),
                            ),
                        )
                        .child(command("connection-auth-key", m::KEY_AUTH, cx).on_click(
                            cx.listener(move |selector, _, window, cx| {
                                selector.new_editor(p, AuthMethod::ApiKey, window, cx)
                            }),
                        )),
                    controls,
                )
            }
            Form::Edit(editor) => self.render_editor(body, controls, editor, cx),
            Form::Probe(profile, generation) => {
                let id = profile.id;
                let generation = generation.clone();
                (
                    body.child(connection_target(profile, cx))
                        .child(caption(m::BILLING.text(cx), cx)),
                    controls.child(command("connection-probe-confirm", m::PROBE, cx).on_click(
                        cx.listener(move |selector, _, window, cx| {
                            selector.close_form(window, cx);
                            selector.run(
                                Request::Probe(id, generation.clone()),
                                OperationKind::Probe,
                                window,
                                cx,
                            );
                        }),
                    )),
                )
            }
            Form::Codex {
                editor,
                acknowledged,
            } => (
                body.child(connection_target(&editor.profile, cx))
                    .when_some(editor.name.as_ref(), |body, input| {
                        body.child(field("connection-name", m::NAME, input, cx))
                    })
                    .child(status(
                        foil_ai::provider::CODEX_LOGIN_RISK_WARNING_KEY,
                        m::CODEX_LOGIN_RISK_WARNING.text(cx),
                        cx,
                    ))
                    .child(
                        Checkbox::new("connection-codex-risk")
                            .label(m::CODEX_ACKNOWLEDGE.text(cx))
                            .checked(*acknowledged)
                            .tab_stop(true)
                            .on_click(cx.listener(|selector, checked, _, cx| {
                                if let Some(Form::Codex { acknowledged, .. }) = &mut selector.form {
                                    *acknowledged = *checked;
                                    cx.notify();
                                }
                            })),
                    ),
                controls
                    .child(
                        command("connection-codex-device", m::CODEX_DEVICE, cx)
                            .disabled(!acknowledged)
                            .on_click(cx.listener(|selector, _, window, cx| {
                                selector.codex(CodexLoginMethod::DeviceCode, window, cx)
                            })),
                    )
                    .child(
                        command("connection-submit", m::CODEX_BROWSER, cx)
                            .primary()
                            .disabled(!acknowledged)
                            .on_click(cx.listener(|selector, _, window, cx| {
                                selector.codex(CodexLoginMethod::Browser, window, cx)
                            })),
                    ),
            ),
            Form::Disconnect(profile) => {
                let id = profile.id;
                (
                    body.child(connection_target(profile, cx))
                        .child(caption(disconnect_note(profile.provider).text(cx), cx)),
                    controls.child(
                        command("connection-disconnect-confirm", m::CONFIRM_DISCONNECT, cx)
                            .danger()
                            .on_click(cx.listener(move |selector, _, window, cx| {
                                selector.disconnect(id, window, cx)
                            })),
                    ),
                )
            }
            Form::Model { profile, input, .. } => {
                (
                    body.child(connection_target(profile, cx)).child(field(
                        "connection-model-id",
                        m::MODEL_ID,
                        input,
                        cx,
                    )),
                    controls.child(
                        command("connection-use-model", m::USE_MODEL, cx)
                            .primary()
                            .on_click(cx.listener(|selector, _, window, cx| {
                                selector.submit_model(window, cx)
                            })),
                    ),
                )
            }
        }
    }

    fn render_editor(
        &self,
        body: Div,
        controls: Div,
        editor: &Editor,
        cx: &mut Context<Self>,
    ) -> (Div, Div) {
        let profile = &editor.profile;
        let target = connection_target(profile, cx);
        let note = match profile.auth_method {
            AuthMethod::OpenRouterPkce => Some(m::OPENROUTER_LOGIN),
            _ => None,
        };
        let submit = match profile.auth_method {
            AuthMethod::ApiKey => m::SAVE_KEY,
            AuthMethod::Local => m::ADD_LOCAL,
            _ => m::SIGN_IN,
        };
        let offers_probe = profile.provider == ProviderId::OpenAiCompatible
            && editor.key.is_some()
            && (editor.model.is_some() || profile.model.is_some());
        (
            body.child(target)
                .when_some(note, |body, note| body.child(caption(note.text(cx), cx)))
                .when_some(editor.name.as_ref(), |body, input| {
                    body.child(field("connection-name", m::NAME, input, cx))
                })
                .when_some(editor.base.as_ref(), |body, input| {
                    let note = if profile.provider.default_local_url().is_some() {
                        m::LOCAL_ENDPOINT
                    } else {
                        m::ENDPOINT
                    };
                    body.child(field("connection-base", m::BASE_URL, input, cx))
                        .child(caption(note.text(cx), cx))
                })
                .when_some(editor.model.as_ref(), |body, input| {
                    body.child(field("connection-model-id", m::MODEL_ID, input, cx))
                })
                .when_some(editor.key.as_ref(), |body, input| {
                    let label = m::KEY.text(cx);
                    body.child(
                        column().gap_1().child(label).child(
                            Input::new(input)
                                .id("connection-key")
                                // No native autofill content type; masking suppresses the AX value.
                                .role(Role::PasswordInput)
                                .aria_label(label),
                        ),
                    )
                })
                .when(offers_probe, |body| {
                    body.child(caption(m::BILLING_KEY.text(cx), cx))
                }),
            controls
                .when(offers_probe, |controls| {
                    controls.child(
                        command("connection-probe-and-save", m::PROBE_AND_SAVE_KEY, cx).on_click(
                            cx.listener(|selector, _, window, cx| {
                                selector.submit(KeyVerification::FixedJsonProbe, window, cx);
                            }),
                        ),
                    )
                })
                .child(
                    command("connection-submit", submit, cx)
                        .primary()
                        .on_click(cx.listener(|selector, _, window, cx| {
                            selector.submit(KeyVerification::Catalog, window, cx);
                        })),
                ),
        )
    }
}

fn disconnect_note(provider: ProviderId) -> Message {
    if provider == ProviderId::Codex {
        m::CODEX_DISCONNECT_NOTE
    } else {
        m::DISCONNECT_NOTE
    }
}

fn status(id: &'static str, text: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    let text = text.into();
    div()
        .id(id)
        .role(Role::Status)
        .test_support()
        .aria_label(text.clone())
        .child(caption(text, cx))
}

fn device_prompt(url: &SharedString, code: &SharedString, cx: &App) -> Div {
    let copy = |id, label, value: SharedString| {
        command(id, label, cx).on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(value.to_string()));
        })
    };
    column()
        .gap_2()
        .child(m::CODEX_DEVICE_HELP.text(cx))
        .child(status("connection-device-code", code.clone(), cx))
        .child(status("connection-device-url", url.clone(), cx))
        .child(
            actions_row()
                .child(copy(
                    "connection-copy-code",
                    m::COPY_DEVICE_CODE,
                    code.clone(),
                ))
                .child(copy(
                    "connection-copy-url",
                    m::COPY_VERIFICATION_URL,
                    url.clone(),
                )),
        )
}

fn connection_target(profile: &ConnectionProfile, cx: &App) -> Div {
    let provider = m::provider(profile.provider).text(cx);
    column()
        .gap_1()
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(profile.label.clone()),
        )
        .child(caption(provider, cx))
        .when_some(profile.base_url.as_ref(), |body, url| {
            body.child(caption(url.clone(), cx))
        })
        .when_some(profile.model.as_ref(), |body, model| {
            body.child(caption(model.clone(), cx))
        })
}
