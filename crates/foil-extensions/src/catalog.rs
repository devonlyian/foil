//! The tools registered in this app session: what may run now and what is waiting to replace it.
//!
//! Pure state. It reads no files, watches nothing and starts no process; the owner does that
//! and reports the results back. Permission grants live in [`crate::policy::Grants`], keyed by
//! the source IDs handed out here.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use foil_registry::packs::tools::{Capability, CommandKey, ToolId, ToolPackage};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::Revision;
use crate::development::{Development, DevelopmentError, Snapshot};
use crate::process::HostError;
use crate::store::StoreError;

/// Installed and development tools together.
pub const MAX_TOOLS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CatalogError {
    #[error("An extension with this ID is already added.")]
    IdInUse,
    #[error("Foil holds at most 64 extensions.")]
    TooMany,
    #[error("The extension is no longer added.")]
    NotFound,
    #[error("The extension is disabled.")]
    Disabled,
    #[error("The extension is being checked.")]
    Checking,
    #[error("The extension changed in the meantime.")]
    Stale,
    #[error("Restart Foil to keep using extensions.")]
    Exhausted,
}

/// Why the latest version of a tool is not the one in use.
#[derive(Clone, Debug)]
pub enum Failure {
    /// The development folder could not be read or does not hold a valid package.
    Source(Arc<DevelopmentError>),
    /// The folder now holds a different extension, which has to be opened separately.
    IdChanged,
    /// The registration check failed.
    Probe(HostError),
    /// The checked package could not be saved.
    Save(Arc<StoreError>),
}

#[derive(Clone, Debug)]
pub enum Source {
    /// A stored `.foil-ext`; `digest` is that of the version in use or being installed.
    Installed {
        digest: Revision,
    },
    Folder(Arc<Development>),
}

/// What started a development reload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// The folder watcher. A change within the confirmed scope needs no confirmation, unless
    /// these contents were already put to the user and never came into use.
    Auto,
    /// The user's reload or retry. A changed package is confirmed again.
    Manual,
}

/// How a package's commands and permissions differ from the version in use.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeChange {
    pub added_commands: BTreeSet<CommandKey>,
    pub removed_commands: BTreeSet<CommandKey>,
    pub added_permissions: BTreeSet<Capability>,
    pub removed_permissions: BTreeSet<Capability>,
}

impl ScopeChange {
    fn between(old: Option<&ToolPackage>, new: &ToolPackage) -> Self {
        let commands = |package: &ToolPackage| -> BTreeSet<CommandKey> {
            package
                .commands()
                .iter()
                .map(|command| command.key().clone())
                .collect()
        };
        let old_commands = old.map(commands).unwrap_or_default();
        let old_permissions = old.map(|old| old.permissions().clone()).unwrap_or_default();
        let new_commands = commands(new);
        let new_permissions = new.permissions();
        Self {
            added_commands: new_commands.difference(&old_commands).cloned().collect(),
            removed_commands: old_commands.difference(&new_commands).cloned().collect(),
            added_permissions: new_permissions
                .difference(&old_permissions)
                .copied()
                .collect(),
            removed_permissions: old_permissions
                .difference(new_permissions)
                .copied()
                .collect(),
        }
    }

    /// Whether the user's rules and grants would cover more than they confirmed.
    pub fn expands(&self) -> bool {
        !self.added_commands.is_empty() || !self.added_permissions.is_empty()
    }
}

/// Permission to run the registration check of one candidate. Run
/// [`crate::process::Job::Probe`] with `package` and `request_id`, stop it when `cancel` fires,
/// and hand the ticket back to [`Catalog::activate`] or [`Catalog::fail`].
#[derive(Clone, Debug)]
pub struct ProbeTicket {
    pub tool: ToolId,
    pub source: Uuid,
    pub digest: Revision,
    pub request_id: Uuid,
    pub package: Arc<ToolPackage>,
    pub cancel: CancellationToken,
    generation: u64,
}

/// The right to use one activation of a tool. It ends when the tool is replaced, checked,
/// revoked, disabled or removed.
#[derive(Clone, Debug)]
pub struct Lease {
    tool: ToolId,
    source: Uuid,
    digest: Revision,
    activation: u64,
    package: Arc<ToolPackage>,
    cancel: CancellationToken,
}

impl Lease {
    pub fn tool(&self) -> &ToolId {
        &self.tool
    }

    /// The trust key for [`crate::policy::Grants`].
    pub fn source(&self) -> Uuid {
        self.source
    }

    pub fn digest(&self) -> Revision {
        self.digest
    }

    pub fn activation(&self) -> u64 {
        self.activation
    }

    pub fn package(&self) -> &Arc<ToolPackage> {
        &self.package
    }

    /// Fires when the lease ends. Cancelling it affects this lease only.
    pub fn cancel_token(&self) -> &CancellationToken {
        &self.cancel
    }
}

/// The result of [`Catalog::offer`].
#[derive(Debug)]
pub enum Offer {
    /// The folder holds the version in use, or a candidate that is already being handled.
    Unchanged,
    Probe(ProbeTicket),
    /// Ask the user, then call [`Catalog::confirm`] or [`Catalog::reject`] with `generation`.
    NeedsConfirmation {
        generation: u64,
    },
    /// The candidate is recorded as failed; the version in use stays.
    Failed,
    /// The result belongs to a folder that is closed, disabled or not yet checked.
    Ignored,
}

/// What a successful [`Catalog::activate`] requires the owner to forget.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Activation {
    /// The source of a replaced installation, or of a folder whose new contents the user
    /// confirmed: drop all of its grants.
    pub discard_source: Option<Uuid>,
    /// What a reloaded folder no longer declares: drop those grants, so that declaring it
    /// again asks again.
    pub removed_commands: BTreeSet<CommandKey>,
    pub removed_permissions: BTreeSet<Capability>,
}

#[derive(Clone, Debug)]
pub enum Status<'a> {
    Active,
    Disabled,
    Checking,
    NeedsConfirmation {
        generation: u64,
    },
    /// The version in use, if any, can still run while the tool is enabled.
    Failed(&'a Failure),
}

#[derive(Debug)]
enum Candidate {
    Checking {
        snapshot: Snapshot,
        generation: u64,
        request_id: Uuid,
        cancel: CancellationToken,
        /// The user accepted this candidate, so earlier grants do not carry over.
        confirmed: bool,
    },
    Waiting {
        snapshot: Snapshot,
        generation: u64,
    },
    Failed {
        /// `None` when there was no readable package.
        digest: Option<Revision>,
        failure: Failure,
    },
}

impl Drop for Candidate {
    fn drop(&mut self) {
        // A finished check is past caring; a superseded one must stop.
        if let Self::Checking { cancel, .. } = self {
            cancel.cancel();
        }
    }
}

#[derive(Debug)]
struct Epoch {
    activation: u64,
    cancel: CancellationToken,
}

impl Drop for Epoch {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Debug)]
pub struct Entry {
    source: Source,
    source_id: Uuid,
    enabled: bool,
    /// `None` only while the first check of a new tool runs.
    active: Option<Snapshot>,
    /// Created by the first lease after a change.
    epoch: Option<Epoch>,
    candidate: Option<Candidate>,
    /// Folder contents that needed confirmation and never came into use, so that the watcher
    /// cannot activate them on its own. `true` once the user declined them.
    held: BTreeMap<Revision, bool>,
}

impl Entry {
    pub fn source(&self) -> &Source {
        &self.source
    }

    pub fn source_id(&self) -> Uuid {
        self.source_id
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// The version in use, also while another is waiting or has failed.
    pub fn active(&self) -> Option<&Snapshot> {
        self.active.as_ref()
    }

    /// The version that is waiting to replace the one in use.
    pub fn candidate(&self) -> Option<&Snapshot> {
        match &self.candidate {
            Some(Candidate::Checking { snapshot, .. } | Candidate::Waiting { snapshot, .. }) => {
                Some(snapshot)
            }
            Some(Candidate::Failed { .. }) | None => None,
        }
    }

    /// The candidate's state, or whether the tool is enabled if there is none.
    pub fn status(&self) -> Status<'_> {
        match &self.candidate {
            Some(Candidate::Checking { .. }) => Status::Checking,
            Some(Candidate::Waiting { generation, .. }) => Status::NeedsConfirmation {
                generation: *generation,
            },
            Some(Candidate::Failed { failure, .. }) => Status::Failed(failure),
            None if self.enabled => Status::Active,
            None => Status::Disabled,
        }
    }
}

#[derive(Debug, Default)]
pub struct Catalog {
    entries: BTreeMap<ToolId, Entry>,
    /// Numbers activations and candidates, never reusing one.
    counter: u64,
}

impl Catalog {
    pub fn get(&self, id: &ToolId) -> Option<&Entry> {
        self.entries.get(id)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&ToolId, &Entry)> {
        self.entries.iter()
    }

    /// Registers a stored installation at startup, without running any of it. The caller has
    /// checked that the user confirmed this digest.
    pub fn restore(&mut self, snapshot: Snapshot, enabled: bool) -> Result<(), CatalogError> {
        let id = snapshot.package.id().clone();
        self.vacant(&id)?;
        self.entries.insert(
            id,
            Entry {
                source: Source::Installed {
                    digest: snapshot.digest,
                },
                source_id: Uuid::new_v4(),
                enabled,
                active: Some(snapshot),
                epoch: None,
                candidate: None,
                held: BTreeMap::new(),
            },
        );
        Ok(())
    }

    /// Starts installing or updating from a file the user has confirmed. An update keeps the
    /// tool's enabled state. Publish the record between a successful check and
    /// [`Self::activate`], after making sure the ticket [`Self::is_pending`].
    pub fn install(&mut self, snapshot: Snapshot) -> Result<ProbeTicket, CatalogError> {
        let id = snapshot.package.id().clone();
        match self.entries.get(&id) {
            Some(entry) if matches!(entry.source, Source::Folder(_)) => Err(CatalogError::IdInUse),
            Some(_) => self.check(&id, snapshot, true),
            None => {
                let source = Source::Installed {
                    digest: snapshot.digest,
                };
                self.add(source, Uuid::new_v4(), snapshot)
            }
        }
    }

    /// Starts connecting a development folder the user has confirmed.
    pub fn connect(
        &mut self,
        folder: Arc<Development>,
        snapshot: Snapshot,
    ) -> Result<ProbeTicket, CatalogError> {
        self.vacant(snapshot.package.id())?;
        let source_id = folder.source();
        self.add(Source::Folder(folder), source_id, snapshot)
    }

    /// Takes a new reading of the folder whose [`Development::source`] is `source`.
    pub fn offer(
        &mut self,
        id: &ToolId,
        source: Uuid,
        reading: Result<Snapshot, Arc<DevelopmentError>>,
        trigger: Trigger,
    ) -> Result<Offer, CatalogError> {
        let Some(entry) = self.entries.get_mut(id).filter(|entry| {
            entry.source_id == source && entry.enabled && matches!(entry.source, Source::Folder(_))
        }) else {
            return Ok(Offer::Ignored);
        };
        let Some(active) = &entry.active else {
            return Ok(Offer::Ignored);
        };
        let snapshot = match reading {
            Ok(snapshot) if snapshot.package.id() == id => snapshot,
            Ok(snapshot) => {
                entry.candidate = Some(Candidate::Failed {
                    digest: Some(snapshot.digest),
                    failure: Failure::IdChanged,
                });
                return Ok(Offer::Failed);
            }
            Err(error) => {
                entry.candidate = Some(Candidate::Failed {
                    digest: None,
                    failure: Failure::Source(error),
                });
                return Ok(Offer::Failed);
            }
        };
        if snapshot.digest == active.digest {
            entry.candidate = None;
            return Ok(Offer::Unchanged);
        }
        match &entry.candidate {
            // A manual reload still asks about contents the watcher is checking unasked.
            Some(Candidate::Checking {
                snapshot: old,
                confirmed,
                ..
            }) if old.digest == snapshot.digest && (*confirmed || trigger == Trigger::Auto) => {
                return Ok(Offer::Unchanged);
            }
            Some(Candidate::Waiting {
                snapshot: old,
                generation,
            }) if old.digest == snapshot.digest => {
                return Ok(Offer::NeedsConfirmation {
                    generation: *generation,
                });
            }
            Some(Candidate::Failed { digest, .. })
                if *digest == Some(snapshot.digest) && trigger == Trigger::Auto =>
            {
                return Ok(Offer::Unchanged);
            }
            _ => {}
        }
        if trigger == Trigger::Auto {
            match entry.held.get(&snapshot.digest) {
                // Declined: the folder no longer holds any earlier candidate either.
                Some(true) => {
                    entry.candidate = None;
                    return Ok(Offer::Unchanged);
                }
                None if !ScopeChange::between(Some(&active.package), &snapshot.package)
                    .expands() =>
                {
                    return self.check(id, snapshot, false).map(Offer::Probe);
                }
                _ => {}
            }
        }
        self.wait(id, snapshot)
    }

    /// Takes a fresh reading of a disabled folder that the user is turning on again. Unchanged
    /// contents are checked again; changed ones wait for confirmation. The tool stays disabled:
    /// after [`Self::activate`] succeeds, call [`Self::set_enabled`].
    pub fn resume(
        &mut self,
        id: &ToolId,
        source: Uuid,
        snapshot: Snapshot,
    ) -> Result<Offer, CatalogError> {
        let Some(entry) = self.entries.get_mut(id).filter(|entry| {
            entry.source_id == source
                && !entry.enabled
                && matches!(entry.source, Source::Folder(_))
                && snapshot.package.id() == id
        }) else {
            return Ok(Offer::Ignored);
        };
        let Some(active) = &entry.active else {
            return Ok(Offer::Ignored);
        };
        if snapshot.digest == active.digest {
            return self.check(id, snapshot, false).map(Offer::Probe);
        }
        if let Some(Candidate::Waiting {
            snapshot: old,
            generation,
        }) = &entry.candidate
            && old.digest == snapshot.digest
        {
            return Ok(Offer::NeedsConfirmation {
                generation: *generation,
            });
        }
        self.wait(id, snapshot)
    }

    /// The user accepted the candidate they were shown.
    pub fn confirm(&mut self, id: &ToolId, generation: u64) -> Result<ProbeTicket, CatalogError> {
        let entry = self.entries.get_mut(id).ok_or(CatalogError::NotFound)?;
        let snapshot = match &entry.candidate {
            Some(Candidate::Waiting {
                snapshot,
                generation: waiting,
            }) if *waiting == generation => snapshot.clone(),
            _ => return Err(CatalogError::Stale),
        };
        self.check(id, snapshot, true)
    }

    /// The user declined the candidate they were shown.
    pub fn reject(&mut self, id: &ToolId, generation: u64) {
        if let Some(entry) = self.entries.get_mut(id)
            && let Some(Candidate::Waiting {
                snapshot,
                generation: waiting,
            }) = &entry.candidate
            && *waiting == generation
        {
            entry.held.insert(snapshot.digest, true);
            entry.candidate = None;
        }
    }

    /// Whether the ticket's candidate is still the one being checked.
    pub fn is_pending(&self, ticket: &ProbeTicket) -> bool {
        self.entries.get(&ticket.tool).is_some_and(|entry| {
            entry.source_id == ticket.source
                && matches!(
                    &entry.candidate,
                    Some(Candidate::Checking { snapshot, generation, request_id, .. })
                        if snapshot.digest == ticket.digest
                            && *generation == ticket.generation
                            && *request_id == ticket.request_id
                )
        })
    }

    /// Puts a checked candidate into use.
    pub fn activate(&mut self, ticket: &ProbeTicket) -> Result<Activation, CatalogError> {
        if !self.is_pending(ticket) {
            return Err(CatalogError::Stale);
        }
        let entry = self
            .entries
            .get_mut(&ticket.tool)
            .ok_or(CatalogError::Stale)?;
        let Some(Candidate::Checking {
            snapshot,
            confirmed,
            ..
        }) = &entry.candidate
        else {
            return Err(CatalogError::Stale);
        };
        let (snapshot, confirmed) = (snapshot.clone(), *confirmed);
        let mut activation = Activation::default();
        match &mut entry.source {
            Source::Installed { digest } => {
                // Also for a new tool, whose first candidate may have been replaced.
                *digest = snapshot.digest;
                if entry.active.is_some() {
                    activation.discard_source = Some(entry.source_id);
                    entry.source_id = Uuid::new_v4();
                }
            }
            Source::Folder(_) => {
                if let Some(old) = &entry.active {
                    let change = ScopeChange::between(Some(&old.package), &snapshot.package);
                    activation.removed_commands = change.removed_commands;
                    activation.removed_permissions = change.removed_permissions;
                    // The source stays: later readings of the folder are offered under it.
                    activation.discard_source = confirmed.then_some(entry.source_id);
                }
            }
        }
        entry.held.remove(&snapshot.digest);
        entry.active = Some(snapshot);
        entry.epoch = None;
        entry.candidate = None;
        Ok(activation)
    }

    /// Records that a candidate could not be used. A new tool is dropped; otherwise the version
    /// in use stays. Returns `false` for a superseded ticket, whose failure means nothing.
    pub fn fail(&mut self, ticket: &ProbeTicket, failure: Failure) -> bool {
        if !self.is_pending(ticket) {
            return false;
        }
        if let Some(entry) = self.entries.get_mut(&ticket.tool) {
            if entry.active.is_none() {
                self.entries.remove(&ticket.tool);
            } else {
                entry.candidate = Some(Candidate::Failed {
                    digest: Some(ticket.digest),
                    failure,
                });
            }
        }
        true
    }

    /// How `package` differs from the version of `id` in use, for the confirmation screen.
    pub fn scope_change(&self, id: &ToolId, package: &ToolPackage) -> ScopeChange {
        let old = self
            .entries
            .get(id)
            .and_then(|entry| entry.active.as_ref())
            .map(|snapshot| &*snapshot.package);
        ScopeChange::between(old, package)
    }

    pub fn lease(&mut self, id: &ToolId) -> Result<Lease, CatalogError> {
        let entry = self.entries.get_mut(id).ok_or(CatalogError::NotFound)?;
        if !entry.enabled {
            return Err(CatalogError::Disabled);
        }
        if matches!(entry.candidate, Some(Candidate::Checking { .. })) {
            return Err(CatalogError::Checking);
        }
        let active = entry.active.as_ref().ok_or(CatalogError::Checking)?;
        let epoch = match &mut entry.epoch {
            Some(epoch) => epoch,
            none => none.insert(Epoch {
                activation: tick(&mut self.counter)?,
                cancel: CancellationToken::new(),
            }),
        };
        Ok(Lease {
            tool: id.clone(),
            source: entry.source_id,
            digest: active.digest,
            activation: epoch.activation,
            package: active.package.clone(),
            cancel: epoch.cancel.child_token(),
        })
    }

    pub fn is_current(&self, lease: &Lease) -> bool {
        !lease.cancel.is_cancelled()
            && self.entries.get(&lease.tool).is_some_and(|entry| {
                entry.source_id == lease.source
                    && entry
                        .epoch
                        .as_ref()
                        .is_some_and(|epoch| epoch.activation == lease.activation)
            })
    }

    /// Ends the outstanding leases, for a permission that was withdrawn.
    pub fn revoke(&mut self, id: &ToolId) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.epoch = None;
        }
    }

    /// Disabling ends leases, drops the candidate and returns the source whose grants are to be
    /// dropped; a tool that was still being checked for the first time is removed.
    pub fn set_enabled(
        &mut self,
        id: &ToolId,
        enabled: bool,
    ) -> Result<Option<Uuid>, CatalogError> {
        let entry = self.entries.get_mut(id).ok_or(CatalogError::NotFound)?;
        if enabled {
            entry.enabled = true;
            return Ok(None);
        }
        if entry.active.is_none() {
            return Ok(self.remove(id));
        }
        entry.enabled = false;
        entry.epoch = None;
        entry.candidate = None;
        Ok(Some(entry.source_id))
    }

    /// Removes a tool or closes its folder, returning the source whose grants are to be dropped.
    pub fn remove(&mut self, id: &ToolId) -> Option<Uuid> {
        self.entries.remove(id).map(|entry| entry.source_id)
    }

    fn vacant(&self, id: &ToolId) -> Result<(), CatalogError> {
        if self.entries.contains_key(id) {
            Err(CatalogError::IdInUse)
        } else if self.entries.len() >= MAX_TOOLS {
            Err(CatalogError::TooMany)
        } else {
            Ok(())
        }
    }

    fn add(
        &mut self,
        source: Source,
        source_id: Uuid,
        snapshot: Snapshot,
    ) -> Result<ProbeTicket, CatalogError> {
        let id = snapshot.package.id().clone();
        self.vacant(&id)?;
        self.entries.insert(
            id.clone(),
            Entry {
                source,
                source_id,
                enabled: true,
                active: None,
                epoch: None,
                candidate: None,
                held: BTreeMap::new(),
            },
        );
        self.check(&id, snapshot, false)
            .inspect_err(|_| drop(self.entries.remove(&id)))
    }

    /// Holds a folder's contents until the user accepts or declines them.
    fn wait(&mut self, id: &ToolId, snapshot: Snapshot) -> Result<Offer, CatalogError> {
        let entry = self.entries.get_mut(id).ok_or(CatalogError::NotFound)?;
        let generation = tick(&mut self.counter)?;
        entry.held.insert(snapshot.digest, false);
        entry.candidate = Some(Candidate::Waiting {
            snapshot,
            generation,
        });
        Ok(Offer::NeedsConfirmation { generation })
    }

    /// Ends the leases, so that no run overlaps the check, and supersedes any candidate.
    fn check(
        &mut self,
        id: &ToolId,
        snapshot: Snapshot,
        confirmed: bool,
    ) -> Result<ProbeTicket, CatalogError> {
        let entry = self.entries.get_mut(id).ok_or(CatalogError::NotFound)?;
        let generation = tick(&mut self.counter)?;
        let ticket = ProbeTicket {
            tool: id.clone(),
            source: entry.source_id,
            digest: snapshot.digest,
            request_id: Uuid::new_v4(),
            package: snapshot.package.clone(),
            cancel: CancellationToken::new(),
            generation,
        };
        entry.epoch = None;
        entry.candidate = Some(Candidate::Checking {
            snapshot,
            generation,
            request_id: ticket.request_id,
            cancel: ticket.cancel.clone(),
            confirmed,
        });
        Ok(ticket)
    }
}

fn tick(counter: &mut u64) -> Result<u64, CatalogError> {
    *counter = counter.checked_add(1).ok_or(CatalogError::Exhausted)?;
    Ok(*counter)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    const BOTH: &[&str] = &["selection.notes.read", "edits.propose"];
    const READ: &[&str] = &["selection.notes.read"];

    fn files(commands: &[&str], permissions: &[&str], source: &str) -> BTreeMap<String, Vec<u8>> {
        let commands: Vec<_> = commands
            .iter()
            .map(|id| serde_json::json!({"id": id, "titleKey": "title"}))
            .collect();
        let manifest = serde_json::json!({
            "id": "studio.transpose",
            "name": "Transpose",
            "version": "1.0.0",
            "apiVersion": 1,
            "main": "main.js",
            "permissions": permissions,
            "contributes": {"commands": commands},
        });
        BTreeMap::from([
            (
                "foil-extension.json".into(),
                manifest.to_string().into_bytes(),
            ),
            ("main.js".into(), source.into()),
            ("l10n/en.json".into(), br#"{"title":"Up"}"#.to_vec()),
        ])
    }

    fn snapshot(commands: &[&str], permissions: &[&str], source: &str) -> Snapshot {
        let package = ToolPackage::from_files(files(commands, permissions, source)).unwrap();
        Snapshot {
            package: Arc::new(package),
            digest: Revision::of(format!("{commands:?}{permissions:?}{source}").as_bytes()),
        }
    }

    fn id() -> ToolId {
        "studio.transpose".parse().unwrap()
    }

    /// A catalog with a checked development folder holding `up` with both permissions.
    fn connected() -> (tempfile::TempDir, Catalog, Uuid) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("l10n")).unwrap();
        for (path, bytes) in files(&["up"], BOTH, "one") {
            fs::write(dir.path().join(path), bytes).unwrap();
        }
        let folder = Arc::new(Development::open(dir.path()).unwrap());
        let source = folder.source();
        let mut catalog = Catalog::default();
        let ticket = catalog
            .connect(folder, snapshot(&["up"], BOTH, "one"))
            .unwrap();
        assert_eq!(catalog.lease(&id()).unwrap_err(), CatalogError::Checking);
        catalog.activate(&ticket).unwrap();
        (dir, catalog, source)
    }

    fn offer(catalog: &mut Catalog, source: Uuid, next: Snapshot, trigger: Trigger) -> Offer {
        catalog.offer(&id(), source, Ok(next), trigger).unwrap()
    }

    fn probe(offer: Offer) -> ProbeTicket {
        match offer {
            Offer::Probe(ticket) => ticket,
            other => panic!("{other:?}"),
        }
    }

    fn waiting(offer: Offer) -> u64 {
        match offer {
            Offer::NeedsConfirmation { generation } => generation,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_change_within_the_confirmed_scope_reloads_and_ends_old_leases() {
        let (_dir, mut catalog, source) = connected();
        let old = catalog.lease(&id()).unwrap();
        let next = snapshot(&["up"], BOTH, "two");
        let ticket = probe(offer(&mut catalog, source, next.clone(), Trigger::Auto));
        assert!(!catalog.is_current(&old));
        assert!(old.cancel_token().is_cancelled());
        assert_eq!(catalog.lease(&id()).unwrap_err(), CatalogError::Checking);
        assert_eq!(catalog.activate(&ticket).unwrap().discard_source, None);
        let new = catalog.lease(&id()).unwrap();
        assert_eq!((new.source(), new.digest()), (source, next.digest));
        assert!(catalog.is_current(&new) && !catalog.is_current(&old));
        assert!(matches!(
            offer(&mut catalog, source, next, Trigger::Manual),
            Offer::Unchanged
        ));
        assert!(catalog.is_current(&new));
    }

    #[test]
    fn a_wider_scope_or_a_manual_change_waits_while_the_old_version_runs() {
        let (_dir, mut catalog, source) = connected();
        let lease = catalog.lease(&id()).unwrap();
        let wider = snapshot(&["up", "down"], BOTH, "one");
        let first = waiting(offer(&mut catalog, source, wider, Trigger::Auto));
        let manual = snapshot(&["up"], BOTH, "two");
        let second = waiting(offer(&mut catalog, source, manual, Trigger::Manual));
        assert!(catalog.is_current(&lease));
        assert_eq!(
            catalog.confirm(&id(), first).unwrap_err(),
            CatalogError::Stale
        );
        catalog.reject(&id(), second);
        assert!(matches!(
            catalog.get(&id()).unwrap().status(),
            Status::Active
        ));
    }

    #[test]
    fn a_command_or_permission_declared_again_needs_confirmation() {
        let (_dir, mut catalog, source) = connected();
        let narrow = snapshot(&["up"], READ, "one");
        let ticket = probe(offer(&mut catalog, source, narrow, Trigger::Auto));
        let activation = catalog.activate(&ticket).unwrap();
        assert_eq!(
            activation.removed_permissions,
            BTreeSet::from([Capability::ProposeEdits])
        );
        let again = snapshot(&["up"], BOTH, "two");
        let generation = waiting(offer(&mut catalog, source, again, Trigger::Auto));
        let ticket = catalog.confirm(&id(), generation).unwrap();
        let activation = catalog.activate(&ticket).unwrap();
        assert_eq!(activation.discard_source, Some(source));
        // The folder keeps reloading under the same source afterwards.
        let next = snapshot(&["up"], BOTH, "three");
        probe(offer(&mut catalog, source, next, Trigger::Auto));
    }

    #[test]
    fn failures_keep_the_version_in_use_and_are_not_retried_automatically() {
        let (_dir, mut catalog, source) = connected();
        let good = snapshot(&["up"], BOTH, "one");
        let broken = snapshot(&["up"], BOTH, "broken");
        let ticket = probe(offer(&mut catalog, source, broken.clone(), Trigger::Auto));
        assert!(catalog.fail(&ticket, Failure::Probe(HostError::Timeout)));
        assert_eq!(catalog.lease(&id()).unwrap().digest(), good.digest);
        assert!(matches!(
            offer(&mut catalog, source, broken.clone(), Trigger::Auto),
            Offer::Unchanged
        ));
        waiting(offer(&mut catalog, source, broken, Trigger::Manual));
        assert!(matches!(
            offer(&mut catalog, source, good, Trigger::Auto),
            Offer::Unchanged
        ));
        assert!(matches!(
            catalog.get(&id()).unwrap().status(),
            Status::Active
        ));
    }

    #[test]
    fn superseded_and_closed_checks_resolve_nothing() {
        let (_dir, mut catalog, source) = connected();
        let two = snapshot(&["up"], BOTH, "two");
        let early = probe(offer(&mut catalog, source, two, Trigger::Auto));
        let three = snapshot(&["up"], BOTH, "three");
        let late = probe(offer(&mut catalog, source, three, Trigger::Auto));
        assert!(early.cancel.is_cancelled());
        assert_eq!(catalog.activate(&early), Err(CatalogError::Stale));
        assert!(!catalog.fail(&early, Failure::Probe(HostError::Cancelled)));

        assert_eq!(catalog.set_enabled(&id(), false), Ok(Some(source)));
        assert!(late.cancel.is_cancelled());
        assert_eq!(catalog.activate(&late), Err(CatalogError::Stale));
        let four = snapshot(&["up"], BOTH, "four");
        assert!(matches!(
            offer(&mut catalog, source, four, Trigger::Auto),
            Offer::Ignored
        ));
        assert_eq!(catalog.lease(&id()).unwrap_err(), CatalogError::Disabled);
    }

    #[test]
    fn an_update_renews_the_source_and_stays_disabled() {
        let mut catalog = Catalog::default();
        catalog
            .restore(snapshot(&["up"], BOTH, "one"), true)
            .unwrap();
        let lease = catalog.lease(&id()).unwrap();
        catalog.revoke(&id());
        assert!(!catalog.is_current(&lease));
        catalog.set_enabled(&id(), false).unwrap();
        let ticket = catalog.install(snapshot(&["up"], BOTH, "two")).unwrap();
        let activation = catalog.activate(&ticket).unwrap();
        assert_eq!(activation.discard_source, Some(lease.source()));
        let entry = catalog.get(&id()).unwrap();
        assert!(!entry.enabled());
        assert_ne!(entry.source_id(), lease.source());
    }

    #[test]
    fn the_watcher_cannot_activate_contents_that_were_put_to_the_user() {
        let (_dir, mut catalog, source) = connected();
        let good = snapshot(&["up"], BOTH, "one");
        let held = snapshot(&["up"], BOTH, "two");
        waiting(offer(&mut catalog, source, held.clone(), Trigger::Manual));
        offer(&mut catalog, source, good.clone(), Trigger::Auto);
        let generation = waiting(offer(&mut catalog, source, held.clone(), Trigger::Auto));
        catalog.reject(&id(), generation);
        for next in [held.clone(), good, held.clone()] {
            assert!(matches!(
                offer(&mut catalog, source, next, Trigger::Auto),
                Offer::Unchanged
            ));
            assert!(catalog.get(&id()).unwrap().candidate().is_none());
        }
        let generation = waiting(offer(&mut catalog, source, held.clone(), Trigger::Manual));
        let ticket = catalog.confirm(&id(), generation).unwrap();
        // A confirmed check that fails does not turn into an unattended one.
        assert!(catalog.fail(&ticket, Failure::Probe(HostError::Timeout)));
        let broken = Err(Arc::new(DevelopmentError::Unsafe { file: "main.js" }));
        catalog.offer(&id(), source, broken, Trigger::Auto).unwrap();
        waiting(offer(&mut catalog, source, held, Trigger::Auto));
    }

    #[test]
    fn a_manual_reload_asks_about_contents_already_being_checked_unasked() {
        let (_dir, mut catalog, source) = connected();
        let next = snapshot(&["up"], BOTH, "two");
        let ticket = probe(offer(&mut catalog, source, next.clone(), Trigger::Auto));
        waiting(offer(&mut catalog, source, next, Trigger::Manual));
        assert!(ticket.cancel.is_cancelled());
        assert_eq!(catalog.activate(&ticket), Err(CatalogError::Stale));
    }

    #[test]
    fn a_new_install_replaced_during_its_check_records_the_version_in_use() {
        let mut catalog = Catalog::default();
        let first = catalog.install(snapshot(&["up"], BOTH, "one")).unwrap();
        let next = snapshot(&["up"], BOTH, "two");
        let second = catalog.install(next.clone()).unwrap();
        assert_eq!(catalog.activate(&first), Err(CatalogError::Stale));
        assert_eq!(catalog.activate(&second), Ok(Activation::default()));
        assert!(matches!(
            catalog.get(&id()).unwrap().source(),
            Source::Installed { digest } if *digest == next.digest
        ));
    }

    #[test]
    fn a_resumed_folder_stays_disabled_until_its_check_and_keeps_no_grants() {
        let (_dir, mut catalog, source) = connected();
        catalog.set_enabled(&id(), false).unwrap();
        let same = snapshot(&["up"], BOTH, "one");
        let ticket = probe(catalog.resume(&id(), source, same).unwrap());
        assert_eq!(catalog.lease(&id()).unwrap_err(), CatalogError::Disabled);
        assert_eq!(catalog.activate(&ticket), Ok(Activation::default()));
        assert!(!catalog.get(&id()).unwrap().enabled());

        let next = snapshot(&["up"], BOTH, "two");
        let generation = waiting(catalog.resume(&id(), source, next.clone()).unwrap());
        assert!(!catalog.get(&id()).unwrap().enabled());
        let ticket = catalog.confirm(&id(), generation).unwrap();
        let activation = catalog.activate(&ticket).unwrap();
        assert_eq!(activation.discard_source, Some(source));
        catalog.set_enabled(&id(), true).unwrap();
        assert_eq!(catalog.lease(&id()).unwrap().digest(), next.digest);
    }

    #[test]
    fn a_new_tool_that_fails_its_check_is_not_registered() {
        let mut catalog = Catalog::default();
        let ticket = catalog.install(snapshot(&["up"], BOTH, "one")).unwrap();
        assert!(catalog.fail(&ticket, Failure::Probe(HostError::Timeout)));
        assert!(catalog.get(&id()).is_none());
    }
}
