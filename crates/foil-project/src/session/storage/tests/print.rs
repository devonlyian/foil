use serde_json::{Value, json};

use super::*;
use crate::review::music::{ClipProperty, MusicChangeKey};
use crate::session::{
    print::{
        PrintEdit, PrintKind, PrintPlan, Tail,
        tests::{band, freeze},
    },
    timing::{TimingChange, TimingEdit},
    versions::VersionTransition,
};

const DAMAGED: &str = "invalid frozen track";
const GATE: &str = "legacy project contains rendered audio";

#[test]
fn tempo_map_frozen_originals_keep_overlap_playback() {
    let (mut session, tracks) = band();
    let change = TimingChange::PlayOverlaps(tracks[0], true);
    let edit = TimingEdit::new(&session, change).unwrap();
    session.execute(Command::Timing(Box::new(edit))).unwrap();
    freeze(&mut session, &tracks);

    let mut opened = reopened(&session);
    assert!(session.song_snapshot().matches(&opened));
    assert!(!opened.channel(tracks[0]).unwrap().play_overlaps());
    unfreeze(&mut opened, &tracks);
    assert!(opened.channel(tracks[0]).unwrap().play_overlaps());
}

fn version(session: &mut Session, op: VersionOp) {
    let ready: VersionTransition = session.prepare_version(op).unwrap();
    session.commit_version(ready).unwrap();
}

fn checkpoint(session: &mut Session) -> CheckpointId {
    let label = "Frozen".into();
    let reason = VersionReason::Manual;
    version(session, VersionOp::Checkpoint { label, reason });
    session.versions().current().head().unwrap()
}

fn unfreeze(session: &mut Session, tracks: &[ChannelId]) {
    let edit = PrintEdit::unfreeze(session, tracks).unwrap();
    session.execute(Command::Print(Box::new(edit))).unwrap();
}

/// Opens a document whose files are all where they were.
fn reopened(session: &Session) -> Session {
    let known: HashMap<_, _> = session
        .version_media()
        .map(|media| media.fingerprint())
        .map(|file| (file.path().to_owned(), file.clone()))
        .collect();
    serde_json::from_value::<ProjectFile>(document(session))
        .unwrap()
        .open(None, |path| known.get(path).cloned())
        .unwrap()
}

#[test]
fn a_frozen_song_reopens_with_its_originals_and_checkpoints() {
    let (mut session, tracks) = band();
    let before = session.song_snapshot();
    session
        .execute(Command::Set(Param::Gain(tracks[0]), -5.))
        .unwrap();
    freeze(&mut session, &tracks);
    let frozen = session.song_snapshot();
    let saved = checkpoint(&mut session);
    session.execute(Command::Mute(tracks[1])).unwrap();
    let print = session.clips()[0].id();
    let delete = Operation::Delete(Selection::Clips(vec![print]));
    let delete = ClipEdit::new(&session, delete);
    session.execute(Command::EditClips(delete)).unwrap();

    let mut opened = reopened(&session);
    assert!(session.song_snapshot().matches(&opened));
    assert_eq!(opened.channels().len(), session.channels().len());
    assert_eq!(opened.end_time(), session.end_time());
    // The deleted print is still what an untouched track would have to equal.
    let all = opened
        .media_sources()
        .iter()
        .filter(|media| media.is_rendered());
    assert_eq!(all.count(), 2);
    assert_eq!(reopened(&opened).song_snapshot().media_sources().len(), 4);
    version(&mut opened, VersionOp::Restore(saved));
    assert!(frozen.matches(&opened));
    unfreeze(&mut opened, &tracks);
    opened
        .execute(Command::Set(Param::Gain(tracks[0]), 0.))
        .unwrap();
    let changes = crate::review::music::compare(&before, &opened.song_snapshot());
    assert_eq!(changes, []);
}

#[test]
fn a_v22_song_keeps_its_exact_records_and_cannot_contain_rendered_audio() {
    let (mut session, tracks) = band();
    fix_audio(&mut session);
    checkpoint(&mut session);
    let mut legacy = document(&session);
    legacy["format_version"] = 22.into();
    assert!(!legacy.to_string().contains("\"rendered\""));
    let known = open(&legacy).unwrap();
    for key in ["media", "tracks", "versions"] {
        assert_eq!(document(&known)[key], legacy[key], "{key}");
    }

    freeze(&mut session, &tracks);
    let frozen = document(&session);
    let old = |mut doc: Value| {
        doc["format_version"] = 22.into();
        doc
    };
    assert_eq!(invalid_reason(&old(frozen.clone())), GATE);
    let mut linked = frozen.clone();
    for media in linked["media"].as_array_mut().unwrap() {
        media.as_object_mut().unwrap().remove("rendered");
    }
    assert_eq!(invalid_reason(&old(linked)), GATE);
    let mut null = frozen;
    null["tracks"][0]["frozen"] = Value::Null;
    assert!(open(&null).is_err());

    // Also where only a checkpoint has it.
    checkpoint(&mut session);
    unfreeze(&mut session, &tracks);
    let history = document(&session);
    assert!(!history["tracks"].to_string().contains("\"frozen\""));
    assert_eq!(invalid_reason(&old(history)), GATE);
}

#[test]
fn damaged_links_between_frozen_tracks_and_originals_are_refused() {
    let (mut session, tracks) = band();
    freeze(&mut session, &tracks);
    let good = document(&session);
    let rows = good["tracks"].as_array().unwrap().len();
    // Two frozen tracks, then their originals.
    assert_eq!(rows, 4);
    let archive = |doc: &Value, ix: usize| doc["tracks"][ix]["frozen"]["source"].clone();
    let check = |edit: &dyn Fn(&mut Value)| {
        let mut doc = good.clone();
        edit(&mut doc);
        assert_eq!(invalid_reason(&doc), DAMAGED);
    };
    check(&|doc| doc["tracks"][0]["frozen"]["source"] = archive(doc, 1));
    check(&|doc| doc["tracks"][0]["frozen"]["source"] = doc["tracks"][0]["id"].clone());
    check(&|doc| doc["tracks"][0]["frozen"]["source"] = doc["tracks"][1]["id"].clone());
    check(&|doc| doc["tracks"][0]["frozen"]["source"] = json!(9_999));
    check(&|doc| doc["tracks"][2]["frozen"] = doc["tracks"][1]["frozen"].clone());
    check(&|doc| doc["tracks"][2]["gain_db"] = json!(-1.));
    check(&|doc| doc["tracks"][3]["muted"] = json!(true));
    check(&|doc| doc["tracks"][0]["frozen"]["clip"] = json!(9_999));
    check(&|doc| doc["tracks"][0]["frozen"]["media"] = json!(0));
    check(&|doc| doc["tracks"][0]["frozen"]["end_ticks"] = json!(u64::MAX));
    check(&|doc| doc["tracks"][0]["frozen"]["end_ticks"] = json!(0));
    // A recorded clip of the original on the track that plays the print.
    check(&|doc| {
        let owner = doc["tracks"][0]["id"].clone();
        let original = archive(doc, 0);
        let clips = doc["clips"].as_array_mut().unwrap();
        let clip = clips.iter_mut().find(|clip| clip["track"] == original);
        let clip = clip.unwrap();
        clip["track"] = owner;
        clip["start_ticks"] = json!(clip["start_ticks"].as_u64().unwrap() + 40 * TICKS_PER_SECOND);
        clip["end_ticks"] = json!(clip["end_ticks"].as_u64().unwrap() + 40 * TICKS_PER_SECOND);
        doc["crossfades"].as_array_mut().unwrap().clear();
    });
    // One that never froze cannot stand behind it, and two cannot share a device.
    let mut twin = good.clone();
    let id = twin["tracks"][3]["instrument"]["clap"]["id"].clone();
    twin["fx"]["inserts"][0]["id"] = id;
    assert!(open(&twin).is_err());
}

#[test]
fn a_loop_through_a_hidden_original_is_refused() {
    let mut session = Session::empty();
    let file = source("a.wav", 48_000, 48_000);
    add(&mut session, vec![file], Time::ZERO, NEW_TRACK);
    session.execute(Command::AddAudioTrack).unwrap();
    let [track, other] = [0, 1].map(|ix| session.channels()[ix].id());
    for (channel, key) in [(track, other), (other, track)] {
        let unit = BuiltInEffect::Compressor.unit();
        apply_route(
            &mut session,
            RoutingOp::Insert {
                channel,
                index: 0,
                unit,
            },
        );
        if channel == track {
            let device = session.channel(track).unwrap().inserts()[0];
            apply_route(
                &mut session,
                RoutingOp::SetSidechain {
                    channel,
                    device,
                    source: Some(key),
                },
            );
        }
    }
    freeze(&mut session, &[track]);
    let mut doc = document(&session);
    assert!(open(&doc).is_ok());
    let ChannelId::Track(id) = other else {
        unreachable!()
    };
    let inserts = doc["fx"]["inserts"].as_array_mut().unwrap();
    let mut listening = inserts
        .iter()
        .find_map(|insert| insert.get("sidechain"))
        .unwrap()
        .clone();
    let ChannelId::Track(owner) = track else {
        unreachable!()
    };
    listening["track"] = owner.into();
    let insert = inserts
        .iter_mut()
        .find(|insert| insert["channel"]["track"] == id)
        .unwrap();
    insert["sidechain"] = listening;
    assert_eq!(invalid_reason(&doc), DAMAGED);
}

/// A track that plays a four-frame recording from `recovery`, frozen.
fn small_frozen_song(recovery: &Path) -> (Session, ChannelId) {
    let take = small_recording(recovery, "take.wav", 0.25);
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    add_recordings(&mut session, track, &[take]);
    let plan = PrintPlan::tracks(&session, PrintKind::Freeze, &[track], 48_000, Tail::Off).unwrap();
    let render = small_recording(recovery, "render.wav", 0.5);
    let edit = plan.complete(vec![(render, 0)]).unwrap();
    session.execute(Command::Print(Box::new(edit))).unwrap();
    (session, track)
}

fn load(path: &Path) -> Session {
    read_project(path)
        .unwrap()
        .open(path.parent(), |path| probe_recording(path).ok())
        .unwrap()
}

#[test]
fn a_saved_copy_carries_renders_and_originals_without_the_old_folders() {
    let root = tempdir().unwrap();
    let recovery = root.path().join("recovery");
    fs::create_dir(&recovery).unwrap();
    let (mut session, track) = small_frozen_song(&recovery);
    let saved = checkpoint(&mut session);
    let frozen = session.song_snapshot();
    // From here on only the checkpoint and Undo use the render.
    unfreeze(&mut session, &[track]);

    let file = session.to_project_file().unwrap();
    let first = root.path().join("First");
    assert!(matches!(
        save_project(file.clone(), SaveTarget::New(first.clone())),
        Err(StorageError::RecordingsRequireVerification)
    ));
    let (path, moved) =
        save_with_recordings(file, SaveTarget::New(first), probe_recording).unwrap();
    assert_eq!(moved.len(), 2);
    let count = |path: &Path, folder: &str| {
        let folder = path.parent().unwrap().join(MEDIA_DIR).join(folder);
        fs::read_dir(folder).unwrap().count()
    };
    assert_eq!(
        (count(&path, RENDERS_DIR), count(&path, RECORDINGS_DIR)),
        (1, 1)
    );
    session.rebase_recordings(&moved);
    assert!(recovery.join("render.wav").is_file());
    fs::remove_dir_all(&recovery).unwrap();

    session.execute(Command::Undo).unwrap();
    assert!(session.is_frozen(track));
    let playing = session
        .media_for_playback()
        .next()
        .unwrap()
        .fingerprint()
        .clone();
    assert!(playing.path().is_file());
    let compared = crate::review::music::compare(&frozen, &session.song_snapshot());
    // The copy has a new date, which counts as other audio, but the track is as frozen as before.
    let rows: Vec<_> = compared.iter().map(|row| row.key()).collect();
    assert!(
        matches!(rows[..], [MusicChangeKey::Clip(_, ClipProperty::Source)]),
        "{rows:?}"
    );
    session.execute(Command::Redo).unwrap();

    // Save As from the reopened project, then lose the first folder too.
    let opened = load(&path);
    let file = opened.to_project_file().unwrap();
    let second = root.path().join("Second");
    let (path, _) = save_with_recordings(file, SaveTarget::New(second), probe_recording).unwrap();
    assert_eq!(
        (count(&path, RENDERS_DIR), count(&path, RECORDINGS_DIR)),
        (1, 1)
    );
    fs::remove_dir_all(root.path().join("First")).unwrap();
    let mut opened = load(&path);
    version(&mut opened, VersionOp::Restore(saved));
    assert!(opened.is_frozen(track));
    assert!(opened.media_in_use().all(|media| !media.is_offline()));
    unfreeze(&mut opened, &[track]);
    assert_eq!(opened.takes().len(), 1);

    // A recovery copy refers to the files where they are.
    let recovery = root.path().join("song.recovery");
    write_recovery(opened.to_project_file().unwrap(), &recovery, None).unwrap();
    assert!(
        load(&recovery)
            .media_in_use()
            .all(|media| !media.is_offline())
    );
}

#[test]
fn a_missing_render_stops_a_save_and_a_located_one_has_to_be_float() {
    let root = tempdir().unwrap();
    let (session, _) = small_frozen_song(root.path());
    let render = session.media_for_playback().next().unwrap();
    let (id, info) = (render.id(), render.fingerprint().clone());
    let hidden = root.path().join("hidden.wav");
    fs::rename(info.path(), &hidden).unwrap();
    let file = session.to_project_file().unwrap();
    let target = root.path().join("Song");
    assert!(save_with_recordings(file, SaveTarget::New(target.clone()), probe_recording).is_err());
    assert!(!target.join("Song.foil").exists());
    fs::rename(&hidden, info.path()).unwrap();
    let mut integer = info.clone();
    integer.format = PcmFormat::I32;
    let locate = |session: &Session, file| {
        Command::RelinkMedia(MediaRelink::new(
            session,
            RelinkAction::Locate,
            vec![(id, file)],
        ))
    };
    let mut session = session;
    let refused = locate(&session, integer);
    assert!(matches!(
        session.execute(refused),
        Err(EditError::InvalidSource(_))
    ));
    let other = small_recording(root.path(), "other.wav", 0.75);
    let accepted = locate(&session, other);
    session.execute(accepted).unwrap();
    assert!(session.media(id).unwrap().is_rendered());
}

#[test]
fn muted_parts_reopen_and_older_formats_cannot_contain_them() {
    let (mut session, [_, keys]) = band();
    fix_audio(&mut session);
    let part = |session: &Session| {
        let clips = session.clips().iter();
        clips
            .map(|clip| clip.as_ref())
            .find(|clip| clip.channel() == keys)
            .unwrap()
            .id()
    };
    let id = part(&session);
    checkpoint(&mut session);
    let plain = document(&session);
    assert!(!plain.to_string().contains("\"muted\":true"));
    let mut legacy = plain.clone();
    legacy["format_version"] = 23.into();
    let known = open(&legacy).unwrap();
    for key in ["midi_clips", "midi_takes", "versions"] {
        assert_eq!(document(&known)[key], legacy[key], "{key}");
    }

    let edit = PrintEdit::mute_parts(&session, &[id], true).unwrap();
    session.execute(Command::Print(Box::new(edit))).unwrap();
    let muted = document(&session);
    let opened = open(&muted).unwrap();
    assert!(opened.clip(id).unwrap().muted());
    assert_eq!(document(&opened), muted);

    let old = |mut doc: Value| {
        doc["format_version"] = 23.into();
        doc
    };
    let gate = "legacy project contains muted MIDI clips";
    assert_eq!(invalid_reason(&old(muted.clone())), gate);
    let mut take = plain;
    let clip = take["midi_takes"].as_array_mut().unwrap();
    let mut clip = clip
        .iter_mut()
        .filter_map(|take| take.pointer_mut("/midi_clips/0"));
    clip.next().unwrap()["muted"] = true.into();
    assert_eq!(invalid_reason(&old(take)), gate);
    checkpoint(&mut session);
    let edit = PrintEdit::mute_parts(&session, &[id], false).unwrap();
    session.execute(Command::Print(Box::new(edit))).unwrap();
    assert_eq!(invalid_reason(&old(document(&session))), gate);

    let mut audio = muted;
    audio["clips"][0]["muted"] = true.into();
    assert!(open(&audio).is_err(), "only MIDI clips can be muted");
}
