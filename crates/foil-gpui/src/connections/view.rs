use gpui_kit::{
    component::{
        Disableable as _, Selectable as _,
        button::{Button, ButtonVariants as _},
        input::Input,
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    prelude::*,
};

use crate::{
    arrange::{button, column, row, text_input},
    messages::{display_path, preferences::CANCEL},
    theme,
};

use super::*;

const MODEL_PAGE_ROWS: usize = 8;
const INSTALL_CODEX: &str = "https://developers.openai.com/codex/cli";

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
        .text_sm()
        .text_color(theme::palette(cx).secondary)
        .child(text.into())
}

fn actions_row() -> Div {
    row().gap_2().flex_wrap()
}

impl Render for ConnectionSelector {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let profiles = self.profiles();
        let (body, decision) = match (&self.form, &profiles) {
            (Some(form), _) => {
                let (fields, actions) = self.render_form(form, cx);
                (fields, Some(actions))
            }
            (_, Ok(profiles)) => (self.render_selector(profiles, cx), None),
            (_, Err(error)) => (column().child(caption(m::diagnostic(*error, cx), cx)), None),
        };
        let pending = self
            .service
            .backend()
            .and_then(|backend| backend.pending_deletions());
        let feedback = self.feedback.map(|result| match result {
            Ok(message) => message.text(cx).to_owned(),
            Err(error) => m::diagnostic(error, cx),
        });
        let shows_codex_setup = match (&self.form, &profiles) {
            (Some(Form::Edit(editor)), _) => editor.profile.provider == ProviderId::Codex,
            (None, Ok(profiles)) => profiles.iter().any(|profile| {
                Some(profile.value.id) == self.viewing
                    && profile.value.provider == ProviderId::Codex
            }),
            _ => false,
        };
        let scroll = column().id("connections-scroll").min_h_0().overflow_y_scroll().p_1().gap_3().child(body)
            .when_some(feedback, |body, text| {
                body.child(div().id("connection-feedback").role(Role::Status).test_support().aria_label(text.clone()).child(caption(text, cx)))
            })
            .when(self.feedback.is_some_and(|feedback| matches!(feedback, Err(error) if error.action == Action::CodexUnavailable)), |body| {
                body.when(!shows_codex_setup, |body| body.child(self.render_codex_setup(cx)))
            })
            .children(pending.ok().into_iter().flatten().map(|(id, provider)| {
                actions_row().id(id.to_string()).child(caption(m::provider(provider).text(cx), cx))
                    .child(command("connection-retry-deletion", m::RETRY_DELETE, cx)
                        .disabled(self.active.is_some())
                        .on_click(cx.listener(move |selector, _, window, cx| {
                            selector.run(Request::RetryDelete(id), OperationKind::Remove, window, cx);
                        })))
            }));
        column()
            .min_h_0()
            .gap_2()
            .child(scroll)
            .children(decision)
            .when_some(self.active.as_ref(), |body, op| {
                let label = if op.cancel.is_cancelled() {
                    m::STOPPING
                } else if op.browser {
                    m::BROWSER_WAIT
                } else {
                    op.kind.label()
                }
                .text(cx);
                body.child(
                    actions_row()
                        .flex_none()
                        .child(
                            div()
                                .id("connection-progress")
                                .role(Role::Status)
                                .test_support()
                                .aria_label(label)
                                .child(caption(label, cx)),
                        )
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
            .when(p.provider == ProviderId::Codex, |body| {
                body.child(caption(m::CODEX_SHARED.text(cx), cx))
                    .child(self.render_codex_setup(cx))
            })
            .when(!profile.available, |body| {
                body.child(caption(m::NO_ACCESS.text(cx), cx))
            })
            .child(
                actions_row()
                    .when(profile.available, |row| {
                        row.child(
                            command("connection-status", m::CHECK_STATUS, cx)
                                .disabled(busy)
                                .on_click(cx.listener(move |selector, _, window, cx| {
                                    selector.run(
                                        Request::Status(id),
                                        OperationKind::Status,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .when(profile.available && p.model.is_some(), |row| {
                        let profile = p.clone();
                        row.child(
                            command("connection-check", m::CHECK_MODEL, cx)
                                .disabled(busy)
                                .on_click(cx.listener(move |selector, _, window, cx| {
                                    selector.confirm_probe(profile.clone(), window, cx);
                                })),
                        )
                    })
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
                    .when(p.provider == ProviderId::OpenAiCompatible, |row| {
                        let profile = p.clone();
                        row.child(
                            command("connection-manual-model", m::MANUAL_MODEL, cx)
                                .disabled(!mutable)
                                .on_click(cx.listener(move |selector, _, window, cx| {
                                    selector.manual_model(profile.clone(), window, cx)
                                })),
                        )
                    }),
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
            body = body
                .child(field("connection-model-search", m::SEARCH, search, cx))
                .child(self.render_models(p, search, cx));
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

    fn render_models(
        &self,
        profile: &ConnectionProfile,
        search: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> Div {
        let query = search.read(cx).value().to_lowercase();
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
            Form::Provider => (
                body.child(m::PICK_PROVIDER.text(cx))
                    .children(ProviderId::ALL.map(|p| {
                        command(p.as_str(), m::provider(p), cx).on_click(cx.listener(
                            move |selector, _, window, cx| selector.choose_provider(p, window, cx),
                        ))
                    })),
                controls,
            ),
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
            Form::ChangeCodex(profile, existing) => {
                let profile = profile.clone();
                let existing = *existing;
                (
                    body.child(connection_target(&profile, cx))
                        .child(caption(m::CODEX_CHANGE.text(cx), cx)),
                    controls.child(
                        command("connection-change-codex", m::CHANGE_ACCOUNT, cx).on_click(
                            cx.listener(move |selector, _, window, cx| {
                                selector.close_form(window, cx);
                                selector.codex(
                                    profile.clone(),
                                    existing,
                                    CodexAccountChange::AllowReplacement,
                                    window,
                                    cx,
                                );
                            }),
                        ),
                    ),
                )
            }
            Form::Disconnect(profile) => {
                let id = profile.id;
                (
                    body.child(connection_target(profile, cx))
                        .child(caption(m::DISCONNECT_NOTE.text(cx), cx)),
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

    fn render_codex_setup(&self, cx: &mut Context<Self>) -> Div {
        let choose = command("connection-choose-codex", m::CHOOSE_CODEX, cx)
            .disabled(self.active.is_some() || self.codex_picking)
            .on_click(cx.listener(|selector, _, window, cx| selector.choose_codex(window, cx)));
        column()
            .gap_1()
            .child(m::CODEX_EXECUTABLE.text(cx))
            .when_some(self.codex_path.as_ref(), |body, result| match result {
                Ok(path) => {
                    let path = display_path(path).to_string();
                    body.child(
                        caption(path.clone(), cx)
                            .id("connection-codex-path")
                            .role(Role::Status)
                            .test_support()
                            .aria_label(path),
                    )
                }
                Err(error) if !matches!(self.feedback, Some(Err(failure)) if failure == *error) => {
                    body.child(caption(m::diagnostic(*error, cx), cx))
                }
                Err(_) => body,
            })
            .child(
                actions_row().child(choose).child(
                    command("connection-install-codex", m::CODEX_INSTALL, cx)
                        .on_click(|_, _, cx| cx.open_url(INSTALL_CODEX)),
                ),
            )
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
            AuthMethod::CodexLogin => Some(m::CODEX_SHARED),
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
                .when(profile.provider == ProviderId::Codex, |body| {
                    body.child(self.render_codex_setup(cx))
                })
                .when_some(editor.name.as_ref(), |body, input| {
                    body.child(field("connection-name", m::NAME, input, cx))
                })
                .when_some(editor.base.as_ref(), |body, input| {
                    body.child(field("connection-base", m::BASE_URL, input, cx))
                        .child(caption(m::ENDPOINT.text(cx), cx))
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
                        .disabled(self.codex_picking)
                        .on_click(cx.listener(|selector, _, window, cx| {
                            selector.submit(KeyVerification::Catalog, window, cx);
                        })),
                ),
        )
    }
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
