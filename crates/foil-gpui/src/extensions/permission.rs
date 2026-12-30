//! The one permission question asked before a command runs.
//!
//! Nothing is sent to the extension until the answer is in effect. A permanent answer is on disk
//! before the command starts, and the call is checked again after the write.

use std::collections::BTreeSet;

use foil_extensions::policy::{Capability, Rule, Scope};
use gpui_kit::{
    base::{FocusTrapElement as _, TestSupportExt as _},
    component::scroll::ScrollableElement as _,
    *,
};

use crate::{
    arrange::{FoilApp, button, column, row},
    extensions::{CallPhase, Invocation},
    import::{import_backdrop, import_card},
    messages::{
        Locale,
        extensions::{permission as m, rules},
    },
    theme::palette,
};

pub(crate) struct Consent {
    pub(crate) call: Invocation,
    pending: BTreeSet<Capability>,
    trap: FocusHandle,
    cancel: FocusHandle,
    restore: Option<FocusHandle>,
}

impl Consent {
    fn restore_focus(self, fallback: &FocusHandle, window: &mut Window, cx: &mut App) {
        self.restore.as_ref().unwrap_or(fallback).focus(window, cx);
    }
}

#[derive(Clone, Copy)]
enum Answer {
    Once,
    Song,
    Always,
    Deny,
    DenyAlways,
}

impl FoilApp {
    /// Asks about `pending`, the capabilities of `call` that no rule or grant settles.
    pub(crate) fn ask_extension(
        &mut self,
        call: Invocation,
        pending: BTreeSet<Capability>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Questions are never queued, and a save in flight still belongs to its question.
        if self.extensions.consent.is_some() || self.extensions.saving.is_some() {
            self.extension_status(m::BUSY.into(), cx);
            return;
        }
        if let Err(notice) = self.check_extension_call(&call, CallPhase::Start, window, cx) {
            self.extension_failure(call.key.clone(), notice, cx);
            return;
        }
        let cancel = cx.focus_handle().tab_stop(true);
        let restore = window.focused(cx);
        cancel.focus(window, cx);
        self.extensions.consent = Some(Consent {
            call,
            pending,
            trap: cx.focus_handle(),
            cancel,
            restore,
        });
        cx.notify();
    }

    /// Cancels the question, or the command waiting for its "Always Allow" rule to be saved.
    /// Returns whether there was either.
    pub(crate) fn dismiss_extension_consent(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let saving = self.extensions.saving.take().is_some();
        let Some(consent) = self.extensions.consent.take() else {
            return saving;
        };
        consent.restore_focus(&self.focus, window, cx);
        cx.notify();
        true
    }

    fn answer_extension_consent(
        &mut self,
        answer: Answer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Taken out so that the question itself does not count as a blocking modal.
        let Some(mut consent) = self.extensions.consent.take() else {
            return;
        };
        cx.notify();
        // Refusing needs no check: it only narrows what may run.
        if matches!(answer, Answer::Deny | Answer::DenyAlways) {
            let scope = Scope::Command(consent.call.key.clone());
            let pending = std::mem::take(&mut consent.pending);
            consent.restore_focus(&self.focus, window, cx);
            self.extension_status(m::DENIED.into(), cx);
            if matches!(answer, Answer::DenyAlways) {
                self.invalidate_extension(&scope, window, cx);
                let mut next = self.extensions.policy.clone();
                for capability in pending {
                    next.set(&scope, capability, Some(Rule::Deny));
                }
                let expected = self.extensions.policy_revision;
                self.persist_extension_policy(next, expected, true, window, cx, |_, _, _, _| {});
            }
            return;
        }
        if let Err(notice) = self.check_extension_call(&consent.call, CallPhase::Start, window, cx)
        {
            let key = consent.call.key.clone();
            consent.restore_focus(&self.focus, window, cx);
            self.extension_failure(key, notice, cx);
            return;
        }
        if matches!(answer, Answer::Always) {
            self.allow_extension_always(consent, window, cx);
            return;
        }
        let pending = std::mem::take(&mut consent.pending);
        let mut call = consent.call.clone();
        consent.restore_focus(&self.focus, window, cx);
        if matches!(answer, Answer::Song) {
            for capability in pending {
                self.extensions.grants.allow_song(
                    call.lease.source(),
                    call.key.clone(),
                    capability,
                    call.song(),
                );
            }
        } else {
            call.once.extend(pending);
        }
        self.start_extension_call(call, window, cx);
    }

    /// Saves the rule, then starts the call unless something ended it meanwhile.
    fn allow_extension_always(
        &mut self,
        consent: Consent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scope = Scope::Command(consent.call.key.clone());
        let mut next = self.extensions.policy.clone();
        for &capability in &consent.pending {
            next.set(&scope, capability, Some(Rule::Allow));
        }
        let Consent {
            mut call,
            pending,
            restore,
            ..
        } = consent;
        restore.as_ref().unwrap_or(&self.focus).focus(window, cx);
        let request = call.request_id;
        // Cleared by Cancel, Panic, a replaced song and a closed window.
        self.extensions.saving = Some(request);
        let expected = self.extensions.policy_revision;
        self.persist_extension_policy(
            next,
            expected,
            false,
            window,
            cx,
            move |app, saved, window, cx| {
                if app.extensions.saving != Some(request) {
                    return;
                }
                app.extensions.saving = None;
                cx.notify();
                if !saved {
                    return app.extension_failure(call.key, m::NOT_SAVED.into(), cx);
                }
                let allowed = pending.iter().all(|&capability| {
                    app.extensions.policy.resolve(&call.key, capability).rule == Rule::Allow
                });
                if !allowed || !app.extensions.catalog.is_current(&call.lease) {
                    return app.extension_failure(call.key, m::CHANGED.into(), cx);
                }
                // The only change this call may outlive is the one it just saved.
                call.policy_revision = app.extensions.policy_revision;
                match app.check_extension_call(&call, CallPhase::Start, window, cx) {
                    Ok(()) => app.start_extension_call(call, window, cx),
                    Err(notice) => app.extension_failure(call.key, notice, cx),
                }
            },
        );
    }

    pub(crate) fn extension_consent(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let consent = self.extensions.consent.as_ref()?;
        let call = &consent.call;
        let p = palette(cx);
        let locale = Locale::get(cx);
        let package = call.lease.package();
        let title = package
            .commands()
            .iter()
            .find(|command| command.key() == &call.key)
            .map_or(call.key.local(), |command| command.title(locale.tag()));
        let id = package.id().as_str();
        let field = |label: &str, value: String| div().child(format!("{label}: {value}"));
        let details = column()
            .gap_1()
            .child(field(
                m::EXTENSION.text(cx),
                format!("{} · {id}", package.name()),
            ))
            .child(field(m::VERSION.text(cx), package.version().to_owned()))
            .child(field(
                m::COMMAND.text(cx),
                format!("{title} · {}", call.key.as_str()),
            ))
            .child(field(
                m::SOURCE.text(cx),
                format!("{} · {}", call.source_name, m::NOT_VERIFIED.text(cx)),
            ))
            .child(m::selected_notes(locale, call.request().notes().len()))
            .child(div().pt_1().child(m::ASKS_FOR.text(cx)))
            .children(consent.pending.iter().map(|capability| {
                let name = match capability {
                    Capability::ReadNotes => rules::READ_NOTES,
                    Capability::ProposeEdits => rules::PROPOSE_EDITS,
                };
                div().pl_2().child(name.text(cx))
            }))
            .child(
                div()
                    .pt_1()
                    .text_color(p.secondary)
                    .child(m::SEPARATE.text(cx)),
            );
        let answer = |id: &'static str, label: &'static str, answer: Answer| {
            button(id, label)
                .outline()
                .on_click(cx.listener(move |app, _, window, cx| {
                    app.answer_extension_consent(answer, window, cx)
                }))
        };
        Some(
            import_backdrop(p)
                .id("extension-consent")
                .role(Role::Dialog)
                .aria_label(m::TITLE.text(cx))
                .test_support()
                .px_4()
                .child(
                    import_card(p)
                        .max_h_full()
                        .focus_trap("extension-consent-trap", &consent.trap)
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(m::TITLE.text(cx)),
                        )
                        .child(
                            details
                                .max_h_48()
                                .overflow_y_scrollbar()
                                .id("extension-consent-details"),
                        )
                        .child(
                            row()
                                .flex_wrap()
                                .justify_end()
                                .gap_2()
                                .child(
                                    button("extension-consent-cancel", m::CANCEL.text(cx))
                                        .track_focus(&consent.cancel)
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.dismiss_extension_consent(window, cx);
                                        })),
                                )
                                .child(answer(
                                    "extension-deny-always",
                                    m::DENY_ALWAYS.text(cx),
                                    Answer::DenyAlways,
                                ))
                                .child(answer("extension-deny", m::DENY.text(cx), Answer::Deny))
                                .child(answer(
                                    "extension-allow-always",
                                    m::ALWAYS.text(cx),
                                    Answer::Always,
                                ))
                                .child(answer(
                                    "extension-allow-song",
                                    m::SONG.text(cx),
                                    Answer::Song,
                                ))
                                .child(answer(
                                    "extension-allow-once",
                                    m::ONCE.text(cx),
                                    Answer::Once,
                                )),
                        ),
                )
                .into_any_element(),
        )
    }
}
