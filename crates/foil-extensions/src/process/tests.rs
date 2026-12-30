//! The child is a shell script replaying prepared frames.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use tempfile::TempDir;

use super::*;
use crate::protocol::{self, FromHost, Operation};

/// Consumes one length-prefixed frame from the parent without reading past it.
const TAKE_FRAME: &str = "n=$(/bin/dd bs=1 count=4 2>/dev/null | /usr/bin/od -An -tu4)\n\
                          /bin/dd bs=1 count=$((n)) of=/dev/null 2>/dev/null\n";

fn package(id: &str) -> Arc<ToolPackage> {
    let manifest = format!(
        r#"{{"id":"{id}","name":"Test","version":"1.0.0","apiVersion":1,"main":"main.js",
            "permissions":["selection.notes.read","edits.propose"],
            "contributes":{{"commands":[{{"id":"run","titleKey":"run"}}]}}}}"#
    );
    let files = BTreeMap::from([
        ("foil-extension.json".to_owned(), manifest.into_bytes()),
        (
            "main.js".to_owned(),
            b"export function activate() {}".to_vec(),
        ),
        ("l10n/en.json".to_owned(), br#"{"run":"Run"}"#.to_vec()),
    ]);
    Arc::new(ToolPackage::from_files(files).unwrap())
}

fn invoke(package: &Arc<ToolPackage>, request_id: Uuid) -> Job {
    Job::Invoke {
        package: package.clone(),
        request_id,
        command: package.commands()[0].key().clone(),
    }
}

fn frame(dir: &Path, name: &str, id: Uuid, message: FromHost, extra: &[u8]) -> String {
    let mut bytes = protocol::encode(id, &message, protocol::LIMIT).unwrap();
    bytes.extend_from_slice(extra);
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    format!("/bin/cat '{}'\n", path.display())
}

fn host(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("host");
    fs::write(&path, format!("#!/bin/sh\n{TAKE_FRAME}{body}")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

fn alive(pid: &str) -> bool {
    Command::new("/bin/kill")
        .args(["-0", pid.trim()])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

#[tokio::test]
async fn any_byte_after_done_voids_the_run() {
    for (extra, expected) in [
        (&b""[..], Ok(HostEvent::Completed)),
        (&b"x"[..], Err(HostError::Protocol)),
    ] {
        let dir = TempDir::new().unwrap();
        let id = Uuid::new_v4();
        let done = frame(dir.path(), "done", id, FromHost::Done {}, extra);
        let supervisor = Supervisor::start(host(dir.path(), &done)).unwrap();
        let mut run = supervisor.submit(invoke(&package("test.eof"), id)).unwrap();
        assert_eq!(run.next().await, expected);
    }
}

#[tokio::test]
async fn a_hung_child_times_out_and_is_reaped() {
    let dir = TempDir::new().unwrap();
    let pid = dir.path().join("pid");
    let body = format!("echo $$ > '{}'\nexec /bin/sleep 30\n", pid.display());
    let supervisor = Supervisor::start(host(dir.path(), &body)).unwrap();
    let mut run = supervisor
        .submit(invoke(&package("test.hang"), Uuid::new_v4()))
        .unwrap();
    assert_eq!(run.next().await, Err(HostError::Timeout));
    assert!(!alive(&fs::read_to_string(pid).unwrap()));
}

#[tokio::test]
async fn cancelling_reaps_the_child_and_frees_the_tool() {
    let dir = TempDir::new().unwrap();
    let pid = dir.path().join("pid");
    let id = Uuid::new_v4();
    let read = frame(dir.path(), "read", id, FromHost::ReadNotes {}, b"");
    let body = format!("echo $$ > '{}'\n{read}exec /bin/sleep 30\n", pid.display());
    let supervisor = Supervisor::start(host(dir.path(), &body)).unwrap();
    let package = package("test.cancel");
    let mut run = supervisor.submit(invoke(&package, id)).unwrap();
    assert_eq!(run.next().await, Ok(HostEvent::ReadNotes));
    assert_eq!(
        supervisor.submit(invoke(&package, id)).err(),
        Some(HostError::Busy)
    );

    run.cancel();
    supervisor.idle(package.id()).await;
    assert!(!alive(&fs::read_to_string(pid).unwrap()));
    assert_eq!(run.next().await, Err(HostError::Cancelled));
    assert!(supervisor.submit(invoke(&package, id)).is_ok());

    supervisor.shutdown().await;
    assert_eq!(
        supervisor.submit(invoke(&package, id)).err(),
        Some(HostError::Cancelled)
    );
}

#[tokio::test]
async fn a_proposal_outside_the_selection_is_never_published() {
    let dir = TempDir::new().unwrap();
    let id = Uuid::new_v4();
    let read = frame(dir.path(), "read", id, FromHost::ReadNotes {}, b"");
    let proposal = ProposalInput {
        base_revision: 7,
        operations: vec![Operation::Transpose {
            note_ids: vec![2],
            semitones: 12,
        }],
    };
    let propose = frame(dir.path(), "propose", id, FromHost::Propose(proposal), b"");
    let body = format!("{read}{TAKE_FRAME}{propose}exec /bin/sleep 30\n");
    let supervisor = Supervisor::start(host(dir.path(), &body)).unwrap();
    let mut run = supervisor
        .submit(invoke(&package("test.subset"), id))
        .unwrap();
    assert_eq!(run.next().await, Ok(HostEvent::ReadNotes));
    run.respond(Answer::Selection {
        revision: 7,
        note_ids: vec![1],
    })
    .await
    .unwrap();
    assert_eq!(
        run.next().await,
        Err(HostError::Child(FailureCode::InvalidProposal))
    );
}
