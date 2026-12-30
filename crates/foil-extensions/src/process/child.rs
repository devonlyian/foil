//! One child from spawn to reap. Nothing the child says is trusted.

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use foil_registry::packs::tools::{Capability, ToolPackage};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{Answer, HostError, HostEvent};
use crate::protocol::{self, FailureCode, FromHost, Mode, Start, ToHost};

/// Covers the whole run, from spawn to exit.
const DEADLINE: Duration = Duration::from_secs(3);

pub(super) struct Request {
    pub id: Uuid,
    pub package: Arc<ToolPackage>,
    pub start: Start,
    pub events: async_channel::Sender<Result<HostEvent, HostError>>,
    pub replies: mpsc::Receiver<Answer>,
}

/// Runs the request and returns only after the child has been reaped.
pub(super) async fn run(
    executable: &Path,
    request: Request,
    cancel: CancellationToken,
) -> Result<(), HostError> {
    if cancel.is_cancelled() {
        return Err(HostError::Cancelled);
    }
    // Unrelated to the app and the project, and removed after the child is gone.
    let directory = tempfile::tempdir().map_err(|_| HostError::Spawn)?;
    let mut command = Command::new(executable);
    command
        .arg("--foil-extension-host")
        .env_clear()
        .current_dir(directory.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
    }
    let mut child = command.spawn().map_err(|_| HostError::Spawn)?;

    // Cancellation and the deadline race every pipe operation and the wait for exit. Dropping
    // the exchange closes both pipes.
    let outcome = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(HostError::Cancelled),
        () = tokio::time::sleep(DEADLINE) => Err(HostError::Timeout),
        outcome = exchange(&mut child, request) => outcome,
    };
    if outcome.is_err() {
        // Also succeeds if the child has already exited. `kill_on_drop` retries a failure.
        child.kill().await.map_err(|_| HostError::Disconnected)?;
    }
    outcome
}

async fn exchange(child: &mut Child, request: Request) -> Result<(), HostError> {
    let Request {
        id,
        package,
        start,
        events,
        mut replies,
    } = request;
    let (Some(mut input), Some(mut output)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(HostError::Spawn);
    };
    let permits = |capability| package.permissions().contains(&capability);
    let invoke = start.mode == Mode::Invoke;
    send(&mut input, id, &ToHost::Start(start), protocol::START_LIMIT).await?;

    let mut selection: Option<(u64, Vec<u64>)> = None;
    let mut proposed = false;
    let mut refused = false;
    loop {
        match receive(&mut output, id).await? {
            FromHost::ReadNotes {} => {
                if !invoke || !permits(Capability::ReadNotes) {
                    return Err(HostError::Child(FailureCode::Forbidden));
                }
                if selection.is_some() || refused {
                    return Err(HostError::Protocol);
                }
                let reply = match ask(&events, &mut replies, HostEvent::ReadNotes).await? {
                    Answer::Selection { revision, note_ids } => {
                        selection = Some((revision, note_ids.clone()));
                        ToHost::Selection { revision, note_ids }
                    }
                    Answer::Refused => {
                        refused = true;
                        ToHost::Refused {}
                    }
                    Answer::Accepted => return Err(HostError::Protocol),
                };
                send(&mut input, id, &reply, protocol::LIMIT).await?;
            }
            FromHost::Propose(proposal) => {
                if !invoke || !permits(Capability::ProposeEdits) {
                    return Err(HostError::Child(FailureCode::Forbidden));
                }
                let Some((revision, note_ids)) = selection.as_ref().filter(|_| !proposed) else {
                    return Err(HostError::Protocol);
                };
                if !proposal.validate(*revision, note_ids) {
                    return Err(HostError::Child(FailureCode::InvalidProposal));
                }
                proposed = true;
                let reply = match ask(&events, &mut replies, HostEvent::Propose(proposal)).await? {
                    Answer::Accepted => ToHost::Accepted {},
                    Answer::Refused => {
                        refused = true;
                        ToHost::Refused {}
                    }
                    Answer::Selection { .. } => return Err(HostError::Protocol),
                };
                send(&mut input, id, &reply, protocol::LIMIT).await?;
            }
            FromHost::Done {} => break,
            FromHost::Failed { code } => return Err(HostError::Child(code)),
        }
    }

    // Done must be the last byte, and only a clean exit completes the run.
    let mut extra = [0];
    match output.read(&mut extra).await {
        Ok(0) => {}
        Ok(_) => return Err(HostError::Protocol),
        Err(_) => return Err(HostError::Disconnected),
    }
    drop(input);
    let status = child.wait().await.map_err(|_| HostError::Disconnected)?;
    if !status.success() {
        return Err(HostError::Disconnected);
    }
    // A child that carries on after being refused publishes nothing.
    if refused {
        return Err(HostError::Child(FailureCode::Forbidden));
    }
    Ok(())
}

async fn ask(
    events: &async_channel::Sender<Result<HostEvent, HostError>>,
    replies: &mut mpsc::Receiver<Answer>,
    event: HostEvent,
) -> Result<Answer, HostError> {
    events
        .send(Ok(event))
        .await
        .map_err(|_| HostError::Cancelled)?;
    replies.recv().await.ok_or(HostError::Cancelled)
}

async fn send(
    input: &mut ChildStdin,
    id: Uuid,
    message: &ToHost,
    limit: usize,
) -> Result<(), HostError> {
    let frame = protocol::encode(id, message, limit).map_err(|_| HostError::Protocol)?;
    input
        .write_all(&frame)
        .await
        .map_err(|_| HostError::Disconnected)?;
    input.flush().await.map_err(|_| HostError::Disconnected)
}

async fn receive(output: &mut ChildStdout, id: Uuid) -> Result<FromHost, HostError> {
    let mut length = [0; 4];
    output
        .read_exact(&mut length)
        .await
        .map_err(|_| HostError::Disconnected)?;
    let length = u32::from_le_bytes(length) as usize;
    if length > protocol::LIMIT {
        return Err(HostError::Protocol);
    }
    let mut payload = vec![0; length];
    output
        .read_exact(&mut payload)
        .await
        .map_err(|_| HostError::Protocol)?;
    match protocol::decode(&payload) {
        Ok((answered, message)) if answered == id => Ok(message),
        _ => Err(HostError::Protocol),
    }
}
