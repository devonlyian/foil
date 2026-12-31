//! Parent side of tool execution: one short-lived child process per request.
//!
//! Every child is run by a dedicated thread, so callers only ever wait on channels.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use foil_registry::packs::tools::{CommandKey, ToolId, ToolPackage};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use uuid::Uuid;

use crate::protocol::{FailureCode, Mode, ProposalInput, Start};

mod child;
#[cfg(all(test, unix))]
mod tests;

/// Children alive at once across all tools, registration checks included.
const MAX_RUNS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    #[error("Another extension run is still in progress.")]
    Busy,
    #[error("The extension host could not be started.")]
    Spawn,
    #[error("The extension stopped responding.")]
    Timeout,
    #[error("The extension run was cancelled.")]
    Cancelled,
    #[error("The extension host sent an unexpected message.")]
    Protocol,
    #[error("The extension host stopped unexpectedly.")]
    Disconnected,
    #[error("The extension failed.")]
    Child(FailureCode),
}

#[derive(Clone, Debug)]
pub enum Job {
    /// Checks that the module registers every declared command.
    Probe {
        package: Arc<ToolPackage>,
        request_id: Uuid,
    },
    Invoke {
        package: Arc<ToolPackage>,
        request_id: Uuid,
        command: CommandKey,
    },
}

/// The one reply to [`HostEvent::ReadNotes`] or [`HostEvent::Propose`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Selection { revision: u64, note_ids: Vec<u64> },
    Accepted,
    Refused,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostEvent {
    ReadNotes,
    /// Provisional until [`HostEvent::Completed`].
    Propose(ProposalInput),
    /// The child finished, closed its output and exited successfully.
    Completed,
}

/// Starts children. Dropping the last clone cancels every run.
#[derive(Clone)]
pub struct Supervisor {
    shared: Arc<Shared>,
}

struct Shared {
    executable: Arc<PathBuf>,
    runtime: tokio::runtime::Handle,
    tracker: TaskTracker,
    stop: CancellationToken,
    /// Tools whose child has not been reaped yet.
    active: watch::Sender<BTreeSet<ToolId>>,
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Supervisor {
    /// `executable` is run with the single argument `--foil-extension-host`.
    pub fn start(executable: PathBuf) -> Result<Self, HostError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| HostError::Spawn)?;
        let handle = runtime.handle().clone();
        let tracker = TaskTracker::new();
        let stop = CancellationToken::new();
        let (runs, stopped) = (tracker.clone(), stop.clone());
        thread::Builder::new()
            .name("foil-extensions".into())
            .spawn(move || {
                runtime.block_on(async {
                    stopped.cancelled().await;
                    runs.close();
                    runs.wait().await;
                });
            })
            .map_err(|_| HostError::Spawn)?;
        Ok(Self {
            shared: Arc::new(Shared {
                executable: Arc::new(executable),
                runtime: handle,
                tracker,
                stop,
                active: watch::Sender::new(BTreeSet::new()),
            }),
        })
    }

    /// Starts `job` without waiting. Fails with [`HostError::Busy`] if the tool already has a
    /// child or too many children are alive; nothing is queued.
    pub fn submit(&self, job: Job) -> Result<Run, HostError> {
        let shared = &self.shared;
        if shared.stop.is_cancelled() {
            return Err(HostError::Cancelled);
        }
        let (package, request_id, command) = match job {
            Job::Probe {
                package,
                request_id,
            } => (package, request_id, None),
            Job::Invoke {
                package,
                request_id,
                command,
            } => (package, request_id, Some(command)),
        };
        let declared = |key: &CommandKey| package.commands().iter().any(|entry| entry.key() == key);
        if !command.as_ref().is_none_or(declared) {
            return Err(HostError::Protocol);
        }
        let start = Start {
            mode: if command.is_some() {
                Mode::Invoke
            } else {
                Mode::Probe
            },
            source: package.source().to_owned(),
            commands: package
                .commands()
                .iter()
                .map(|entry| entry.key().local().to_owned())
                .collect(),
            command: command.map(|key| key.local().to_owned()),
        };
        let reserved = shared.active.send_if_modified(|active| {
            active.len() < MAX_RUNS && active.insert(package.id().clone())
        });
        if !reserved {
            return Err(HostError::Busy);
        }
        let slot = Slot {
            active: shared.active.clone(),
            id: package.id().clone(),
        };

        let token = shared.stop.child_token();
        // At most a read, a proposal and the outcome.
        let (events, received) = async_channel::bounded(3);
        let (answers, replies) = mpsc::channel(1);
        let request = child::Request {
            id: request_id,
            package,
            start,
            events,
            replies,
        };
        let executable = shared.executable.clone();
        let cancel = token.clone();
        shared.tracker.spawn_on(
            async move {
                let events = request.events.clone();
                let outcome = child::run(&executable, request, cancel).await;
                // Free the tool before the caller hears the outcome, so it can run again at once.
                drop(slot);
                if let Err(error) = events.try_send(outcome.map(|()| HostEvent::Completed)) {
                    // The queue has room for every message of a run, so only a dropped run
                    // refuses one.
                    debug_assert!(error.is_closed());
                }
            },
            &shared.runtime,
        );
        Ok(Run {
            events: received,
            answers,
            awaiting: false,
            token,
        })
    }

    /// Resolves once `tool` has no child left to reap.
    pub async fn idle(&self, tool: &ToolId) {
        self.shared
            .active
            .subscribe()
            .wait_for(|active| !active.contains(tool))
            .await
            .expect("the supervisor holds the sender");
    }

    /// Cancels every run, refuses new ones and resolves once every child is reaped.
    pub async fn shutdown(&self) {
        self.shared.stop.cancel();
        self.shared
            .active
            .subscribe()
            .wait_for(BTreeSet::is_empty)
            .await
            .expect("the supervisor holds the sender");
    }
}

struct Slot {
    active: watch::Sender<BTreeSet<ToolId>>,
    id: ToolId,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.active.send_modify(|active| {
            active.remove(&self.id);
        });
    }
}

/// One submitted job. Dropping it cancels the child.
pub struct Run {
    events: async_channel::Receiver<Result<HostEvent, HostError>>,
    answers: mpsc::Sender<Answer>,
    awaiting: bool,
    token: CancellationToken,
}

impl Run {
    /// The next request or the outcome. After [`HostEvent::Completed`] or an error there is
    /// nothing more to read.
    pub async fn next(&mut self) -> Result<HostEvent, HostError> {
        let event = self.events.recv().await;
        // Whatever was already queued is void once the run is cancelled.
        if self.token.is_cancelled() {
            return Err(HostError::Cancelled);
        }
        let event = event.map_err(|_| HostError::Disconnected)??;
        self.awaiting = event != HostEvent::Completed;
        Ok(event)
    }

    /// Replies to the request last returned by [`Run::next`].
    pub async fn respond(&mut self, answer: Answer) -> Result<(), HostError> {
        if self.token.is_cancelled() {
            return Err(HostError::Cancelled);
        }
        if !std::mem::take(&mut self.awaiting) {
            return Err(HostError::Protocol);
        }
        self.answers
            .send(answer)
            .await
            .map_err(|_| HostError::Disconnected)
    }

    pub fn cancel(&self) {
        self.token.cancel();
    }

    /// Cancels this run from elsewhere while something else is waiting on it.
    pub fn cancellation(&self) -> CancellationToken {
        self.token.clone()
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.token.cancel();
    }
}
