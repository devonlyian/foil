//! Single-writer Live Set bundles. All filesystem operations run on a document worker.
use super::{MAX_PROJECT_BYTES, parent_dir};
use crate::session::live::*;
use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt, OpenOptionsSyncExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;
mod codec;
mod copies;
pub use copies::StagedMedia;
#[cfg(test)]
mod tests;

pub const EXTENSION: &str = "foil-live";
const LOCK: &str = ".foil-live.lock";
#[derive(Debug, thiserror::Error)]
pub enum LiveStorageError {
    #[error("Invalid or unsupported Live Set or media file")]
    Invalid,
    #[error("Operation cancelled")]
    Cancelled,
    #[error("Read-only Live Set. Use Save As.")]
    ReadOnly,
    #[error("File changed or destination occupied. Reopen or use Save As.")]
    Conflict,
    #[error("File published but durability could not be confirmed: {0}. Reopen or use Save As.")]
    Unconfirmed(io::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Model(#[from] LiveError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}
use LiveStorageError::{Conflict, Invalid, ReadOnly};

#[derive(Debug)]
pub struct LiveFile {
    path: PathBuf,
    root: Dir,
    lock: Option<File>,
    id: Uuid,
    digest: [u8; 32],
    saved_revision: u64,
}

pub struct Recovery {
    pub draft: LiveSet,
    pub matches_base: bool,
}

fn safe_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !stem.is_empty()
        && !name.ends_with([' ', '.'])
        && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        && !name.chars().any(char::is_control)
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|s| {
                matches!(
                    s,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        })
}
fn read_bytes(root: &Dir, name: &str, max: u64) -> Result<Vec<u8>, LiveStorageError> {
    let mut opts = OpenOptions::new();
    opts.read(true).follow(FollowSymlinks::No).nonblock(true);
    let file = root.open_with(name, &opts)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > max {
        return Err(Invalid);
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(Invalid);
    }
    Ok(bytes)
}
fn lock(root: &Dir) -> Result<Option<File>, LiveStorageError> {
    let mut opts = OpenOptions::new();
    opts.create(true)
        .read(true)
        .write(true)
        .follow(FollowSymlinks::No)
        .nonblock(true);
    let file = match root.open_with(LOCK, &opts) {
        Ok(f) => f.into_std(),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e.into()),
    };
    if !file.metadata()?.is_file() {
        return Err(Invalid);
    }
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}
impl LiveFile {
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn is_read_only(&self) -> bool {
        self.lock.is_none()
    }
    fn filename(&self) -> Result<&str, LiveStorageError> {
        self.path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(Invalid)
    }
    fn recovery_name(&self) -> Result<String, LiveStorageError> {
        Ok(format!("{}-recovery", self.filename()?))
    }
    pub fn open(path: &Path) -> Result<(Self, LiveSet), LiveStorageError> {
        let filename = path.file_name().and_then(|s| s.to_str()).ok_or(Invalid)?;
        if !safe_name(filename)
            || !path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case(EXTENSION))
        {
            return Err(Invalid);
        }
        let dir = fs::canonicalize(parent_dir(path))?;
        let root = Dir::open_ambient_dir(&dir, ambient_authority())?;
        let lock = lock(&root)?;
        Self::load(dir.join(filename), root, lock)
    }

    /// Keep the writer lease and the original digest valid until the user accepts the candidate.
    pub fn reopen(&self) -> Result<(Self, LiveSet), LiveStorageError> {
        let Some(lock) = &self.lock else {
            return Self::open(&self.path);
        };
        Self::load(
            self.path.clone(),
            self.root.try_clone()?,
            Some(lock.try_clone()?),
        )
    }

    fn load(
        path: PathBuf,
        root: Dir,
        lock: Option<File>,
    ) -> Result<(Self, LiveSet), LiveStorageError> {
        let filename = path.file_name().and_then(|s| s.to_str()).ok_or(Invalid)?;
        let bytes = read_bytes(&root, filename, MAX_PROJECT_BYTES)?;
        let mut set = codec::decode(&bytes)?;
        set.set_read_only(lock.is_none());
        Ok((
            Self {
                path,
                root,
                lock,
                id: set.id(),
                digest: Sha256::digest(bytes).into(),
                saved_revision: set.revision(),
            },
            set,
        ))
    }
    pub fn create(chosen: &Path, set: &LiveSet) -> Result<Self, LiveStorageError> {
        if !set.songs().is_empty() {
            return Err(Invalid);
        }
        Self::new_bundle(chosen, set, None)
    }
    pub fn save_as(&self, chosen: &Path, set: &LiveSet) -> Result<Self, LiveStorageError> {
        if set.id() != self.id {
            return Err(Invalid);
        }
        Self::new_bundle(chosen, set, Some(self))
    }
    pub fn writable_copy(&self, set: &LiveSet) -> Result<LiveSet, LiveStorageError> {
        if self.is_read_only() || self.id != set.id() {
            return Err(ReadOnly);
        }
        let mut copy = set.clone();
        copy.set_read_only(false);
        Ok(copy)
    }
    fn new_bundle(
        chosen: &Path,
        set: &LiveSet,
        source: Option<&Self>,
    ) -> Result<Self, LiveStorageError> {
        let name = if chosen
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case(EXTENSION))
        {
            chosen.file_stem()
        } else {
            chosen.file_name()
        }
        .and_then(|s| s.to_str())
        .filter(|s| safe_name(s))
        .ok_or(Invalid)?;
        let bytes = codec::encode(set)?;
        let dir = chosen.with_file_name(name);
        match fs::create_dir(&dir) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(Conflict),
            Err(e) => return Err(e.into()),
        }
        let dir = fs::canonicalize(dir)?;
        let root = Dir::open_ambient_dir(&dir, ambient_authority())?;
        let lock = Some(lock(&root)?.ok_or(ReadOnly)?);
        root.create_dir("media")?;
        let target = Self {
            path: dir.join(format!("{name}.{EXTENSION}")),
            root,
            lock,
            id: set.id(),
            digest: Sha256::digest(&bytes).into(),
            saved_revision: set.revision(),
        };
        if let Some(source) = source {
            for media in set.media() {
                source.copy_media(&target, media.digest(), media.kind())?;
            }
        }
        target.publish(target.filename()?, &[], &bytes, true)?;
        super::sync_directory(parent_dir(&dir)).map_err(LiveStorageError::Unconfirmed)?;
        Ok(target)
    }
    fn check_base(&self) -> Result<(), LiveStorageError> {
        if self.is_read_only() {
            return Err(ReadOnly);
        }
        let bytes = read_bytes(&self.root, self.filename()?, MAX_PROJECT_BYTES)?;
        if <[u8; 32]>::from(Sha256::digest(bytes)) != self.digest {
            return Err(Conflict);
        }
        Ok(())
    }
    fn sync(&self) -> io::Result<()> {
        #[cfg(unix)]
        self.root.try_clone()?.into_std_file().sync_all()?;
        Ok(())
    }
    fn publish(
        &self,
        name: &str,
        header: &[u8],
        bytes: &[u8],
        new: bool,
    ) -> Result<(), LiveStorageError> {
        if bytes.len() as u64 > MAX_PROJECT_BYTES {
            return Err(Invalid);
        }
        let temp = format!(".{}.tmp", Uuid::new_v4());
        let mut file = self
            .root
            .open_with(&temp, OpenOptions::new().write(true).create_new(true))?;
        let result = (|| -> Result<(), LiveStorageError> {
            file.write_all(header)?;
            file.write_all(bytes)?;
            file.flush()?;
            file.sync_all()?;
            drop(file);
            if new {
                self.root.hard_link(&temp, &self.root, name)?;
                self.root
                    .remove_file(&temp)
                    .map_err(LiveStorageError::Unconfirmed)?;
            } else {
                self.check_base()?;
                self.root.rename(&temp, &self.root, name)?;
            }
            self.sync().map_err(LiveStorageError::Unconfirmed)
        })();
        if result.is_err() && !matches!(result, Err(LiveStorageError::Unconfirmed(_))) {
            self.root.remove_file(&temp)?;
        }
        result
    }
    pub fn save(&mut self, set: &LiveSet) -> Result<(), LiveStorageError> {
        self.check_base()?;
        if set.id() != self.id || set.revision() < self.saved_revision {
            return Err(Conflict);
        }
        let bytes = codec::encode(set)?;
        self.publish(self.filename()?, &[], &bytes, false)?;
        self.digest = Sha256::digest(bytes).into();
        self.saved_revision = set.revision();
        self.discard_recovery()
    }
    pub fn save_recovery(&self, set: &LiveSet) -> Result<(), LiveStorageError> {
        self.check_base()?;
        if set.id() != self.id {
            return Err(Conflict);
        }
        if set.revision() <= self.saved_revision {
            return Ok(());
        }
        let mut header = [0; 48];
        header[..32].copy_from_slice(&self.digest);
        header[32..].copy_from_slice(self.id.as_bytes());
        self.publish(&self.recovery_name()?, &header, &codec::encode(set)?, false)
    }
    pub fn recovery(&self) -> Result<Option<Recovery>, LiveStorageError> {
        let bytes = match read_bytes(&self.root, &self.recovery_name()?, MAX_PROJECT_BYTES + 48) {
            Err(LiveStorageError::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        if bytes.get(32..48) != Some(self.id.as_bytes().as_slice()) {
            return Err(Invalid);
        }
        let mut draft = codec::decode(&bytes[48..])?;
        if draft.id() != self.id {
            return Err(Invalid);
        }
        let matches_base = bytes[..32] == self.digest;
        draft.set_read_only(!matches_base || self.is_read_only());
        Ok(Some(Recovery {
            draft,
            matches_base,
        }))
    }
    pub fn discard_recovery(&self) -> Result<(), LiveStorageError> {
        if self.is_read_only() {
            return Err(ReadOnly);
        }
        match self.root.remove_file(self.recovery_name()?) {
            Ok(()) => Ok(self.sync()?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}
