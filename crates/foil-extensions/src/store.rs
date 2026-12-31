//! Installed tool records, one `<id>.json` per tool, and the digests the user confirmed for them.
//!
//! Nothing here runs a tool. Every call does file I/O, so keep it off the UI thread.

use std::collections::BTreeSet;
use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use foil_registry::packs::tools::ToolId;
use tempfile::NamedTempFile;

use crate::Revision;

mod record;
#[cfg(test)]
mod tests;
mod trust;

pub use record::{Chord, RecordError, ToolRecord};

use record::{MAX_RECORD_BYTES, RecordFile};
use trust::TrustFile;

pub const MAX_TOOLS: usize = 64;

const SUFFIX: &str = ".json";
const LOCK: &str = ".lock";

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("Another Foil window is managing extensions, so they are read-only here.")]
    Busy,
    #[error("The extension changed on disk. Reload and try again.")]
    Changed,
    #[error("A language or theme pack already uses this ID.")]
    Collision,
    #[error("Foil holds at most 64 extensions. Remove one first.")]
    TooMany,
    #[error(transparent)]
    Record(#[from] RecordError),
    #[error("The list of confirmed extensions cannot be read or is damaged.")]
    Trust,
    #[error("The extension could not be saved: {0}")]
    Io(#[from] io::Error),
}

/// Whether the record still holds the package the user confirmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trust {
    Confirmed,
    /// The package differs from the confirmed one. Do not run it before the user confirms it.
    Unconfirmed,
    /// The trust file is damaged or not configured, or still lists a replaced digest that could
    /// not be struck from it. Nothing may run unattended.
    Unavailable,
}

#[derive(Clone, Debug)]
pub struct StoredTool {
    /// From the file name, so a damaged record can still be removed.
    pub id: ToolId,
    /// Of the record file as read.
    pub revision: Revision,
    pub record: Result<ToolRecord, RecordError>,
    pub trust: Trust,
}

/// A record as data only, for safe mode: the package is neither decoded nor validated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryEntry {
    pub id: ToolId,
    pub revision: Revision,
    /// `None` if the record is damaged, so it can only be removed.
    pub enabled: Option<bool>,
}

/// The tool folder. The first change (or [`ToolStore::lock`]) makes this value the only writer
/// among all processes until it is dropped.
#[derive(Debug)]
pub struct ToolStore {
    dir: PathBuf,
    trust: Option<PathBuf>,
    writer: Mutex<Option<File>>,
    /// Replaced or removed digests that could not be struck from the trust file.
    superseded: Mutex<Vec<(ToolId, Revision)>>,
}

impl ToolStore {
    /// `dir` is the `tools` folder inside the resource pack folder; packs beside it share the
    /// ID namespace.
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            trust: None,
            writer: Mutex::new(None),
            superseded: Mutex::new(Vec::new()),
        }
    }

    /// Sets `extension-trust.json`. Without it nothing can be published or is trusted.
    pub fn with_trust(mut self, path: PathBuf) -> Self {
        self.trust = Some(path);
        self
    }

    /// Becomes the single writer without waiting, or returns [`StoreError::Busy`].
    pub fn lock(&self) -> Result<(), StoreError> {
        self.writer().map(drop)
    }

    /// Whether a tool, damaged or not, uses `id`. A resource pack must not be installed over one.
    pub fn contains(&self, id: &str) -> io::Result<bool> {
        match id.parse::<ToolId>() {
            Ok(id) => exists(&self.path(&id)),
            Err(_) => Ok(false),
        }
    }

    /// Reads and validates every record, sorted by ID.
    ///
    /// The writer also finishes what an interrupted change left in the trust file: it keeps only
    /// the digest that matches the record on disk and forgets tools that have no record. A tool
    /// whose entry is left unsettled is [`Trust::Unavailable`].
    pub fn list(&self) -> Result<Vec<StoredTool>, StoreError> {
        // Held throughout, so a publish by this store is never seen, or settled, halfway.
        let writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let ids = self.ids()?;
        let mut trust = self.trust.as_deref().and_then(TrustFile::read);
        if writer.is_some()
            && let Some(settled) = &mut trust
            && self.settle(&ids, settled)
            && self.write_trust(settled).is_err()
        {
            trust = self.trust.as_deref().and_then(TrustFile::read);
        }
        let superseded = self.superseded();
        Ok(ids
            .into_iter()
            .enumerate()
            .filter_map(|(index, id)| {
                let bytes = read_record(&self.path(&id))?;
                let record = if index < MAX_TOOLS {
                    ToolRecord::decode(&id, &bytes)
                } else {
                    Err(RecordError::TooMany)
                };
                let trust = match trust.as_ref().map(|trust| trust.tools.get(&id)) {
                    None => Trust::Unavailable,
                    Some(Some(digests)) if digests.len() > 1 => Trust::Unavailable,
                    Some(digests) => match (digests.map(Vec::as_slice), &record) {
                        (Some(&[digest]), Ok(record))
                            if digest == record.digest()
                                && !superseded.contains(&(id.clone(), digest)) =>
                        {
                            Trust::Confirmed
                        }
                        _ => Trust::Unconfirmed,
                    },
                };
                Some(StoredTool {
                    revision: Revision::of(&bytes),
                    id,
                    record,
                    trust,
                })
            })
            .collect())
    }

    /// Drops what no record on disk backs up. Returns whether anything changed.
    fn settle(&self, ids: &BTreeSet<ToolId>, trust: &mut TrustFile) -> bool {
        let superseded = self.superseded();
        let mut changed = false;
        trust.tools.retain(|id, digests| {
            let before = digests.len();
            if !ids.contains(id) {
                digests.clear();
            } else if before > 1 {
                // Left by a publish that did not finish.
                let current = read_record(&self.path(id))
                    .and_then(|bytes| RecordFile::parse(id, &bytes).ok())
                    .map(|file| file.digest);
                digests.retain(|digest| {
                    Some(*digest) == current && !superseded.contains(&(id.clone(), *digest))
                });
            }
            changed |= digests.len() != before;
            !digests.is_empty()
        });
        changed
    }

    /// Lists records for removal or disabling without reading any package.
    pub fn recovery_list(&self) -> Result<Vec<RecoveryEntry>, StoreError> {
        let _writer = self.writer()?;
        Ok(self
            .ids()?
            .into_iter()
            .filter_map(|id| {
                let bytes = read_record(&self.path(&id))?;
                Some(RecoveryEntry {
                    revision: Revision::of(&bytes),
                    enabled: RecordFile::parse(&id, &bytes).ok().map(|file| file.enabled),
                    id,
                })
            })
            .collect())
    }

    /// Saves a record the user confirmed and trusts its digest. `expected` is the revision being
    /// replaced, or `None` for a new tool. On failure the previous record remains, and so does its
    /// trust; an error restoring the trust file is returned in place of the one that caused it.
    pub fn publish(
        &self,
        record: &ToolRecord,
        expected: Option<Revision>,
    ) -> Result<Revision, StoreError> {
        let _writer = self.writer()?;
        let id = record.id();
        let pack_dir = self.dir.parent().ok_or(StoreError::Collision)?;
        // Held until the record is in place, so a resource pack cannot take the ID meanwhile.
        let _packs = foil_registry::packs::lock_package_dir(pack_dir)?;
        if exists(&pack_dir.join(format!("{id}.foil-ext")))? {
            return Err(StoreError::Collision);
        }
        let path = self.path(id);
        let current = read_record(&path);
        if current.as_deref().map(Revision::of) != expected {
            return Err(StoreError::Changed);
        }
        if current.is_none() && self.ids()?.len() >= MAX_TOOLS {
            return Err(StoreError::TooMany);
        }
        let bytes = record.encode()?;
        let staged = crate::stage(&path, &bytes)?;

        // Trust both digests while the record is swapped, so a crash on either side of the
        // swap leaves the record that is on disk confirmed.
        let mut trust = self.read_trust()?;
        // Only the digest of the record on disk is carried over, or restored on failure.
        let prior = current
            .and_then(|bytes| RecordFile::parse(id, &bytes).ok())
            .map(|file| file.digest)
            .filter(|digest| trust.confirms(id, *digest));
        let old = prior.filter(|old| *old != record.digest());
        trust.tools.insert(
            id.clone(),
            old.into_iter().chain([record.digest()]).collect(),
        );
        self.write_trust(&trust)?;

        if let Err(error) = persist(staged, &path) {
            match prior {
                Some(digest) => trust.tools.insert(id.clone(), vec![digest]),
                None => trust.tools.remove(id),
            };
            // The old record stays among the trusted digests even if this fails.
            self.write_trust(&trust)?;
            return Err(error.into());
        }
        self.superseded()
            .retain(|entry| *entry != (id.clone(), record.digest()));
        if let Some(old) = old {
            trust.tools.insert(id.clone(), vec![record.digest()]);
            // The publish is already committed, so a failure here only leaves the old digest on
            // disk. It is distrusted from here on, and [`ToolStore::list`] retires it.
            if self.write_trust(&trust).is_err() {
                self.superseded().push((id.clone(), old));
            }
        }
        Ok(Revision::of(&bytes))
    }

    /// Turns a tool off without validating its package or changing what is trusted.
    pub fn disable(&self, id: &ToolId, expected: Revision) -> Result<Revision, StoreError> {
        let _writer = self.writer()?;
        let path = self.path(id);
        let current = read_record(&path)
            .filter(|bytes| Revision::of(bytes) == expected)
            .ok_or(StoreError::Changed)?;
        let mut file = RecordFile::parse(id, &current)?;
        file.enabled = false;
        let bytes = file.encode()?;
        persist(crate::stage(&path, &bytes)?, &path)?;
        Ok(Revision::of(&bytes))
    }

    /// Deletes the record and forgets its trust. Permission rules are not touched.
    pub fn remove(&self, id: &ToolId, expected: Revision) -> Result<(), StoreError> {
        let _writer = self.writer()?;
        let path = self.path(id);
        let current = read_record(&path)
            .filter(|bytes| Revision::of(bytes) == expected)
            .ok_or(StoreError::Changed)?;
        // A damaged trust file is left alone and must not keep a tool installed. Publishing a
        // new record never carries over digests trusted before the removal. A readable one is
        // updated first, so a tool is never gone while its trust remains; an entry that stays
        // behind in an unreadable one is forgotten by the next [`ToolStore::list`].
        match self.read_trust() {
            Ok(mut trust) => {
                if trust.tools.remove(id).is_some() {
                    self.write_trust(&trust)?;
                }
            }
            Err(_) => {
                if let Ok(file) = RecordFile::parse(id, &current) {
                    self.superseded().push((id.clone(), file.digest));
                }
            }
        }
        fs::remove_file(path)?;
        Ok(())
    }

    fn writer(&self) -> Result<MutexGuard<'_, Option<File>>, StoreError> {
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        if writer.is_none() {
            fs::create_dir_all(&self.dir)?;
            let file = File::options()
                .write(true)
                .create(true)
                .truncate(false)
                .open(self.dir.join(LOCK))?;
            file.try_lock().map_err(|error| match error {
                TryLockError::WouldBlock => StoreError::Busy,
                TryLockError::Error(error) => StoreError::Io(error),
            })?;
            *writer = Some(file);
        }
        Ok(writer)
    }

    fn path(&self, id: &ToolId) -> PathBuf {
        self.dir.join(format!("{id}{SUFFIX}"))
    }

    fn ids(&self) -> io::Result<BTreeSet<ToolId>> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
            Err(error) => return Err(error),
        };
        let mut ids = BTreeSet::new();
        for entry in entries {
            let entry = entry?;
            if let Some(id) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.strip_suffix(SUFFIX))
                .and_then(|name| name.parse().ok())
                && !entry.file_type()?.is_dir()
            {
                ids.insert(id);
            }
        }
        Ok(ids)
    }

    fn read_trust(&self) -> Result<TrustFile, StoreError> {
        let path = self.trust.as_deref().ok_or(StoreError::Trust)?;
        let mut trust = TrustFile::read(path).ok_or(StoreError::Trust)?;
        for (id, digest) in self.superseded().iter() {
            if let Some(digests) = trust.tools.get_mut(id) {
                digests.retain(|trusted| trusted != digest);
            }
        }
        trust.tools.retain(|_, digests| !digests.is_empty());
        Ok(trust)
    }

    fn superseded(&self) -> MutexGuard<'_, Vec<(ToolId, Revision)>> {
        self.superseded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn write_trust(&self, trust: &TrustFile) -> Result<(), StoreError> {
        let path = self.trust.as_deref().ok_or(StoreError::Trust)?;
        let bytes = trust.encode().ok_or(StoreError::Trust)?;
        persist(crate::stage(path, &bytes)?, path)?;
        Ok(())
    }
}

fn exists(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// `None` if there is no record. A link, special or unreadable file reads as empty, and an
/// oversized one stops just past the limit: all are damaged, yet keep a revision so they can be
/// removed.
fn read_record(path: &Path) -> Option<Vec<u8>> {
    match crate::read_prefix(path, MAX_RECORD_BYTES) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(_) => Some(Vec::new()),
    }
}

/// Atomically replaces `path`, leaving a read-only file as it is.
fn persist(staged: NamedTempFile, path: &Path) -> io::Result<()> {
    if path
        .metadata()
        .is_ok_and(|meta| meta.permissions().readonly())
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    staged.persist(path).map_err(|error| error.error)?;
    Ok(())
}
