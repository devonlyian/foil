//! Finding plug-ins that are files.
//!
//! A song names a plug-in only by its ID. Which file provides it is found on this computer.

use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, SystemTime},
};

use foil_project::session::routing::PluginKey;
use foil_registry::plugins::{self, BundleScan, PluginCache, PluginRecord};
use serde::{Deserialize, Serialize};

use super::{
    Cancellation, Error, PluginInfo, SettingsWire, clap,
    process::{Connection, HostKind},
    vst3,
};
use crate::EffectFailureKind;

const MAX_DEPTH: usize = 8;
const MAX_WORKERS: usize = 4;
const MAX_PLUGINS: usize = 1024;
const MAX_TEXT: usize = 200;
const MAX_VERSION_BYTES: usize = 255;
/// Where a plug-in that is a folder keeps the program for this computer, inside `Contents`.
pub(super) const PROGRAM: &str = if cfg!(target_os = "macos") {
    "MacOS"
} else if cfg!(target_arch = "aarch64") {
    "arm64-win"
} else {
    "x86_64-win"
};

/// A plug-in format whose plug-ins are files that a host process loads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FileFormat {
    Clap,
    Vst3,
}

impl FileFormat {
    const ALL: [Self; 2] = [Self::Clap, Self::Vst3];

    const fn extension(self) -> &'static str {
        match self {
            Self::Clap => "clap",
            Self::Vst3 => "vst3",
        }
    }

    fn of(path: &Path) -> Option<Self> {
        let extension = path.extension()?;
        Self::ALL
            .into_iter()
            .find(|format| extension.eq_ignore_ascii_case(format.extension()))
    }

    /// Where the format's plug-ins are installed, in search order.
    fn folders(self) -> Vec<PathBuf> {
        match self {
            Self::Clap => clap::folders(),
            Self::Vst3 => vst3::folders(),
        }
    }

    const fn host(self) -> HostKind {
        match self {
            Self::Clap => HostKind::Clap,
            Self::Vst3 => HostKind::Vst3,
        }
    }

    fn info(self, plugin: &PluginRecord, kind: PluginKind) -> Option<PluginInfo> {
        match self {
            Self::Clap => clap::info(plugin, kind),
            Self::Vst3 => vst3::info(plugin, kind),
        }
    }

    fn key(self, id: &str, version: &str) -> Option<PluginKey> {
        let version = version.into();
        let key = match self {
            Self::Clap => PluginKey::Clap {
                id: id.into(),
                version,
                instrument: false,
            },
            Self::Vst3 => PluginKey::Vst3 {
                class: id.parse().ok()?,
                version,
                instrument: false,
            },
        };
        key.is_valid().then_some(key)
    }
}

/// Where installers put the plug-ins of a format: for this user, then for everyone.
pub(super) fn installed(name: &str) -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        let folder = Path::new("Library/Audio/Plug-Ins").join(name);
        let own = std::env::home_dir().map(|home| home.join(&folder));
        return own
            .into_iter()
            .chain([Path::new("/").join(folder)])
            .collect();
    }
    let below = |variable: &str, rest: &[&str]| {
        let mut path = PathBuf::from(std::env::var_os(variable)?);
        path.extend(rest);
        Some(path)
    };
    [
        below("LOCALAPPDATA", &["Programs", "Common", name]),
        below("COMMONPROGRAMFILES", &[name]),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// One plug-in for the host to load.
#[derive(Serialize, Deserialize)]
pub(super) struct FileUnit {
    pub path: String,
    pub id: String,
    pub instrument: bool,
    #[serde(default)]
    pub sidechain: bool,
    #[serde(flatten)]
    pub settings: SettingsWire,
    #[serde(default)]
    pub driven: Vec<u64>,
}

impl FileUnit {
    /// Searches this computer for the file that provides `id`.
    pub fn find(
        format: FileFormat,
        id: String,
        instrument: bool,
        sidechain: bool,
        settings: SettingsWire,
        driven: Vec<u64>,
        cancel: Option<&Cancellation>,
    ) -> Result<Self, Error> {
        match locate(format, &id, cancel)?.into_os_string().into_string() {
            Ok(path) => Ok(Self {
                path,
                id,
                instrument,
                sidechain,
                settings,
                driven,
            }),
            Err(_) => Err(Error::Missing(id)),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct HostScan {
    pub path: String,
}

/// Keeps what a file says about one of its plug-ins within limits, or refuses it.
fn accept(format: FileFormat, plugin: PluginRecord) -> Option<PluginRecord> {
    let clean = |text: &str| {
        let text: String = text
            .chars()
            .filter(|character| !character.is_control())
            .take(MAX_TEXT)
            .collect();
        text.trim().to_owned()
    };
    let mut version = clean(&plugin.version);
    while version.len() > MAX_VERSION_BYTES {
        version.pop();
    }
    format.key(&plugin.id, &version)?;
    let name = clean(&plugin.name);
    Some(PluginRecord {
        name: if name.is_empty() {
            clean(&plugin.id)
        } else {
            name
        },
        id: plugin.id,
        vendor: clean(&plugin.vendor),
        version,
        features: plugin.features,
    })
}

/// Changes whenever a plug-in file is replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    modified_ms: u64,
    bytes: u64,
}

impl Stamp {
    fn read(path: &Path) -> io::Result<Self> {
        let of = |metadata: fs::Metadata| {
            let modified = metadata.modified()?.duration_since(SystemTime::UNIX_EPOCH);
            Ok::<_, io::Error>(Self {
                modified_ms: modified.map_or(0, |since| since.as_millis() as u64),
                bytes: metadata.len(),
            })
        };
        let metadata = fs::metadata(path)?;
        if metadata.is_file() {
            return of(metadata);
        }
        let mut total = Self {
            modified_ms: 0,
            bytes: 0,
        };
        let contents = path.join("Contents");
        // Without a file for this processor the host says what is wrong.
        let files = fs::read_dir(contents.join(PROGRAM)).or_else(|_| fs::read_dir(contents))?;
        for file in files {
            let stamp = of(fs::metadata(file?.path())?)?;
            total.modified_ms = total.modified_ms.max(stamp.modified_ms);
            total.bytes += stamp.bytes;
        }
        Ok(total)
    }
}

type Scan = Result<Vec<PluginRecord>, (EffectFailureKind, String)>;

struct Bundle {
    format: FileFormat,
    path: PathBuf,
    stamp: Stamp,
    scan: Scan,
}

impl Bundle {
    fn from_cache(saved: plugins::Bundle) -> Option<Self> {
        let path = PathBuf::from(saved.path);
        let format = FileFormat::of(&path)?;
        Some(Self {
            format,
            path,
            stamp: Stamp {
                modified_ms: saved.modified_ms,
                bytes: saved.bytes,
            },
            scan: match saved.scan {
                BundleScan::Plugins(plugins) => {
                    let accept = |plugin| accept(format, plugin);
                    Ok(plugins.into_iter().filter_map(accept).collect())
                }
                BundleScan::Crashed => Err((
                    EffectFailureKind::Crash,
                    "It crashed when Foil last checked it.".into(),
                )),
            },
        })
    }

    /// Other failures may pass, so they are remembered only until the app quits.
    fn to_cache(&self) -> Option<plugins::Bundle> {
        Some(plugins::Bundle {
            path: self.path.to_str()?.into(),
            modified_ms: self.stamp.modified_ms,
            bytes: self.stamp.bytes,
            scan: match &self.scan {
                Ok(plugins) => BundleScan::Plugins(plugins.clone()),
                Err((EffectFailureKind::Crash, _)) => BundleScan::Crashed,
                Err(_) => return None,
            },
        })
    }
}

struct Library {
    /// In search order: the first file that offers an ID provides it.
    bundles: Vec<Arc<Bundle>>,
    cache: Option<PluginCache>,
    /// The cache is read when plug-ins are first needed, not while the app starts.
    cache_read: bool,
    #[cfg(feature = "test-support")]
    test_paths: Option<Vec<PathBuf>>,
}

static LIBRARY: Mutex<Library> = Mutex::new(Library {
    bundles: Vec::new(),
    cache: None,
    cache_read: false,
    #[cfg(feature = "test-support")]
    test_paths: None,
});
/// Held for a whole search. `LIBRARY` is not, so known plug-ins stay available meanwhile.
static SEARCH: Mutex<()> = Mutex::new(());

fn library() -> MutexGuard<'static, Library> {
    let mut library = LIBRARY.lock().unwrap_or_else(PoisonError::into_inner);
    if !library.cache_read {
        library.cache_read = true;
        library.bundles = library
            .cache
            .iter()
            .flat_map(PluginCache::read)
            .filter_map(|saved| Bundle::from_cache(saved).map(Arc::new))
            .collect();
    }
    library
}

/// Sets where the results of a search are kept between launches. Call once, at launch.
pub fn configure_cache(path: Option<PathBuf>) {
    let mut library = LIBRARY.lock().unwrap_or_else(PoisonError::into_inner);
    library.cache = path.map(PluginCache::new);
    library.cache_read = false;
}

#[cfg(feature = "test-support")]
static SCANS: AtomicUsize = AtomicUsize::new(0);

/// How many plug-in files this process has read in a host so far.
#[cfg(feature = "test-support")]
pub fn scan_count_for_test() -> usize {
    SCANS.load(Ordering::Relaxed)
}

/// Replaces every search folder and forgets what was found in the previous ones.
#[cfg(feature = "test-support")]
pub fn set_test_search_paths(paths: Vec<PathBuf>) {
    let mut library = library();
    library.bundles.clear();
    library.test_paths = Some(paths);
}

fn search_paths() -> Vec<PathBuf> {
    #[cfg(feature = "test-support")]
    if let Some(paths) = &library().test_paths {
        return paths.clone();
    }
    FileFormat::ALL
        .into_iter()
        .flat_map(FileFormat::folders)
        .collect()
}

/// Links can lead to the same folder or file twice, or around in a circle.
fn first_visit(path: &Path, seen: &mut HashSet<PathBuf>) -> bool {
    fs::canonicalize(path).is_ok_and(|real| seen.insert(real))
}

/// Whether a plug-in in this format is at `path`. On macOS it is always a folder, and on Windows a
/// VST3 plug-in may be one.
fn is_plugin(format: FileFormat, path: &Path, is_folder: bool) -> bool {
    if cfg!(target_os = "macos") || !is_folder {
        return true;
    }
    format == FileFormat::Vst3 && path.join("Contents").is_dir()
}

/// Lists plug-in files below `folder`. A plug-in that is a folder is not searched itself.
fn find_files(folder: &Path, depth: usize, seen: &mut HashSet<PathBuf>, found: &mut Vec<PathBuf>) {
    if !first_visit(folder, seen) {
        return;
    }
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort_unstable();
    for path in paths {
        let is_folder = path.is_dir();
        if FileFormat::of(&path).is_some_and(|format| is_plugin(format, &path, is_folder)) {
            if first_visit(&path, seen) {
                found.push(path);
            }
        } else if is_folder && depth < MAX_DEPTH {
            find_files(&path, depth + 1, seen, found);
        }
    }
}

fn read_bundle(
    format: FileFormat,
    path: &Path,
    cancel: Option<&Cancellation>,
) -> Result<Vec<PluginRecord>, Error> {
    #[cfg(feature = "test-support")]
    SCANS.fetch_add(1, Ordering::Relaxed);
    let path = path
        .to_str()
        .ok_or(Error::Invalid("the plug-in’s path isn’t valid Unicode"))?;
    let mut connection = Connection::spawn(format.host(), 0, cancel, false, false)?;
    let plugins: Vec<PluginRecord> = connection.request("scan", HostScan { path: path.into() })?;
    // The answer is complete. How the plug-in unloads does not change it.
    if let Err(error) = connection.close() {
        eprintln!("A plug-in file did not unload cleanly: {error}");
    }
    Ok(plugins
        .into_iter()
        .take(MAX_PLUGINS)
        .filter_map(|plugin| accept(format, plugin))
        .collect())
}

fn cancelled(cancel: Option<&Cancellation>) -> Result<(), Error> {
    if cancel.is_some_and(Cancellation::cancelled) {
        return Err(Error::Cancelled);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanMode {
    /// Reads new and changed files. A file that failed stays failed until it changes.
    Changed,
    /// Also tries the files that failed again.
    RetryFailed,
}

/// Brings `LIBRARY` up to date, several files at a time. A cancelled search keeps its results.
fn search(mode: ScanMode, cancel: Option<&Cancellation>) -> Result<(), Error> {
    let _search = loop {
        cancelled(cancel)?;
        match SEARCH.try_lock() {
            Ok(guard) => break guard,
            Err(TryLockError::Poisoned(error)) => break error.into_inner(),
            Err(TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(10)),
        }
    };
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    for folder in search_paths() {
        find_files(&folder, 0, &mut seen, &mut files);
    }
    let previous = library().bundles.clone();
    let slots: Vec<(FileFormat, PathBuf, Stamp, OnceLock<Arc<Bundle>>)> = files
        .into_iter()
        .filter_map(|path| {
            let format = FileFormat::of(&path)?;
            let stamp = Stamp::read(&path).ok()?;
            let slot = OnceLock::new();
            let unchanged = previous.iter().find(|bundle| {
                bundle.path == path
                    && bundle.stamp == stamp
                    && (bundle.scan.is_ok() || mode == ScanMode::Changed)
            });
            if let Some(bundle) = unchanged {
                slot.get_or_init(|| Arc::clone(bundle));
            }
            Some((format, path, stamp, slot))
        })
        .collect();
    let next = AtomicUsize::new(0);
    let read = || {
        while let Some((format, path, stamp, slot)) =
            slots.get(next.fetch_add(1, Ordering::Relaxed))
        {
            if slot.get().is_some() {
                continue;
            }
            let scan = match read_bundle(*format, path, cancel) {
                Err(Error::Cancelled) => return,
                scan => scan.map_err(|error| ((&error).into(), error.to_string())),
            };
            slot.get_or_init(|| {
                Arc::new(Bundle {
                    format: *format,
                    path: path.clone(),
                    stamp: *stamp,
                    scan,
                })
            });
        }
    };
    let waiting = slots.iter().filter(|(.., slot)| slot.get().is_none());
    let workers = waiting.count().min(MAX_WORKERS);
    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(read);
        }
    });
    let bundles: Vec<_> = slots
        .into_iter()
        .filter_map(|(.., slot)| slot.into_inner())
        .collect();
    let mut library = library();
    let same = library.bundles.len() == bundles.len()
        && library
            .bundles
            .iter()
            .zip(&bundles)
            .all(|(old, new)| Arc::ptr_eq(old, new));
    library.bundles = bundles.clone();
    let cache = library.cache.clone().filter(|_| !same);
    drop(library);
    if let Some(cache) = cache {
        let saved: Vec<_> = bundles
            .iter()
            .filter_map(|bundle| bundle.to_cache())
            .collect();
        // The search itself succeeded. Without the cache the next launch only repeats it.
        if let Err(error) = cache.write(&saved) {
            eprintln!("Could not remember the plug-ins that were found: {error}");
        }
    }
    cancelled(cancel)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginKind {
    Effect,
    Instrument,
}

/// A plug-in file that could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleProblem {
    pub path: PathBuf,
    pub kind: EffectFailureKind,
    pub reason: String,
}

#[derive(Debug)]
pub struct Catalogue {
    pub plugins: Vec<PluginInfo>,
    pub problems: Vec<BundleProblem>,
    /// Audio Units could not be listed. The other plug-ins above are still complete.
    pub au_error: Option<Error>,
}

/// Lists every installed plug-in of one kind. It fails only when cancelled.
pub fn catalogue(
    kind: PluginKind,
    mode: ScanMode,
    cancel: &Cancellation,
) -> Result<Catalogue, Error> {
    let (units, searched) = thread::scope(|scope| {
        let units = scope.spawn(|| match kind {
            _ if !cfg!(target_os = "macos") => Ok(Vec::new()),
            PluginKind::Effect => super::enumerate_cancellable(cancel),
            PluginKind::Instrument => super::enumerate_instruments_cancellable(cancel),
        });
        let searched = search(mode, Some(cancel));
        let units = units.join().unwrap_or(Err(Error::Invalid(
            "The Audio Unit list stopped unexpectedly.",
        )));
        (units, searched)
    });
    searched?;
    let (mut plugins, au_error) = match units {
        Ok(units) => (units, None),
        Err(Error::Cancelled) => return Err(Error::Cancelled),
        Err(error) => (Vec::new(), Some(error)),
    };
    let bundles = library().bundles.clone();
    let mut ids = HashSet::new();
    let mut problems = Vec::new();
    for bundle in &bundles {
        match &bundle.scan {
            Ok(found) => plugins.extend(
                found
                    .iter()
                    .filter(|plugin| ids.insert((bundle.format.extension(), plugin.id.as_str())))
                    .filter_map(|plugin| bundle.format.info(plugin, kind)),
            ),
            Err((kind, reason)) => problems.push(BundleProblem {
                path: bundle.path.clone(),
                kind: *kind,
                reason: reason.clone(),
            }),
        }
    }
    Ok(Catalogue {
        plugins,
        problems,
        au_error,
    })
}

/// Whether this system can load the format of `key` at all.
pub fn supported(key: &PluginKey) -> bool {
    match key {
        PluginKey::BuiltIn(_) => true,
        PluginKey::AudioUnit { .. } => cfg!(target_os = "macos"),
        PluginKey::Clap { .. } | PluginKey::Vst3 { .. } => {
            cfg!(any(target_os = "macos", windows))
        }
    }
}

fn known(format: FileFormat, id: &str) -> Option<PathBuf> {
    library()
        .bundles
        .iter()
        .find(|bundle| {
            bundle.format == format
                && bundle
                    .scan
                    .as_ref()
                    .is_ok_and(|plugins| plugins.iter().any(|plugin| plugin.id == id))
        })
        .filter(|bundle| Stamp::read(&bundle.path).is_ok_and(|stamp| stamp == bundle.stamp))
        .map(|bundle| bundle.path.clone())
}

/// The file that provides `id`, searching for it if it is new or has moved.
fn locate(format: FileFormat, id: &str, cancel: Option<&Cancellation>) -> Result<PathBuf, Error> {
    if let Some(path) = known(format, id) {
        return Ok(path);
    }
    search(ScanMode::Changed, cancel)?;
    known(format, id).ok_or_else(|| Error::Missing(id.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_found_once_in_order_and_bundles_are_not_searched() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let deep = root.join("b/c");
        fs::create_dir_all(&deep).unwrap();
        fs::write(root.join("a.CLAP"), []).unwrap();
        fs::write(root.join("notes.txt"), []).unwrap();
        fs::write(deep.join("d.clap"), []).unwrap();
        let bundle = root.join("e.clap/Contents");
        if cfg!(target_os = "macos") {
            fs::create_dir_all(&bundle).unwrap();
            fs::write(bundle.join("inner.clap"), []).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(root, deep.join("loop")).unwrap();

        let mut seen = HashSet::new();
        let mut found = Vec::new();
        find_files(root, 0, &mut seen, &mut found);
        find_files(&deep, 0, &mut seen, &mut found);
        let mut expected = vec![root.join("a.CLAP"), deep.join("d.clap")];
        if cfg!(target_os = "macos") {
            expected.push(root.join("e.clap"));
        }
        assert_eq!(found, expected);
    }

    #[test]
    fn a_changed_bundle_has_another_stamp() {
        let folder = tempfile::tempdir().unwrap();
        let contents = folder.path().join("Contents").join(PROGRAM);
        fs::create_dir_all(&contents).unwrap();
        fs::write(contents.join("a"), [0; 3]).unwrap();
        let before = Stamp::read(folder.path()).unwrap();
        assert_eq!(before.bytes, 3);
        assert_eq!(Stamp::read(folder.path()).unwrap(), before);
        fs::write(contents.join("b"), [0; 2]).unwrap();
        assert_eq!(Stamp::read(folder.path()).unwrap().bytes, 5);
        assert!(Stamp::read(&folder.path().join("missing")).is_err());
        // A plug-in for another processor is still listed, so that its problem can be shown.
        fs::rename(&contents, folder.path().join("Contents/other")).unwrap();
        assert!(Stamp::read(folder.path()).is_ok());
    }

    #[test]
    fn a_plugin_describes_itself_within_limits() {
        let plugin = |id: &str, name: &str| {
            let record = PluginRecord {
                id: id.into(),
                name: name.into(),
                vendor: " Maker\n".into(),
                version: "é".repeat(200),
                features: vec![],
            };
            accept(FileFormat::Clap, record)
        };
        let accepted =
            plugin("com.maker.synth", &format!("Syn\u{7}th{}", "x".repeat(300))).unwrap();
        assert!(accepted.name.starts_with("Synthx"));
        assert_eq!(accepted.name.chars().count(), MAX_TEXT);
        assert_eq!(accepted.vendor, "Maker");
        assert!(accepted.version.len() <= MAX_VERSION_BYTES);
        assert_eq!(
            plugin("com.maker.synth", "\t ").unwrap().name,
            "com.maker.synth"
        );
        assert_eq!(plugin("", "Synth"), None);
        assert_eq!(plugin("a\nb", "Synth"), None);
        assert_eq!(plugin(&"x".repeat(256), "Synth"), None);
    }
}
