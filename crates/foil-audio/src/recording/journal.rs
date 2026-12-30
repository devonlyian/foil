//! App-owned registry of recordings that have not been applied to a project yet.

use std::{
    fs::{self, File, Metadata, TryLockError},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

use foil_project::{
    session::{
        Channel,
        storage::{self, ProjectFile},
    },
    time::TempoMap,
};
use serde::{Deserialize, Serialize};

use super::{
    midi::MidiSchedule,
    storage::{RecordingLayout, RecordingStorageError, RecordingTrack},
};

const VERSION: u32 = 3;
const MAX_RECORD_BYTES: u64 = 64 * 1024;
const RUN_PREFIX: &str = "run-";
const RUN_SUFFIX_LEN: usize = 12;
const RECORDINGS: &str = "recordings";
const BASE: &str = "base.foil-recovery";

#[derive(Clone, Debug)]
pub struct RecordingJournal {
    recovery_dir: PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    version: u32,
    directory: PathBuf,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    project_path: Option<PathBuf>,
    rate_hz: u32,
    tracks: Vec<RecordingTrack>,
    first_start_frame: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pass_frames: Option<u64>,
    looping: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    midi: Option<MidiSchedule>,
}

/// The locked registry entry. Dropping it releases the run to another claimant.
#[derive(Debug)]
struct Claim {
    path: PathBuf,
    file: File,
}

/// Exclusive claim on a run. Dropping the claim leaves the journal entry for recovery.
#[derive(Debug)]
pub struct RecordingRegistration {
    claim: Claim,
    directory: PathBuf,
    project_path: Option<PathBuf>,
    layout: RecordingLayout,
    /// The map of the base project, verified against the MIDI schedule.
    tempo: TempoMap,
}

impl Entry {
    fn into_parts(self) -> (PathBuf, Option<PathBuf>, RecordingLayout) {
        let layout = RecordingLayout {
            rate_hz: self.rate_hz,
            tracks: self.tracks,
            first_start_frame: self.first_start_frame,
            pass_frames: self.pass_frames,
            looping: self.looping,
            midi: self.midi,
        };
        (self.directory, self.project_path, layout)
    }
}

impl RecordingJournal {
    pub fn new(recovery_dir: PathBuf) -> Self {
        Self { recovery_dir }
    }

    /// The chosen location before any disk I/O or input stream setup.
    pub fn destination_parent(&self, project_path: Option<&Path>) -> PathBuf {
        match project_path.and_then(Path::parent) {
            Some(project_dir) => project_dir.join(storage::MEDIA_DIR).join(RECORDINGS),
            None => self.recovery_dir.join(RECORDINGS),
        }
    }

    pub(super) fn create_run(
        &self,
        project_path: Option<&Path>,
    ) -> Result<(PathBuf, PathBuf, Option<PathBuf>), RecordingStorageError> {
        let registry = self.registry(true)?;
        let project_path = project_path.map(prepare_project_path).transpose()?;
        let parent = match &project_path {
            Some(path) => saved_destination_parent(path, true)?,
            None => registry.clone(),
        };
        let directory = tempfile::Builder::new()
            .prefix(RUN_PREFIX)
            .rand_bytes(RUN_SUFFIX_LEN)
            .tempdir_in(&parent)
            .map_err(|error| RecordingStorageError::io(&parent, error))?
            .keep();
        sync_dir(&parent)?;
        Ok((registry, directory, project_path))
    }

    pub(super) fn register(
        registry: &Path,
        directory: PathBuf,
        project_path: Option<PathBuf>,
        layout: RecordingLayout,
        tempo: TempoMap,
    ) -> Result<RecordingRegistration, RecordingStorageError> {
        let run = run_name(&directory)?;
        let path = registry.join(format!("{run}.json"));
        let entry = Entry {
            version: VERSION,
            directory,
            project_path,
            rate_hz: layout.rate_hz,
            tracks: layout.tracks,
            first_start_frame: layout.first_start_frame,
            pass_frames: layout.pass_frames,
            looping: layout.looping,
            midi: layout.midi,
        };
        let bytes = serde_json::to_vec(&entry).map_err(|source| RecordingStorageError::Json {
            path: path.clone(),
            source,
        })?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            return Err(RecordingStorageError::invalid(
                &path,
                "the registry entry is too large",
            ));
        }
        // The temporary name is not a recovery candidate. Keep the same locked inode
        // when publishing the final, non-replacing name.
        let mut pending = tempfile::Builder::new()
            .prefix(".recording-")
            .tempfile_in(registry)
            .map_err(|error| RecordingStorageError::io(registry, error))?;
        pending
            .as_file()
            .try_lock()
            .map_err(|error| RecordingStorageError::io(pending.path(), error.into()))?;
        pending
            .write_all(&bytes)
            .and_then(|()| pending.as_file().sync_all())
            .map_err(|error| RecordingStorageError::io(pending.path(), error))?;
        let file = pending
            .persist_noclobber(&path)
            .map_err(|error| RecordingStorageError::io(&path, error.error))?;
        sync_dir(registry)?;
        let (directory, project_path, layout) = entry.into_parts();
        Ok(RecordingRegistration {
            claim: Claim { path, file },
            directory,
            project_path,
            layout,
            tempo,
        })
    }

    /// Opens and locks abandoned runs, leaving live runs and all source files alone.
    /// An invalid entry does not hide other recoverable runs.
    pub fn leftovers(&self) -> Vec<Result<RecordingRegistration, RecordingStorageError>> {
        let registry = match self.registry(false) {
            Ok(registry) => registry,
            Err(error) if error.is_not_found() => return Vec::new(),
            Err(error) => return vec![Err(error)],
        };
        let dir = match fs::read_dir(&registry) {
            Ok(dir) => dir,
            Err(error) => return vec![Err(RecordingStorageError::io(&registry, error))],
        };
        let mut paths = Vec::new();
        let mut candidates = Vec::new();
        for entry in dir {
            match entry {
                Ok(entry) if entry.path().extension().is_some_and(|ext| ext == "json") => {
                    paths.push(entry.path())
                }
                Ok(_) => {}
                Err(error) => candidates.push(Err(RecordingStorageError::io(&registry, error))),
            }
        }
        paths.sort_unstable();
        for path in paths {
            match open_abandoned(path) {
                Ok(Some(entry)) => candidates.push(Ok(entry)),
                Ok(None) => {}
                Err(error) => candidates.push(Err(error)),
            }
        }
        candidates
    }

    fn registry(&self, create: bool) -> Result<PathBuf, RecordingStorageError> {
        if !self.recovery_dir.is_absolute() {
            return Err(RecordingStorageError::invalid(
                &self.recovery_dir,
                "the recovery directory must be absolute",
            ));
        }
        if create {
            ensure_recovery_root(&self.recovery_dir)?;
        }
        let metadata = fs::symlink_metadata(&self.recovery_dir)
            .map_err(|error| RecordingStorageError::io(&self.recovery_dir, error))?;
        if !metadata.is_dir() || is_reparse(&metadata) {
            return Err(RecordingStorageError::invalid(
                &self.recovery_dir,
                "the recovery root is not an ordinary directory",
            ));
        }
        let root = fs::canonicalize(&self.recovery_dir)
            .map_err(|error| RecordingStorageError::io(&self.recovery_dir, error))?;
        child_directory(&root, RECORDINGS, create)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        // On Unix, flock belongs to the open file description. A concurrent spawn can
        // keep it alive in the child until exec, even with close-on-exec set.
        if let Err(error) = self.file.unlock() {
            eprintln!(
                "Could not unlock recording registry entry {}: {error}. Closing its file handle.",
                self.path.display()
            );
        }
    }
}

impl RecordingRegistration {
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn project_path(&self) -> Option<&Path> {
        self.project_path.as_deref()
    }

    pub fn layout(&self) -> &RecordingLayout {
        &self.layout
    }

    pub(super) fn tempo(&self) -> &TempoMap {
        &self.tempo
    }

    pub fn midi_events_path(&self) -> Option<PathBuf> {
        self.layout
            .midi_track()
            .map(|_| super::midi::events_path(self.directory()))
    }

    pub fn base_path(&self) -> PathBuf {
        self.directory().join(BASE)
    }

    /// The base is checked again: it may have changed since this run was claimed, while
    /// [`Self::summary`] maps MIDI with the tempo map verified then.
    pub fn read_base(&self) -> Result<ProjectFile, RecordingStorageError> {
        self.validate_directory()?;
        let file = read_base(self.directory())?;
        validate_base(file.clone(), self.directory(), &self.layout)?;
        Ok(file)
    }

    /// Call only after the applied recovery snapshot is durable. This never deletes audio.
    pub fn release(self) -> Result<(), RecordingStorageError> {
        let registry = self.registry();
        safe_directory(registry)?;
        let Claim { path, file } = &self.claim;
        recheck_file(path, file)?;
        fs::remove_file(path).map_err(|error| RecordingStorageError::io(path, error))?;
        sync_dir(registry)
    }

    pub(super) fn registry(&self) -> &Path {
        self.claim
            .path
            .parent()
            .expect("registry entry is inside its registry")
    }

    pub(super) fn validate_directory(&self) -> Result<(), RecordingStorageError> {
        validate_directory(&self.claim.path, self.directory(), self.project_path())
    }
}

fn validate_directory(
    entry: &Path,
    directory: &Path,
    project_path: Option<&Path>,
) -> Result<(), RecordingStorageError> {
    let registry = entry
        .parent()
        .expect("registry entry is inside its registry");
    safe_directory(registry)?;
    let run = run_name(directory)?;
    if entry.file_stem().and_then(|name| name.to_str()) != Some(run) {
        return Err(RecordingStorageError::invalid(
            entry,
            "the registry name does not match the recording directory",
        ));
    }
    let parent = match project_path {
        Some(path) => saved_destination_parent(path, false)?,
        None => registry.to_owned(),
    };
    if directory != parent.join(run) {
        return Err(RecordingStorageError::invalid(
            directory,
            "the recording directory is outside its registered destination",
        ));
    }
    safe_directory(directory)
}

fn read_base(directory: &Path) -> Result<ProjectFile, RecordingStorageError> {
    let path = base_path(directory);
    regular_metadata(&path)?;
    storage::read_project(&path).map_err(|source| RecordingStorageError::Base { path, source })
}

pub(super) fn base_path(directory: &Path) -> PathBuf {
    directory.join(BASE)
}

pub(super) fn validate_base(
    file: ProjectFile,
    directory: &Path,
    layout: &RecordingLayout,
) -> Result<TempoMap, RecordingStorageError> {
    let session =
        file.open(Some(directory), |_| None)
            .map_err(|source| RecordingStorageError::Base {
                path: base_path(directory),
                source,
            })?;
    if layout.tracks().iter().any(|track| {
        !session
            .channel(track.track())
            .is_some_and(Channel::is_audio_track)
    }) || layout.midi.as_ref().is_some_and(|midi| {
        !session
            .channel(midi.track())
            .is_some_and(Channel::is_instrument)
            || !midi.matches_tempo(session.tempo(), layout.rate_hz)
    }) {
        return Err(RecordingStorageError::invalid(
            &base_path(directory),
            "the tracks or tempo map do not match the base project",
        ));
    }
    Ok(session.tempo().clone())
}

fn open_abandoned(path: PathBuf) -> Result<Option<RecordingRegistration>, RecordingStorageError> {
    let file = match open_regular(&path, true) {
        Ok(file) => file,
        Err(error) if error.is_not_found() => return Ok(None),
        Err(error) => return Err(error),
    };
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(None),
        Err(TryLockError::Error(error)) => return Err(RecordingStorageError::io(&path, error)),
    }
    let mut claim = Claim { path, file };
    let path = &claim.path;
    // The previous claimant could have removed this name after we opened it.
    match recheck_file(path, &claim.file) {
        Ok(()) => {}
        Err(error) if error.is_not_found() => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut bytes = Vec::new();
    (&mut claim.file)
        .take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| RecordingStorageError::io(path, error))?;
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return Err(RecordingStorageError::invalid(
            path,
            "the registry entry is too large",
        ));
    }
    let entry: Entry =
        serde_json::from_slice(&bytes).map_err(|source| RecordingStorageError::Json {
            path: path.clone(),
            source,
        })?;
    if !matches!(
        (
            entry.version,
            entry.midi.as_ref().map(MidiSchedule::is_legacy)
        ),
        (VERSION, None | Some(false)) | (2, None | Some(true)) | (1, None)
    ) {
        return Err(RecordingStorageError::invalid(
            path,
            "unsupported recording registry version",
        ));
    }
    let (directory, project_path, layout) = entry.into_parts();
    layout
        .validate()
        .map_err(|reason| RecordingStorageError::invalid(path, reason))?;
    validate_directory(path, &directory, project_path.as_deref())?;
    let tempo = validate_base(read_base(&directory)?, &directory, &layout)?;
    let registration = RecordingRegistration {
        claim,
        directory,
        project_path,
        layout,
        tempo,
    };
    registration.summary()?;
    Ok(Some(registration))
}

fn run_name(path: &Path) -> Result<&str, RecordingStorageError> {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| {
            name.strip_prefix(RUN_PREFIX).is_some_and(|suffix| {
                suffix.len() == RUN_SUFFIX_LEN
                    && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
            })
        })
        .ok_or_else(|| RecordingStorageError::invalid(path, "invalid recording directory name"))
}

fn prepare_project_path(path: &Path) -> Result<PathBuf, RecordingStorageError> {
    let parent = project_parent(path)?;
    let dir = fs::canonicalize(parent).map_err(|error| RecordingStorageError::io(parent, error))?;
    let name = path
        .file_name()
        .ok_or_else(|| RecordingStorageError::invalid(path, "invalid project path"))?;
    let project = dir.join(name);
    regular_metadata(&project)?;
    Ok(project)
}

fn project_parent(path: &Path) -> Result<&Path, RecordingStorageError> {
    path.parent()
        .filter(|_| {
            path.is_absolute()
                && !path
                    .components()
                    .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case(storage::EXTENSION))
        })
        .ok_or_else(|| RecordingStorageError::invalid(path, "invalid saved project path"))
}

fn saved_destination_parent(path: &Path, create: bool) -> Result<PathBuf, RecordingStorageError> {
    let parent = project_parent(path)?;
    safe_directory(parent)?;
    match regular_metadata(path) {
        Ok(_) => {}
        Err(error) if !create && error.is_not_found() => {}
        Err(error) => return Err(error),
    }
    let media = child_directory(parent, storage::MEDIA_DIR, create)?;
    child_directory(&media, RECORDINGS, create)
}

fn ensure_recovery_root(path: &Path) -> Result<(), RecordingStorageError> {
    let parent = path.parent();
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound && parent.is_some() => {
            if let Some(parent) = parent {
                ensure_recovery_root(parent)?;
            }
            match fs::create_dir(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
                Err(error) => return Err(RecordingStorageError::io(path, error)),
            }
        }
        Err(error) => return Err(RecordingStorageError::io(path, error)),
    }
    if let Some(parent) = parent {
        sync_dir(parent)?;
    }
    Ok(())
}

fn child_directory(
    parent: &Path,
    name: &str,
    create: bool,
) -> Result<PathBuf, RecordingStorageError> {
    let path = parent.join(name);
    if create {
        match fs::create_dir(&path) {
            Ok(()) => sync_dir(parent)?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(RecordingStorageError::io(&path, error)),
        }
    }
    safe_directory(&path)?;
    Ok(path)
}

pub(super) fn safe_directory(path: &Path) -> Result<(), RecordingStorageError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|error| RecordingStorageError::io(path, error))?;
    if !metadata.is_dir() || is_reparse(&metadata) {
        return Err(RecordingStorageError::invalid(
            path,
            "not an ordinary directory",
        ));
    }
    let canonical =
        fs::canonicalize(path).map_err(|error| RecordingStorageError::io(path, error))?;
    if canonical != path {
        return Err(RecordingStorageError::invalid(
            path,
            "the directory traverses a symbolic link or reparse point",
        ));
    }
    Ok(())
}

fn regular_metadata(path: &Path) -> Result<Metadata, RecordingStorageError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|error| RecordingStorageError::io(path, error))?;
    if !metadata.is_file() || is_reparse(&metadata) {
        return Err(RecordingStorageError::invalid(path, "not an ordinary file"));
    }
    Ok(metadata)
}

pub(super) fn open_regular(path: &Path, writable: bool) -> Result<File, RecordingStorageError> {
    regular_metadata(path)?;
    let mut options = File::options();
    options.read(true).write(writable);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: don't follow a swapped final path component.
        options.custom_flags(0x0020_0000);
    }
    let file = options
        .open(path)
        .map_err(|error| RecordingStorageError::io(path, error))?;
    recheck_file(path, &file)?;
    Ok(file)
}

pub(super) fn recheck_file(path: &Path, file: &File) -> Result<(), RecordingStorageError> {
    let named = regular_metadata(path)?;
    let opened = file
        .metadata()
        .map_err(|error| RecordingStorageError::io(path, error))?;
    if !opened.is_file() || is_reparse(&opened) || !same_file(&named, &opened) {
        return Err(RecordingStorageError::invalid(
            path,
            "the file changed while opening it",
        ));
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn same_file(a: &Metadata, b: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_file(a: &Metadata, b: &Metadata) -> bool {
    a.len() == b.len() && a.modified().ok() == b.modified().ok()
}

fn is_reparse(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT includes junctions and other non-symlink redirects.
        metadata.file_attributes() & 0x0400 != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

pub(super) fn sync_dir(path: &Path) -> Result<(), RecordingStorageError> {
    #[cfg(unix)]
    File::open(path)
        .and_then(|dir| dir.sync_all())
        .map_err(|error| RecordingStorageError::io(path, error))?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests;
