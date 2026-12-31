//! Window-owned extension state. Only the audio window consumes the startup slot.
pub(crate) mod invoke;
pub(crate) mod lifecycle;
pub(crate) mod palette;
pub(crate) mod permission;
pub(crate) mod review;
pub(crate) mod rules;
pub(crate) mod selection;
pub(crate) mod shortcuts;
mod tools;
pub(crate) mod views;
use crate::{
    arrange::FoilApp,
    messages::{Notice, extensions::startup as m},
};
use foil_extensions::{
    Revision, Supervisor,
    catalog::Catalog,
    development::Snapshot,
    policy::{Grants, POLICY_FILE, Policy, PolicyStore, Scope},
    store::{RecoveryEntry, StoreError, ToolRecord, ToolStore, Trust},
};
use foil_project::review::proposal::{EditProposalBase, RequestScope};
use foil_registry::packs::tools::{Capability, CommandKey, ToolId, ToolPackage};
use gpui_kit::{App, Context, Global, Task, Window, WindowId};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;

#[derive(Clone)]
pub(crate) struct Invocation {
    pub(crate) request_id: Uuid,
    pub(crate) window: WindowId,
    pub(crate) key: CommandKey,
    pub(crate) lease: foil_extensions::catalog::Lease,
    pub(crate) policy_revision: Option<Revision>,
    pub(crate) base: EditProposalBase,
    pub(crate) prevent_overlap: bool,
    pub(crate) once: BTreeSet<Capability>,
    pub(crate) source_name: String,
}

impl Invocation {
    pub(crate) fn request(&self) -> &RequestScope {
        self.base.scope().request()
    }
    pub(crate) fn song(&self) -> foil_extensions::policy::Song {
        foil_extensions::policy::Song {
            project_id: self.request().document_id(),
            origin: self.request().origin(),
        }
    }
    pub(crate) fn matches(&self, scope: &Scope) -> bool {
        match scope {
            Scope::All => true,
            Scope::Extension(id) => self.lease.tool() == id,
            Scope::Command(key) => self.key == *key,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallPhase {
    Start,
    Read,
    Propose,
    Review,
    Apply,
}

pub(crate) struct Running {
    pub(crate) call: Invocation,
    pub(crate) _task: Task<()>,
}

pub(crate) struct Installed {
    pub(crate) revision: Revision,
    pub(crate) record: Option<Arc<ToolRecord>>,
    pub(crate) trust: Trust,
}

#[derive(Default)]
pub(crate) struct ExtensionStartup {
    safe_mode: bool,
    store: Option<Arc<ToolStore>>,
    recovery_dir: Option<PathBuf>,
    trust_path: Option<PathBuf>,
    supervisor: Option<Supervisor>,
    policy_store: Option<Arc<PolicyStore>>,
    policy: Policy,
    policy_revision: Option<Revision>,
    policy_error: Option<Notice>,
    catalog: Catalog,
    records: BTreeMap<ToolId, Installed>,
    notice: Option<Notice>,
    writable: bool,
}
impl Global for ExtensionStartup {}
impl ExtensionStartup {
    pub(crate) fn load(config: Option<PathBuf>, packs: Option<&Path>, safe_mode: bool) -> Self {
        let mut state = Self {
            safe_mode,
            recovery_dir: packs.map(|path| path.join("tools")),
            trust_path: config
                .as_ref()
                .map(|path| path.join("extension-trust.json")),
            ..Self::default()
        };
        if safe_mode {
            return state;
        }
        let (Some(config), Some(packs), Some(dir), Some(trust)) =
            (config, packs, &state.recovery_dir, &state.trust_path)
        else {
            state.notice = Some(m::UNAVAILABLE.into());
            return state;
        };
        let policy = Arc::new(PolicyStore::new(config.join(POLICY_FILE)));
        match policy.load() {
            Ok((rules, revision)) => {
                state.policy = rules;
                state.policy_revision = revision;
            }
            Err(error) => state.policy_error = Some(Notice::detail(m::POLICY, error)),
        }
        state.policy_store = Some(policy);
        let store = Arc::new(ToolStore::new(dir.clone()).with_trust(trust.clone()));
        state.store = Some(store.clone());
        match store.lock() {
            Ok(()) => state.writable = true,
            Err(StoreError::Busy) => state.notice = Some(m::BUSY.into()),
            Err(error) => state.notice = Some(Notice::detail(m::UNAVAILABLE, error)),
        }
        let records = match store.list() {
            Ok(records) => records,
            Err(error) => {
                state.writable = false;
                state.notice = Some(Notice::detail(m::UNAVAILABLE, error));
                return state;
            }
        };
        for item in records {
            let record = item.record.ok().map(Arc::new);
            let mut trust = item.trust;
            if let Some(tool) = &record
                && trust == Trust::Confirmed
                && state.writable
            {
                match packs.join(format!("{}.foil-ext", item.id)).try_exists() {
                    Ok(false) => {
                        let snapshot = Snapshot {
                            package: tool.package().clone(),
                            digest: tool.digest(),
                        };
                        if let Err(error) = state.catalog.restore(snapshot, tool.enabled()) {
                            state.notice = Some(Notice::detail(m::UNAVAILABLE, error));
                            trust = Trust::Unconfirmed;
                        }
                    }
                    _ => {
                        trust = Trust::Unconfirmed;
                        state.notice = Some(Notice::detail(m::COLLISION, &item.id));
                    }
                }
            }
            state.records.insert(
                item.id,
                Installed {
                    revision: item.revision,
                    record,
                    trust,
                },
            );
        }
        if state.writable {
            match std::env::current_exe()
                .map_err(|_| foil_extensions::HostError::Spawn)
                .and_then(Supervisor::start)
            {
                Ok(host) => state.supervisor = Some(host),
                Err(error) => state.notice = Some(Notice::detail(m::UNAVAILABLE, error)),
            }
        }
        state
    }
    pub(crate) fn install(self, cx: &mut App) {
        if let Some(host) = self.supervisor.clone() {
            cx.on_app_quit(move |_| {
                let host = host.clone();
                async move {
                    host.shutdown().await;
                }
            })
            .detach();
        }
        cx.set_global(self);
    }
}

#[derive(Default)]
pub(crate) struct ExtensionState {
    pub(crate) palette: Option<palette::PaletteState>,
    pub(crate) view: Option<foil_registry::packs::tools::ViewKey>,
    pub(crate) bindings: shortcuts::Bindings,
    pub(crate) saving: Option<Uuid>,
    pub(crate) running: BTreeMap<ToolId, Running>,
    pub(crate) consent: Option<permission::Consent>,
    pub(crate) review: Option<review::ToolReview>,
    pub(crate) applying: Option<Task<()>>,
    pub(crate) status: Option<Notice>,
    pub(crate) retry: Option<CommandKey>,
    #[cfg(test)]
    pub(crate) test_host: Option<invoke::TestHost>,
    pub(crate) safe_mode: bool,
    pub(crate) store: Option<Arc<ToolStore>>,
    pub(crate) recovery_dir: Option<PathBuf>,
    pub(crate) trust_path: Option<PathBuf>,
    pub(crate) supervisor: Option<Supervisor>,
    pub(crate) policy_store: Option<Arc<PolicyStore>>,
    pub(crate) policy: Policy,
    pub(crate) policy_revision: Option<Revision>,
    pub(crate) policy_error: Option<Notice>,
    pub(crate) grants: Grants,
    pub(crate) catalog: Catalog,
    pub(crate) records: BTreeMap<ToolId, Installed>,
    pub(crate) recovery: Vec<RecoveryEntry>,
    pub(crate) notice: Option<Notice>,
    pub(crate) rules: rules::RulesState,
    pub(crate) lifecycle: lifecycle::Lifecycle,
    pub(crate) writable: bool,
}
impl ExtensionState {
    pub(crate) fn command(&self, key: &CommandKey) -> Option<&ToolPackage> {
        let tool = self
            .catalog
            .iter()
            .find(|(id, entry)| id.as_str() == key.tool_id() && entry.enabled())?
            .1
            .active()?;
        tool.package
            .commands()
            .iter()
            .any(|command| command.key() == key)
            .then_some(&tool.package)
    }

    pub(crate) fn source_name(&self, id: &ToolId) -> String {
        if let Some(folder) = self.lifecycle.folder(id) {
            return folder.path().display().to_string();
        }
        self.records
            .get(id)
            .and_then(|item| item.record.as_ref())
            .map_or_else(|| id.to_string(), |record| record.source_name().to_owned())
    }

    pub(crate) fn has_work(&self) -> bool {
        !self.running.is_empty() || self.review.is_some() || self.consent.is_some()
    }
    pub(crate) fn take(demo: bool, cx: &mut App) -> Self {
        if demo || cx.try_global::<ExtensionStartup>().is_none() {
            return Self::default();
        }
        let ExtensionStartup {
            safe_mode,
            store,
            recovery_dir,
            trust_path,
            supervisor,
            policy_store,
            policy,
            policy_revision,
            policy_error,
            catalog,
            records,
            notice,
            writable,
        } = cx.remove_global();
        Self {
            safe_mode,
            store,
            recovery_dir,
            trust_path,
            supervisor,
            policy_store,
            policy,
            policy_revision,
            policy_error,
            catalog,
            records,
            notice,
            writable,
            ..Self::default()
        }
    }
    pub(crate) fn available(&self) -> bool {
        !self.safe_mode
            && self.writable
            && self.supervisor.is_some()
            && self.policy_error.is_none()
            && self.rules.current()
    }
}
impl FoilApp {
    pub(crate) fn invalidate_extension(
        &mut self,
        scope: &Scope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.extensions.grants.revoke(scope);
        self.invalidate_extension_calls(scope, window, cx);
    }
    pub(crate) fn invalidate_extension_calls(
        &mut self,
        scope: &Scope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_extension_calls(
            scope,
            crate::messages::extensions::tools::REVOKED,
            window,
            cx,
        );
    }

    fn cancel_extension_calls(
        &mut self,
        scope: &Scope,
        reason: crate::messages::Message,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut interrupted = false;
        self.extensions.running.retain(|_, running| {
            if running.call.matches(scope) {
                running.call.lease.cancel_token().cancel();
                interrupted = true;
                return false;
            }
            true
        });
        if let Some(consent) = &self.extensions.consent
            && consent.call.matches(scope)
        {
            consent.call.lease.cancel_token().cancel();
            if consent.call.window == window.window_handle().window_id() {
                self.dismiss_extension_consent(window, cx);
            } else {
                self.extensions.consent = None;
            }
            interrupted = true;
        }
        if let Some(review) = &self.extensions.review
            && review.call.matches(scope)
        {
            review.call.lease.cancel_token().cancel();
            self.discard_extension_review(cx);
            interrupted = true;
        }
        if interrupted {
            self.extension_status(reason.into(), cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extension_safe_mode_does_not_touch_disk_or_take_the_writer_lock() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        let packs = root.path().join("extensions");
        let safe = ExtensionStartup::load(Some(config.clone()), Some(&packs), true);
        assert!(!config.exists() && !packs.exists());
        assert!(safe.store.is_none() && safe.supervisor.is_none() && safe.policy_store.is_none());
        let first = ExtensionStartup::load(Some(config.clone()), Some(&packs), false);
        let second = ExtensionStartup::load(Some(config), Some(&packs), false);
        assert!(first.writable && first.supervisor.is_some());
        assert!(!second.writable && second.supervisor.is_none());
    }
}
