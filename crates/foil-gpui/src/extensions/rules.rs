//! The permission rules in effect: following the file, saving it and withdrawing permissions.
//!
//! A restriction takes effect before it is saved and stays if saving fails. A permission takes
//! effect only once the file holds it.

use foil_extensions::{
    Revision,
    policy::{Capability, Policy, PolicyError, Rule, Scope},
    watch::{self, Update, Watch, WatchError},
};
use foil_registry::packs::tools::ToolPackage;
use gpui_kit::*;

use crate::{
    arrange::FoilApp,
    messages::{Notice, display_path, extensions::rules as m},
};

pub(crate) const CAPABILITIES: [Capability; 2] = [Capability::ReadNotes, Capability::ProposeEdits];

/// One rule to write at a scope; `None` removes it, so that the scope inherits.
pub(crate) type RuleChange = (Scope, Capability, Option<Rule>);

type Reading = Result<(Policy, Option<Revision>), PolicyError>;

type Confirm = Box<dyn FnOnce(&mut FoilApp, bool, &mut Window, &mut Context<FoilApp>)>;

#[derive(Default)]
pub(crate) struct RulesState {
    #[cfg(test)]
    manual_watch: bool,
    watch: Option<Watch<Reading>>,
    /// Starts the watch and receives its readings; replaced to read the file again.
    watching: Option<Task<()>>,
    /// The watch generation of the reading in effect.
    seen: Option<u64>,
    writing: bool,
    /// Restrictions in effect that the file does not hold.
    unsaved: Vec<RuleChange>,
    /// Saves waiting for the watch to read back what they wrote.
    confirming: Vec<(Revision, Confirm)>,
}

impl RulesState {
    /// Whether the rules in effect are those of the file, as far as the watch knows right now.
    pub(crate) fn current(&self) -> bool {
        #[cfg(test)]
        if self.manual_watch {
            return !self.writing && self.seen.is_some();
        }
        !self.writing
            && self
                .watch
                .as_ref()
                .is_some_and(|watch| Some(watch.generation()) == self.seen)
    }

    pub(crate) fn writing(&self) -> bool {
        self.writing
    }

    pub(crate) fn unsaved(&self) -> bool {
        !self.unsaved.is_empty()
    }
}

impl FoilApp {
    #[cfg(test)]
    pub(crate) fn start_test_policy_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.extensions.rules.manual_watch = true;
        self.start_policy_watch(window, cx);
    }

    /// Reads the rules file now and follows its changes. Until the first reading arrives,
    /// [`RulesState::current`] is false.
    pub(crate) fn start_policy_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = self.extensions.policy_store.clone() else {
            return;
        };
        let rules = &mut self.extensions.rules;
        // A save reads the file again when it is done.
        if rules.writing {
            return;
        }
        rules.watch = None;
        rules.seen = None;
        #[cfg(test)]
        if rules.manual_watch {
            rules.watching = Some(cx.spawn_in(window, async move |view, cx| {
                let result = cx.background_spawn(async move { store.load() }).await;
                view.update_in(cx, |app, window, cx| {
                    app.policy_read(
                        Ok(Update {
                            generation: 1,
                            result,
                        }),
                        window,
                        cx,
                    );
                })
                .ok();
            }));
            return;
        }
        rules.watching = Some(cx.spawn_in(window, async move |view, cx| {
            let started = cx
                .background_spawn(async move { watch::policy(store) })
                .await;
            let watch = match started {
                Ok(watch) => watch,
                Err(error) => {
                    view.update_in(cx, |app, window, cx| {
                        app.policy_read(Err(error), window, cx)
                    })
                    .ok(); // The window closed.
                    return;
                }
            };
            let updates = watch.updates();
            if view
                .update(cx, |app, _| app.extensions.rules.watch = Some(watch))
                .is_err()
            {
                return;
            }
            loop {
                let update = updates.next().await;
                let ended = update.is_err();
                if view
                    .update_in(cx, |app, window, cx| app.policy_read(update, window, cx))
                    .is_err()
                    || ended
                {
                    return;
                }
            }
        }));
    }

    /// Saves `next` if the file is still at `expected`. With `restrictive`, what `next` forbids
    /// beyond the rules in effect applies at once and stays even if saving fails. `done` receives
    /// `true` once the file holds `next` and has been read back.
    pub(crate) fn persist_extension_policy(
        &mut self,
        next: Policy,
        expected: Option<Revision>,
        restrictive: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, bool, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if restrictive {
            let changes = self.restrictions(&next);
            if !changes.is_empty() {
                self.extensions.rules.unsaved.extend(changes);
                let policy = self.extensions.policy.clone();
                self.adopt_policy(policy, false, window, cx);
            }
        }
        let store =
            self.extensions.policy_store.clone().filter(|_| {
                !self.extensions.rules.writing && self.extensions.policy_error.is_none()
            });
        let Some(store) = store else {
            self.extensions.notice = Some(m::NOT_SAVED.into());
            cx.notify();
            done(self, false, window, cx);
            return;
        };
        let rules = &mut self.extensions.rules;
        rules.writing = true;
        // Restarted after the write, so its own events need no telling apart.
        rules.watching = None;
        rules.watch = None;
        rules.seen = None;
        let covered = rules.unsaved.len();
        let write = cx.background_spawn(async move { (store.save(expected, &next), next) });
        cx.spawn_in(window, async move |view, cx| {
            let (result, next) = write.await;
            view.update_in(cx, |app, window, cx| {
                app.extensions.rules.writing = false;
                match result {
                    Ok(revision) => {
                        app.extensions.rules.unsaved.drain(..covered);
                        app.extensions.policy_revision = Some(revision);
                        app.adopt_policy(next, false, window, cx);
                        app.extensions
                            .rules
                            .confirming
                            .push((revision, Box::new(done)));
                        app.start_policy_watch(window, cx);
                    }
                    Err(error) => {
                        app.extensions.notice = Some(match error {
                            PolicyError::Conflict => m::CONFLICT.into(),
                            error => Notice::detail(m::NOT_SAVED, error),
                        });
                        app.start_policy_watch(window, cx);
                        done(app, false, window, cx);
                    }
                }
                cx.notify();
            })
            .ok(); // The window closed; the write finishes regardless.
        })
        .detach();
        cx.notify();
    }

    /// Stops what `scope` permits now, then saves it as asking again, or as `denied`.
    pub(crate) fn revoke_extension_permissions(
        &mut self,
        scope: Scope,
        denied: &[Capability],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.invalidate_extension(&scope, window, cx);
        let mut next = self.extensions.policy.clone();
        for capability in CAPABILITIES {
            if next.rule(&scope, capability) != Some(Rule::Deny) {
                let rule = if denied.contains(&capability) {
                    Rule::Deny
                } else {
                    Rule::Ask
                };
                next.set(&scope, capability, Some(rule));
            }
            // A narrower allow would keep permitting what was just withdrawn.
            for narrower in self.rule_scopes() {
                let below = match (&scope, &narrower) {
                    (Scope::All, narrower) => *narrower != Scope::All,
                    (Scope::Extension(id), Scope::Command(key)) => key.tool_id() == id.as_str(),
                    _ => false,
                };
                if below && next.rule(&narrower, capability) == Some(Rule::Allow) {
                    next.set(&narrower, capability, Some(Rule::Ask));
                }
            }
        }
        let expected = self.extensions.policy_revision;
        self.persist_extension_policy(next, expected, true, window, cx, |_, _, _, _| {});
    }

    /// The added tools whose rules can be edited.
    pub(crate) fn rule_packages(&self) -> impl Iterator<Item = &ToolPackage> {
        self.extensions
            .catalog
            .iter()
            .filter_map(|(_, entry)| entry.active().or_else(|| entry.candidate()))
            .map(|snapshot| &*snapshot.package)
    }

    /// Every level at which the rules of an added tool can be written, broadest first.
    fn rule_scopes(&self) -> impl Iterator<Item = Scope> {
        std::iter::once(Scope::All).chain(self.rule_packages().flat_map(|package| {
            std::iter::once(Scope::Extension(package.id().clone())).chain(
                package
                    .commands()
                    .iter()
                    .map(|command| Scope::Command(command.key().clone())),
            )
        }))
    }

    /// The rules of `next` that forbid more than the rules in effect.
    fn restrictions(&self, next: &Policy) -> Vec<RuleChange> {
        let mut changes = Vec::new();
        for scope in self.rule_scopes() {
            for capability in CAPABILITIES {
                let old = self.extensions.policy.rule(&scope, capability);
                let new = next.rule(&scope, capability);
                let stricter = old != new
                    && old != Some(Rule::Deny)
                    && (matches!(new, Some(Rule::Ask | Rule::Deny)) || old == Some(Rule::Allow));
                if stricter {
                    changes.push((scope.clone(), capability, new));
                }
            }
        }
        changes
    }

    /// Puts `next`, narrowed by the unsaved restrictions, into effect and ends what it affects.
    fn adopt_policy(
        &mut self,
        mut next: Policy,
        deleted: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (scope, capability, rule) in &self.extensions.rules.unsaved {
            let loosens = match next.rule(scope, *capability) {
                Some(Rule::Deny) => true,
                current => rule.is_none() && current != Some(Rule::Allow),
            };
            if !loosens {
                next.set(scope, *capability, *rule);
            }
        }
        let old = std::mem::replace(&mut self.extensions.policy, next);
        if deleted {
            self.extensions.grants.clear();
            self.invalidate_extension_calls(&Scope::All, window, cx);
            return;
        }
        let policy = &self.extensions.policy;
        self.extensions.grants.policy_changed(&old, policy);
        let affected: Vec<_> = self
            .rule_packages()
            .flat_map(|package| package.commands())
            .map(|command| command.key())
            .filter(|key| {
                CAPABILITIES.iter().any(|&capability| {
                    old.resolve(key, capability) != self.extensions.policy.resolve(key, capability)
                })
            })
            .cloned()
            .collect();
        for key in affected {
            self.invalidate_extension_calls(&Scope::Command(key), window, cx);
        }
    }

    fn policy_read(
        &mut self,
        update: Result<Update<Reading>, WatchError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let read = match update {
            Ok(Update { generation, result }) => {
                self.extensions.rules.seen = Some(generation);
                result.map_err(|error| self.policy_problem(m::INVALID, error))
            }
            Err(error) => {
                self.extensions.rules.watch = None;
                self.extensions.rules.seen = None;
                Err(self.policy_problem(m::WATCH_FAILED, error))
            }
        };
        let revision = match read {
            Ok((policy, revision)) => {
                // An unchanged file keeps the rules in effect, and so every running call.
                if revision != self.extensions.policy_revision
                    || self.extensions.policy_error.is_some()
                {
                    let deleted = self.extensions.policy_revision.is_some() && revision.is_none();
                    self.extensions.policy_revision = revision;
                    self.extensions.policy_error = None;
                    self.adopt_policy(policy, deleted, window, cx);
                }
                Some(revision)
            }
            Err(notice) => {
                self.extensions.policy_error = Some(notice);
                self.invalidate_extension_calls(&Scope::All, window, cx);
                None
            }
        };
        self.refresh_extension_palette(window, cx);
        for (saved, done) in std::mem::take(&mut self.extensions.rules.confirming) {
            done(self, revision == Some(Some(saved)), window, cx);
        }
        cx.notify();
    }

    fn policy_problem(
        &self,
        message: crate::messages::Message,
        error: impl std::fmt::Display,
    ) -> Notice {
        match &self.extensions.policy_store {
            Some(store) => Notice::detail(
                message,
                format_args!("{}\n{error}", display_path(store.path())),
            ),
            None => Notice::detail(message, error),
        }
    }
}
