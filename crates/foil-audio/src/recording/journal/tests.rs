use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
};

use foil_project::{
    session::{
        ChannelId, Command as Edit, Param, Session,
        midi::{MidiEdit, MidiOp, MidiRecordMode},
        storage::{SaveTarget, save_project, write_recovery},
        versions::{VersionFrom, VersionOp, VersionReason},
    },
    time::Time,
};
use serde_json::{Value, json};

use super::*;
use crate::{
    MidiInputRoute, MidiInputSource,
    export::ExportJournal,
    recording::{RecordSchedule, TakeStore, storage::tests::fixture},
};

fn fixture_run(root: &Path) -> (RecordingJournal, PathBuf, PathBuf) {
    let journal = RecordingJournal::new(root.join("recovery"));
    let (session, layout) = fixture(root);
    let mut store =
        TakeStore::new(&journal, None, session.to_project_file().unwrap(), layout).unwrap();
    store.write_block(&[&[0.25; 49], &[-0.5; 98]]).unwrap();
    let directory = store.directory().to_owned();
    let record_path = directory.with_extension("json");
    drop(store);
    (journal, directory, record_path)
}

#[test]
fn discovers_saved_project_runs_and_retains_the_exact_base_snapshot() {
    let temp = tempfile::tempdir().unwrap();
    let (mut session, layout) = fixture(temp.path());
    let snapshot = session.to_project_file().unwrap();
    let project = save_project(snapshot, SaveTarget::New(temp.path().join("Song"))).unwrap();
    let registry = temp.path().join("recovery");
    let journal = RecordingJournal::new(registry.clone());
    let parent = journal.destination_parent(Some(&project));
    assert_eq!(parent, project.parent().unwrap().join("media/recordings"));
    assert!(!parent.exists() && !registry.exists());
    session
        .execute(Edit::Set(Param::Gain(ChannelId::Master), -6.))
        .unwrap();
    let snapshot = session.to_project_file().unwrap();
    let mut store = TakeStore::new(&journal, Some(&project), snapshot.clone(), layout).unwrap();
    assert_eq!(store.directory().parent(), Some(parent.as_path()));
    store.write_block(&[&[0.125], &[-0.125, 0.5]]).unwrap();
    assert!(journal.leftovers().is_empty());
    drop(store);
    // The project could be renamed after the crash. Its already claimed run remains discoverable.
    fs::rename(&project, project.with_file_name("Renamed.foil")).unwrap();
    let entry = journal.leftovers().pop().unwrap().unwrap();
    assert_eq!(entry.project_path(), Some(project.as_path()));
    assert!(entry.base_path().starts_with(&parent));
    let raw: Value = serde_json::from_slice(&fs::read(entry.base_path()).unwrap()).unwrap();
    assert!(
        raw["media"][0]["relative_path"]
            .as_str()
            .unwrap()
            .ends_with("guide-1.wav")
    );
    let restored = entry
        .read_base()
        .unwrap()
        .open(Some(entry.directory()), |_| None)
        .unwrap();
    assert_eq!(restored.value(Param::Gain(ChannelId::Master)), Some(-6.));
    assert_eq!(restored.to_project_file().unwrap(), snapshot);
}

#[test]
fn journal_base_preserves_the_inactive_working_copy_and_uses_its_media_table() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (mut session, layout) = fixture(root);
    let main = session.versions().active_branch();
    let media_id = session.media_sources()[0].id();
    let original_source = session.media_sources()[0].fingerprint().path().to_owned();
    let transition = session
        .prepare_version(VersionOp::Checkpoint {
            label: "Guide".into(),
            reason: VersionReason::Manual,
        })
        .unwrap();
    session.commit_version(transition).unwrap();
    let transition = session
        .prepare_version(VersionOp::CreateBranch {
            name: "Quiet".into(),
            from: VersionFrom::Working,
            switch: true,
        })
        .unwrap();
    session.commit_version(transition).unwrap();
    session
        .execute(Edit::Set(Param::Gain(ChannelId::Master), -12.))
        .unwrap();
    let journal = RecordingJournal::new(root.join("recovery"));
    let mut store =
        TakeStore::new(&journal, None, session.to_project_file().unwrap(), layout).unwrap();
    store.write_block(&[&[0.25; 2], &[-0.5; 4]]).unwrap();
    drop(store);
    let run = journal.leftovers().pop().unwrap().unwrap();
    let mut restored = run
        .read_base()
        .unwrap()
        .open(Some(run.directory()), |_| None)
        .unwrap();
    assert_eq!(restored.value(Param::Gain(ChannelId::Master)), Some(-12.));
    let transition = restored.prepare_version(VersionOp::Switch(main)).unwrap();
    restored.commit_version(transition).unwrap();
    assert_eq!(restored.value(Param::Gain(ChannelId::Master)), Some(0.));
    assert_eq!(
        restored.media(media_id).unwrap().fingerprint().path(),
        original_source
    );
}

#[test]
fn dropping_the_claim_reopens_the_run_even_with_a_shared_file_description() {
    let temp = tempfile::tempdir().unwrap();
    let (journal, directory, _) = fixture_run(temp.path());
    let claim = journal.leftovers().pop().unwrap().unwrap();
    // Model the descriptor a Unix child shares until it closes it during exec.
    let inherited_file = claim.claim.file.try_clone().unwrap();
    drop(claim);

    let recovered = journal.leftovers().pop().unwrap().unwrap();
    assert_eq!(recovered.directory(), directory);
    drop(inherited_file);
}

#[test]
fn rejects_tampered_or_oversized_registry_entries_without_deleting_a_valid_run() {
    let temp = tempfile::tempdir().unwrap();
    let (journal, directory, record_path) = fixture_run(temp.path());
    let bytes = fs::read(&record_path).unwrap();
    let original: Value = serde_json::from_slice(&bytes).unwrap();
    for (field, replacement) in [
        ("version", json!(VERSION + 1)),
        ("directory", json!(directory.join(".."))),
        (
            "directory",
            json!(temp.path().join(directory.file_name().unwrap())),
        ),
        ("project_path", json!("../Elsewhere.foil")),
        ("rate_hz", json!(96_000)),
        ("pass_frames", json!(0)),
        ("first_start_frame", json!(u64::MAX)),
        ("unknown", json!(true)),
        (
            "tracks",
            json!([original["tracks"][0], original["tracks"][0]]),
        ),
        ("tracks", json!([{"track": 1, "channels": 3}])),
        ("tracks", json!([{"track": 99999, "channels": 2}])),
    ] {
        let mut changed = original.clone();
        changed[field] = replacement;
        fs::write(&record_path, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert!(
            journal.leftovers().pop().unwrap().is_err(),
            "accepted {field}: {changed}"
        );
        assert!(record_path.exists() && base_path(&directory).exists());
    }
    for mandatory in ["project_path", "pass_frames"] {
        let mut changed = original.clone();
        changed.as_object_mut().unwrap().remove(mandatory);
        fs::write(&record_path, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert!(
            journal.leftovers().pop().unwrap().is_err(),
            "accepted missing {mandatory}"
        );
    }
    File::options()
        .write(true)
        .open(&record_path)
        .unwrap()
        .set_len(MAX_RECORD_BYTES + 1)
        .unwrap();
    assert!(journal.leftovers().pop().unwrap().is_err());
    let mut v1 = original;
    v1["version"] = json!(1);
    fs::write(&record_path, serde_json::to_vec(&v1).unwrap()).unwrap();
    assert_eq!(
        journal
            .leftovers()
            .pop()
            .unwrap()
            .unwrap()
            .summary()
            .unwrap()
            .common_frames,
        49
    );
}

#[test]
fn tempo_map_review_recovery_reads_version_2_and_rejects_a_changed_base() {
    let temp = tempfile::tempdir().unwrap();
    let journal = RecordingJournal::new(temp.path().join("recovery"));
    let mut session = Session::empty();
    let edit = MidiEdit::new(
        &session,
        vec![MidiOp::AddTrack {
            name: "Piano".into(),
            clips: Vec::new(),
        }],
    );
    session.execute(Edit::Midi(edit)).unwrap();
    let route = MidiInputRoute {
        track: session.channels()[0].id(),
        source: MidiInputSource::ComputerKeyboard,
        channel: None,
        monitor: false,
        mode: MidiRecordMode::Merge,
    };
    let schedule = RecordSchedule::new(Time::ZERO, None, None, 1, false)
        .compile(session.tempo(), 48_000)
        .unwrap();
    let midi = MidiSchedule::new(&route, &schedule);
    let layout =
        RecordingLayout::with_midi(48_000, Vec::new(), 0, None, false, Some(midi)).unwrap();
    let store = TakeStore::new(&journal, None, session.to_project_file().unwrap(), layout).unwrap();
    let directory = store.directory().to_owned();
    let record_path = directory.with_extension("json");
    drop(store);
    let original_base = fs::read(base_path(&directory)).unwrap();
    let current: Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    assert_eq!(current["version"], json!(3));

    let mut legacy = current.clone();
    legacy["version"] = json!(2);
    let fields = legacy["midi"].as_object_mut().unwrap();
    fields.remove("count_in_bars");
    fields.remove("tempo_digest");
    fields.insert("tempo_bpm".into(), json!(120));
    let check = |entry: &Value| {
        fs::write(&record_path, serde_json::to_vec(entry).unwrap()).unwrap();
        journal.leftovers().pop().unwrap().map(drop)
    };
    check(&legacy).unwrap();
    for (version, field, value) in [
        (2, "tempo_bpm", json!(90)),
        (2, "count_in_frames", json!(1)),
        (2, "count_in_bars", json!(1)),
        (3, "tempo_bpm", json!(120)),
    ] {
        let mut changed = legacy.clone();
        changed["version"] = json!(version);
        changed["midi"][field] = value;
        assert!(check(&changed).is_err(), "accepted {changed}");
    }
    let mut changed = current.clone();
    changed["midi"]["tempo_bpm"] = json!(120);
    assert!(check(&changed).is_err());

    fs::write(&record_path, serde_json::to_vec(&current).unwrap()).unwrap();
    let claimed = journal.leftovers().pop().unwrap().unwrap();
    claimed.read_base().unwrap();
    session.execute(Edit::SetTempo(90)).unwrap();
    write_recovery(
        session.to_project_file().unwrap(),
        &base_path(&directory),
        Some(&directory),
    )
    .unwrap();
    // A claim made before the base changed must not hand out the other map.
    let error = claimed.read_base().unwrap_err();
    assert!(error.to_string().contains("tempo map"), "{error}");
    drop(claimed);
    for entry in [&current, &legacy] {
        let error = check(entry).unwrap_err();
        assert!(error.to_string().contains("tempo map"), "{error}");
    }
    fs::write(base_path(&directory), original_base).unwrap();
    check(&current).unwrap();
}

#[test]
fn registry_publication_never_replaces_an_existing_name() {
    let temp = tempfile::tempdir().unwrap();
    let (journal, directory, record_path) = fixture_run(temp.path());
    let original = fs::read(&record_path).unwrap();
    let registry = journal.registry(false).unwrap();
    let current = journal.leftovers().pop().unwrap().unwrap();
    let attempted = RecordingJournal::register(
        &registry,
        directory,
        None,
        current.layout().clone(),
        current.tempo().clone(),
    );
    assert!(attempted.is_err());
    assert!(journal.leftovers().is_empty());
    assert_eq!(fs::read_dir(registry).unwrap().count(), 2);
    // Windows locks are mandatory, so the bytes can be compared only after the claim is released.
    drop(current);
    assert_eq!(fs::read(record_path).unwrap(), original);
}

#[cfg(unix)]
#[test]
fn rejects_symlinks_in_registry_directory_snapshot_and_sources() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let (journal, directory, record_path) = fixture_run(temp.path());
    let first_part = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "part")
        })
        .unwrap();
    for target in [
        record_path,
        base_path(&directory),
        first_part,
        directory.clone(),
    ] {
        let moved = target.with_extension("moved");
        fs::rename(&target, &moved).unwrap();
        symlink(&moved, &target).unwrap();
        assert!(
            journal.leftovers().pop().unwrap().is_err(),
            "accepted {}",
            target.display()
        );
        assert!(moved.exists());
        fs::remove_file(&target).unwrap();
        fs::rename(moved, target).unwrap();
    }
    let registry = directory.parent().unwrap();
    let moved = registry.with_extension("moved");
    fs::rename(registry, &moved).unwrap();
    symlink(&moved, registry).unwrap();
    assert!(journal.leftovers().pop().unwrap().is_err());
}

#[test]
fn handles_partial_publication_and_restart_without_changing_originals() {
    let temp = tempfile::tempdir().unwrap();
    let (session, layout) = fixture(temp.path());
    let journal = RecordingJournal::new(temp.path().join("recovery"));
    let mut store =
        TakeStore::new(&journal, None, session.to_project_file().unwrap(), layout).unwrap();
    store.write_block(&[&[0.25; 49], &[-0.5; 98]]).unwrap();
    let completed = store.finish().unwrap();
    let files = &completed.summary().files;
    let first_final = files[0].path.clone();
    let first_part = first_final.with_extension("wav.part");
    let second_part = files[1].path.with_extension("wav.part");
    fs::hard_link(&first_final, &first_part).unwrap();
    fs::rename(&files[1].path, &second_part).unwrap();
    let originals = [&first_final, &first_part, &second_part].map(|path| fs::read(path).unwrap());
    drop(completed);
    let entry = journal.leftovers().pop().unwrap().unwrap();
    assert!(journal.leftovers().is_empty());
    let first = entry.recover().unwrap();
    let first_dir = first.directory().to_owned();
    drop(first);
    let second = journal
        .leftovers()
        .pop()
        .unwrap()
        .unwrap()
        .recover()
        .unwrap();
    assert_ne!(first_dir, second.directory());
    assert_eq!(second.summary().common_frames, 49);
    assert_eq!(
        [&first_final, &first_part, &second_part].map(|path| fs::read(path).unwrap()),
        originals
    );
    drop(second);
    fs::remove_file(&first_part).unwrap();
    let mut tampered = originals[1].clone();
    tampered[58..62].copy_from_slice(&0.75_f32.to_le_bytes());
    fs::write(&first_part, &tampered).unwrap();
    let failure = journal.leftovers().pop().unwrap().unwrap_err();
    assert!(failure.to_string().contains("files differ"));
    assert_eq!(fs::read(&first_final).unwrap(), originals[0]);
    assert_eq!(fs::read(&first_part).unwrap(), tampered);
    fs::remove_file(&first_part).unwrap();
    let mut bad_header = originals[2].clone();
    bad_header[50] = b'x';
    fs::write(&second_part, &bad_header).unwrap();
    assert!(matches!(
        journal.leftovers().pop().unwrap(),
        Err(RecordingStorageError::Wav { .. })
    ));
}

#[test]
fn killed_writer_releases_lock_and_reopens_full_and_partial_passes() {
    const CHILD_ROOT: &str = "FOIL_RECORDING_STORAGE_CRASH_CHILD";
    const MARKER: &str = "foil-recording-synced";
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let root = PathBuf::from(root);
        let (session, mut layout) = fixture(&root);
        layout.pass_frames = Some(24_000);
        let journal = RecordingJournal::new(root.join("recovery"));
        let mut store =
            TakeStore::new(&journal, None, session.to_project_file().unwrap(), layout).unwrap();
        // One second is checkpointed, and another short pass is already in the files.
        store
            .write_block(&[&vec![0.125; 48_000], &vec![-0.5; 96_000]])
            .unwrap();
        store.write_block(&[&[0.25; 5], &[0.5; 10]]).unwrap();
        println!("{MARKER}");
        io::stdout().flush().unwrap();
        io::stdin().read_line(&mut String::new()).unwrap();
        drop(store);
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "recording::journal::tests::killed_writer_releases_lock_and_reopens_full_and_partial_passes", "--nocapture"])
        .env(CHILD_ROOT, temp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(
            stdout.read_line(&mut line).unwrap(),
            0,
            "child exited before checkpoint"
        );
        if line.contains(MARKER) {
            break;
        }
    }
    let root = temp.path().join("recovery");
    let journal = RecordingJournal::new(root.clone());
    let running_is_hidden = journal.leftovers().is_empty();
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    assert!(running_is_hidden);
    let entry = journal.leftovers().pop().unwrap().unwrap();
    assert!(ExportJournal::new(root).sweep().is_empty());
    assert!(
        ExportJournal::new(entry.registry().to_owned())
            .sweep()
            .is_empty()
    );
    assert!(
        ExportJournal::new(entry.directory().to_owned())
            .sweep()
            .is_empty()
    );
    let stored = entry.recover().unwrap();
    assert_eq!(stored.summary().common_frames, 48_005);
    let entry = stored.registration().unwrap();
    assert_eq!(
        entry
            .layout()
            .passes(48_005)
            .unwrap()
            .map(|pass| (
                pass.project_start_frame,
                pass.source_start_frame,
                pass.frames,
                pass.complete
            ))
            .collect::<Vec<_>>(),
        [
            (24_000, 0, 24_000, true),
            (24_000, 24_000, 24_000, true),
            (24_000, 48_000, 5, false)
        ]
    );
    let mut reader = foil_dsp::wav::WavReader::open(&stored.summary().files[0].path).unwrap();
    let mut boundary = [0.0; 2];
    assert_eq!(reader.read_at(47_999, &mut boundary).unwrap(), 2);
    assert_eq!(boundary, [0.125, 0.25]);
    stored.into_registration().unwrap().release().unwrap();
    assert!(journal.leftovers().is_empty());
}
