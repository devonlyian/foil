//! Adding, updating, reloading and removing tools: the registration check, the writes to the
//! tool store and the watches on development folders.
//!
//! The catalog decides what may run. A check can be dropped at any time, but a write that has
//! started always finishes, and writes of one tool run one after another.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use foil_extensions::{
    HostError, HostEvent, Job, Revision, Supervisor,
    catalog::{CatalogError, Failure, Offer, ProbeTicket, Source, Status, Trigger},
    development::{Development, DevelopmentError, Snapshot},
    policy::Scope,
    store::{Chord, StoreError, ToolRecord, ToolStore, Trust},
    watch::{self, WatchError},
};
use foil_registry::packs::tools::{CommandKey, ToolId, ToolPackage};
use gpui_kit::*;

#[cfg(test)]
mod tests;
mod writes;

use self::writes::Writes;
use super::Installed;
use crate::{
    arrange::FoilApp,
    messages::{Notice, extensions::lifecycle as m},
    preferences::Preferences,
};

/// What the user is asked to confirm: a `.foil-ext` record or a development folder.
#[derive(Clone)]
pub(crate) struct ToolCandidate {
    pub(crate) package: Arc<ToolPackage>,
    pub(crate) source_name: String,
    pub(crate) folder: Option<Arc<Development>>,
    pub(crate) record: Option<Arc<ToolRecord>>,
    pub(crate) digest: Revision,
    generation: Option<u64>,
}

impl ToolCandidate {
    pub(crate) fn archive(record: ToolRecord) -> Self {
        Self {
            package: record.package().clone(),
            source_name: record.source_name().to_owned(),
            folder: None,
            digest: record.digest(),
            record: Some(Arc::new(record)),
            generation: None,
        }
    }

    /// Reads the folder, so call it off the UI thread.
    pub(crate) fn folder(root: &Path) -> Result<Self, Notice> {
        let invalid = |error: DevelopmentError| Notice::detail(m::FOLDER_INVALID, error);
        let folder = Development::open(root).map_err(invalid)?;
        let snapshot = folder.snapshot().map_err(invalid)?;
        Ok(Self::of_folder(Arc::new(folder), snapshot))
    }

    fn of_folder(folder: Arc<Development>, snapshot: Snapshot) -> Self {
        Self {
            package: snapshot.package,
            source_name: folder.path().display().to_string(),
            folder: Some(folder),
            record: None,
            digest: snapshot.digest,
            generation: None,
        }
    }
}

#[derive(Default)]
pub(crate) struct Lifecycle {
    tools: BTreeMap<ToolId, Tool>,
    writes: Writes,
    recovery: Option<Task<()>>,
}

#[derive(Default)]
struct Tool {
    folder: Option<Arc<Development>>,
    watch: Option<Task<()>>,
    scanner: Option<watch::Watch<Result<Snapshot, DevelopmentError>>>,
    manual: bool,
    lost: bool,
    /// The registration check. Dropping it stops the child.
    check: Option<Task<()>>,
    /// A manual reading of the folder.
    reading: Option<Task<()>>,
    pending: Option<ToolCandidate>,
    error: Option<Notice>,
    retry: Option<Retry>,
}

/// What [`FoilApp::reload_tool`] repeats for a tool without a folder.
enum Retry {
    Install(ToolCandidate, Option<Revision>),
    Enable,
    Disable,
    Remove,
}

/// A confirmed record that is saved once its registration check passes.
struct Installation {
    record: ToolRecord,
    expected: Option<Revision>,
    policy: Option<Revision>,
    enabling: bool,
}

impl Installation {
    fn retry(&self) -> Retry {
        if self.enabling {
            Retry::Enable
        } else {
            Retry::Install(ToolCandidate::archive(self.record.clone()), self.policy)
        }
    }
}

#[derive(Clone, Copy)]
enum Write {
    Disable,
    Remove,
}

impl Lifecycle {
    pub(crate) fn busy(&self, id: &ToolId) -> bool {
        self.tools
            .get(id)
            .is_some_and(|tool| tool.manual || tool.check.is_some() || tool.reading.is_some())
            || self.writes.pending(id)
    }

    pub(crate) fn lost(&self, id: &ToolId) -> bool {
        self.tools.get(id).is_some_and(|tool| tool.lost)
    }

    /// The changed folder contents that wait for the user's confirmation.
    pub(crate) fn pending(&self, id: &ToolId) -> Option<&ToolCandidate> {
        self.tools.get(id)?.pending.as_ref()
    }

    pub(crate) fn error(&self, id: &ToolId) -> Option<&Notice> {
        self.tools.get(id)?.error.as_ref()
    }

    pub(crate) fn folder(&self, id: &ToolId) -> Option<&Arc<Development>> {
        self.tools.get(id)?.folder.as_ref()
    }

    pub(crate) fn folders(&self) -> impl Iterator<Item = &ToolId> {
        self.tools
            .iter()
            .filter_map(|(id, tool)| tool.folder.is_some().then_some(id))
    }

    fn tool(&mut self, id: &ToolId) -> &mut Tool {
        self.tools.entry(id.clone()).or_default()
    }

    /// Abandons whatever is still being checked, read or watched for `id`.
    fn stop(&mut self, id: &ToolId) {
        if let Some(tool) = self.tools.get_mut(id) {
            let folder = tool.folder.take();
            *tool = Tool {
                folder,
                ..Tool::default()
            };
        }
    }
}

impl FoilApp {
    fn interrupt_tool(&mut self, id: &ToolId, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_extension_calls(&Scope::Extension(id.clone()), m::RELOADED, window, cx);
    }

    /// Installs, updates or connects what the user has just confirmed. `policy_revision` is that
    /// of the rules shown with the confirmation.
    pub(crate) fn confirm_tool(
        &mut self,
        candidate: ToolCandidate,
        policy_revision: Option<Revision>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = candidate.package.id().clone();
        if !self.may_add_tool(&id, policy_revision, cx) {
            return;
        }
        if let Some(folder) = candidate.folder.clone() {
            self.confirm_folder(candidate, folder, window, cx);
        } else if let Some(record) = candidate.record {
            self.confirm_record(Arc::unwrap_or_clone(record), policy_revision, window, cx);
        }
        cx.notify();
    }

    pub(crate) fn enable_tool(&mut self, id: ToolId, window: &mut Window, cx: &mut Context<Self>) {
        let policy = self.extensions.policy_revision;
        if !self.may_add_tool(&id, policy, cx) {
            return;
        }
        if let Some(folder) = self.extensions.lifecycle.folder(&id).cloned() {
            if self.extensions.lifecycle.lost(&id) {
                self.report_tool(&id, m::FOLDER_MOVED.into(), cx);
                return;
            }
            self.read_folder(id, folder, window, cx);
            return;
        }
        let Some(Installed {
            revision,
            record: Some(record),
            trust,
        }) = self.extensions.records.get(&id)
        else {
            self.report_tool(&id, m::DAMAGED.into(), cx);
            return;
        };
        if *trust != Trust::Confirmed {
            self.report_tool(&id, m::UNTRUSTED.into(), cx);
            return;
        }
        let mut record = (**record).clone();
        record.set_enabled(true);
        let installation = Installation {
            expected: Some(*revision),
            record,
            policy,
            enabling: true,
        };
        self.check_installation(installation, window, cx);
        cx.notify();
    }

    /// Stops the tool at once, then saves that it is off.
    pub(crate) fn disable_tool(&mut self, id: ToolId, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_tool(&id, window, cx);
        if self.extensions.lifecycle.folder(&id).is_some() {
            // A folder that never passed its first check is gone from the catalog.
            if self.extensions.catalog.get(&id).is_none() {
                self.extensions.lifecycle.tools.remove(&id);
            }
        } else {
            self.write_tool(id, Write::Disable, window, cx);
        }
        cx.notify();
    }

    /// Removes an installed copy, or closes a development folder without touching its files.
    pub(crate) fn remove_tool(&mut self, id: ToolId, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_tool(&id, window, cx);
        if self.extensions.lifecycle.folder(&id).is_some() {
            self.drop_from_catalog(&id);
            self.extensions.lifecycle.tools.remove(&id);
        } else {
            self.write_tool(id, Write::Remove, window, cx);
        }
        cx.notify();
    }

    /// Reads a development folder again, or repeats the change that failed.
    pub(crate) fn reload_tool(&mut self, id: ToolId, window: &mut Window, cx: &mut Context<Self>) {
        self.extensions.notice = None;
        if self.extensions.lifecycle.busy(&id) {
            self.report_tool(&id, m::BUSY.into(), cx);
            return;
        }
        let Some(folder) = self.extensions.lifecycle.folder(&id).cloned() else {
            let tool = self.extensions.lifecycle.tool(&id);
            tool.error = None;
            match tool.retry.take() {
                Some(Retry::Install(candidate, policy)) => {
                    self.confirm_tool(candidate, policy, window, cx)
                }
                Some(Retry::Enable) => self.enable_tool(id, window, cx),
                Some(Retry::Disable) => self.disable_tool(id, window, cx),
                Some(Retry::Remove) => self.remove_tool(id, window, cx),
                None => cx.notify(),
            }
            return;
        };
        if !self
            .extensions
            .catalog
            .get(&id)
            .is_some_and(|entry| entry.enabled())
        {
            self.report_tool(&id, m::DISABLED.into(), cx);
            return;
        }
        let tool = self.extensions.lifecycle.tool(&id);
        if let Some(scanner) = &tool.scanner {
            tool.manual = true;
            scanner.request_scan();
            cx.notify();
            return;
        }
        // Don't let an opening watch race a one-off read when retrying a failed watch.
        tool.watch = None;
        self.read_folder(id, folder, window, cx);
    }

    fn read_folder(
        &mut self,
        id: ToolId,
        folder: Arc<Development>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = folder.source();
        let reading = cx.background_spawn(async move { folder.snapshot() });
        let tool_id = id.clone();
        let task = cx.spawn_in(window, async move |view, cx| {
            let reading = reading.await;
            view.update_in(cx, |app, window, cx| {
                app.extensions.lifecycle.tool(&tool_id).reading = None;
                app.apply_reading(&tool_id, source, reading, Trigger::Manual, window, cx);
                // Retry a stopped watch only now, so it cannot take this change as automatic.
                if app.extensions.lifecycle.tool(&tool_id).watch.is_none()
                    && app
                        .extensions
                        .catalog
                        .get(&tool_id)
                        .is_some_and(|entry| entry.enabled())
                {
                    app.watch_folder(&tool_id, window, cx);
                }
                cx.notify();
            })
            .ok(); // The window closed.
        });
        self.extensions.lifecycle.tool(&id).reading = Some(task);
        cx.notify();
    }

    /// Lists the stored tools as data only, so that they can be turned off or removed.
    pub(crate) fn load_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = match (&self.extensions.store, &self.extensions.recovery_dir) {
            (Some(store), _) => store.clone(),
            (None, Some(dir)) => {
                let store = ToolStore::new(dir.clone());
                Arc::new(match &self.extensions.trust_path {
                    Some(path) => store.with_trust(path.clone()),
                    None => store,
                })
            }
            (None, None) => {
                self.extensions.notice = Some(m::NO_STORE.into());
                cx.notify();
                return;
            }
        };
        let read = cx.background_spawn(async move {
            let result = store.recovery_list();
            (store, result)
        });
        self.extensions.lifecycle.recovery = Some(cx.spawn_in(window, async move |view, cx| {
            let (store, result) = read.await;
            view.update(cx, |app, cx| {
                match result {
                    Ok(recovery) => {
                        // Keeping the store keeps its write lock for the changes that follow.
                        app.extensions.store.get_or_insert(store);
                        app.extensions.recovery = recovery;
                    }
                    Err(error) => app.extensions.notice = Some(store_notice(&error)),
                }
                cx.notify();
            })
            .ok(); // The window closed.
        }));
    }

    fn may_add_tool(
        &mut self,
        id: &ToolId,
        policy_revision: Option<Revision>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.extensions.notice = None;
        let refusal = if !self.extensions.available() {
            m::UNAVAILABLE
        } else if !self.rules_unchanged(policy_revision) {
            m::RULES_CHANGED
        } else if self.extensions.lifecycle.busy(id) {
            m::BUSY
        } else if Preferences::has_resource(id.as_str(), cx) {
            m::RESOURCE_ID
        } else {
            return true;
        };
        self.report_tool(id, refusal.into(), cx);
        false
    }

    fn rules_unchanged(&self, revision: Option<Revision>) -> bool {
        self.extensions.policy_revision == revision
            && self.extensions.policy_error.is_none()
            && self.extensions.rules.current()
    }

    fn report_tool(&mut self, id: &ToolId, notice: Notice, cx: &mut Context<Self>) {
        if self.extensions.records.contains_key(id)
            || self.extensions.lifecycle.folder(id).is_some()
        {
            self.extensions.lifecycle.tool(id).error = Some(notice);
        } else {
            self.extensions.notice = Some(notice);
        }
        cx.notify();
    }

    fn confirm_folder(
        &mut self,
        candidate: ToolCandidate,
        folder: Arc<Development>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = candidate.package.id().clone();
        // Installed and damaged tools keep their ID until they are removed.
        if self.extensions.records.contains_key(&id) {
            self.report_tool(&id, m::ID_IN_USE.into(), cx);
            return;
        }
        let ticket = match self.extensions.catalog.get(&id) {
            None => self.extensions.catalog.connect(
                folder.clone(),
                Snapshot {
                    package: candidate.package,
                    digest: candidate.digest,
                },
            ),
            Some(entry) if matches!(entry.source(), Source::Folder(open) if Arc::ptr_eq(open, &folder)) => {
                match (entry.status(), entry.candidate()) {
                    (Status::NeedsConfirmation { generation }, Some(waiting))
                        if waiting.digest == candidate.digest
                            && candidate.generation == Some(generation) =>
                    {
                        self.extensions.catalog.confirm(&id, generation)
                    }
                    _ => Err(CatalogError::Stale),
                }
            }
            Some(_) => Err(CatalogError::IdInUse),
        };
        match ticket {
            Ok(ticket) => {
                self.interrupt_tool(&id, window, cx);
                let tool = self.extensions.lifecycle.tool(&id);
                tool.folder = Some(folder);
                tool.pending = None;
                tool.error = None;
                self.check_tool(ticket, None, window, cx);
            }
            Err(error) => self.report_tool(&id, catalog_notice(error), cx),
        }
    }

    fn confirm_record(
        &mut self,
        mut record: ToolRecord,
        policy: Option<Revision>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = record.id().clone();
        let expected = match self.extensions.records.get(&id) {
            None => None,
            Some(Installed {
                record: Some(previous),
                revision,
                trust,
            }) => {
                // Confirming the stored package again is how a disabled tool gets enabled.
                let reconfirmed =
                    previous.digest() == record.digest() && *trust != Trust::Confirmed;
                record.carry_over(previous);
                if reconfirmed {
                    record.set_enabled(true);
                }
                Some(*revision)
            }
            Some(Installed { record: None, .. }) => {
                self.report_tool(&id, m::DAMAGED.into(), cx);
                return;
            }
        };
        let installation = Installation {
            record,
            expected,
            policy,
            enabling: false,
        };
        self.check_installation(installation, window, cx);
    }

    fn check_installation(
        &mut self,
        installation: Installation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let record = &installation.record;
        let id = record.id().clone();
        let snapshot = Snapshot {
            package: record.package().clone(),
            digest: record.digest(),
        };
        match self.extensions.catalog.install(snapshot) {
            Ok(ticket) => {
                self.interrupt_tool(&id, window, cx);
                let tool = self.extensions.lifecycle.tool(&id);
                tool.error = None;
                tool.retry = None;
                self.check_tool(ticket, Some(installation), window, cx);
            }
            Err(error) => self.report_tool(&id, catalog_notice(error), cx),
        }
    }

    fn check_tool(
        &mut self,
        ticket: ProbeTicket,
        installation: Option<Installation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = ticket.tool.clone();
        let Some(supervisor) = self.extensions.supervisor.clone() else {
            self.check_failed(&ticket, Failure::Probe(HostError::Spawn), installation, cx);
            return;
        };
        let policy = self.extensions.policy_revision;
        let rules = self.extensions.policy_store.clone();
        let folder = self.extensions.lifecycle.folder(&id).cloned();
        let task = cx.spawn_in(window, async move |view, cx| {
            // A user may have changed rules or replaced the directory before the OS reports it.
            let digest = ticket.digest;
            let verify = || {
                let rules = rules.clone();
                let folder = folder.clone();
                async move {
                    if !rules.is_some_and(|store| {
                        store.load().is_ok_and(|(_, revision)| revision == policy)
                    }) {
                        return Err(m::RULES_CHANGED);
                    }
                    if let Some(folder) = folder {
                        match folder.snapshot() {
                            Ok(current) if current.digest == digest => {}
                            Err(DevelopmentError::RootChanged) => return Err(m::FOLDER_MOVED),
                            _ => return Err(m::STALE),
                        }
                    }
                    Ok(())
                }
            };
            let outcome = match cx.background_spawn(verify()).await {
                Err(reason) => Err(reason),
                Ok(()) => match probe(&supervisor, &ticket).await {
                    None => return,
                    Some(Err(error)) => Ok(Err(error)),
                    Some(Ok(())) => cx.background_spawn(verify()).await.map(|()| Ok(())),
                },
            };
            view.update_in(cx, |app, window, cx| {
                if !app.extensions.catalog.is_pending(&ticket) {
                    return;
                }
                app.extensions.lifecycle.tool(&ticket.tool).check = None;
                match outcome {
                    Ok(outcome) => {
                        app.tool_checked(ticket, installation, policy, outcome, window, cx)
                    }
                    Err(reason) if reason == m::FOLDER_MOVED => {
                        app.folder_lost(&ticket.tool, window, cx)
                    }
                    Err(reason) => {
                        app.check_failed(&ticket, Failure::Probe(HostError::Cancelled), None, cx);
                        app.report_tool(&ticket.tool, reason.into(), cx);
                    }
                }
            })
            .ok(); // The window closed.
        });
        self.extensions.lifecycle.tool(&id).check = Some(task);
    }

    fn tool_checked(
        &mut self,
        ticket: ProbeTicket,
        installation: Option<Installation>,
        policy: Option<Revision>,
        outcome: Result<(), HostError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.rules_unchanged(policy) {
            self.check_failed(&ticket, Failure::Probe(HostError::Cancelled), None, cx);
            self.report_tool(&ticket.tool, m::RULES_CHANGED.into(), cx);
            return;
        }
        match (outcome, installation) {
            (Err(error), installation) => {
                self.check_failed(&ticket, Failure::Probe(error), installation, cx)
            }
            (Ok(()), Some(installation)) => self.publish_tool(ticket, installation, window, cx),
            (Ok(()), None) => {
                self.activate_tool(&ticket, window, cx);
                self.extension_surfaces_changed(window, cx);
            }
        }
        cx.notify();
    }

    /// Keeps the version in use, or drops a tool that never had one.
    fn check_failed(
        &mut self,
        ticket: &ProbeTicket,
        failure: Failure,
        installation: Option<Installation>,
        cx: &mut Context<Self>,
    ) {
        let notice = failure_notice(&failure, self.active_version(&ticket.tool));
        if !self.extensions.catalog.fail(ticket, failure) {
            return;
        }
        let id = &ticket.tool;
        if self.extensions.catalog.get(id).is_none() && !self.extensions.records.contains_key(id) {
            // No row can offer Retry. Release the failed archive and let the user choose again.
            self.extensions.lifecycle.tools.remove(id);
        } else {
            self.extensions.lifecycle.tool(id).retry =
                installation.as_ref().map(Installation::retry);
        }
        self.report_tool(id, notice, cx);
    }

    fn active_version(&self, id: &ToolId) -> Option<String> {
        let active = self.extensions.catalog.get(id)?.active()?;
        Some(active.package.version().to_owned())
    }

    fn activate_tool(&mut self, ticket: &ProbeTicket, window: &mut Window, cx: &mut Context<Self>) {
        let id = &ticket.tool;
        let activation = match self.extensions.catalog.activate(ticket) {
            Ok(activation) => activation,
            Err(error) => {
                self.report_tool(id, catalog_notice(error), cx);
                return;
            }
        };
        if let Some(source) = activation.discard_source {
            self.extensions.grants.remove_source(source);
        }
        self.extensions.grants.forget(
            ticket.source,
            &activation.removed_commands,
            &activation.removed_permissions,
        );
        let tool = self.extensions.lifecycle.tool(id);
        tool.pending = None;
        tool.error = None;
        tool.retry = None;
        if tool.folder.is_some() {
            if let Err(error) = self.extensions.catalog.set_enabled(id, true) {
                self.report_tool(id, catalog_notice(error), cx);
                return;
            }
            if tool.watch.is_none() {
                self.watch_folder(id, window, cx);
            }
        }
    }

    fn publish_tool(
        &mut self,
        ticket: ProbeTicket,
        installation: Installation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = self.extensions.store.clone() else {
            let failure = Failure::Save(Arc::new(StoreError::Trust));
            self.check_failed(&ticket, failure, Some(installation), cx);
            self.report_tool(&ticket.tool, m::NO_STORE.into(), cx);
            return;
        };
        let expected = installation.expected;
        let rules = self.extensions.policy_store.clone();
        let queued = self.extensions.lifecycle.writes.push(
            ticket.tool.clone(),
            expected,
            move |saved| {
                // The file may have changed before the view heard of it. `None` publishes
                // nothing.
                let current = rules.is_some_and(|rules| {
                    rules
                        .load()
                        .is_ok_and(|(_, revision)| revision == installation.policy)
                });
                let result = current.then(|| store.publish(&installation.record, expected));
                let now = match &result {
                    Some(Ok(revision)) => Some(*revision),
                    _ => saved,
                };
                ((installation, result), now)
            },
            cx,
        );
        cx.spawn_in(window, async move |view, cx| {
            let Some(((installation, result), applied)) = queued.finish().await else {
                return;
            };
            view.update_in(cx, |app, window, cx| {
                drop(applied);
                if let Some(result) = result {
                    app.tool_published(ticket, installation, result, window, cx);
                } else if app.extensions.catalog.is_pending(&ticket) {
                    let failure = Failure::Probe(HostError::Cancelled);
                    app.check_failed(&ticket, failure, None, cx);
                    app.report_tool(&ticket.tool, m::RULES_CHANGED.into(), cx);
                }
            })
            .ok(); // The window closed; the change is on disk.
        })
        .detach();
    }

    fn tool_published(
        &mut self,
        ticket: ProbeTicket,
        installation: Installation,
        result: Result<Revision, StoreError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let revision = match result {
            Ok(revision) => revision,
            Err(error) => {
                let failure = Failure::Save(Arc::new(error));
                self.check_failed(&ticket, failure, Some(installation), cx);
                return;
            }
        };
        let id = ticket.tool.clone();
        let enabled = installation.record.enabled();
        self.extensions.recovery.retain(|entry| entry.id != id);
        self.extensions.records.insert(
            id.clone(),
            Installed {
                revision,
                record: Some(Arc::new(installation.record)),
                trust: Trust::Confirmed,
            },
        );
        if self.extensions.catalog.is_pending(&ticket) {
            self.activate_tool(&ticket, window, cx);
            match self.extensions.catalog.set_enabled(&id, enabled) {
                Ok(Some(source)) => self.extensions.grants.remove_source(source),
                Ok(None) => {}
                Err(error) => self.report_tool(&id, catalog_notice(error), cx),
            }
        } else {
            // Turned off during the write: register what is now on disk, still off. The queued
            // write saves that.
            self.drop_from_catalog(&id);
            let restored = self
                .extensions
                .records
                .get(&id)
                .and_then(|installed| installed.record.as_ref())
                .map(|record| Snapshot {
                    package: record.package().clone(),
                    digest: record.digest(),
                });
            if let Some(snapshot) = restored
                && let Err(error) = self.extensions.catalog.restore(snapshot, false)
            {
                self.report_tool(&id, catalog_notice(error), cx);
            }
        }
        self.extension_surfaces_changed(window, cx);
        cx.notify();
    }

    /// Ends everything the tool is doing, before anything is written.
    fn stop_tool(&mut self, id: &ToolId, window: &mut Window, cx: &mut Context<Self>) {
        self.extensions.notice = None;
        let scope = Scope::Extension(id.clone());
        self.extensions.grants.revoke(&scope);
        self.cancel_extension_calls(
            &scope,
            crate::messages::extensions::tools::CANCELLED,
            window,
            cx,
        );
        self.extensions.lifecycle.stop(id);
        if self.extensions.catalog.get(id).is_some() {
            match self.extensions.catalog.set_enabled(id, false) {
                Ok(Some(source)) => self.extensions.grants.remove_source(source),
                Ok(None) => {}
                Err(error) => self.report_tool(id, catalog_notice(error), cx),
            }
        }
        self.extension_surfaces_changed(window, cx);
    }

    fn drop_from_catalog(&mut self, id: &ToolId) {
        if let Some(source) = self.extensions.catalog.remove(id) {
            self.extensions.grants.remove_source(source);
        }
    }

    fn write_tool(
        &mut self,
        id: ToolId,
        write: Write,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Safe mode takes the store's lock itself, through `load_recovery`.
        if !self.extensions.writable && !self.extensions.safe_mode {
            self.report_tool(&id, m::READ_ONLY.into(), cx);
            return;
        }
        let saved = self
            .extensions
            .records
            .get(&id)
            .map(|installed| installed.revision)
            .or_else(|| {
                self.extensions
                    .recovery
                    .iter()
                    .find(|entry| entry.id == id)
                    .map(|entry| entry.revision)
            });
        // A queued install has a revision the view does not know yet.
        if saved.is_none() && !self.extensions.lifecycle.writes.pending(&id) {
            // Nothing was ever saved.
            if matches!(write, Write::Remove) {
                self.forget_tool(&id);
            }
            return;
        }
        let Some(store) = self.extensions.store.clone() else {
            self.report_tool(&id, m::NO_STORE.into(), cx);
            return;
        };
        let tool = id.clone();
        let queued = self.extensions.lifecycle.writes.push(
            id.clone(),
            saved,
            move |saved| {
                // `None` if the install queued before this one failed.
                let Some(revision) = saved else {
                    return (Ok(None), None);
                };
                let result = match write {
                    Write::Disable => store.disable(&tool, revision).map(Some),
                    Write::Remove => store.remove(&tool, revision).map(|()| None),
                };
                let now = *result.as_ref().unwrap_or(&Some(revision));
                (result, now)
            },
            cx,
        );
        cx.spawn_in(window, async move |view, cx| {
            let Some((result, applied)) = queued.finish().await else {
                return;
            };
            view.update(cx, |app, cx| {
                drop(applied);
                // A failed install leaves nothing to turn off; a removal still forgets it.
                if matches!((write, &result), (Write::Disable, Ok(None))) {
                    cx.notify();
                } else {
                    app.tool_written(id, write, result, cx);
                }
            })
            .ok(); // The window closed; the change is on disk.
        })
        .detach();
    }

    /// Writes an installed tool's record with a changed shortcut. The key in use stays until
    /// the record is on disk.
    pub(super) fn save_shortcut(
        &mut self,
        id: ToolId,
        key: CommandKey,
        chord: Option<Chord>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.extensions.writable {
            self.extensions.bindings.problem = Some((key, m::READ_ONLY.into()));
            cx.notify();
            return;
        }
        if self.extensions.lifecycle.busy(&id) {
            self.extensions.bindings.problem = Some((key, m::BUSY.into()));
            cx.notify();
            return;
        }
        let (store, record, revision) = match self.shortcut_change(&id, key.local(), chord) {
            Ok(change) => change,
            Err(notice) => {
                self.extensions.bindings.problem = Some((key, notice));
                cx.notify();
                return;
            }
        };
        self.extensions.bindings.saving = Some(key.clone());
        let queued = self.extensions.lifecycle.writes.push(
            id.clone(),
            Some(revision),
            move |_| {
                let result = store.publish(&record, Some(revision));
                let now = result.as_ref().ok().copied().or(Some(revision));
                ((record, result), now)
            },
            cx,
        );
        cx.spawn_in(window, async move |view, cx| {
            let Some(((record, result), applied)) = queued.finish().await else {
                return;
            };
            view.update(cx, |app, cx| {
                drop(applied);
                app.extensions.bindings.saving = None;
                match result {
                    Ok(revision) => {
                        if let Some(installed) = app.extensions.records.get_mut(&id) {
                            installed.revision = revision;
                            installed.record = Some(Arc::new(record));
                        }
                        app.reconcile_shortcuts();
                    }
                    Err(error) => {
                        app.extensions.bindings.problem = Some((key, store_notice(&error)));
                    }
                }
                cx.notify();
            })
            .ok(); // The window closed; the change is on disk.
        })
        .detach();
        cx.notify();
    }

    fn shortcut_change(
        &self,
        id: &ToolId,
        command: &str,
        chord: Option<Chord>,
    ) -> Result<(Arc<ToolStore>, ToolRecord, Revision), Notice> {
        let store = self.extensions.store.clone().ok_or(m::NO_STORE)?;
        let Some(Installed {
            revision,
            record: Some(record),
            trust: Trust::Confirmed,
        }) = self.extensions.records.get(id)
        else {
            return Err(m::UNTRUSTED.into());
        };
        let mut record = (**record).clone();
        record
            .set_shortcut(command, chord)
            .map_err(|error| Notice::detail(m::SAVE_FAILED, error))?;
        Ok((store, record, *revision))
    }

    /// `result` holds the new revision of a record that is still there.
    fn tool_written(
        &mut self,
        id: ToolId,
        write: Write,
        result: Result<Option<Revision>, StoreError>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(Some(revision)) => {
                if let Some(installed) = self.extensions.records.get_mut(&id) {
                    installed.revision = revision;
                    if let Some(record) = &mut installed.record {
                        Arc::make_mut(record).set_enabled(false);
                    }
                }
                if let Some(entry) = self
                    .extensions
                    .recovery
                    .iter_mut()
                    .find(|entry| entry.id == id)
                {
                    entry.revision = revision;
                    entry.enabled = Some(false);
                }
            }
            Ok(None) => self.forget_tool(&id),
            Err(error) => {
                let (message, retry) = match write {
                    Write::Disable => (m::DISABLE_NOT_SAVED, Retry::Disable),
                    Write::Remove => (m::REMOVE_FAILED, Retry::Remove),
                };
                let cause = store_notice(&error);
                let notice = Notice::formatted(move |locale| {
                    format!("{}\n{}", message.in_locale(locale), cause.in_locale(locale))
                });
                self.extensions.lifecycle.tool(&id).retry = Some(retry);
                self.report_tool(&id, notice, cx);
            }
        }
        cx.notify();
    }

    /// Forgets a tool whose stored copy is gone.
    fn forget_tool(&mut self, id: &ToolId) {
        self.extensions.records.remove(id);
        self.extensions.recovery.retain(|entry| entry.id != *id);
        self.drop_from_catalog(id);
        self.extensions.lifecycle.tools.remove(id);
    }

    fn watch_folder(&mut self, id: &ToolId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.extensions.lifecycle.folder(id).cloned() else {
            return;
        };
        let source = folder.source();
        let tool_id = id.clone();
        let task = cx.spawn_in(window, async move |view, cx| {
            let opened = cx
                .background_spawn(async move { watch::development(folder) })
                .await;
            let error =
                match opened {
                    Err(error) => error,
                    Ok(watch) => {
                        let updates = watch.updates();
                        if view
                            .update(cx, |app, _| {
                                app.extensions.lifecycle.tool(&tool_id).scanner = Some(watch);
                            })
                            .is_err()
                        {
                            return;
                        }
                        loop {
                            let update = match updates.next().await {
                                Ok(update) => update,
                                Err(error) => break error,
                            };
                            if view
                                .update_in(cx, |app, window, cx| {
                                    let tool = app.extensions.lifecycle.tool(&tool_id);
                                    if tool.scanner.as_ref().is_none_or(|scanner| {
                                        scanner.generation() != update.generation
                                    }) {
                                        return;
                                    }
                                    let trigger = if std::mem::take(&mut tool.manual) {
                                        Trigger::Manual
                                    } else {
                                        Trigger::Auto
                                    };
                                    app.apply_reading(
                                        &tool_id,
                                        source,
                                        update.result,
                                        trigger,
                                        window,
                                        cx,
                                    );
                                })
                                .is_err()
                            {
                                return;
                            }
                        }
                    }
                };
            view.update_in(cx, |app, window, cx| {
                app.watch_stopped(&tool_id, error, window, cx)
            })
            .ok(); // The window closed.
        });
        self.extensions.lifecycle.tool(id).watch = Some(task);
    }

    fn apply_reading(
        &mut self,
        id: &ToolId,
        source: uuid::Uuid,
        reading: Result<Snapshot, DevelopmentError>,
        trigger: Trigger,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A reading of a folder that has been closed means nothing.
        if self
            .extensions
            .lifecycle
            .folder(id)
            .is_none_or(|folder| folder.source() != source)
        {
            return;
        }
        if matches!(reading, Err(DevelopmentError::RootChanged)) {
            self.folder_lost(id, window, cx);
            return;
        }
        let catalog = &mut self.extensions.catalog;
        let offer = if trigger == Trigger::Manual
            && catalog.get(id).is_some_and(|entry| !entry.enabled())
        {
            match reading {
                Ok(snapshot) if snapshot.package.id() == id => catalog.resume(id, source, snapshot),
                Ok(_) => return self.report_tool(id, m::ID_CHANGED.into(), cx),
                Err(error) => {
                    return self.report_tool(id, Notice::detail(m::FOLDER_INVALID, error), cx);
                }
            }
        } else {
            catalog.offer(id, source, reading.map_err(Arc::new), trigger)
        };
        match offer {
            Ok(Offer::Ignored) => {}
            Ok(Offer::Probe(ticket)) => {
                // What the user allowed still holds; only the runs of the old code end.
                self.interrupt_tool(id, window, cx);
                let tool = self.extensions.lifecycle.tool(id);
                tool.pending = None;
                tool.error = None;
                self.check_tool(ticket, None, window, cx);
            }
            Ok(Offer::Unchanged | Offer::NeedsConfirmation { .. } | Offer::Failed) => {
                self.show_candidate(id, cx)
            }
            Err(error) => self.report_tool(id, catalog_notice(error), cx),
        }
        cx.notify();
    }

    /// Brings what is shown about a folder in line with the catalog.
    fn show_candidate(&mut self, id: &ToolId, cx: &mut Context<Self>) {
        let Some(entry) = self.extensions.catalog.get(id) else {
            return;
        };
        let (pending, error) = match entry.status() {
            Status::Checking => return,
            Status::Active | Status::Disabled => (None, None),
            Status::NeedsConfirmation { generation } => {
                let folder = self.extensions.lifecycle.folder(id).cloned();
                let pending = folder.zip(entry.candidate()).map(|(folder, waiting)| {
                    let mut candidate = ToolCandidate::of_folder(folder, waiting.clone());
                    candidate.generation = Some(generation);
                    candidate
                });
                (pending, None)
            }
            Status::Failed(failure) => {
                let version = entry
                    .active()
                    .map(|active| active.package.version().to_owned());
                (None, Some(failure_notice(failure, version)))
            }
        };
        let tool = self.extensions.lifecycle.tool(id);
        // Any check still running is for contents the folder no longer has.
        tool.check = None;
        tool.pending = pending;
        tool.error = None;
        if let Some(error) = error {
            self.report_tool(id, error, cx);
        }
    }

    fn watch_stopped(
        &mut self,
        id: &ToolId,
        error: WatchError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(error, WatchError::RootChanged) {
            self.folder_lost(id, window, cx);
            return;
        }
        let tool = self.extensions.lifecycle.tool(id);
        tool.watch = None;
        tool.scanner = None;
        tool.manual = false;
        self.report_tool(id, Notice::detail(m::AUTO_RELOAD_STOPPED, error), cx);
    }

    /// The path no longer leads to the folder the user trusted.
    fn folder_lost(&mut self, id: &ToolId, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_tool(id, window, cx);
        if self.extensions.catalog.get(id).is_none() {
            self.extensions.lifecycle.tools.remove(id);
        } else {
            self.extensions.lifecycle.tool(id).lost = true;
        }
        self.report_tool(id, m::FOLDER_MOVED.into(), cx);
    }
}

impl super::ExtensionState {
    pub(crate) fn reject_folder_update(&mut self, candidate: &ToolCandidate) {
        let Some(generation) = candidate.generation else {
            return;
        };
        let id = candidate.package.id();
        if self
            .lifecycle
            .pending(id)
            .is_some_and(|current| current.generation == Some(generation))
        {
            self.catalog.reject(id, generation);
            self.lifecycle.tool(id).pending = None;
        }
    }
}

/// Runs the registration check once the tool has no child left, or returns `None` if the
/// candidate is superseded first.
async fn probe(supervisor: &Supervisor, ticket: &ProbeTicket) -> Option<Result<(), HostError>> {
    ticket
        .cancel
        .run_until_cancelled(run_probe(supervisor, ticket))
        .await
}

async fn run_probe(supervisor: &Supervisor, ticket: &ProbeTicket) -> Result<(), HostError> {
    supervisor.idle(&ticket.tool).await;
    let mut run = supervisor.submit(Job::Probe {
        package: ticket.package.clone(),
        request_id: ticket.request_id,
    })?;
    match run.next().await? {
        HostEvent::Completed => Ok(()),
        _ => Err(HostError::Protocol),
    }
}

fn catalog_notice(error: CatalogError) -> Notice {
    match error {
        CatalogError::IdInUse => m::ID_IN_USE,
        CatalogError::TooMany => m::TOO_MANY,
        CatalogError::Disabled => m::DISABLED,
        CatalogError::Checking => m::BUSY,
        CatalogError::NotFound | CatalogError::Stale => m::STALE,
        CatalogError::Exhausted => m::EXHAUSTED,
    }
    .into()
}

fn store_notice(error: &StoreError) -> Notice {
    match error {
        StoreError::Busy => m::READ_ONLY.into(),
        StoreError::Changed => m::CHANGED_ON_DISK.into(),
        StoreError::Collision => m::RESOURCE_ID.into(),
        StoreError::TooMany => m::TOO_MANY.into(),
        _ => Notice::detail(m::SAVE_FAILED, error),
    }
}

/// `version` is the one still in use, if there is one.
fn failure_notice(failure: &Failure, version: Option<String>) -> Notice {
    let cause = match failure {
        Failure::Source(error) => Notice::detail(m::FOLDER_INVALID, error),
        Failure::IdChanged => m::ID_CHANGED.into(),
        Failure::Probe(HostError::Timeout) => m::TIMEOUT.into(),
        Failure::Probe(HostError::Busy) => m::HOST_BUSY.into(),
        Failure::Probe(error) => {
            super::invoke::host_notice(*error).unwrap_or_else(|| m::CHECK_FAILED.into())
        }
        Failure::Save(error) => store_notice(error),
    };
    match version {
        None => cause,
        Some(version) => Notice::formatted(move |locale| {
            format!(
                "{}\n{}",
                m::update_failed(locale, &version),
                cause.in_locale(locale)
            )
        }),
    }
}
