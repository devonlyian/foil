//! The queue of changes to the tool store. A change runs on the background executor as soon as
//! the ones queued before it for the same tool have finished, so closing the window loses none,
//! and quitting waits for them.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use async_channel::{Receiver, Sender};
use foil_extensions::Revision;
use foil_registry::packs::tools::ToolId;
use gpui_kit::App;

/// Per tool, the channel that closes when its latest write has finished.
type Running = Arc<Mutex<BTreeMap<ToolId, Receiver<()>>>>;

#[derive(Default)]
pub(super) struct Writes {
    chains: BTreeMap<ToolId, Chain>,
    /// Shared with the quit hook, which outlives the window. `None` until the first write.
    running: Option<Running>,
}

struct Chain {
    /// The revision on disk after the latest finished write; `None` if there is no record.
    on_disk: Arc<Mutex<Option<Revision>>>,
    /// Closes once the view has taken the latest result, or has gone.
    applied: Receiver<()>,
}

/// The view's side of one queued write. Dropping it does not cancel the write.
pub(super) struct Queued<T> {
    result: Receiver<T>,
    earlier: Option<Receiver<()>>,
    applied: Sender<()>,
}

impl<T> Queued<T> {
    /// The result, after the results queued before it have been taken. Drop the sender when
    /// applying it.
    pub(super) async fn finish(self) -> Option<(T, Sender<()>)> {
        let result = self.result.recv().await.ok()?;
        if let Some(earlier) = self.earlier {
            // Nothing is ever sent: the channel closing is the signal.
            earlier.recv().await.ok();
        }
        Some((result, self.applied))
    }
}

impl Writes {
    /// Whether a write is queued, running or not yet reflected in the view.
    pub(super) fn pending(&self, id: &ToolId) -> bool {
        self.chains
            .get(id)
            .is_some_and(|chain| !chain.applied.is_closed())
    }

    /// Queues `write`. It is given the revision it replaces — `saved`, the one the view knows,
    /// unless an earlier write has yet to reach the view — and returns its result along with the
    /// revision now on disk.
    pub(super) fn push<T: Send + 'static>(
        &mut self,
        id: ToolId,
        saved: Option<Revision>,
        write: impl FnOnce(Option<Revision>) -> (T, Option<Revision>) + Send + 'static,
        cx: &mut App,
    ) -> Queued<T> {
        let running = self.running.get_or_insert_with(|| {
            let running = Running::default();
            let quitting = running.clone();
            cx.on_app_quit(move |_| {
                let last: Vec<_> = lock(&quitting).values().cloned().collect();
                async move {
                    for done in last {
                        done.recv().await.ok();
                    }
                }
            })
            .detach();
            running
        });
        let (done, finished) = async_channel::bounded::<()>(1);
        let (applied, taken) = async_channel::bounded(1);
        let before = lock(running).insert(id.clone(), finished);
        let (on_disk, earlier) = match self.chains.remove(&id) {
            Some(chain)
                if !chain.applied.is_closed()
                    || before.as_ref().is_some_and(|done| !done.is_closed()) =>
            {
                (chain.on_disk, Some(chain.applied))
            }
            // Everything queued has reached the view, so its revision is the current one.
            _ => (Arc::new(Mutex::new(saved)), None),
        };
        self.chains.insert(
            id,
            Chain {
                on_disk: on_disk.clone(),
                applied: taken,
            },
        );
        let (sender, result) = async_channel::bounded(1);
        cx.background_executor()
            .spawn(async move {
                if let Some(before) = before {
                    before.recv().await.ok();
                }
                let replaced = *lock(&on_disk);
                let (outcome, now) = write(replaced);
                *lock(&on_disk) = now;
                drop(done);
                // The window may have closed; the change is on disk.
                sender.try_send(outcome).ok();
            })
            .detach();
        Queued {
            result,
            earlier,
            applied,
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write as _};
    use std::path::Path;

    use foil_extensions::store::{ToolRecord, ToolStore};
    use gpui_kit::TestAppContext;

    use super::*;

    fn record(version: &str) -> ToolRecord {
        let manifest = format!(
            r#"{{"id":"studio.transpose","name":"Transpose","version":"{version}",
            "apiVersion":1,"main":"main.js","permissions":[],
            "contributes":{{"commands":[{{"id":"up","titleKey":"up"}}]}}}}"#
        );
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, text) in [
            ("foil-extension.json", manifest.as_str()),
            ("main.js", "export function activate() {}"),
            ("l10n/en.json", r#"{"up":"Up"}"#),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        ToolRecord::new("tool.foil-ext", zip.finish().unwrap().into_inner()).unwrap()
    }

    fn store(root: &Path) -> Arc<ToolStore> {
        Arc::new(ToolStore::new(root.join("extensions/tools")).with_trust(root.join("trust.json")))
    }

    fn publish(
        writes: &mut Writes,
        store: &Arc<ToolStore>,
        record: ToolRecord,
        expected: Option<Revision>,
        cx: &mut App,
    ) -> Queued<()> {
        let (id, store) = (record.id().clone(), store.clone());
        writes.push(
            id,
            expected,
            move |_| ((), Some(store.publish(&record, expected).unwrap())),
            cx,
        )
    }

    /// Turns the tool off, or removes it, starting from the revision the view still has.
    fn follow_up(
        writes: &mut Writes,
        store: &Arc<ToolStore>,
        stale: Option<Revision>,
        remove: bool,
        cx: &mut App,
    ) -> Queued<()> {
        let id = record("1.0.0").id().clone();
        let (store, tool) = (store.clone(), id.clone());
        writes.push(
            id,
            stale,
            move |saved| {
                let saved = saved.expect("the earlier write's revision");
                if remove {
                    store.remove(&tool, saved).unwrap();
                    ((), None)
                } else {
                    ((), Some(store.disable(&tool, saved).unwrap()))
                }
            },
            cx,
        )
    }

    #[gpui_kit::test]
    fn extension_disable_behind_an_update_survives_the_closed_window(cx: &mut TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let store = store(root.path());
        let installed = store.publish(&record("1.0.0"), None).unwrap();
        let mut writes = Writes::default();
        cx.update(|cx| {
            drop(publish(
                &mut writes,
                &store,
                record("2.0.0"),
                Some(installed),
                cx,
            ));
            drop(follow_up(&mut writes, &store, Some(installed), false, cx));
        });
        drop(writes);
        cx.run_until_parked();

        let tools = store.list().unwrap();
        let tool = tools[0].record.as_ref().unwrap();
        assert_eq!(tool.package().version(), "2.0.0");
        assert!(!tool.enabled());
    }

    #[gpui_kit::test]
    fn extension_quitting_finishes_a_removal_queued_behind_an_install(cx: &mut TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let store = store(root.path());
        let mut writes = Writes::default();
        cx.update(|cx| {
            drop(publish(&mut writes, &store, record("1.0.0"), None, cx));
            drop(follow_up(&mut writes, &store, None, true, cx));
        });
        drop(writes);
        // The test scheduler otherwise times a shutdown out after a random number of steps.
        cx.executor().set_block_on_ticks(1000..=1000);
        cx.quit();

        assert!(store.list().unwrap().is_empty());
    }
}
