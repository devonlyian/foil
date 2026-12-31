//! The permission rules in effect: following the file, saving it and withdrawing permissions.
//!
//! A restriction takes effect before it is saved and stays if saving fails. A permission takes
//! effect only once the file holds it.

use std::{cell::RefCell, rc::Rc};

use foil_extensions::{
    Revision,
    policy::{Capability, Policy, PolicyError, Restriction, Rule, Scope},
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
    unsaved: Vec<Restriction>,
    /// Restrictions made during a write, which that write's task saves after it.
    queued: Rc<RefCell<Vec<Restriction>>>,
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
    /// beyond the rules in effect applies at once and stays even if saving fails; during another
    /// write it is saved after that one. `done` receives `true` once the file holds `next` and
    /// has been read back. A window that can't run tools never writes.
    pub(crate) fn persist_extension_policy(
        &mut self,
        next: Policy,
        expected: Option<Revision>,
        restrictive: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, bool, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let mut queued = false;
        if restrictive && self.extensions.writable {
            let changes = self.extensions.policy.restrictions(&next);
            if !changes.is_empty() {
                let rules = &mut self.extensions.rules;
                if rules.writing {
                    rules.queued.borrow_mut().extend_from_slice(&changes);
                    queued = true;
                }
                rules.unsaved.extend(changes);
                let policy = self.extensions.policy.clone();
                self.adopt_policy(policy, false, window, cx);
            }
        }
        if !self.extensions.writable
            || self.extensions.policy_store.is_none()
            || self.extensions.policy_error.is_some()
            || self.extensions.rules.writing
        {
            if !queued {
                self.extensions.notice = Some(m::NOT_SAVED.into());
            }
            cx.notify();
            done(self, false, window, cx);
            return;
        }
        self.write_policy(Some((next, expected)), Box::new(done), window, cx);
    }

    /// Saves `first`, if any, and then whatever is restricted until the queue is empty. The
    /// writes go on if the window closes, so that a withdrawal still reaches the file.
    fn write_policy(
        &mut self,
        first: Option<(Policy, Option<Revision>)>,
        done: Confirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = self.extensions.policy_store.clone() else {
            return;
        };
        let rules = &mut self.extensions.rules;
        rules.writing = true;
        // Restarted after the writes, so their own events need no telling apart.
        rules.watching = None;
        rules.watch = None;
        rules.seen = None;
        let covered = rules.unsaved.len();
        let queue = rules.queued.clone();
        cx.spawn_in(window, async move |view, cx| {
            let mut stored = false;
            if let Some((next, expected)) = first {
                let store = store.clone();
                let result = cx
                    .background_spawn(async move {
                        store.save(expected, &next).map(|revision| (next, revision))
                    })
                    .await;
                stored = result.is_ok();
                view.update_in(cx, |app, window, cx| {
                    if result.is_ok() {
                        app.extensions.rules.unsaved.drain(..covered);
                    }
                    app.policy_written(result, window, cx);
                })
                .ok(); // The window closed.
            }
            loop {
                let batch = queue.take();
                if batch.is_empty() {
                    break;
                }
                let store = store.clone();
                let (result, batch) = cx
                    .background_spawn(async move { (store.restrict(&batch), batch) })
                    .await;
                view.update_in(cx, |app, window, cx| {
                    if result.is_ok() {
                        let unsaved = &mut app.extensions.rules.unsaved;
                        unsaved.retain(|restriction| !batch.contains(restriction));
                    }
                    app.policy_written(result, window, cx);
                })
                .ok(); // The window closed.
            }
            view.update_in(cx, |app, window, cx| {
                app.extensions.rules.writing = false;
                if let Some(revision) = app.extensions.policy_revision.filter(|_| stored) {
                    app.extensions.rules.confirming.push((revision, done));
                    app.start_policy_watch(window, cx);
                } else {
                    app.start_policy_watch(window, cx);
                    done(app, false, window, cx);
                }
                cx.notify();
            })
            .ok(); // The window closed.
        })
        .detach();
        cx.notify();
    }

    fn policy_written(
        &mut self,
        result: Result<(Policy, Revision), PolicyError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok((policy, revision)) => {
                self.extensions.policy_revision = Some(revision);
                // An earlier save still waiting to be read back is part of this one.
                for (saved, _) in &mut self.extensions.rules.confirming {
                    *saved = revision;
                }
                self.adopt_policy(policy, false, window, cx);
            }
            Err(error) => {
                self.extensions.notice = Some(match error {
                    PolicyError::Conflict => m::CONFLICT.into(),
                    error => Notice::detail(m::NOT_SAVED, error),
                });
            }
        }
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
        if !self.extensions.writable {
            return;
        }
        let restriction = Restriction::Revoke {
            scope,
            denied: denied.iter().copied().collect(),
        };
        let rules = &mut self.extensions.rules;
        rules.unsaved.push(restriction.clone());
        rules.queued.borrow_mut().push(restriction);
        let writing = rules.writing;
        let policy = self.extensions.policy.clone();
        self.adopt_policy(policy, false, window, cx);
        if writing {
            return;
        }
        if self.extensions.policy_store.is_none() || self.extensions.policy_error.is_some() {
            self.extensions.rules.queued.borrow_mut().clear();
            self.extensions.notice = Some(m::NOT_SAVED.into());
            cx.notify();
            return;
        }
        self.write_policy(None, Box::new(|_, _, _, _| {}), window, cx);
    }

    /// The added tools whose rules can be edited.
    pub(crate) fn rule_packages(&self) -> impl Iterator<Item = &ToolPackage> {
        self.extensions
            .catalog
            .iter()
            .filter_map(|(_, entry)| entry.active().or_else(|| entry.candidate()))
            .map(|snapshot| &*snapshot.package)
    }

    /// Puts `next`, narrowed by the unsaved restrictions, into effect and ends what it affects.
    fn adopt_policy(
        &mut self,
        mut next: Policy,
        deleted: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for restriction in &self.extensions.rules.unsaved {
            next.restrict(restriction);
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

#[cfg(test)]
mod tests {
    use std::{cell::Cell, time::Duration};

    use foil_audio::{AudioEngine, ManualOutput};
    use foil_extensions::policy::{POLICY_FILE, PolicyStore};
    use foil_registry::packs::tools::CommandKey;
    use gpui_kit::{AppContext as _, TestAppContext, test::TestAppContextExt};

    use super::{AnyWindowHandle, Capability, Entity, FoilApp, Policy, Rc, Rule, Scope};
    use crate::{SessionMode, extensions::ExtensionStartup, tests::open_mode};

    fn rules_dir() -> (tempfile::TempDir, PolicyStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = PolicyStore::new(dir.path().join("config").join(POLICY_FILE));
        (dir, store)
    }

    async fn open(
        cx: &mut TestAppContext,
        dir: &tempfile::TempDir,
    ) -> (AnyWindowHandle, Entity<FoilApp>, ManualOutput) {
        cx.update(crate::initialize).unwrap();
        let startup = ExtensionStartup::load(
            Some(dir.path().join("config")),
            Some(&dir.path().join("extensions")),
            false,
        );
        cx.update(|cx| startup.install(cx));
        let (engine, output) = AudioEngine::with_manual_output(48_000).unwrap();
        let (handle, view) =
            open_mode(cx, 1280., 800., SessionMode::ManualAudio(Box::new(engine))).await;
        (handle, view, output)
    }

    /// The real watch: an outside rewrite closes the gate before the file has been read again.
    #[gpui_kit::test]
    async fn extension_rules_are_not_current_between_a_rewrite_and_its_reading(
        cx: &mut TestAppContext,
    ) {
        let (dir, store) = rules_dir();
        store.save(None, &Policy::default()).unwrap();
        let (handle, view, _output) = open(cx, &dir).await;
        // The watch reports from a thread of its own.
        cx.executor().allow_parking();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |app, cx| app.start_policy_watch(window, cx));
        })
        .unwrap();
        let deadline = Duration::from_secs(10);
        cx.wait_for(handle, deadline, |_, cx| {
            view.read(cx).extensions.rules.current()
        })
        .await;

        let mut denied = Policy::default();
        denied.set(&Scope::All, Capability::ProposeEdits, Some(Rule::Deny));
        std::fs::write(store.path(), denied.to_bytes().unwrap()).unwrap();
        cx.update(|cx| {
            let state = &view.read(cx).extensions;
            // Deliver the invalidation synchronously, before a settled read can run.
            state.rules.watch.as_ref().unwrap().request_scan();
            assert!(!state.available());
            assert_eq!(state.policy, Policy::default());
        });
        cx.wait_for(handle, deadline, |_, cx| {
            let state = &view.read(cx).extensions;
            state.available() && state.policy == denied
        })
        .await;
    }

    enum Meanwhile {
        Nothing,
        ExternalEdit,
        WindowCloses,
    }

    /// Revokes everything while an "Always Allow" rule is still being written.
    async fn revoke_during_a_grant(cx: &mut TestAppContext, meanwhile: Meanwhile) {
        let (dir, store) = rules_dir();
        let granted: CommandKey = "studio.transpose/upOctave".parse().unwrap();
        let removed: CommandKey = "studio.gone/run".parse().unwrap();
        let allow = |policy: &mut Policy, key: &CommandKey| {
            let scope = Scope::Command(key.clone());
            policy.set(&scope, Capability::ProposeEdits, Some(Rule::Allow));
        };
        let mut initial = Policy::default();
        allow(&mut initial, &removed);
        store.save(None, &initial).unwrap();

        let (handle, view, _output) = open(cx, &dir).await;
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |app, cx| app.start_test_policy_watch(window, cx));
        })
        .unwrap();
        cx.run_until_parked();

        let saved = Rc::new(Cell::new(None));
        let done = saved.clone();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |app, cx| {
                let mut next = app.extensions.policy.clone();
                allow(&mut next, &granted);
                let expected = app.extensions.policy_revision;
                app.persist_extension_policy(
                    next,
                    expected,
                    false,
                    window,
                    cx,
                    move |_, stored, _, _| done.set(Some(stored)),
                );
                app.revoke_extension_permissions(Scope::All, &[], window, cx);
            });
            match meanwhile {
                Meanwhile::Nothing => {}
                Meanwhile::ExternalEdit => {
                    let mut edited = initial.clone();
                    edited.set(&Scope::All, Capability::ReadNotes, Some(Rule::Deny));
                    std::fs::write(store.path(), edited.to_bytes().unwrap()).unwrap();
                }
                Meanwhile::WindowCloses => window.remove_window(),
            }
        })
        .unwrap();
        cx.run_until_parked();

        let (disk, revision) = store.load().unwrap();
        for key in [&granted, &removed] {
            assert_ne!(
                disk.resolve(key, Capability::ProposeEdits).rule,
                Rule::Allow
            );
        }
        match meanwhile {
            Meanwhile::WindowCloses => return,
            Meanwhile::Nothing => assert_eq!(saved.get(), Some(true)),
            Meanwhile::ExternalEdit => {
                assert_eq!(saved.get(), Some(false));
                assert_eq!(
                    disk.rule(&Scope::All, Capability::ReadNotes),
                    Some(Rule::Deny)
                );
            }
        }
        cx.update(|cx| {
            let state = &view.read(cx).extensions;
            assert_eq!(state.policy, disk);
            assert_eq!(state.policy_revision, revision);
            assert!(state.rules.current() && !state.rules.unsaved());
        });
    }

    #[gpui_kit::test]
    async fn extension_revoke_outlasts_the_grant_being_saved(cx: &mut TestAppContext) {
        revoke_during_a_grant(cx, Meanwhile::Nothing).await;
    }

    #[gpui_kit::test]
    async fn extension_revoke_is_merged_into_an_edited_file(cx: &mut TestAppContext) {
        revoke_during_a_grant(cx, Meanwhile::ExternalEdit).await;
    }

    #[gpui_kit::test]
    async fn extension_revoke_reaches_the_file_after_the_window_closes(cx: &mut TestAppContext) {
        revoke_during_a_grant(cx, Meanwhile::WindowCloses).await;
    }
}
