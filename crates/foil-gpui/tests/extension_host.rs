//! The extension host through the real app binary: the pipe protocol and supervised jobs.

use std::{
    collections::BTreeMap,
    io::{ErrorKind, Read, Write},
    process::{ChildStdin, Command, Stdio},
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use foil_extensions::{
    Answer, HostError, HostEvent, Job, Run, Supervisor,
    protocol::{
        self, FailureCode, FromHost, LIMIT, Mode, Operation, ProposalInput, START_LIMIT, Start,
        ToHost,
    },
};
use foil_registry::packs::tools::{CommandKey, ToolPackage};
use serde_json::json;
use uuid::Uuid;

#[path = "extension_host/end_to_end.rs"]
mod end_to_end;

const APP: &str = env!("CARGO_BIN_EXE_foil-app");
const HOST_FLAG: &str = "--foil-extension-host";
/// Longer than the supervisor's own three second deadline.
const WAIT: Duration = Duration::from_secs(10);
/// Above 2^53, where a JavaScript number would lose the low bits.
const REVISION: u64 = (1 << 53) + 1;
const IDS: [u64; 2] = [(1 << 53) + 3, u64::MAX];
const BOTH: &[&str] = &["selection.notes.read", "edits.propose"];

const TRANSPOSE: &str = r#"
export function activate(foil) {
  foil.commands.register("up", async () => {
    const { revision, noteIds } = await foil.selection.notes();
    await foil.edits.propose({
      baseRevision: revision,
      operations: [{ kind: "transpose", noteIds, semitones: 12 }]
    });
  });
}
"#;

/// A module whose only command runs `body`, with `foil` and the helper `send(semitones, ids)`.
fn handler(body: &str) -> String {
    format!(
        r#"
export function activate(foil) {{
  foil.commands.register("up", async () => {{
    const send = async (semitones, ids) => {{
      const {{ revision, noteIds }} = selected;
      await foil.edits.propose({{
        baseRevision: revision,
        operations: [{{ kind: "transpose", noteIds: ids ?? noteIds, semitones }}]
      }});
    }};
    let selected;
    const read = async () => (selected = await foil.selection.notes());
    {body}
  }});
}}
"#
    )
}

fn package(id: &str, permissions: &[&str], source: &str) -> Arc<ToolPackage> {
    let manifest = json!({
        "id": id,
        "name": "Fixture",
        "version": "1.0.0",
        "apiVersion": 1,
        "main": "main.js",
        "permissions": permissions,
        "contributes": { "commands": [{ "id": "up", "titleKey": "title" }] },
    });
    let files = BTreeMap::from([
        (
            "foil-extension.json".to_owned(),
            serde_json::to_vec(&manifest).unwrap(),
        ),
        ("main.js".to_owned(), source.as_bytes().to_vec()),
        ("l10n/en.json".to_owned(), br#"{"title":"Up"}"#.to_vec()),
    ]);
    Arc::new(ToolPackage::from_files(files).unwrap())
}

fn probe(package: &Arc<ToolPackage>) -> Job {
    Job::Probe {
        package: package.clone(),
        request_id: Uuid::new_v4(),
    }
}

fn invoke_as(package: &Arc<ToolPackage>, request_id: Uuid) -> Job {
    Job::Invoke {
        package: package.clone(),
        request_id,
        command: CommandKey::new(package.id(), "up").unwrap(),
    }
}

fn invoke(package: &Arc<ToolPackage>) -> Job {
    invoke_as(package, Uuid::new_v4())
}

fn supervisor() -> Supervisor {
    Supervisor::start(APP.into()).unwrap()
}

async fn next(run: &mut Run) -> Result<HostEvent, HostError> {
    tokio::time::timeout(WAIT, run.next())
        .await
        .expect("the supervisor reported nothing")
}

fn selection() -> Answer {
    Answer::Selection {
        revision: REVISION,
        note_ids: IDS.to_vec(),
    }
}

/// Answers every request until the run completes or fails, and returns what it proposed.
/// A proposal counts only when the result is `Ok`.
async fn finish(mut run: Run) -> (Vec<ProposalInput>, Result<(), HostError>) {
    let mut proposals = Vec::new();
    loop {
        let answer = match next(&mut run).await {
            Ok(HostEvent::ReadNotes) => selection(),
            Ok(HostEvent::Propose(proposal)) => {
                proposals.push(proposal);
                Answer::Accepted
            }
            Ok(HostEvent::Completed) => return (proposals, Ok(())),
            Err(error) => return (proposals, Err(error)),
        };
        match run.respond(answer).await {
            // A run that already failed reports why on the next read.
            Ok(()) | Err(HostError::Cancelled | HostError::Disconnected) => {}
            Err(error) => panic!("the answer was rejected: {error}"),
        }
    }
}

async fn outcome(supervisor: &Supervisor, job: Job) -> (Vec<ProposalInput>, Result<(), HostError>) {
    finish(supervisor.submit(job).unwrap()).await
}

fn expected_proposal() -> ProposalInput {
    ProposalInput {
        base_revision: REVISION,
        operations: vec![Operation::Transpose {
            note_ids: IDS.to_vec(),
            semitones: 12,
        }],
    }
}

/// The next job of the same tool runs, so the previous child was released.
async fn assert_runs_again(supervisor: &Supervisor, id: &str) {
    let tool = package(id, BOTH, TRANSPOSE);
    let (proposals, result) = outcome(supervisor, invoke(&tool)).await;
    result.unwrap();
    assert_eq!(proposals, [expected_proposal()]);
}

#[tokio::test]
async fn probe_and_invoke_round_trip_exact_ids() {
    let supervisor = supervisor();
    let tool = package("studio.transpose", BOTH, TRANSPOSE);
    let (proposals, result) = outcome(&supervisor, probe(&tool)).await;
    result.unwrap();
    assert!(proposals.is_empty(), "a probe ran the command");

    assert_runs_again(&supervisor, "studio.transpose").await;
}

#[tokio::test]
async fn command_without_a_proposal_completes() {
    let supervisor = supervisor();
    let tool = package("studio.quiet", &[], &handler(""));
    let (proposals, result) = outcome(&supervisor, invoke(&tool)).await;
    result.unwrap();
    assert!(proposals.is_empty());
}

#[tokio::test]
async fn module_and_registration_errors_fail_the_probe() {
    use FailureCode::{Forbidden, InvalidModule, Registration};
    let supervisor = supervisor();
    let register = r#"foil.commands.register("up", () => {});"#;
    let cases = [
        (
            "syntax",
            "export function activate( {".to_owned(),
            InvalidModule,
        ),
        (
            "no activate",
            "export const x = 1;".to_owned(),
            InvalidModule,
        ),
        (
            "os import",
            format!("import \"os\";\nexport function activate(foil) {{ {register} }}"),
            InvalidModule,
        ),
        (
            "node import",
            format!("import fs from \"node:fs\";\nexport function activate(foil) {{ {register} }}"),
            InvalidModule,
        ),
        (
            "unregistered",
            "export function activate(foil) {}".to_owned(),
            Registration,
        ),
        (
            "registered twice",
            format!("export function activate(foil) {{ {register} {register} }}"),
            Registration,
        ),
        (
            "undeclared",
            format!(
                "export function activate(foil) {{ {register} foil.commands.register(\"down\", () => {{}}); }}"
            ),
            Registration,
        ),
        (
            "reads during probe",
            format!(
                "export async function activate(foil) {{ {register} try {{ await foil.selection.notes(); }} catch {{}} }}"
            ),
            Forbidden,
        ),
        (
            "proposes during probe",
            format!(
                "export async function activate(foil) {{ {register} try {{ await foil.edits.propose({{ baseRevision: \"1\", operations: [] }}); }} catch {{}} }}"
            ),
            Forbidden,
        ),
    ];
    for (name, source, expected) in cases {
        let tool = package("studio.broken", BOTH, &source);
        let (proposals, result) = outcome(&supervisor, probe(&tool)).await;
        assert!(proposals.is_empty(), "{name}");
        assert!(
            matches!(result, Err(HostError::Child(code)) if code == expected),
            "{name}: {result:?}"
        );
    }
}

#[tokio::test]
async fn the_vm_exposes_no_system_globals() {
    let supervisor = supervisor();
    let source = r#"
const names = ["process", "require", "fetch", "std", "os", "console", "print",
  "setTimeout", "setInterval", "XMLHttpRequest", "WebSocket", "Deno", "Bun"];
const found = names.filter((name) => typeof globalThis[name] !== "undefined");
if (found.length) throw new Error("exposed");
export function activate(foil) { foil.commands.register("up", () => {}); }
"#;
    let tool = package("studio.globals", &[], source);
    outcome(&supervisor, probe(&tool)).await.1.unwrap();
}

#[tokio::test]
async fn invalid_calls_never_complete_even_when_caught() {
    let supervisor = supervisor();
    let cases = [
        (
            "propose twice",
            "await read(); await send(1); try { await send(1); } catch {}",
        ),
        ("read twice", "await read(); try { await read(); } catch {}"),
        (
            "propose before read",
            "selected = { revision: \"1\", noteIds: [\"1\"] }; try { await send(1); } catch {}",
        ),
        (
            "throw after propose",
            "await read(); await send(1); throw new Error(\"/secret\");",
        ),
        (
            "reject after propose",
            "await read(); await send(1); Promise.reject(1);",
        ),
        (
            "forged id",
            "await read(); try { await send(1, [\"7\"]); } catch {}",
        ),
        (
            "duplicate id",
            "await read(); try { await send(1, [selected.noteIds[0], selected.noteIds[0]]); } catch {}",
        ),
        (
            "no ids",
            "await read(); try { await send(1, []); } catch {}",
        ),
        (
            "zero shift",
            "await read(); try { await send(0); } catch {}",
        ),
        (
            "oversized shift",
            "await read(); try { await send(65535); } catch {}",
        ),
        (
            "fractional shift",
            "await read(); try { await send(1.5); } catch {}",
        ),
        (
            "65535 digit id",
            "await read(); try { await send(1, [\"9\".repeat(65535)]); } catch {}",
        ),
        (
            "65535 ids",
            "await read(); try { await send(1, new Array(65535).fill(selected.noteIds[0])); } catch {}",
        ),
        (
            "stale base",
            "await read(); selected = { revision: \"1\", noteIds: selected.noteIds }; try { await send(1); } catch {}",
        ),
    ];
    for (name, body) in cases {
        let tool = package("studio.hostile", BOTH, &handler(body));
        let (_, result) = outcome(&supervisor, invoke(&tool)).await;
        assert!(
            matches!(&result, Err(error) if !matches!(error, HostError::Timeout)),
            "{name}: {result:?}"
        );
    }
    assert_runs_again(&supervisor, "studio.hostile").await;
}

#[tokio::test]
async fn undeclared_permissions_are_refused() {
    let supervisor = supervisor();
    let cases: [(&str, &[&str]); 3] = [
        ("none", &[]),
        ("read only", &["selection.notes.read"]),
        ("propose only", &["edits.propose"]),
    ];
    for (name, permissions) in cases {
        let tool = package("studio.greedy", permissions, TRANSPOSE);
        let (proposals, result) = outcome(&supervisor, invoke(&tool)).await;
        assert!(proposals.is_empty(), "{name}");
        assert!(result.is_err(), "{name}");
    }
}

#[tokio::test]
async fn runaway_code_fails_without_blocking_another_tool() {
    let supervisor = supervisor();
    let cases = [
        ("busy loop", "while (true) {}"),
        ("endless promise", "await new Promise(() => {});"),
        (
            "memory",
            "const all = []; while (true) all.push(new Array(100000).fill(1));",
        ),
        ("stack", "const f = () => f(); f();"),
        ("endless jobs", "while (true) await 0;"),
    ];
    for (name, body) in cases {
        let tool = package("studio.runaway", BOTH, &handler(body));
        let runaway = supervisor.submit(invoke(&tool)).unwrap();
        let healthy = package("studio.healthy", BOTH, TRANSPOSE);
        let ((_, failed), (proposals, completed)) =
            tokio::join!(finish(runaway), outcome(&supervisor, invoke(&healthy)));
        assert!(
            matches!(failed, Err(HostError::Child(_) | HostError::Timeout)),
            "{name}: {failed:?}"
        );
        completed.unwrap();
        assert_eq!(proposals, [expected_proposal()], "{name}");
    }
    assert_runs_again(&supervisor, "studio.runaway").await;
}

#[tokio::test]
async fn cancelling_a_running_command_reports_and_releases_it() {
    let supervisor = supervisor();
    let looping = package("studio.cancel", BOTH, &handler("while (true) {}"));
    let mut run = supervisor.submit(invoke(&looping)).unwrap();
    run.cancel();
    run.cancel();
    assert!(matches!(next(&mut run).await, Err(HostError::Cancelled)));
    drop(run);
    assert_runs_again(&supervisor, "studio.cancel").await;

    // Cancelled while the child waits for the parent.
    let waiting = package("studio.cancel", BOTH, TRANSPOSE);
    let mut run = supervisor.submit(invoke(&waiting)).unwrap();
    assert!(matches!(next(&mut run).await, Ok(HostEvent::ReadNotes)));
    run.cancel();
    assert!(matches!(next(&mut run).await, Err(HostError::Cancelled)));
    drop(run);
    assert_runs_again(&supervisor, "studio.cancel").await;
}

#[tokio::test]
async fn an_unanswered_request_times_out() {
    let supervisor = supervisor();
    let tool = package("studio.slow", BOTH, TRANSPOSE);
    let mut run = supervisor.submit(invoke(&tool)).unwrap();
    assert!(matches!(next(&mut run).await, Ok(HostEvent::ReadNotes)));
    assert!(matches!(next(&mut run).await, Err(HostError::Timeout)));
    assert_runs_again(&supervisor, "studio.slow").await;
}

#[tokio::test]
async fn one_job_per_tool_and_four_in_total() {
    let supervisor = supervisor();
    let tools: Vec<_> = (0..5)
        .map(|n| package(&format!("studio.tool{n}"), BOTH, TRANSPOSE))
        .collect();
    let first = supervisor.submit(invoke(&tools[0])).unwrap();
    assert!(matches!(
        supervisor.submit(invoke(&tools[0])),
        Err(HostError::Busy)
    ));
    let mut runs = vec![first];
    for tool in &tools[1..4] {
        runs.push(supervisor.submit(invoke(tool)).unwrap());
    }
    assert!(matches!(
        supervisor.submit(probe(&tools[4])),
        Err(HostError::Busy)
    ));
    for run in runs {
        finish(run).await.1.unwrap();
    }
}

/// A host process driven frame by frame.
struct Raw {
    child: std::process::Child,
    stdin: Option<ChildStdin>,
    frames: mpsc::Receiver<Option<(Uuid, FromHost)>>,
}

impl Raw {
    fn start() -> Self {
        let mut child = Command::new(APP)
            .arg(HOST_FLAG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let mut stdout = child.stdout.take().unwrap();
        let (sender, frames) = mpsc::channel();
        thread::spawn(move || {
            loop {
                let mut length = [0; 4];
                let frame = stdout.read_exact(&mut length).is_ok().then(|| {
                    let length = u32::from_le_bytes(length) as usize;
                    assert!(length <= LIMIT, "the host wrote an oversized frame");
                    let mut payload = vec![0; length];
                    stdout.read_exact(&mut payload).unwrap();
                    protocol::decode::<FromHost>(&payload).unwrap()
                });
                let closed = frame.is_none();
                // Sending fails once the test has dropped the host.
                if sender.send(frame).is_err() || closed {
                    return;
                }
            }
        });
        Self {
            child,
            stdin,
            frames,
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        // The host may exit before it takes everything.
        if let Err(error) = self.stdin.as_mut().unwrap().write_all(bytes) {
            assert_eq!(error.kind(), ErrorKind::BrokenPipe, "{error}");
        }
    }

    /// The next frame, or `None` once the host closes its output.
    fn frame(&mut self) -> Option<(Uuid, FromHost)> {
        self.frames
            .recv_timeout(WAIT)
            .expect("the host neither answered nor closed its output")
    }

    fn rest(&mut self) -> Vec<FromHost> {
        std::iter::from_fn(|| self.frame().map(|(_, message)| message)).collect()
    }

    fn exit_code(mut self) -> Option<i32> {
        self.stdin = None;
        self.child.wait().unwrap().code()
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        // Both also succeed for a host that has already exited.
        let reaped = self.child.kill().and_then(|()| self.child.wait());
        // A second panic while unwinding would abort and hide the first.
        if !thread::panicking() {
            reaped.expect("the host could not be reaped");
        }
    }
}

fn start(mode: Mode, source: &str) -> ToHost {
    ToHost::Start(Start {
        mode,
        source: source.to_owned(),
        commands: vec!["up".to_owned()],
        command: (mode == Mode::Invoke).then(|| "up".to_owned()),
    })
}

fn framed(payload: &[u8]) -> Vec<u8> {
    let mut bytes = u32::try_from(payload.len()).unwrap().to_le_bytes().to_vec();
    bytes.extend_from_slice(payload);
    bytes
}

fn message(value: serde_json::Value) -> Vec<u8> {
    framed(&serde_json::to_vec(&value).unwrap())
}

#[test]
fn a_well_formed_probe_is_answered_under_its_request_id() {
    let id = Uuid::new_v4();
    let mut host = Raw::start();
    host.write(&protocol::encode(id, &start(Mode::Probe, TRANSPOSE), START_LIMIT).unwrap());
    assert_eq!(host.frame(), Some((id, FromHost::Done {})));
    assert_eq!(host.frame(), None);
    assert_eq!(host.exit_code(), Some(0));
}

#[test]
fn a_malformed_first_frame_ends_the_host() {
    let id = Uuid::new_v4().to_string();
    let good = json!({
        "protocol": 1, "requestId": id, "kind": "start",
        "mode": "probe", "source": TRANSPOSE, "commands": ["up"],
    });
    let with = |key: &str, value: serde_json::Value| {
        let mut frame = good.clone();
        frame[key] = value;
        message(frame)
    };
    let text = serde_json::to_string(&good).unwrap();
    let duplicate = format!("{},\"mode\":\"probe\"}}", text.strip_suffix('}').unwrap());
    let mut invalid_utf8 = text.clone().into_bytes();
    let at = text.find("activate").unwrap();
    invalid_utf8[at] = 0xff;
    let whole = message(good.clone());

    // With `open`, the host must refuse without waiting for more input.
    let cases: Vec<(&str, Vec<u8>, bool)> = vec![
        ("nothing", Vec::new(), false),
        ("short length", vec![1, 0], false),
        ("short payload", whole[..whole.len() - 1].to_vec(), false),
        (
            "length over the limit",
            u32::try_from(START_LIMIT + 1)
                .unwrap()
                .to_le_bytes()
                .to_vec(),
            true,
        ),
        ("largest length", u32::MAX.to_le_bytes().to_vec(), true),
        ("not JSON", framed(b"not json"), false),
        (
            "two values",
            framed(format!("{text}{{}}").as_bytes()),
            false,
        ),
        ("invalid UTF-8", framed(&invalid_utf8), false),
        ("duplicate field", framed(duplicate.as_bytes()), false),
        ("unknown field", with("path", json!("/tmp")), false),
        ("other protocol", with("protocol", json!(2)), false),
        ("malformed request id", with("requestId", json!("1")), false),
        (
            "nil request id",
            with("requestId", json!(Uuid::nil().to_string())),
            false,
        ),
        ("unknown kind", with("kind", json!("run")), false),
        ("unknown mode", with("mode", json!("eval")), false),
        ("probe with a command", with("command", json!("up")), false),
        (
            "invoke without a command",
            with("mode", json!("invoke")),
            false,
        ),
        (
            "answer before start",
            message(json!({ "protocol": 1, "requestId": id, "kind": "accepted" })),
            false,
        ),
    ];
    for (name, bytes, open) in cases {
        let mut host = Raw::start();
        host.write(&bytes);
        if !open {
            host.stdin = None;
        }
        let frames = host.rest();
        assert!(
            frames
                .iter()
                .all(|frame| matches!(frame, FromHost::Failed { .. })),
            "{name}: {frames:?}"
        );
        assert_eq!(host.exit_code(), Some(2), "{name}");
    }
}

#[test]
fn a_bad_selection_reply_yields_no_proposal() {
    let id = Uuid::new_v4();
    let good = json!({
        "protocol": 1, "requestId": id.to_string(), "kind": "selection",
        "revision": REVISION.to_string(), "noteIds": [IDS[0].to_string()],
    });
    let with = |key: &str, value: serde_json::Value| {
        let mut frame = good.clone();
        frame[key] = value;
        message(frame)
    };
    let text = serde_json::to_string(&good).unwrap();
    let duplicate = format!("{},\"noteIds\":[]}}", text.strip_suffix('}').unwrap());
    let whole = message(good.clone());
    let cases = [
        (
            "other request id",
            with("requestId", json!(Uuid::new_v4().to_string())),
        ),
        ("numeric revision", with("revision", json!(1))),
        ("leading zero", with("revision", json!("01"))),
        ("signed id", with("noteIds", json!(["+1"]))),
        (
            "id past u64",
            with("noteIds", json!(["18446744073709551616"])),
        ),
        (
            "65535 digit id",
            with("noteIds", json!(["9".repeat(65535)])),
        ),
        ("unknown field", with("title", json!("x"))),
        ("duplicate field", framed(duplicate.as_bytes())),
        ("truncated", whole[..whole.len() - 1].to_vec()),
        (
            "length over the limit",
            u32::try_from(LIMIT + 1).unwrap().to_le_bytes().to_vec(),
        ),
    ];
    for (name, bytes) in cases {
        let mut host = Raw::start();
        host.write(&protocol::encode(id, &start(Mode::Invoke, TRANSPOSE), START_LIMIT).unwrap());
        assert_eq!(host.frame(), Some((id, FromHost::ReadNotes {})), "{name}");
        host.write(&bytes);
        host.stdin = None;
        let frames = host.rest();
        assert!(
            frames
                .iter()
                .all(|frame| matches!(frame, FromHost::Failed { .. })),
            "{name}: {frames:?}"
        );
    }
}

#[test]
fn the_parent_parser_rejects_malformed_host_frames() {
    let id = Uuid::new_v4().to_string();
    let good = json!({
        "protocol": 1, "requestId": id, "kind": "propose",
        "baseRevision": REVISION.to_string(),
        "operations": [{
            "kind": "transpose",
            "noteIds": [IDS[0].to_string(), IDS[1].to_string()],
            "semitones": 12,
        }],
    });
    let text = serde_json::to_string(&good).unwrap();
    let (_, parsed) = protocol::decode::<FromHost>(text.as_bytes()).unwrap();
    assert_eq!(parsed, FromHost::Propose(expected_proposal()));
    let written = protocol::encode(Uuid::parse_str(&id).unwrap(), &parsed, LIMIT).unwrap();
    let written: serde_json::Value = serde_json::from_slice(&written[4..]).unwrap();
    assert_eq!(written, good);

    let replaced = |from: &str, to: &str| {
        let changed = text.replacen(from, to, 1);
        assert_ne!(changed, text, "{from}");
        changed.into_bytes()
    };
    let revision = format!("\"{REVISION}\"");
    let mut invalid_utf8 = text.clone().into_bytes();
    let at = text.find("transpose").unwrap();
    invalid_utf8[at] = 0xff;
    let cases = [
        ("unknown field", replaced("{", "{\"author\":\"x\",")),
        (
            "unknown operation field",
            replaced("\"semitones\"", "\"group\":1,\"semitones\""),
        ),
        (
            "duplicate field",
            replaced(
                "\"baseRevision\"",
                "\"baseRevision\":\"1\",\"baseRevision\"",
            ),
        ),
        ("duplicate kind", replaced("{", "{\"kind\":\"done\",")),
        (
            "numeric revision",
            replaced(&revision, &REVISION.to_string()),
        ),
        ("leading zero", replaced(&revision, "\"01\"")),
        (
            "revision past u64",
            replaced(&revision, "\"18446744073709551616\""),
        ),
        (
            "65535 digit revision",
            replaced(&revision, &format!("\"{}\"", "9".repeat(65535))),
        ),
        (
            "shift past i16",
            replaced("\"semitones\":12", "\"semitones\":65535"),
        ),
        (
            "other protocol",
            replaced("\"protocol\":1", "\"protocol\":2"),
        ),
        ("nil request id", replaced(&id, &Uuid::nil().to_string())),
        ("trailing value", format!("{text}{{}}").into_bytes()),
        ("truncated", text.as_bytes()[..text.len() - 1].to_vec()),
        ("invalid UTF-8", invalid_utf8),
    ];
    for (name, payload) in cases {
        assert!(protocol::decode::<FromHost>(&payload).is_err(), "{name}");
    }

    let whole = framed(text.as_bytes());
    let oversized = u32::try_from(LIMIT + 1).unwrap().to_le_bytes();
    for (name, bytes) in [
        ("short length", &whole[..3]),
        ("short payload", &whole[..whole.len() - 1]),
        ("length over the limit", &oversized[..]),
    ] {
        let mut input = bytes;
        assert!(
            protocol::read::<_, FromHost>(&mut input, LIMIT).is_err(),
            "{name}"
        );
    }
}

/// A supervisor whose child is a script, for frames the real host never writes.
#[cfg(unix)]
mod forged_host {
    use std::{fs, os::unix::fs::PermissionsExt};

    use super::*;

    /// Reads one parent frame before writing each chunk, then exits.
    const SCRIPT: &str = r#"#!/usr/bin/perl
binmode STDIN;
binmode STDOUT;
$| = 1;
for (my $i = 0; -e "$0.$i"; $i++) {
    read(STDIN, my $length, 4) == 4 or exit 1;
    read(STDIN, my $payload, unpack("V", $length));
    open my $file, "<", "$0.$i" or exit 1;
    binmode $file;
    local $/;
    print scalar <$file>;
}
"#;

    async fn run(
        id: Uuid,
        permissions: &[&str],
        probing: bool,
        chunks: &[Vec<u8>],
    ) -> (Vec<ProposalInput>, Result<(), HostError>) {
        let folder = tempfile::tempdir().unwrap();
        let script = folder.path().join("host");
        fs::write(&script, SCRIPT).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        for (index, chunk) in chunks.iter().enumerate() {
            fs::write(folder.path().join(format!("host.{index}")), chunk).unwrap();
        }
        let supervisor = Supervisor::start(script).unwrap();
        let tool = package("studio.forged", permissions, TRANSPOSE);
        let job = if probing {
            Job::Probe {
                package: tool,
                request_id: id,
            }
        } else {
            invoke_as(&tool, id)
        };
        outcome(&supervisor, job).await
    }

    fn reply(id: Uuid, message: &FromHost) -> Vec<u8> {
        protocol::encode(id, message, LIMIT).unwrap()
    }

    fn propose(id: Uuid, revision: u64, note_ids: &[u64], semitones: i16) -> Vec<u8> {
        reply(
            id,
            &FromHost::Propose(ProposalInput {
                base_revision: revision,
                operations: vec![Operation::Transpose {
                    note_ids: note_ids.to_vec(),
                    semitones,
                }],
            }),
        )
    }

    #[tokio::test]
    async fn a_scripted_exchange_that_follows_the_protocol_completes() {
        let id = Uuid::new_v4();
        let chunks = [
            reply(id, &FromHost::ReadNotes {}),
            propose(id, REVISION, &IDS, 12),
            reply(id, &FromHost::Done {}),
        ];
        let (proposals, result) = run(id, BOTH, false, &chunks).await;
        result.unwrap();
        assert_eq!(proposals, [expected_proposal()]);
    }

    #[tokio::test]
    async fn the_supervisor_rejects_a_child_that_breaks_the_protocol() {
        let id = Uuid::new_v4();
        let other = Uuid::new_v4();
        let read = || reply(id, &FromHost::ReadNotes {});
        let done = || reply(id, &FromHost::Done {});
        let good = || propose(id, REVISION, &IDS, 12);
        let joined = |a: Vec<u8>, b: Vec<u8>| [a, b].concat();
        let oversized = u32::try_from(LIMIT + 1).unwrap().to_le_bytes().to_vec();
        let cases: Vec<(&str, Vec<Vec<u8>>)> = vec![
            ("forged request id", vec![reply(other, &FromHost::Done {})]),
            ("propose before read", vec![good(), done()]),
            ("read twice", vec![read(), read(), done()]),
            ("propose twice", vec![read(), good(), good(), done()]),
            (
                "forged note id",
                vec![read(), propose(id, REVISION, &[7], 12), done()],
            ),
            (
                "repeated note id",
                vec![read(), propose(id, REVISION, &[IDS[0], IDS[0]], 12), done()],
            ),
            (
                "stale revision",
                vec![read(), propose(id, 1, &IDS, 12), done()],
            ),
            (
                "zero shift",
                vec![read(), propose(id, REVISION, &IDS, 0), done()],
            ),
            (
                "shift past an octave range",
                vec![read(), propose(id, REVISION, &IDS, 128), done()],
            ),
            ("byte after done", vec![joined(done(), vec![0])]),
            ("frame after done", vec![joined(done(), done())]),
            (
                "byte after a proposal's done",
                vec![read(), good(), joined(done(), vec![0])],
            ),
            (
                "failure after a proposal",
                vec![
                    read(),
                    good(),
                    reply(
                        id,
                        &FromHost::Failed {
                            code: FailureCode::Exception,
                        },
                    ),
                ],
            ),
            ("exit without done", vec![read(), good()]),
            ("truncated frame", vec![done()[..5].to_vec()]),
            ("oversized frame", vec![oversized]),
            ("not JSON", vec![framed(b"garbage")]),
        ];
        for (name, chunks) in cases {
            let (_, result) = run(id, BOTH, false, &chunks).await;
            assert!(
                matches!(&result, Err(error) if !matches!(error, HostError::Timeout)),
                "{name}: {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn the_supervisor_enforces_mode_and_permissions_itself() {
        let id = Uuid::new_v4();
        let read = reply(id, &FromHost::ReadNotes {});
        let done = reply(id, &FromHost::Done {});

        let chunks = [read.clone(), done.clone()];
        let (_, probed) = run(id, BOTH, true, &chunks).await;
        assert!(probed.is_err(), "a probe read the selection");
        let (_, unpermitted) = run(id, &[], false, &chunks).await;
        assert!(unpermitted.is_err(), "read without permission");

        let chunks = [read, propose(id, REVISION, &IDS, 12), done];
        let (proposals, result) = run(id, &["selection.notes.read"], false, &chunks).await;
        assert!(proposals.is_empty());
        assert!(result.is_err(), "proposed without permission");
    }
}
