//! The permission screen of the extension manager.

use std::borrow::Cow;

use foil_extensions::{
    Revision,
    policy::{Capability, Decision, Origin, Policy, Rule, Scope},
};
use gpui_kit::{
    component::{Disableable as _, button::ButtonVariants as _},
    prelude::*,
    *,
};

use crate::{
    arrange::{FoilApp, button, column, row},
    extensions::rules::{CAPABILITIES, RuleChange},
    messages::{Locale, Message, display_path, extensions::rules as m},
    output::choice_button,
    preferences::panel::{settings_choice, settings_group, settings_readout},
    theme::palette,
};

/// The permission screen's selection and unsaved changes. The rules themselves stay with the
/// app, so an unedited row follows the file.
pub(in crate::preferences) struct Editor {
    scope: Scope,
    edits: Vec<RuleChange>,
    /// The file revision the first edit was made against.
    base: Option<Revision>,
    focus: FocusHandle,
}

impl Editor {
    fn new(cx: &mut Context<FoilApp>) -> Self {
        Self {
            scope: Scope::All,
            edits: Vec::new(),
            base: None,
            focus: cx.focus_handle().tab_stop(true),
        }
    }

    /// `saved` with the unsaved changes.
    fn draft<'a>(&self, saved: &'a Policy) -> Cow<'a, Policy> {
        let mut policy = Cow::Borrowed(saved);
        for (scope, capability, rule) in &self.edits {
            policy.to_mut().set(scope, *capability, *rule);
        }
        policy
    }
}

fn rule_message(rule: Rule) -> Message {
    match rule {
        Rule::Ask => m::ASK,
        Rule::Allow => m::ALLOW,
        Rule::Deny => m::DENY,
    }
}

/// What applies at `scope`: a deny anywhere above wins, otherwise the narrowest rule.
fn effective(policy: &Policy, scope: &Scope, capability: Capability) -> Decision {
    if let Scope::Command(key) = scope {
        return policy.resolve(key, capability);
    }
    // Without a command there are at most the default and the extension levels.
    let extension = matches!(scope, Scope::Extension(_)).then_some((Origin::Extension, scope));
    let mut decision = Decision {
        rule: Rule::Ask,
        origin: Origin::Default,
    };
    for (origin, scope) in std::iter::once((Origin::Default, &Scope::All)).chain(extension) {
        if let Some(rule) = policy.rule(scope, capability) {
            decision = Decision { rule, origin };
            if rule == Rule::Deny {
                break;
            }
        }
    }
    decision
}

/// One identifier per level and capability; only one scope is shown at a time.
fn rule_id(scope: &Scope, capability: Capability) -> &'static str {
    use Capability::{ProposeEdits, ReadNotes};
    match (scope, capability) {
        (Scope::All, ReadNotes) => "extension-rule-all-selection.notes.read",
        (Scope::All, ProposeEdits) => "extension-rule-all-edits.propose",
        (Scope::Extension(_), ReadNotes) => "extension-rule-extension-selection.notes.read",
        (Scope::Extension(_), ProposeEdits) => "extension-rule-extension-edits.propose",
        (Scope::Command(_), ReadNotes) => "extension-rule-command-selection.notes.read",
        (Scope::Command(_), ProposeEdits) => "extension-rule-command-edits.propose",
    }
}

fn alert(id: &'static str, text: SharedString) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::Alert)
        .test_support()
        .aria_label(text.clone())
        .child(text)
}

fn pick_scope(app: &mut FoilApp, scope: Scope, _: &mut Window, cx: &mut Context<FoilApp>) {
    if let Some(editor) = app.rules_editor() {
        editor.scope = scope;
        cx.notify();
    }
}

fn pick_rule(
    app: &mut FoilApp,
    (capability, rule): (Capability, Option<Rule>),
    _: &mut Window,
    cx: &mut Context<FoilApp>,
) {
    let revision = app.extensions.policy_revision;
    let Some(scope) = app.rules_editor().map(|editor| editor.scope.clone()) else {
        return;
    };
    let saved = app.extensions.policy.rule(&scope, capability);
    let Some(editor) = app.rules_editor() else {
        return;
    };
    if editor.edits.is_empty() {
        editor.base = revision;
    }
    editor
        .edits
        .retain(|(at, what, _)| *at != scope || *what != capability);
    if saved != rule {
        editor.edits.push((scope, capability, rule));
    }
    cx.notify();
}

impl FoilApp {
    fn rules_editor(&mut self) -> Option<&mut Editor> {
        self.extensions_page()?.rules.as_mut()
    }

    pub(super) fn open_extension_rules(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = Editor::new(cx);
        if let Some(page) = self.extensions_page() {
            editor.focus.focus(window, cx);
            page.rules = Some(editor);
            cx.notify();
        }
    }

    fn save_extension_rules(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let policy = self.extensions.policy.clone();
        let Some(editor) = self.rules_editor() else {
            return;
        };
        let saved = editor.edits.clone();
        let base = editor.base;
        let next = editor.draft(&policy).into_owned();
        self.persist_extension_policy(next, base, true, window, cx, move |app, stored, _, cx| {
            let revision = app.extensions.policy_revision;
            if stored && let Some(editor) = app.rules_editor() {
                editor.edits.retain(|edit| !saved.contains(edit));
                editor.base = revision;
                cx.notify();
            }
        });
    }

    fn revoke_shown_rules(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let policy = self.extensions.policy.clone();
        let Some(editor) = self.rules_editor() else {
            return;
        };
        let scope = editor.scope.clone();
        let draft = editor.draft(&policy);
        let denied: Vec<_> = CAPABILITIES
            .into_iter()
            .filter(|&capability| draft.rule(&scope, capability) == Some(Rule::Deny))
            .collect();
        editor.edits.retain(|(at, ..)| *at != scope);
        self.revoke_extension_permissions(scope, &denied, window, cx);
    }

    fn reload_extension_rules(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.rules_editor() {
            editor.edits.clear();
        }
        self.extensions.notice = None;
        self.start_policy_watch(window, cx);
        cx.notify();
    }

    fn scope_name(&self, scope: &Scope, locale: Locale) -> String {
        match scope {
            Scope::All => m::ALL_EXTENSIONS.in_locale(locale).to_owned(),
            Scope::Extension(id) => self
                .rule_packages()
                .find(|package| package.id() == id)
                .map_or_else(
                    || id.to_string(),
                    |package| format!("{} · {id}", package.name()),
                ),
            Scope::Command(key) => self
                .rule_packages()
                .find_map(|package| {
                    let command = package
                        .commands()
                        .iter()
                        .find(|command| command.key() == key)?;
                    let title = command.title(locale.tag());
                    Some(format!("{title} · {key}"))
                })
                .unwrap_or_else(|| key.to_string()),
        }
    }

    fn rule_scope_choice(&self, editor: &Editor, cx: &mut Context<Self>) -> Div {
        let locale = Locale::get(cx);
        let label = m::APPLIES_TO.in_locale(locale);
        let value = self.scope_name(&editor.scope, locale);
        let scopes = std::iter::once(Scope::All).chain(self.rule_packages().flat_map(|package| {
            std::iter::once(Scope::Extension(package.id().clone())).chain(
                package
                    .commands()
                    .iter()
                    .map(|command| Scope::Command(command.key().clone())),
            )
        }));
        let choices = scopes
            .map(|scope| {
                (
                    self.scope_name(&scope, locale),
                    scope == editor.scope,
                    Some(scope),
                )
            })
            .collect();
        let accessible = format!("{label}: {value}");
        let trigger = button("extensions-permissions-scope", value)
            .w_full()
            .h_8()
            .track_focus(&editor.focus);
        column()
            .gap_1()
            .child(div().child(label))
            .child(choice_button(
                trigger, accessible, choices, false, pick_scope, cx,
            ))
    }

    fn rule_row(
        &self,
        editor: &Editor,
        draft: &Policy,
        capability: Capability,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = palette(cx);
        let locale = Locale::get(cx);
        let scope = &editor.scope;
        let written = draft.rule(scope, capability);
        let inherits = *scope != Scope::All;
        // The default has nothing to inherit from; unset, it asks.
        let shown = if inherits {
            written
        } else {
            Some(written.unwrap_or(Rule::Ask))
        };
        let name = |rule: Option<Rule>| rule.map_or(m::INHERIT, rule_message).in_locale(locale);
        let choices = inherits
            .then_some(None)
            .into_iter()
            .chain([Rule::Ask, Rule::Allow, Rule::Deny].map(Some))
            .map(|rule| {
                (
                    name(rule).to_owned(),
                    rule == shown,
                    Some((capability, rule)),
                )
            })
            .collect();
        let label = match capability {
            Capability::ReadNotes => m::READ_NOTES,
            Capability::ProposeEdits => m::PROPOSE_EDITS,
        };
        let decision = effective(draft, scope, capability);
        let origin = match decision.origin {
            Origin::Default => m::FROM_DEFAULT,
            Origin::Extension => m::FROM_EXTENSION,
            Origin::Command => m::FROM_COMMAND,
        };
        let denied_above = decision.rule == Rule::Deny && written != Some(Rule::Deny);
        column()
            .gap_1()
            .child(settings_choice(
                rule_id(scope, capability),
                label.in_locale(locale),
                name(shown).to_owned(),
                choices,
                false,
                pick_rule,
                cx,
            ))
            .child(div().text_color(p.secondary).child(m::decision(
                locale,
                rule_message(decision.rule),
                origin,
            )))
            .when(denied_above, |row| {
                row.child(
                    div()
                        .text_color(p.secondary)
                        .child(m::DENIED_ABOVE.in_locale(locale)),
                )
            })
    }

    pub(super) fn extension_rules(&self, editor: &Editor, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let locale = Locale::get(cx);
        let state = &self.extensions;
        let store = state.policy_store.as_ref();
        let writing = state.rules.writing();
        let conflict = !editor.edits.is_empty() && editor.base != state.policy_revision;
        // A window that can't run tools shows the rules but leaves the file to the one that can.
        let read_only = store.is_none() || !state.writable;
        let blocked = read_only || state.policy_error.is_some() || writing;
        let draft = editor.draft(&state.policy);
        let rows = CAPABILITIES.map(|capability| self.rule_row(editor, &draft, capability, cx));
        let path = store.map(|store| display_path(store.path()).to_string());

        column()
            .gap_3()
            .child(
                div()
                    .text_color(p.secondary)
                    .child(m::INTRO.in_locale(locale)),
            )
            .when_some(state.policy_error.as_ref(), |body, error| {
                body.child(alert("extension-policy-error", error.in_locale(locale)))
            })
            .when(conflict, |body| {
                body.child(alert(
                    "extension-policy-conflict",
                    m::CONFLICT.in_locale(locale).into(),
                ))
            })
            .when(state.rules.unsaved() && !writing, |body| {
                body.child(alert(
                    "extension-policy-unsaved",
                    m::UNSAVED.in_locale(locale).into(),
                ))
                .child(
                    row().child(
                        button("extension-policy-retry", m::RETRY_SAVE.in_locale(locale))
                            .outline()
                            .tab_stop(true)
                            .disabled(blocked)
                            .on_click(cx.listener(|app, _, window, cx| {
                                let next = app.extensions.policy.clone();
                                let expected = app.extensions.policy_revision;
                                app.persist_extension_policy(
                                    next,
                                    expected,
                                    true,
                                    window,
                                    cx,
                                    |_, _, _, _| {},
                                );
                            })),
                    ),
                )
            })
            .child(
                settings_group(p)
                    .child(self.rule_scope_choice(editor, cx))
                    .children(rows),
            )
            .child(
                row()
                    .gap_3()
                    .justify_end()
                    .child(
                        button("extension-policy-revoke", m::REVOKE.in_locale(locale))
                            .outline()
                            .tab_stop(true)
                            .disabled(read_only)
                            .on_click(
                                cx.listener(|app, _, window, cx| {
                                    app.revoke_shown_rules(window, cx)
                                }),
                            ),
                    )
                    .child(
                        button("extension-policy-save", m::SAVE.in_locale(locale))
                            .primary()
                            .tab_stop(true)
                            .disabled(blocked || conflict || editor.edits.is_empty())
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.save_extension_rules(window, cx)
                            })),
                    ),
            )
            .child(
                div()
                    .text_color(p.secondary)
                    .child(m::REVOKE_HINT.in_locale(locale)),
            )
            .child(
                settings_group(p)
                    .map(|group| match &path {
                        Some(path) => group.child(settings_readout(
                            "extension-policy-path",
                            m::RULES_FILE.in_locale(locale),
                            path.clone(),
                            p,
                        )),
                        None => group.child(m::UNAVAILABLE.in_locale(locale)),
                    })
                    .child(
                        row()
                            .gap_3()
                            .justify_end()
                            .when_some(path, |actions, path| {
                                actions.child(
                                    button("extension-policy-copy", m::COPY_PATH.in_locale(locale))
                                        .outline()
                                        .tab_stop(true)
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                path.clone(),
                                            ));
                                        }),
                                )
                            })
                            .child(
                                button("extension-policy-reload", m::RELOAD.in_locale(locale))
                                    .outline()
                                    .tab_stop(true)
                                    .disabled(store.is_none() || writing)
                                    .on_click(cx.listener(|app, _, window, cx| {
                                        app.reload_extension_rules(window, cx)
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }
}
