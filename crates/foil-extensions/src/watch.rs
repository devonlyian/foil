//! Automatic reload of a development folder and of the permission rules.
//!
//! A change advances [`Watch::generation`] as soon as the system reports it, so a holder of an
//! older [`Update`] knows at once that it is stale. The files are read after they have been
//! quiet for a while, twice, and only two equal readings are published. No async runtime is
//! needed: each watch has a thread of its own, and dropping the watch does not wait for it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use notify::event::ModifyKind;
use notify::{ErrorKind, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::Revision;
use crate::development::{Development, DevelopmentError, Snapshot};
use crate::policy::{Policy, PolicyError, PolicyStore};

const QUIET: Duration = Duration::from_millis(250);
const STABLE: Duration = Duration::from_millis(100);

/// Why a watch could not start or has ended. Nothing is reloaded automatically afterwards.
#[derive(Debug, thiserror::Error)]
pub enum WatchError {
    #[error("The folder could not be watched: {0}")]
    Notify(#[from] notify::Error),
    #[error("The folder could not be watched: {0}")]
    Io(#[from] io::Error),
    #[error("The watched folder is no longer the one that was opened.")]
    RootChanged,
    #[error("Watching has stopped.")]
    Stopped,
}

/// One settled reading.
#[derive(Debug)]
pub struct Update<T> {
    /// The [`Watch::generation`] the reading belongs to; it is stale if the watch has moved on.
    pub generation: u64,
    pub result: T,
}

#[derive(Default)]
struct Shared {
    generation: AtomicU64,
    stopped: AtomicBool,
    /// A watched directory may have been replaced and has to be registered again.
    rearm: AtomicBool,
    failure: Mutex<Option<notify::Error>>,
}

/// The receiving side of a [`Watch`]. A waiting task holds this rather than the watch, so that
/// it does not keep the watch alive.
pub struct Updates<T> {
    receiver: async_channel::Receiver<Result<Update<T>, WatchError>>,
    shared: Arc<Shared>,
}

impl<T> Clone for Updates<T> {
    fn clone(&self) -> Self {
        Self {
            receiver: self.receiver.clone(),
            shared: self.shared.clone(),
        }
    }
}

impl<T> Updates<T> {
    /// The newest reading not yet received; older ones are discarded. Every change is followed
    /// by a reading, also when the files turn out to be as before. After an error, and once the
    /// watch is dropped, this returns [`WatchError::Stopped`].
    pub async fn next(&self) -> Result<Update<T>, WatchError> {
        let update = self.receiver.recv().await;
        if self.shared.stopped.load(Ordering::Acquire) {
            return Err(WatchError::Stopped);
        }
        update.unwrap_or(Err(WatchError::Stopped))
    }
}

/// Watches until it is dropped.
pub struct Watch<T> {
    updates: Updates<T>,
    wake: SyncSender<()>,
}

impl<T> Watch<T> {
    /// See [`Updates::next`].
    pub async fn next(&self) -> Result<Update<T>, WatchError> {
        self.updates.next().await
    }

    pub fn updates(&self) -> Updates<T> {
        self.updates.clone()
    }

    /// The number of changes reported so far.
    pub fn generation(&self) -> u64 {
        self.updates.shared.generation.load(Ordering::Acquire)
    }

    /// Route an explicit reload through the same debounce and generation as file events.
    pub fn request_scan(&self) {
        self.updates
            .shared
            .generation
            .fetch_add(1, Ordering::AcqRel);
        rouse(&self.wake);
    }
}

impl<T> Drop for Watch<T> {
    fn drop(&mut self) {
        self.updates.shared.stopped.store(true, Ordering::Release);
        rouse(&self.wake);
    }
}

fn rouse(wake: &SyncSender<()>) {
    match wake.try_send(()) {
        // A full channel wakes the thread just as well, and a disconnected one has no thread
        // left to wake.
        Ok(()) | Err(TrySendError::Full(()) | TrySendError::Disconnected(())) => {}
    }
}

/// Watches the files of an opened development folder, and reads them once right away.
pub fn development(
    root: Arc<Development>,
) -> Result<Watch<Result<Snapshot, DevelopmentError>>, WatchError> {
    root.identity().map_err(|_| WatchError::RootChanged)?;
    let folder = fs::canonicalize(root.path())?;
    let l10n = folder.join("l10n");
    let layout = Layout {
        files: vec![
            folder.join("foil-extension.json"),
            folder.join("main.js"),
            l10n.join("en.json"),
            l10n.join("ko.json"),
        ],
        root: folder,
        subdir: Some(l10n),
    };
    start(
        layout,
        move |rearm| {
            root.identity().map_err(|_| WatchError::RootChanged)?;
            rearm()?;
            match root.snapshot() {
                Err(DevelopmentError::RootChanged) => Err(WatchError::RootChanged),
                result => Ok(result),
            }
        },
        |first, second| match (first, second) {
            (Ok(first), Ok(second)) => first.digest == second.digest,
            (Err(first), Err(second)) => first.to_string() == second.to_string(),
            _ => false,
        },
    )
}

type Rules = Result<(Policy, Option<Revision>), PolicyError>;

/// Watches the rules file, and reads it once right away. Its directory is created if missing.
pub fn policy(store: Arc<PolicyStore>) -> Result<Watch<Rules>, WatchError> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
    let parent = store.path().parent().ok_or_else(invalid)?;
    let name = store.path().file_name().ok_or_else(invalid)?;
    fs::create_dir_all(parent)?;
    let parent = fs::canonicalize(parent)?;
    let layout = Layout {
        files: vec![parent.join(name)],
        root: parent,
        subdir: None,
    };
    start(
        layout,
        move |rearm| {
            rearm()?;
            Ok(store.load())
        },
        |first, second| match (first, second) {
            (Ok(first), Ok(second)) => first.1 == second.1,
            (Err(first), Err(second)) => first.to_string() == second.to_string(),
            _ => false,
        },
    )
}

/// The paths that matter below one watched directory and at most one directory inside it.
struct Layout {
    root: PathBuf,
    subdir: Option<PathBuf>,
    files: Vec<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
enum Relevance {
    Ignored,
    Changed,
    /// Changed, and a watched directory itself may have been replaced.
    Rearm,
}

impl Layout {
    fn relevance(&self, event: &Event) -> Relevance {
        if event.need_rescan() {
            return Relevance::Rearm;
        }
        if event.kind.is_access() {
            return Relevance::Ignored;
        }
        let replaces = matches!(
            event.kind,
            EventKind::Any
                | EventKind::Create(_)
                | EventKind::Remove(_)
                | EventKind::Modify(ModifyKind::Name(_))
        );
        let mut relevance = Relevance::Ignored;
        for path in &event.paths {
            if *path == self.root || self.subdir.as_ref() == Some(path) {
                if replaces {
                    return Relevance::Rearm;
                }
                relevance = Relevance::Changed;
            } else if self.files.contains(path) {
                relevance = Relevance::Changed;
            }
        }
        relevance
    }

    fn register(&self, watcher: &mut RecommendedWatcher) -> Result<(), notify::Error> {
        watcher.watch(&self.root, RecursiveMode::NonRecursive)?;
        if let Some(subdir) = &self.subdir
            && is_directory(subdir)
            && let Err(error) = watcher.watch(subdir, RecursiveMode::NonRecursive)
            // Gone again: the root reports when it comes back.
            && is_directory(subdir)
        {
            return Err(error);
        }
        Ok(())
    }

    fn unregister(&self, watcher: &mut RecommendedWatcher) -> Result<(), notify::Error> {
        for directory in self.subdir.iter().chain([&self.root]) {
            match watcher.unwatch(directory) {
                // The system may have dropped it already along with its directory.
                Err(error) if !matches!(error.kind, ErrorKind::WatchNotFound) => {
                    return Err(error);
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn is_directory(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|metadata| metadata.is_dir())
}

fn start<T: Send + 'static>(
    layout: Layout,
    mut read: impl FnMut(&mut dyn FnMut() -> Result<(), WatchError>) -> Result<T, WatchError>
    + Send
    + 'static,
    same: fn(&T, &T) -> bool,
) -> Result<Watch<T>, WatchError> {
    let shared = Arc::new(Shared::default());
    let (wake, woken) = mpsc::sync_channel(1);
    let (sender, receiver) = async_channel::bounded(1);
    let layout = Arc::new(layout);

    let mut watcher = notify::recommended_watcher({
        let shared = shared.clone();
        let layout = layout.clone();
        let wake = wake.clone();
        move |event: notify::Result<Event>| {
            match event {
                Ok(event) => match layout.relevance(&event) {
                    Relevance::Ignored => return,
                    Relevance::Changed => {}
                    Relevance::Rearm => shared.rearm.store(true, Ordering::Release),
                },
                Err(error) => {
                    *shared
                        .failure
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = Some(error);
                }
            }
            shared.generation.fetch_add(1, Ordering::AcqRel);
            rouse(&wake);
        }
    })?;
    layout.register(&mut watcher)?;

    let thread_shared = shared.clone();
    thread::Builder::new()
        .name("foil-extension-watch".into())
        .spawn(move || {
            let shared = thread_shared;
            let wait = |timeout: Option<Duration>| {
                let received = match timeout {
                    Some(timeout) => woken.recv_timeout(timeout),
                    None => woken.recv().map_err(|_| RecvTimeoutError::Disconnected),
                };
                if shared.stopped.load(Ordering::Acquire) {
                    return Wake::Stopped;
                }
                match received {
                    Ok(()) => Wake::Changed,
                    Err(RecvTimeoutError::Timeout) => Wake::Elapsed,
                    Err(RecvTimeoutError::Disconnected) => Wake::Stopped,
                }
            };
            let scan = || {
                read(&mut || {
                    let failure = shared
                        .failure
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .take();
                    if let Some(error) = failure {
                        return Err(error.into());
                    }
                    if shared.rearm.swap(false, Ordering::AcqRel) {
                        layout.unregister(&mut watcher)?;
                        layout.register(&mut watcher)?;
                    }
                    Ok(())
                })
            };
            // Replaces an unreceived reading, so a slow receiver only ever sees the newest.
            let publish = |update| match sender.force_send(update) {
                // Refused only once every receiver is gone, leaving nobody to tell.
                Ok(_) | Err(async_channel::SendError(_)) => {}
            };
            settle(&shared.generation, wait, scan, same, publish);
        })?;

    Ok(Watch {
        updates: Updates { receiver, shared },
        wake,
    })
}

enum Wake {
    Changed,
    Elapsed,
    Stopped,
}

/// Debounces wake-ups and publishes readings until stopped or until `scan` fails.
fn settle<T>(
    generation: &AtomicU64,
    mut wait: impl FnMut(Option<Duration>) -> Wake,
    mut scan: impl FnMut() -> Result<T, WatchError>,
    same: fn(&T, &T) -> bool,
    mut publish: impl FnMut(Result<Update<T>, WatchError>),
) {
    // The first reading needs no quiet period: nothing has been reported yet.
    let mut debounce = false;
    loop {
        if debounce {
            loop {
                match wait(Some(QUIET)) {
                    Wake::Changed => {}
                    Wake::Elapsed => break,
                    Wake::Stopped => return,
                }
            }
        }
        debounce = true;
        let seen = generation.load(Ordering::Acquire);
        let first = match scan() {
            Ok(first) => first,
            Err(error) => return publish(Err(error)),
        };
        match wait(Some(STABLE)) {
            Wake::Changed => continue,
            Wake::Elapsed => {}
            Wake::Stopped => return,
        }
        let second = match scan() {
            Ok(second) => second,
            Err(error) => return publish(Err(error)),
        };
        if !same(&first, &second) || generation.load(Ordering::Acquire) != seen {
            continue;
        }
        publish(Ok(Update {
            generation: seen,
            result: second,
        }));
        match wait(None) {
            Wake::Changed | Wake::Elapsed => {}
            Wake::Stopped => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use notify::event::{AccessKind, CreateKind, DataChange, Flag, RenameMode};

    use super::*;
    use crate::policy::{Capability, POLICY_FILE, Rule, Scope};

    /// Runs `settle` against scripted wake-ups and readings, in virtual time.
    fn run(
        wakes: Vec<Wake>,
        readings: Vec<Result<u32, WatchError>>,
    ) -> (Vec<Option<Duration>>, Vec<Result<u32, WatchError>>) {
        let generation = AtomicU64::new(0);
        let mut wakes = VecDeque::from(wakes);
        let mut readings = VecDeque::from(readings);
        let mut waits = Vec::new();
        let mut published = Vec::new();
        settle(
            &generation,
            |timeout| {
                waits.push(timeout);
                let wake = wakes.pop_front().unwrap_or(Wake::Stopped);
                if matches!(wake, Wake::Changed) {
                    generation.fetch_add(1, Ordering::AcqRel);
                }
                wake
            },
            || readings.pop_front().expect("an unscripted reading"),
            |first, second| first == second,
            |update| published.push(update.map(|update| update.result)),
        );
        assert!(readings.is_empty());
        (waits, published)
    }

    #[test]
    fn a_burst_of_changes_is_read_once_after_it_ends() {
        use Wake::{Changed, Elapsed};
        let (waits, published) = run(
            vec![Elapsed, Changed, Changed, Changed, Elapsed, Elapsed],
            vec![Ok(1), Ok(1), Ok(2), Ok(2)],
        );
        assert!(matches!(published[..], [Ok(1), Ok(2)]));
        assert_eq!(
            waits,
            [
                Some(STABLE),
                None,
                Some(QUIET),
                Some(QUIET),
                Some(QUIET),
                Some(STABLE),
                None
            ]
        );
    }

    #[test]
    fn partial_and_overtaken_readings_are_not_published() {
        use Wake::{Changed, Elapsed};
        // Two readings differ; then a change arrives between two readings.
        let (_, published) = run(
            vec![Elapsed, Elapsed, Changed, Elapsed, Elapsed],
            vec![Ok(1), Ok(2), Ok(3), Ok(4), Ok(4)],
        );
        assert!(matches!(published[..], [Ok(4)]));
    }

    #[test]
    fn a_failed_scan_ends_the_watch() {
        let (_, published) = run(
            vec![Wake::Elapsed, Wake::Changed, Wake::Elapsed],
            vec![Ok(1), Ok(1), Err(WatchError::RootChanged)],
        );
        assert!(matches!(
            published[..],
            [Ok(1), Err(WatchError::RootChanged)]
        ));
    }

    #[test]
    fn only_changes_to_the_watched_paths_count() {
        let layout = Layout {
            root: "/tool".into(),
            subdir: Some("/tool/l10n".into()),
            files: vec!["/tool/main.js".into(), "/tool/l10n/ko.json".into()],
        };
        let data = EventKind::Modify(ModifyKind::Data(DataChange::Content));
        let renamed = EventKind::Modify(ModifyKind::Name(RenameMode::Any));
        let event = |kind, path: &str| Event::new(kind).add_path(path.into());
        for (kind, path, relevance) in [
            (data, "/tool/main.js", Relevance::Changed),
            (renamed, "/tool/l10n/ko.json", Relevance::Changed),
            (data, "/tool/notes.txt", Relevance::Ignored),
            (data, "/tool/.git/main.js", Relevance::Ignored),
            (
                EventKind::Access(AccessKind::Read),
                "/tool/main.js",
                Relevance::Ignored,
            ),
            (renamed, "/tool/l10n", Relevance::Rearm),
            (
                EventKind::Create(CreateKind::Folder),
                "/tool",
                Relevance::Rearm,
            ),
        ] {
            assert_eq!(layout.relevance(&event(kind, path)), relevance, "{path}");
        }
        assert_eq!(
            layout.relevance(&Event::new(EventKind::Other).set_flag(Flag::Rescan)),
            Relevance::Rearm
        );
    }

    async fn until<T>(watch: &Watch<T>, wanted: impl Fn(&T) -> bool) -> u64 {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let update = watch.next().await.unwrap();
                if wanted(&update.result) {
                    return update.generation;
                }
            }
        })
        .await
        .expect("no such reading")
    }

    #[tokio::test]
    async fn the_rules_are_reread_when_their_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(PolicyStore::new(dir.path().join("Foil").join(POLICY_FILE)));
        let watch = policy(store.clone()).unwrap();
        until(&watch, |rules| matches!(rules, Ok((_, None)))).await;

        let mut deny = Policy::default();
        deny.set(&Scope::All, Capability::ProposeEdits, Some(Rule::Deny));
        let saved = store.save(None, &deny).unwrap();
        let generation = until(
            &watch,
            |rules| matches!(rules, Ok((_, revision)) if *revision == Some(saved)),
        )
        .await;
        assert!(generation > 0 && generation <= watch.generation());

        fs::write(store.path(), "{").unwrap();
        until(&watch, |rules| rules.is_err()).await;
        fs::remove_file(store.path()).unwrap();
        until(&watch, |rules| matches!(rules, Ok((_, None)))).await;
    }

    fn write_tool(root: &Path) {
        fs::create_dir_all(root.join("l10n")).unwrap();
        fs::write(
            root.join("foil-extension.json"),
            r#"{"id":"studio.transpose","name":"Transpose","version":"1.0.0","apiVersion":1,
            "main":"main.js","permissions":[],
            "contributes":{"commands":[{"id":"upOctave","titleKey":"up"}]}}"#,
        )
        .unwrap();
        fs::write(root.join("main.js"), "export function activate() {}").unwrap();
        fs::write(root.join("l10n/en.json"), r#"{"up":"Up an octave"}"#).unwrap();
    }

    type Reading = Result<Snapshot, DevelopmentError>;

    async fn next_reading(
        watch: &Watch<Reading>,
        wanted: impl Fn(&Reading) -> bool,
    ) -> Result<Reading, WatchError> {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let update = watch.next().await?;
                if wanted(&update.result) {
                    return Ok(update.result);
                }
            }
        })
        .await
        .expect("no such reading")
    }

    #[tokio::test]
    async fn a_folder_is_followed_through_replaced_files_until_it_is_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("tool");
        write_tool(&root);
        let watch = development(Arc::new(Development::open(&root).unwrap())).unwrap();
        let first = next_reading(&watch, |reading| reading.is_ok())
            .await
            .unwrap()
            .unwrap()
            .digest;

        // Editors save by renaming over the file.
        fs::write(root.join("main.tmp"), "export function activate(foil) {}").unwrap();
        fs::rename(root.join("main.tmp"), root.join("main.js")).unwrap();
        let second = next_reading(
            &watch,
            |reading| matches!(reading, Ok(snapshot) if snapshot.digest != first),
        )
        .await
        .unwrap()
        .unwrap()
        .digest;

        // A replaced translation directory is watched again.
        fs::rename(root.join("l10n"), temp.path().join("old")).unwrap();
        next_reading(&watch, |reading| reading.is_err())
            .await
            .unwrap()
            .unwrap_err();
        fs::create_dir(root.join("l10n")).unwrap();
        fs::write(root.join("l10n/en.json"), r#"{"up":"Up an octave"}"#).unwrap();
        next_reading(
            &watch,
            |reading| matches!(reading, Ok(snapshot) if snapshot.digest == second),
        )
        .await
        .unwrap()
        .unwrap();
        fs::write(root.join("l10n/en.json"), r#"{"up":"Raise"}"#).unwrap();
        next_reading(
            &watch,
            |reading| matches!(reading, Ok(snapshot) if snapshot.digest != second),
        )
        .await
        .unwrap()
        .unwrap();

        fs::rename(&root, temp.path().join("moved")).unwrap();
        write_tool(&root);
        let ended = next_reading(&watch, |_| false).await;
        assert!(matches!(ended, Err(WatchError::RootChanged)));
    }

    #[tokio::test]
    async fn a_manual_scan_replaces_an_older_queued_reading() {
        let dir = tempfile::tempdir().unwrap();
        write_tool(dir.path());
        let root = Arc::new(Development::open(dir.path()).unwrap());
        let watch = development(root.clone()).unwrap();
        let initial = until(&watch, |value| value.is_ok()).await;
        watch.request_scan();
        assert!(watch.generation() > initial);
        fs::write(
            dir.path().join("main.js"),
            "export function activate() { return 0; }",
        )
        .unwrap();
        watch.request_scan();
        let latest = root.snapshot().unwrap().digest;
        let requested = watch.generation();
        let generation = until(
            &watch,
            |value| matches!(value, Ok(snapshot) if snapshot.digest == latest),
        )
        .await;
        assert!(generation >= requested);
    }

    #[tokio::test]
    async fn dropping_the_watch_ends_a_pending_wait() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(PolicyStore::new(dir.path().join(POLICY_FILE)));
        let watch = policy(store).unwrap();
        let updates = watch.updates();
        drop(watch);
        let ended = tokio::time::timeout(Duration::from_secs(10), updates.next())
            .await
            .unwrap();
        assert!(matches!(ended, Err(WatchError::Stopped)));
    }
}
