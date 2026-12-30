//! Finding CLAP plug-ins among broken files, and remembering what was found.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use foil_audio::{
    EffectFailureKind,
    plugin::{
        self, Cancellation, Catalogue, ChainConfig, Error, PluginKind, ScanMode, UnitSpec,
        scan_count_for_test,
    },
};
use foil_project::session::routing::PluginKey;

#[path = "clap_fixture/bundle.rs"]
mod bundle;
use bundle::install;

const EFFECTS: [&str; 3] = [
    "org.foil.fixture.gain",
    "org.foil.fixture.sidechain",
    "org.foil.fixture.clock",
];
const INSTRUMENTS: [&str; 1] = ["org.foil.fixture.tone"];

fn list(kind: PluginKind, mode: ScanMode) -> Catalogue {
    plugin::catalogue(kind, mode, &Cancellation::default()).unwrap()
}

fn ids(catalogue: &Catalogue) -> Vec<&str> {
    catalogue
        .plugins
        .iter()
        .filter_map(|info| match &info.key {
            PluginKey::Clap { id, .. } => Some(id.as_ref()),
            PluginKey::Vst3 { .. } => None,
            PluginKey::AudioUnit { .. } | PluginKey::BuiltIn(_) => None,
        })
        .collect()
}

fn problems(catalogue: &Catalogue) -> Vec<(&str, EffectFailureKind)> {
    catalogue
        .problems
        .iter()
        .map(|problem| {
            let name = problem.path.file_stem().unwrap().to_str().unwrap();
            (name, problem.kind)
        })
        .collect()
}

fn uninstall(bundle: &Path) {
    if bundle.is_dir() {
        std::fs::remove_dir_all(bundle).unwrap();
    } else {
        std::fs::remove_file(bundle).unwrap();
    }
}

/// Runs `search` and returns how many files it had to read.
fn reads<T>(search: impl FnOnce() -> T) -> (T, usize) {
    let before = scan_count_for_test();
    let result = search();
    (result, scan_count_for_test() - before)
}

// One test: the search folders and the cache belong to the whole process.
#[test]
fn broken_files_do_not_hide_the_others_and_results_are_remembered() {
    use EffectFailureKind::{Crash, Timeout};
    use PluginKind::{Effect, Instrument};
    use ScanMode::{Changed, RetryFailed};

    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let folder = root.join("CLAP");
    std::fs::create_dir_all(&folder).unwrap();
    let crashing = install(&folder, "a-crash-on-load", "clap");
    let hanging = install(&folder, "b-hang-on-load", "clap");
    let working = install(&folder, "c-working", "clap");
    // A second copy offers the same plug-ins, which must not be listed twice.
    install(&folder, "d-copy", "clap");
    let cache = root.join("data").join("plugins.json");
    plugin::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
    plugin::set_test_search_paths(vec![folder.clone(), root.join("missing")]);
    plugin::configure_cache(Some(cache.clone()));

    // Cancelling ends a search at once, even while a file hangs.
    let cancel = Cancellation::default();
    let start = Instant::now();
    std::thread::scope(|scope| {
        let search = scope.spawn(|| plugin::catalogue(Effect, Changed, &cancel));
        while scan_count_for_test() < 4 && start.elapsed() < Duration::from_secs(5) {
            std::thread::yield_now();
        }
        cancel.cancel();
        assert!(matches!(search.join().unwrap(), Err(Error::Cancelled)));
    });
    assert!(start.elapsed() < Duration::from_secs(8));

    let effects = list(Effect, Changed);
    assert_eq!(ids(&effects), EFFECTS);
    let expected = [("a-crash-on-load", Crash), ("b-hang-on-load", Timeout)];
    assert_eq!(problems(&effects), expected);
    let gain = effects
        .plugins
        .iter()
        .find(|info| matches!(&info.key, PluginKey::Clap { id, .. } if **id == *EFFECTS[0]))
        .unwrap();
    assert_eq!(
        (gain.name.as_str(), gain.maker.as_str(), gain.stereo),
        ("Fixture Gain", "Foil Fixtures", true)
    );
    assert_eq!(
        gain.key,
        PluginKey::Clap {
            id: EFFECTS[0].into(),
            version: "1.2.3".into(),
            instrument: false,
        }
    );
    assert_eq!(
        effects.plugins.len() > EFFECTS.len(),
        cfg!(target_os = "macos")
    );

    // Nothing changed, so nothing is read, and the failures are still shown.
    let (instruments, count) = reads(|| list(Instrument, Changed));
    assert_eq!((ids(&instruments).as_slice(), count), (&INSTRUMENTS[..], 0));
    assert_eq!(problems(&instruments), expected);

    // The next launch remembers the crash, but gives a file that only hung another chance.
    uninstall(&hanging);
    plugin::configure_cache(Some(cache.clone()));
    let (effects, count) = reads(|| list(Effect, Changed));
    assert_eq!((ids(&effects).as_slice(), count), (&EFFECTS[..], 0));
    assert_eq!(problems(&effects), expected[..1]);

    // Opening a song finds its plug-ins without a search too.
    let spec = UnitSpec::new(gain.key.clone(), [].into());
    let config = ChainConfig::new(48_000, 256, false);
    let (_, count) = reads(|| plugin::probe(&spec, config).unwrap());
    assert_eq!(count, 0);

    let (retried, count) = reads(|| list(Effect, RetryFailed));
    assert_eq!((problems(&retried).as_slice(), count), (&expected[..1], 1));

    // Only a replaced file is read again.
    let library = if cfg!(target_os = "macos") {
        working.join("Contents").join("MacOS").join("fixture")
    } else {
        working.clone()
    };
    let replaced = std::fs::File::options().write(true).open(&library).unwrap();
    replaced
        .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        .unwrap();
    drop(replaced);
    let (effects, count) = reads(|| list(Effect, Changed));
    assert_eq!((ids(&effects).as_slice(), count), (&EFFECTS[..], 1));

    std::fs::write(&cache, "{").unwrap();
    plugin::configure_cache(Some(cache.clone()));
    let (effects, count) = reads(|| list(Effect, Changed));
    assert_eq!((ids(&effects).as_slice(), count), (&EFFECTS[..], 3));

    // A cache that cannot be written does not spoil the result.
    uninstall(&crashing);
    plugin::configure_cache(Some(root.join("CLAP")));
    let effects = list(Effect, Changed);
    assert_eq!(ids(&effects), EFFECTS);
    assert_eq!(problems(&effects), []);
}
