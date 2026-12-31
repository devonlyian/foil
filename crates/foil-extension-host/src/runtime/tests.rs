use std::{cell::RefCell, io::Cursor, io::Write, rc::Rc};

use foil_extensions::protocol::{
    self, FailureCode, FromHost, LIMIT, Mode, Operation, ProposalInput, START_LIMIT, Start, ToHost,
};
use uuid::Uuid;

use super::serve;

const BIG: u64 = (1 << 53) + 1;

#[derive(Clone, Default)]
struct Output(Rc<RefCell<Vec<u8>>>);

impl Write for Output {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn run(source: &str, mode: Mode, replies: &[ToHost]) -> Vec<FromHost> {
    let id = Uuid::new_v4();
    let start = ToHost::Start(Start {
        mode,
        source: source.into(),
        commands: vec!["up".into()],
        command: (mode == Mode::Invoke).then(|| "up".into()),
    });
    let mut input = protocol::encode(id, &start, START_LIMIT).unwrap();
    for reply in replies {
        input.extend(protocol::encode(id, reply, LIMIT).unwrap());
    }
    let output = Output::default();
    let result = serve(Box::new(Cursor::new(input)), Box::new(output.clone()));
    let bytes = output.0.borrow();
    let mut frames = bytes.as_slice();
    let mut messages = Vec::new();
    while !frames.is_empty() {
        let (echoed, message) = protocol::read::<_, FromHost>(&mut frames, LIMIT).unwrap();
        assert_eq!(echoed, id);
        messages.push(message);
    }
    assert_eq!(result.is_ok(), messages.last() == Some(&FromHost::Done {}));
    messages
}

fn command(body: &str) -> String {
    format!(
        "export function activate(foil) {{ foil.commands.register('up', async () => {{ {body} }}); }}"
    )
}

fn invoke(body: &str) -> Vec<FromHost> {
    let selection = ToHost::Selection {
        revision: 7,
        note_ids: vec![BIG, 2],
    };
    run(
        &command(body),
        Mode::Invoke,
        &[selection, ToHost::Accepted {}],
    )
}

fn failed(code: FailureCode) -> FromHost {
    FromHost::Failed { code }
}

const READ: &str = "const { revision, noteIds } = await foil.selection.notes();";
const PROPOSE: &str = "await foil.edits.propose({ baseRevision: revision, \
    operations: [{ kind: 'transpose', noteIds, semitones: 12 }] });";

fn proposal() -> FromHost {
    FromHost::Propose(ProposalInput {
        base_revision: 7,
        operations: vec![Operation::Transpose {
            note_ids: vec![BIG, 2],
            semitones: 12,
        }],
    })
}

#[test]
fn transposes_exact_identities_despite_polluted_prototypes() {
    let pollution = "Object.prototype.toJSON = () => 'forged';\
        Object.defineProperty(Array.prototype, 0, { set() { throw 1; }, configurable: true });";
    assert_eq!(
        invoke(&format!("{pollution} {READ} {PROPOSE}")),
        [FromHost::ReadNotes {}, proposal(), FromHost::Done {}]
    );
}

#[test]
fn caught_violations_and_late_errors_still_fail() {
    for (tail, code) in [
        (
            format!("try {{ {PROPOSE} }} catch {{}}"),
            FailureCode::InvalidProposal,
        ),
        (
            "try { await foil.selection.notes(); } catch {}".into(),
            FailureCode::Forbidden,
        ),
        ("throw new Error('private')".into(), FailureCode::Exception),
        ("Promise.reject(1);".into(), FailureCode::Exception),
        (
            "Promise.resolve().then(() => {}).then(() => {}).then(() => {});".into(),
            FailureCode::Exception,
        ),
        (
            "await new Promise(() => {});".into(),
            FailureCode::Exception,
        ),
        ("while (true) {}".into(), FailureCode::ResourceLimit),
        (
            "const held = []; while (true) held.push(new Array(100000).fill(1));".into(),
            FailureCode::ResourceLimit,
        ),
        (
            "const deep = () => deep(); deep();".into(),
            FailureCode::ResourceLimit,
        ),
    ] {
        assert_eq!(
            invoke(&format!("{READ} {PROPOSE} {tail}")),
            [FromHost::ReadNotes {}, proposal(), failed(code)],
            "{tail}"
        );
    }
}

#[test]
fn rejects_malformed_proposals_before_sending_them() {
    let operation = "{ kind: 'transpose', noteIds: ['2'], semitones: 1 }";
    for input in [
        format!("{{ baseRevision: revision, operations: [{operation}], extra: 1 }}"),
        format!("{{ baseRevision: 7, operations: [{operation}] }}"),
        format!("{{ baseRevision: '07', operations: [{operation}] }}"),
        "{ baseRevision: revision, operations: [{ kind: 'transpose', noteIds: ['3'], semitones: 1 }] }".into(),
        "{ baseRevision: revision, operations: [{ kind: 'transpose', noteIds: ['2', '2'], semitones: 1 }] }".into(),
        "{ baseRevision: revision, operations: [{ kind: 'transpose', noteIds: ['2'], semitones: 1.5 }] }".into(),
        "{ baseRevision: revision, operations: new Array(100000) }".into(),
    ] {
        assert_eq!(
            invoke(&format!("{READ} await foil.edits.propose({input});")),
            [FromHost::ReadNotes {}, failed(FailureCode::InvalidProposal)],
            "{input}"
        );
    }
    assert_eq!(
        invoke("await foil.edits.propose({ baseRevision: '7', operations: [] });"),
        [failed(FailureCode::InvalidProposal)]
    );
}

#[test]
fn a_refused_read_fails_the_command() {
    assert_eq!(
        run(&command(READ), Mode::Invoke, &[ToHost::Refused {}]),
        [FromHost::ReadNotes {}, failed(FailureCode::Forbidden)]
    );
}

#[test]
fn probe_checks_registration_without_project_access() {
    let register = "foil.commands.register('up', () => {});";
    let activate = |body: &str| format!("export function activate(foil) {{ {body} }}");
    for (source, expected) in [
        (command("throw 1"), FromHost::Done {}),
        (activate(""), failed(FailureCode::Registration)),
        (
            activate(&format!("{register} {register}")),
            failed(FailureCode::Registration),
        ),
        (
            activate(&format!(
                "{register} try {{ foil.commands.register('other', () => {{}}) }} catch {{}}"
            )),
            failed(FailureCode::Registration),
        ),
        (
            activate(&format!("{register} foil.selection.notes();")),
            failed(FailureCode::Forbidden),
        ),
        (
            format!("import 'os'; {}", activate(register)),
            failed(FailureCode::InvalidModule),
        ),
        (
            "export const x = 1;".into(),
            failed(FailureCode::InvalidModule),
        ),
        (
            activate(&format!(
                "for (const name of ['process', 'require', 'fetch', 'std', 'os', 'console', \
                 'setTimeout', 'queueMicrotask', 'performance']) \
                 if (name in globalThis) throw new Error(name); {register}"
            )),
            FromHost::Done {},
        ),
    ] {
        assert_eq!(run(&source, Mode::Probe, &[]), [expected], "{source}");
    }
}

#[test]
fn proposal_reads_only_dense_own_data_without_running_getters() {
    // A getter that ran would latch `Forbidden` through the second read.
    let trap = "{ enumerable: true, get() { foil.selection.notes(); return 1; } }";
    let operation = "{ kind: 'transpose', noteIds: ['2'], semitones: 1 }";
    let trap_handler = "{ getOwnPropertyDescriptor() { foil.selection.notes(); }, \
        ownKeys() { foil.selection.notes(); return []; } }";
    let propose = "await foil.edits.propose({ baseRevision: revision, operations });";
    for setup in [
        // A hole balanced by an extra key, filled from the prototype.
        "const noteIds = ['2']; noteIds.length = 2; noteIds.extra = 1; Array.prototype[1] = '9007199254740993'; \
         const operations = [{ kind: 'transpose', noteIds, semitones: 1 }];".to_owned(),
        format!(
            "const operations = []; operations.length = 1; operations.extra = 1; Array.prototype[0] = {operation};"
        ),
        format!("const operations = []; Object.defineProperty(operations, 0, {trap});"),
        format!(
            "const operations = [{operation}]; Object.defineProperty(operations[0], 'semitones', {trap});"
        ),
        format!(
            "const operations = [{operation}]; Object.defineProperty(operations[0], 'semitones', {{ get: () => 1 }}); \
             Object.defineProperty(Object.prototype, 'value', {{ get() {{ return 1; }}, configurable: true }});"
        ),
        // Proxies are refused before any trap can answer a read.
        format!("const operations = new Proxy([{operation}], {trap_handler});"),
        format!("const operations = [new Proxy({operation}, {trap_handler})];"),
        format!(
            "const operations = [{operation}]; operations[0].noteIds = new Proxy(['2'], {trap_handler});"
        ),
        format!("const operations = [{operation}]; operations[Symbol()] = 1;"),
    ] {
        let body =
            format!("const {{ revision }} = await foil.selection.notes(); {setup} {propose}");
        assert_eq!(
            invoke(&body),
            [FromHost::ReadNotes {}, failed(FailureCode::InvalidProposal)],
            "{setup}"
        );
    }
}

#[test]
fn queued_jobs_never_cross_into_the_next_phase() {
    let register = format!("foil.commands.register('up', async () => {{ {READ} {PROPOSE} }});");
    let later = |job: &str| {
        format!("Promise.resolve().then(() => {{}}).then(() => {{}}).then(() => {{ {job} }});")
    };
    let read = later("foil.selection.notes();");
    for source in [
        format!(
            "{} export function activate(foil) {{ {register} }}",
            later("")
        ),
        format!("export function activate(foil) {{ {register} {read} }}"),
        format!("export async function activate(foil) {{ {register} {read} }}"),
    ] {
        assert_eq!(
            run(&source, Mode::Invoke, &[]),
            [failed(FailureCode::Exception)],
            "{source}"
        );
    }
}

#[test]
fn settled_sync_and_async_phases_still_succeed() {
    let selection = ToHost::Selection {
        revision: 7,
        note_ids: vec![BIG, 2],
    };
    let source = format!(
        "await Promise.resolve(); export async function activate(foil) {{ \
         await Promise.resolve().then(() => {{}}); \
         foil.commands.register('up', async () => {{ {READ} {PROPOSE} }}); }}"
    );
    assert_eq!(
        run(&source, Mode::Invoke, &[selection, ToHost::Accepted {}]),
        [FromHost::ReadNotes {}, proposal(), FromHost::Done {}]
    );
    let sync = "export function activate(foil) { foil.commands.register('up', () => {}); }";
    assert_eq!(run(sync, Mode::Invoke, &[]), [FromHost::Done {}]);
}
