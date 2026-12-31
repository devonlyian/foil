//! A tool folder the user opened for development, read without following links.
//!
//! Only the four package files are ever opened, each relative to the directory handle held since
//! the folder was opened. Nothing here watches or runs a tool. Every call does file I/O, so keep it
//! off the UI thread.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt, OpenOptionsSyncExt};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, Metadata, OpenOptions};
use foil_registry::packs::tools::{PackageError, ToolPackage};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::Revision;

#[cfg(test)]
mod tests;

const MANIFEST: &str = "foil-extension.json";
const MAIN: &str = "main.js";
const L10N: &str = "l10n";
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DevelopmentError {
    #[error("The extension folder was moved, replaced or removed. Open it again.")]
    RootChanged,
    #[error("{file} must be an ordinary file or folder, not a link or a special file.")]
    Unsafe { file: &'static str },
    #[error("{file} cannot be read: {kind}")]
    Io {
        file: &'static str,
        kind: io::ErrorKind,
    },
    #[error(transparent)]
    Package(#[from] PackageError),
}

/// The validated contents of the folder at one moment.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub package: Arc<ToolPackage>,
    /// Covers the path, length and bytes of every package file.
    pub digest: Revision,
}

/// An opened folder. Its identity is the canonical path together with the directory behind it, so
/// another directory put at the same path is not the same folder.
#[derive(Debug)]
pub struct Development {
    path: PathBuf,
    root: Dir,
    source: Uuid,
}

impl Development {
    /// Opens a folder the user picked. The folder itself must not be a link.
    pub fn open(root: &Path) -> Result<Self, DevelopmentError> {
        let fail = |error: io::Error| DevelopmentError::Io {
            file: ".",
            kind: error.kind(),
        };
        if root.symlink_metadata().map_err(fail)?.is_symlink() {
            return Err(DevelopmentError::Unsafe { file: "." });
        }
        let path = root.canonicalize().map_err(fail)?;
        let root = open_root(&path)?;
        let development = Self {
            path,
            root,
            source: Uuid::new_v4(),
        };
        development.identity()?;
        Ok(development)
    }

    /// The canonical path of the folder.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Unique to this opening of the folder.
    pub fn source(&self) -> Uuid {
        self.source
    }

    /// Fails unless the path still leads to the directory that was opened.
    pub fn identity(&self) -> Result<(), DevelopmentError> {
        let identity = |dir: &Dir| dir.dir_metadata().map(|meta| (meta.dev(), meta.ino()));
        let same = self.path.canonicalize().is_ok_and(|path| path == self.path)
            && open_root(&self.path).is_ok_and(|current| {
                matches!(
                    (identity(&current), identity(&self.root)),
                    (Ok(current), Ok(held)) if current == held
                )
            });
        if same {
            Ok(())
        } else {
            Err(DevelopmentError::RootChanged)
        }
    }

    /// Reads and validates the package files. Files being written may be caught half done, so
    /// accept a change only after two snapshots agree.
    pub fn snapshot(&self) -> Result<Snapshot, DevelopmentError> {
        self.identity()?;
        let files = self.read();
        // A replaced folder explains any read error, so report it first.
        self.identity()?;
        let files = files?;
        let mut hash = Sha256::new();
        for (name, bytes) in &files {
            hash.update(name.as_bytes());
            hash.update([0]);
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        }
        Ok(Snapshot {
            package: Arc::new(ToolPackage::from_files(files)?),
            digest: Revision(hash.finalize().into()),
        })
    }

    /// The files that exist, keyed and therefore ordered by package path. A missing required file
    /// is left for package validation to report.
    fn read(&self) -> Result<BTreeMap<String, Vec<u8>>, DevelopmentError> {
        let mut files = BTreeMap::new();
        let mut add = |dir: &Dir, name: &str, file: &'static str, limit: u64| {
            if let Some(bytes) = read_file(dir, name, file, limit)? {
                files.insert(file.to_owned(), bytes);
            }
            Ok::<_, DevelopmentError>(())
        };
        add(&self.root, MANIFEST, MANIFEST, MAX_MANIFEST_BYTES)?;
        add(&self.root, MAIN, MAIN, MAX_FILE_BYTES)?;
        if let Some(l10n) = self.l10n()? {
            add(&l10n, "en.json", "l10n/en.json", MAX_FILE_BYTES)?;
            add(&l10n, "ko.json", "l10n/ko.json", MAX_FILE_BYTES)?;
        }
        Ok(files)
    }

    fn l10n(&self) -> Result<Option<Dir>, DevelopmentError> {
        let fail = |error: io::Error| DevelopmentError::Io {
            file: L10N,
            kind: error.kind(),
        };
        match self.root.open_dir_nofollow(L10N) {
            Ok(dir) if is_reparse_point(&dir.dir_metadata().map_err(fail)?) => {
                Err(DevelopmentError::Unsafe { file: L10N })
            }
            Ok(dir) => Ok(Some(dir)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => match self.root.symlink_metadata(L10N) {
                Ok(meta) if !meta.is_dir() => Err(DevelopmentError::Unsafe { file: L10N }),
                _ => Err(fail(error)),
            },
        }
    }
}

fn open_root(path: &Path) -> Result<Dir, DevelopmentError> {
    let fail = |error: io::Error| DevelopmentError::Io {
        file: ".",
        kind: error.kind(),
    };
    // Checked by name first so that a link is never opened as the root.
    if !path.symlink_metadata().map_err(fail)?.is_dir() {
        return Err(DevelopmentError::Unsafe { file: "." });
    }
    let root = Dir::open_ambient_dir(path, ambient_authority()).map_err(fail)?;
    if is_reparse_point(&root.dir_metadata().map_err(fail)?) {
        return Err(DevelopmentError::Unsafe { file: "." });
    }
    Ok(root)
}

/// Reads at most one byte past `limit`, which is enough for package validation to reject the file.
fn read_file(
    dir: &Dir,
    name: &str,
    file: &'static str,
    limit: u64,
) -> Result<Option<Vec<u8>>, DevelopmentError> {
    let fail = |error: io::Error| DevelopmentError::Io {
        file,
        kind: error.kind(),
    };
    let mut options = OpenOptions::new();
    // Non-blocking, so that opening a named pipe returns instead of waiting for a writer.
    options.read(true).follow(FollowSymlinks::No).nonblock(true);
    let handle = match dir.open_with(name, &options) {
        Ok(handle) => handle,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(match dir.symlink_metadata(name) {
                Ok(meta) if !meta.is_file() => DevelopmentError::Unsafe { file },
                _ => fail(error),
            });
        }
    };
    // Judged by the open handle, not by the name, which may since point elsewhere.
    let meta = handle.metadata().map_err(fail)?;
    if !meta.is_file() || meta.nlink() != 1 || is_reparse_point(&meta) {
        return Err(DevelopmentError::Unsafe { file });
    }
    let mut bytes = Vec::new();
    handle
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(fail)?;
    Ok(Some(bytes))
}

#[cfg(windows)]
fn is_reparse_point(meta: &Metadata) -> bool {
    use cap_fs_ext::OsMetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Elsewhere the only links are symbolic links, which are never followed.
#[cfg(not(windows))]
fn is_reparse_point(_: &Metadata) -> bool {
    false
}
