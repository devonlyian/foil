//! Finding CLAP plug-ins, and the host process that loads them.
//!
//! A song names a plug-in only by its ID. Which file provides it is found on this computer.

use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError},
    thread,
    time::{Duration, SystemTime},
};

use foil_project::session::routing::PluginKey;
use serde::{Deserialize, Serialize};

use super::{
    Cancellation, Error,
    process::{Connection, HostKind},
};
use crate::EffectFailureKind;

#[cfg(any(target_os = "macos", windows))]
mod host;
#[cfg(any(target_os = "macos", windows))]
mod unit;

const MAX_DEPTH: usize = 8;
const MAX_PLUGINS: usize = 1024;
const MAX_TEXT: usize = 200;
const MAX_VERSION_BYTES: usize = 255;

/// Runs only in the re-executed `foil-app`, on its main thread, before desktop startup.
#[cfg(any(target_os = "macos", windows))]
pub fn run_clap_host() -> Result<(), String> {
    host::run()
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn run_clap_host() -> Result<(), String> {
    Err("CLAP plug-ins are unavailable on this platform".into())
}

/// One plug-in for the host to load, with its saved settings in Base64.
#[derive(Serialize, Deserialize)]
pub(super) struct ClapUnit {
    pub path: String,
    pub id: String,
    pub instrument: bool,
    pub state: String,
}

#[derive(Serialize, Deserialize)]
struct HostScan {
    path: String,
}

/// What a file says about one of its plug-ins. Nothing here is trusted until `accept`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Descriptor {
    id: String,
    name: String,
    vendor: String,
    version: String,
    features: Vec<String>,
}

impl Descriptor {
    fn accept(self) -> Option<Self> {
        let clean = |text: String| {
            let text: String = text
                .chars()
                .filter(|character| !character.is_control())
                .take(MAX_TEXT)
                .collect();
            text.trim().to_owned()
        };
        let mut version = clean(self.version);
        while version.len() > MAX_VERSION_BYTES {
            version.pop();
        }
        let key = PluginKey::Clap {
            id: self.id.as_str().into(),
            version: version.as_str().into(),
            instrument: false,
        };
        if !key.is_valid() {
            return None;
        }
        let name = clean(self.name);
        Some(Self {
            name: if name.is_empty() {
                clean(self.id.clone())
            } else {
                name
            },
            id: self.id,
            vendor: clean(self.vendor),
            version,
            features: self.features,
        })
    }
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
        for file in fs::read_dir(path.join("Contents").join("MacOS"))? {
            let stamp = of(fs::metadata(file?.path())?)?;
            total.modified_ms = total.modified_ms.max(stamp.modified_ms);
            total.bytes += stamp.bytes;
        }
        Ok(total)
    }
}

struct Bundle {
    path: PathBuf,
    stamp: Stamp,
    scan: Result<Vec<Descriptor>, (EffectFailureKind, String)>,
}

struct Library {
    /// In search order: the first file that offers an ID provides it.
    bundles: Vec<Arc<Bundle>>,
    #[cfg(feature = "test-support")]
    test_paths: Option<Vec<PathBuf>>,
}

static LIBRARY: Mutex<Library> = Mutex::new(Library {
    bundles: Vec::new(),
    #[cfg(feature = "test-support")]
    test_paths: None,
});
/// Held for a whole search. `LIBRARY` is not, so known plug-ins stay available meanwhile.
static SEARCH: Mutex<()> = Mutex::new(());

fn library() -> MutexGuard<'static, Library> {
    LIBRARY.lock().unwrap_or_else(PoisonError::into_inner)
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
    let mut paths: Vec<PathBuf> = std::env::var_os("CLAP_PATH")
        .map(|paths| std::env::split_paths(&paths).collect())
        .unwrap_or_default();
    #[cfg(target_os = "macos")]
    {
        const FOLDER: &str = "Library/Audio/Plug-Ins/CLAP";
        paths.extend(std::env::home_dir().map(|home| home.join(FOLDER)));
        paths.push(Path::new("/").join(FOLDER));
    }
    #[cfg(windows)]
    {
        let folder = |variable: &str, rest: &[&str]| {
            let mut path = PathBuf::from(std::env::var_os(variable)?);
            path.extend(rest);
            Some(path)
        };
        paths.extend(folder("LOCALAPPDATA", &["Programs", "Common", "CLAP"]));
        paths.extend(folder("COMMONPROGRAMFILES", &["CLAP"]));
    }
    paths
}

/// Links can lead to the same folder or file twice, or around in a circle.
fn first_visit(path: &Path, seen: &mut HashSet<PathBuf>) -> bool {
    fs::canonicalize(path).is_ok_and(|real| seen.insert(real))
}

/// Lists plug-in files below `folder`. On macOS a plug-in is a folder and is not searched itself.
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
        let named = path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("clap"));
        if named && (cfg!(target_os = "macos") || !is_folder) {
            if first_visit(&path, seen) {
                found.push(path);
            }
        } else if is_folder && depth < MAX_DEPTH {
            find_files(&path, depth + 1, seen, found);
        }
    }
}

fn read_bundle(path: &Path, cancel: Option<&Cancellation>) -> Result<Vec<Descriptor>, Error> {
    let path = path
        .to_str()
        .ok_or(Error::Invalid("the plug-in’s path isn’t valid Unicode"))?;
    let mut connection = Connection::spawn(HostKind::Clap, 0, cancel, false)?;
    let plugins: Vec<Descriptor> = connection.request("scan", HostScan { path: path.into() })?;
    // The answer is complete. How the plug-in unloads does not change it.
    if let Err(error) = connection.close() {
        eprintln!("A plug-in file did not unload cleanly: {error}");
    }
    Ok(plugins
        .into_iter()
        .take(MAX_PLUGINS)
        .filter_map(Descriptor::accept)
        .collect())
}

fn cancelled(cancel: Option<&Cancellation>) -> Result<(), Error> {
    if cancel.is_some_and(Cancellation::cancelled) {
        return Err(Error::Cancelled);
    }
    Ok(())
}

/// Reads new and changed files. A file that failed is not tried again until it changes.
fn search(cancel: Option<&Cancellation>) -> Result<(), Error> {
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
    let known = library().bundles.clone();
    let mut bundles = Vec::with_capacity(files.len());
    let mut result = Ok(());
    for path in files {
        let Ok(stamp) = Stamp::read(&path) else {
            continue;
        };
        let unchanged = known
            .iter()
            .find(|bundle| bundle.path == path && bundle.stamp == stamp);
        if let Some(bundle) = unchanged {
            bundles.push(Arc::clone(bundle));
            continue;
        }
        if result.is_err() {
            continue;
        }
        match read_bundle(&path, cancel) {
            Err(Error::Cancelled) => result = Err(Error::Cancelled),
            scan => bundles.push(Arc::new(Bundle {
                path,
                stamp,
                scan: scan.map_err(|error| ((&error).into(), error.to_string())),
            })),
        }
    }
    library().bundles = bundles;
    result
}

fn known(id: &str) -> Option<PathBuf> {
    library()
        .bundles
        .iter()
        .find(|bundle| {
            bundle
                .scan
                .as_ref()
                .is_ok_and(|plugins| plugins.iter().any(|plugin| plugin.id == id))
        })
        .filter(|bundle| Stamp::read(&bundle.path).is_ok_and(|stamp| stamp == bundle.stamp))
        .map(|bundle| bundle.path.clone())
}

/// The file that provides `id`, searching for it if it is new or has moved.
pub(super) fn locate(id: &str, cancel: Option<&Cancellation>) -> Result<PathBuf, Error> {
    if let Some(path) = known(id) {
        return Ok(path);
    }
    search(cancel)?;
    known(id).ok_or_else(|| Error::Missing(id.into()))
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
        let contents = folder.path().join("Contents/MacOS");
        fs::create_dir_all(&contents).unwrap();
        fs::write(contents.join("a"), [0; 3]).unwrap();
        let before = Stamp::read(folder.path()).unwrap();
        assert_eq!(before.bytes, 3);
        assert_eq!(Stamp::read(folder.path()).unwrap(), before);
        fs::write(contents.join("b"), [0; 2]).unwrap();
        assert_eq!(Stamp::read(folder.path()).unwrap().bytes, 5);
        assert!(Stamp::read(&folder.path().join("missing")).is_err());
    }

    #[test]
    fn a_plugin_describes_itself_within_limits() {
        let plugin = |id: &str, name: &str| {
            Descriptor {
                id: id.into(),
                name: name.into(),
                vendor: " Maker\n".into(),
                version: "é".repeat(200),
                features: vec![],
            }
            .accept()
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
