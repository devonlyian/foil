use std::{
    ffi::OsString,
    fs::{self, File, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use foil_project::session::storage::remove_recovery;

const RECORD_EXTENSION: &str = "export";
/// A record is written under this extension and renamed once it is locked. Only a crash in
/// between leaves one behind, and then the export had not created its file yet.
pub(super) const WRITING_EXTENSION: &str = "new";
/// A writing record exists unlocked for the instant between its creation and its lock, so a
/// sweep removes one only once it is older than any writer could still be in that instant.
pub(super) const WRITING_STALE_AFTER: Duration = Duration::from_secs(60);

/// Records the unfinished file or folder of each running export, so a later launch can remove
/// what a killed process left beside the user's destination.
///
/// A running export keeps its record locked. The operating system releases the lock when the
/// process ends, however it ends, so a record that can be locked belongs to no running export.
#[derive(Clone, Debug)]
pub struct ExportJournal {
    dir: PathBuf,
}

/// An unfinished export a sweep could not remove.
#[derive(Debug)]
pub struct LeftoverExport {
    pub path: PathBuf,
    pub error: io::Error,
}

impl ExportJournal {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Locks a record of `temp` before the export creates it.
    pub(super) fn record(&self, temp: &Path, id: &str) -> io::Result<Record> {
        fs::create_dir_all(&self.dir)?;
        let writing = self.dir.join(format!("{id}.{WRITING_EXTENSION}"));
        let mut file = File::create_new(&writing)?;
        let locked = file
            .try_lock()
            .map_err(io::Error::from)
            .and_then(|()| file.write_all(&path_bytes(temp)))
            .and_then(|()| file.sync_all())
            .and_then(|()| {
                let path = self.dir.join(format!("{id}.{RECORD_EXTENSION}"));
                fs::rename(&writing, &path).map(|()| path)
            });
        match locked {
            Ok(path) => Ok(Record {
                path,
                file: Some(file),
            }),
            Err(error) => {
                drop(file);
                Err(match remove_recovery(&writing) {
                    Ok(()) => error,
                    Err(cleanup) => io::Error::new(
                        error.kind(),
                        format!("{error}; could not remove {}: {cleanup}", writing.display()),
                    ),
                })
            }
        }
    }

    /// Removes the unfinished files of exports whose process has ended, and their records.
    /// Records still locked by a running export are left alone.
    pub fn sweep(&self) -> Vec<LeftoverExport> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
            Err(error) => {
                return vec![LeftoverExport {
                    path: self.dir.clone(),
                    error,
                }];
            }
        };
        let mut leftovers = Vec::new();
        for entry in entries {
            let record = match entry {
                Ok(entry) => entry.path(),
                Err(error) => {
                    leftovers.push(LeftoverExport {
                        path: self.dir.clone(),
                        error,
                    });
                    continue;
                }
            };
            let swept = match record.extension() {
                Some(ext) if ext == RECORD_EXTENSION => sweep_record(&record),
                Some(ext) if ext == WRITING_EXTENSION => sweep_writing_record(&record),
                _ => Ok(()),
            };
            if let Err(leftover) = swept {
                leftovers.push(leftover);
            }
        }
        leftovers
    }
}

fn leftover(path: &Path, error: io::Error) -> LeftoverExport {
    LeftoverExport {
        path: path.to_owned(),
        error,
    }
}

/// Opens and locks a record no running export holds; `None` if it is held or already gone.
fn lock_orphan(record: &Path) -> Result<Option<File>, LeftoverExport> {
    let file = match File::options().read(true).write(true).open(record) {
        Ok(file) => file,
        // Another launch swept it first.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(leftover(record, error)),
    };
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(leftover(record, error)),
    }
}

/// A writer crashed before its export created a file, so only the record itself remains.
fn sweep_writing_record(record: &Path) -> Result<(), LeftoverExport> {
    let modified = match fs::metadata(record).and_then(|metadata| metadata.modified()) {
        Ok(modified) => modified,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(leftover(record, error)),
    };
    // A future time from a changed clock counts as recent; a later launch removes it.
    let stale = SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|age| age >= WRITING_STALE_AFTER);
    if !stale {
        return Ok(());
    }
    let Some(file) = lock_orphan(record)? else {
        return Ok(());
    };
    drop(file);
    remove_recovery(record).map_err(|error| leftover(record, error))
}

fn sweep_record(record: &Path) -> Result<(), LeftoverExport> {
    let Some(mut file) = lock_orphan(record)? else {
        return Ok(());
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|error| leftover(record, error))?;
    // Delete only a name this module creates, whatever the record says.
    if let Some(temp) = path_from(bytes).filter(|temp| is_export_temp(temp)) {
        // Keep the record while anything remains, so the next launch tries again.
        remove_unfinished(&temp).map_err(|error| leftover(&temp, error))?;
    }
    drop(file);
    remove_recovery(record).map_err(|error| leftover(record, error))
}

/// Removes an unfinished file, or the unfinished stems in a folder and then the folder. A folder
/// that holds anything else stays, and that is an error.
pub(super) fn remove_unfinished(path: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
        return remove_recovery(path);
    }
    // Listed first, because removing files while reading a folder can skip some.
    let entries = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
    for entry in entries {
        let file = entry.path();
        if entry.file_type()?.is_file() && file.extension().is_some_and(|ext| ext == "wav") {
            fs::remove_file(file)?;
        }
    }
    fs::remove_dir(path)
}

/// The locked record of a running export.
pub(super) struct Record {
    path: PathBuf,
    file: Option<File>,
}

impl Record {
    /// Forgets the export once its unfinished file is gone.
    pub fn release(mut self) {
        // Closing first releases the lock; Windows cannot delete an open file.
        drop(self.file.take());
        // A record left here is harmless: the next sweep finds no file and removes it.
        if let Err(error) = remove_recovery(&self.path) {
            eprintln!(
                "Could not remove the export record {}: {error}. Foil removes it at the next launch.",
                self.path.display()
            );
        }
    }
}

/// Matches `.{name}.tmp-{pid}-{n}` from `ExportJob::start`.
fn is_export_temp(path: &Path) -> bool {
    let Some(name) = path.file_name().map(|name| name.to_string_lossy()) else {
        return false;
    };
    let Some((stem, suffix)) = name.rsplit_once(".tmp-") else {
        return false;
    };
    let is_number = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    stem.len() > 1
        && stem.starts_with('.')
        && suffix
            .split_once('-')
            .is_some_and(|(pid, n)| is_number(pid) && is_number(n))
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(unix)]
fn path_from(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    (!bytes.is_empty()).then(|| OsString::from_vec(bytes).into())
}

#[cfg(windows)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(windows)]
fn path_from(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let (units, rest) = bytes.as_chunks::<2>();
    let wide: Vec<u16> = units.iter().map(|unit| u16::from_le_bytes(*unit)).collect();
    (rest.is_empty() && !wide.is_empty()).then(|| OsString::from_wide(&wide).into())
}

#[cfg(any(test, feature = "test-support"))]
impl ExportJournal {
    /// Leaves the unlocked record a killed process would, naming `temp`.
    pub fn record_killed_export(&self, temp: &Path) -> io::Result<()> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        fs::create_dir_all(&self.dir)?;
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        fs::write(
            self.dir.join(format!("killed-{id}.{RECORD_EXTENSION}")),
            path_bytes(temp),
        )
    }
}
