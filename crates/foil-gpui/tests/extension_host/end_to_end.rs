//! The documented example from its `.foil-ext` file to an approved, undoable edit, and the
//! permission rules as the real file watcher reports them.

use std::{
    collections::BTreeSet,
    fs,
    io::{Cursor, Write},
    sync::Arc,
};

use foil_extensions::{
    Answer, HostError, HostEvent, Job, Revision, Supervisor,
    policy::{Capability, Grants, Policy, PolicyError, PolicyStore, Rule, Scope, Song},
    protocol::{Operation, ProposalInput},
    store::{ToolRecord, ToolStore, Trust},
    watch::{self, Update, Watch},
};
use foil_project::{
    review::proposal::{ApprovalAuthor, EditScope, GroupId, ProposalOperation, RequestScope},
    session::{
        Command, EditError, Material, Session,
        midi::{CcInput, EventId, MidiClipInput, MidiEdit, MidiOp, MidiPhrase, NoteInput},
    },
    time::Time,
};
use foil_registry::packs::tools::ToolPackage;
use uuid::Uuid;
use zip::{ZipWriter, write::SimpleFileOptions};

use super::{WAIT, next, supervisor};

const DOCS: &str = include_str!("../../../../docs/extensions.md");

/// The first `language` block below the heading that starts with `heading`.
fn documented(heading: &str, language: &str) -> &'static str {
    let (_, section) = DOCS.split_once(heading).expect(heading);
    let (_, block) = section
        .split_once(&format!("```{language}\n"))
        .expect(language);
    block.split_once("```").expect("an unclosed block").0
}

/// The inline JSON that the text puts in the translation file of `locale`.
fn documented_titles(locale: &str) -> &'static str {
    let (before, _) = DOCS
        .split_once(&format!("` in `l10n/{locale}.json`"))
        .expect(locale);
    before.rsplit_once('`').expect(locale).1
}

/// The documented example, zipped the way the guide describes.
fn documented_archive() -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default();
    writer.add_directory("l10n/", options).unwrap();
    for (name, contents) in [
        ("foil-extension.json", documented("## Example 2", "json")),
        ("main.js", documented("## Example 2", "js")),
        ("l10n/en.json", documented_titles("en")),
        ("l10n/ko.json", documented_titles("ko")),
    ] {
        writer.start_file(name, options).unwrap();
        writer.write_all(contents.as_bytes()).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

/// Installs the archive in a fresh store and returns the package as a later start reads it.
fn installed(folder: &std::path::Path) -> Arc<ToolPackage> {
    let tools = folder.join("tools");
    let trust = folder.join("extension-trust.json");
    let record = ToolRecord::new("transpose.foil-ext", documented_archive()).unwrap();
    ToolStore::new(tools.clone())
        .with_trust(trust.clone())
        .publish(&record, None)
        .unwrap();

    let listed = ToolStore::new(tools).with_trust(trust).list().unwrap();
    let [tool] = listed.as_slice() else {
        panic!("expected one tool: {listed:?}");
    };
    assert_eq!(tool.trust, Trust::Confirmed);
    let record = tool.record.as_ref().unwrap();
    assert!(record.enabled());
    assert_eq!(record.digest(), Revision::of(&documented_archive()));
    record.package().clone()
}

fn invoke_documented(package: &Arc<ToolPackage>) -> Job {
    Job::Invoke {
        package: package.clone(),
        request_id: Uuid::new_v4(),
        command: package.commands()[0].key().clone(),
    }
}

/// Runs the command, giving it `note_ids`, and returns its one proposal once it has completed.
async fn run_documented(
    supervisor: &Supervisor,
    package: &Arc<ToolPackage>,
    revision: u64,
    note_ids: &[u64],
) -> ProposalInput {
    let mut run = supervisor.submit(invoke_documented(package)).unwrap();
    assert!(matches!(next(&mut run).await, Ok(HostEvent::ReadNotes)));
    run.respond(Answer::Selection {
        revision,
        note_ids: note_ids.to_vec(),
    })
    .await
    .unwrap();
    let Ok(HostEvent::Propose(proposal)) = next(&mut run).await else {
        panic!("the example proposed nothing");
    };
    run.respond(Answer::Accepted).await.unwrap();
    assert!(matches!(next(&mut run).await, Ok(HostEvent::Completed)));
    proposal
}

/// One MIDI clip with these pitches, a velocity and length of their own, and a controller.
fn song(pitches: &[u8]) -> Session {
    let notes = pitches
        .iter()
        .zip(0u8..)
        .map(|(&pitch, n)| NoteInput::new(0, pitch, u64::from(n) * 240, 90, 70 + n))
        .collect();
    let mut session = Session::empty();
    let add = MidiOp::AddTrack {
        name: Arc::from("Keys"),
        clips: vec![MidiClipInput::new(
            "Keys",
            1_920,
            1_920,
            notes,
            vec![CcInput::new(0, 7, 0, 90)],
        )],
    };
    session
        .execute(Command::Midi(MidiEdit::new(&session, vec![add])))
        .unwrap();
    session
}

fn phrase(session: &Session) -> &MidiPhrase {
    match session.clips()[0].material() {
        Material::Midi(phrase) => phrase,
        _ => panic!("expected MIDI"),
    }
}

fn pitches(session: &Session) -> Vec<u8> {
    phrase(session)
        .notes()
        .iter()
        .map(|note| note.pitch)
        .collect()
}

/// The request for the first two notes of the song.
fn selection(session: &Session) -> EditScope {
    let clip = &session.clips()[0];
    let request = RequestScope::new(session, Uuid::new_v4(), Time::ZERO, 1_920..3_840)
        .with_selection(
            [clip.channel()],
            [clip.id()],
            phrase(session).notes()[..2].iter().map(|note| note.id),
        );
    EditScope::new(request, [ProposalOperation::EditEvents])
}

fn shifts(input: ProposalInput) -> Vec<(EventId, i16)> {
    input
        .operations
        .into_iter()
        .flat_map(
            |Operation::Transpose {
                 note_ids,
                 semitones,
             }| { note_ids.into_iter().map(move |id| (EventId(id), semitones)) },
        )
        .collect()
}

#[tokio::test]
async fn the_documented_tool_previews_applies_and_undoes_in_one_step() {
    let folder = tempfile::tempdir().unwrap();
    let package = installed(folder.path());
    let command = &package.commands()[0];
    assert_eq!(command.key().to_string(), "studio.transpose/upOctave");
    assert_eq!(command.title("en"), "Transpose up one octave");
    assert_eq!(command.title("ko"), "한 옥타브 올리기");

    let supervisor = supervisor();
    let mut run = supervisor
        .submit(Job::Probe {
            package: package.clone(),
            request_id: Uuid::new_v4(),
        })
        .unwrap();
    assert!(matches!(next(&mut run).await, Ok(HostEvent::Completed)));

    let mut session = song(&[60, 64, 67]);
    let original = phrase(&session).clone();
    let history = session.history().past().len();
    let scope = selection(&session);
    let base = session.freeze_proposal_base(&scope).unwrap();
    let request = scope.request();
    let ids: Vec<u64> = request.notes().iter().map(|id| id.0).collect();
    let input = run_documented(&supervisor, &package, request.revision(), &ids).await;
    assert!(input.validate(request.revision(), &ids));
    let proposal = base.propose_transpose(&shifts(input)).unwrap();

    let checked: BTreeSet<GroupId> = proposal.groups().iter().map(|group| group.id()).collect();
    let (preview, rows) = proposal.preview_with(&checked).unwrap();
    assert!(!rows.is_empty());
    assert_eq!(pitches(&preview), [72, 76, 67]);
    assert_eq!(phrase(&preview).cc(), original.cc());
    assert_eq!(phrase(&session), &original, "a preview changed the song");

    let author = ApprovalAuthor::new(
        command.key().to_string(),
        "foil-extension",
        package.version(),
    );
    let approval = proposal.approval(checked, author).unwrap();
    session.execute(Command::Approve(approval.clone())).unwrap();
    assert_eq!(session.history().past().len(), history + 1);
    assert_eq!(phrase(&session), phrase(&preview));
    assert_eq!(session.approvals()[0].request_id(), request.request_id());
    assert_eq!(
        session.execute(Command::Approve(approval)),
        Err(EditError::StaleProposal)
    );
    assert_eq!(session.history().past().len(), history + 1);

    session.execute(Command::Undo).unwrap();
    assert_eq!(phrase(&session), &original);
    assert_eq!(session.history().past().len(), history);
    assert!(session.approvals().is_empty());
    session.execute(Command::Redo).unwrap();
    assert_eq!(phrase(&session), phrase(&preview));
}

#[tokio::test]
async fn one_note_leaving_the_range_rejects_the_documented_tools_whole_proposal() {
    let folder = tempfile::tempdir().unwrap();
    let package = installed(folder.path());
    let session = song(&[60, 120, 67]);
    let original = phrase(&session).clone();
    let history = session.history().past().len();
    let scope = selection(&session);
    let base = session.freeze_proposal_base(&scope).unwrap();
    let request = scope.request();
    let ids: Vec<u64> = request.notes().iter().map(|id| id.0).collect();
    let input = run_documented(&supervisor(), &package, request.revision(), &ids).await;

    assert_eq!(
        base.propose_transpose(&shifts(input)).unwrap_err(),
        EditError::ProposalBounds
    );
    assert_eq!(phrase(&session), &original);
    assert_eq!(session.history().past().len(), history);
}

type Rules = Result<(Policy, Option<Revision>), PolicyError>;

/// The next wanted reading that no later change has overtaken.
async fn settled(watch: &Watch<Rules>, wanted: impl Fn(&Rules) -> bool) -> Update<Rules> {
    tokio::time::timeout(WAIT, async {
        loop {
            let update = watch.next().await.unwrap();
            if update.generation == watch.generation() && wanted(&update.result) {
                return update;
            }
        }
    })
    .await
    .expect("the watcher reported no such reading")
}

/// Saves as an editor does, by renaming a finished file over the rules.
fn edit(store: &PolicyStore, contents: &[u8]) {
    let draft = store.path().with_extension("draft");
    fs::write(&draft, contents).unwrap();
    fs::rename(draft, store.path()).unwrap();
}

#[tokio::test]
async fn rules_edited_on_disk_deny_block_and_recover_through_the_watcher() {
    let folder = tempfile::tempdir().unwrap();
    let package = installed(folder.path());
    let command = package.commands()[0].key().clone();
    let requested = package.permissions().clone();
    let store = Arc::new(PolicyStore::new(
        folder.path().join("extension-permissions.json"),
    ));
    let watch = watch::policy(store.clone()).unwrap();
    let song = Song {
        project_id: Uuid::new_v4(),
        origin: 0,
    };
    let source = Uuid::new_v4();
    let nothing_once = BTreeSet::new();
    let pending = |grants: &Grants, rules: &Policy| {
        grants.pending(rules, source, &command, &requested, song, &nothing_once)
    };

    // No file: everything is asked about.
    let first = settled(&watch, |rules| matches!(rules, Ok((_, None)))).await;
    let (unset, _) = first.result.unwrap();
    let mut grants = Grants::default();
    assert_eq!(pending(&grants, &unset).unwrap(), requested);
    for &capability in &requested {
        grants.allow_song(source, command.clone(), capability, song);
    }
    assert!(pending(&grants, &unset).unwrap().is_empty());

    // The documented rules, written by hand.
    let documented_rules = documented("## Permission rules", "json").as_bytes();
    edit(&store, documented_rules);
    let allowed_revision = Some(Revision::of(documented_rules));
    let allowed = settled(
        &watch,
        |rules| matches!(rules, Ok((_, revision)) if *revision == allowed_revision),
    )
    .await;
    assert!(allowed.generation > first.generation);
    let (allowing, _) = allowed.result.unwrap();
    assert_eq!(
        allowing.resolve(&command, Capability::ReadNotes).rule,
        Rule::Allow
    );
    assert_eq!(
        allowing.resolve(&command, Capability::ProposeEdits).rule,
        Rule::Ask
    );

    // Saving the same bytes is a new generation of the same rules.
    edit(&store, documented_rules);
    let resaved = settled(&watch, Result::is_ok).await;
    assert!(resaved.generation > allowed.generation);
    assert_eq!(resaved.result.unwrap().1, allowed_revision);

    // Denied while a command waits for its selection.
    let supervisor = supervisor();
    let mut run = supervisor.submit(invoke_documented(&package)).unwrap();
    assert!(matches!(next(&mut run).await, Ok(HostEvent::ReadNotes)));
    let mut denying = allowing.clone();
    denying.set(&Scope::All, Capability::ProposeEdits, Some(Rule::Deny));
    edit(&store, &denying.to_bytes().unwrap());
    let denied = settled(
        &watch,
        |rules| matches!(rules, Ok((rules, _)) if *rules == denying),
    )
    .await;
    assert!(denied.generation > resaved.generation);
    run.cancel();
    assert!(matches!(next(&mut run).await, Err(HostError::Cancelled)));
    drop(run);
    let (capability, decision) = pending(&grants, &denying).unwrap_err();
    assert_eq!(capability, Capability::ProposeEdits);
    assert_eq!(decision.rule, Rule::Deny);
    grants.policy_changed(&allowing, &denying);

    // A damaged file blocks and is not overwritten.
    edit(&store, b"{\"version\":1,");
    let damaged = settled(&watch, Result::is_err).await;
    assert!(damaged.generation > denied.generation);
    assert!(matches!(damaged.result, Err(PolicyError::Invalid { .. })));
    assert!(store.save(denied.result.unwrap().1, &allowing).is_err());
    assert_eq!(fs::read(store.path()).unwrap(), b"{\"version\":1,");

    // Repaired: rules apply again, and the denied grant does not come back.
    edit(&store, documented_rules);
    let repaired = settled(
        &watch,
        |rules| matches!(rules, Ok((_, revision)) if *revision == allowed_revision),
    )
    .await;
    assert!(repaired.generation > damaged.generation);
    let (repaired, _) = repaired.result.unwrap();
    assert_eq!(
        pending(&grants, &repaired).unwrap(),
        BTreeSet::from([Capability::ProposeEdits])
    );
    let proposal = run_documented(&supervisor, &package, 1, &[7]).await;
    assert_eq!(shifts(proposal), [(EventId(7), 12)]);
}
