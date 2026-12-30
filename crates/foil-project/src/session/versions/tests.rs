use super::*;
use crate::session::{
    editing::{ClipEdit, Operation, Selection},
    fixtures::{NEW_TRACK, add, media, source},
    midi::{CcInput, MidiClipInput, NoteInput, PIANO_NAME},
    routing::{AuKey, PluginKey, RoutingEdit, RoutingOp},
    storage::{SaveTarget, read_project, recovery_path, save_project, write_recovery},
};

fn apply(session: &mut Session, op: VersionOp) {
    let prepared = session.prepare_version(op).unwrap();
    session.commit_version(prepared).unwrap();
}

#[test]
fn versions_restore_preserves_the_checkpoint_tree_and_is_one_edit() {
    let mut session = Session::empty();
    let gain = Param::Gain(ChannelId::Master);
    apply(
        &mut session,
        VersionOp::Checkpoint {
            label: "Original".into(),
            reason: VersionReason::Manual,
        },
    );
    let original = session.versions().current().head().unwrap();
    session.execute(Command::Set(gain, -6.)).unwrap();
    apply(
        &mut session,
        VersionOp::Checkpoint {
            label: "Quieter".into(),
            reason: VersionReason::Manual,
        },
    );
    let later = session.versions().current().head().unwrap();
    let before = session.history().past().len();
    apply(&mut session, VersionOp::Restore(original));
    assert_eq!(session.value(gain), Some(0.));
    assert_eq!(session.history().past().len(), before + 1);
    assert_eq!(session.versions().current().head(), Some(later));
    assert_eq!(
        session.versions().checkpoint(later).unwrap().parent(),
        Some(original)
    );
    let safety = session.versions().checkpoints().next_back().unwrap();
    assert_eq!(safety.reason(), VersionReason::BeforeRestore);
    assert_eq!(safety.song().value(gain), Some(-6.));
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.value(gain), Some(-6.));
    session.execute(Command::Redo).unwrap();
    assert_eq!(session.value(gain), Some(0.));
}

#[test]
fn versions_tempo_map_stretch_setting_and_track_mode_restore_independently_of_tempo() {
    use crate::{
        review::music::{ChannelProperty, MusicChangeKey as Key},
        session::timing::{AudioTempo, TimingChange, TimingEdit},
    };
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    let mode = session.channels()[0].tempo_mode();
    apply(
        &mut session,
        VersionOp::Checkpoint {
            label: "Original".into(),
            reason: VersionReason::Manual,
        },
    );
    let original = session.versions().current().head().unwrap();
    for change in [
        TimingChange::TrackMode(track, AudioTempo::Stretch),
        TimingChange::StretchNewTracks(true),
    ] {
        let edit = TimingEdit::new(&session, change).unwrap();
        session.execute(Command::Timing(Box::new(edit))).unwrap();
    }
    session.execute(Command::SetTempo(90)).unwrap();

    let picked = [
        Key::Channel(track, ChannelProperty::TempoMode),
        Key::StretchNewTracks,
    ];
    let selection =
        ChangeSelection::new(&session, RestoreSource::Checkpoint(original), picked.into());
    apply(&mut session, VersionOp::RestoreChanges(selection));
    assert_eq!(session.channels()[0].tempo_mode(), mode);
    assert!(!session.stretch_new_tracks());
    assert_eq!(session.tempo().initial_rate().bpm(), 90.);
}

#[test]
fn versions_tempo_map_merge_keeps_independent_columns_and_disputes_the_same_one() {
    use crate::{
        review::music::MusicChangeKey as Key,
        session::timing::{TimingChange, TimingEdit},
    };
    let mut session = Session::empty();
    let main = session.versions().active_branch();
    apply(
        &mut session,
        VersionOp::CreateBranch {
            name: "Faster".into(),
            from: VersionFrom::Working,
            switch: true,
        },
    );
    let faster = session.versions().active_branch();
    session.execute(Command::SetTempo(150)).unwrap();
    apply(&mut session, VersionOp::Switch(main));
    let edit = TimingEdit::new(&session, TimingChange::StretchNewTracks(true)).unwrap();
    session.execute(Command::Timing(Box::new(edit))).unwrap();

    let independent = session.merge_request(faster).unwrap().plan().unwrap();
    assert_eq!(independent.unresolved(), 0);
    assert_eq!(independent.taken(), [Key::Tempo].into());
    assert!(independent.song().stretch_new_tracks());
    assert_eq!(independent.song().tempo().initial_rate().bpm(), 150.);

    session.execute(Command::SetTempo(90)).unwrap();
    let mut conflicting = session.merge_request(faster).unwrap().plan().unwrap();
    assert_eq!(conflicting.unresolved(), 1);
    let (number, conflict) = conflicting.conflicts().next().unwrap();
    assert_eq!(conflict.rows(), [Key::Tempo]);
    assert_eq!(
        conflicting.choose(number, MergeChoice::Both),
        Err(VersionError::Unresolved(1))
    );
    conflicting.choose(number, MergeChoice::Incoming).unwrap();
    assert_eq!(conflicting.song().tempo().initial_rate().bpm(), 150.);
    assert!(conflicting.song().stretch_new_tracks());
}

#[test]
fn automation_restore_and_undo_move_curve_and_base_together() {
    use crate::session::automation::{
        AutomationEdit, AutomationOp, AutomationPoint, Interpolation,
    };
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let gain = Param::Gain(session.channels()[0].id());
    session.execute(Command::Set(gain, -3.)).unwrap();
    let insert = |session: &mut Session, db| {
        let point = AutomationPoint::new(960, db, Interpolation::Smooth);
        session
            .execute(Command::Automation(AutomationEdit::new(
                session,
                gain,
                AutomationOp::Insert(point),
            )))
            .unwrap();
    };
    insert(&mut session, -12.);
    apply(
        &mut session,
        VersionOp::Checkpoint {
            label: "Verse".into(),
            reason: VersionReason::Manual,
        },
    );
    let original = session.versions().current().head().unwrap();
    session
        .execute(Command::Automation(AutomationEdit::new(
            &session,
            gain,
            AutomationOp::Remove { pulse: 960 },
        )))
        .unwrap();
    session.execute(Command::Set(gain, -7.)).unwrap();
    insert(&mut session, 2.);
    apply(&mut session, VersionOp::Restore(original));
    assert_eq!(session.value(gain), Some(-3.));
    assert_eq!(session.effective_value(gain, 1.), Some(-12.));
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.value(gain), Some(-7.));
    assert_eq!(session.effective_value(gain, 1.), Some(2.));
}
#[test]
fn versions_forks_reuse_the_current_checkpoint_and_reject_duplicate_names() {
    let mut session = Session::empty();
    apply(
        &mut session,
        VersionOp::Checkpoint {
            label: "Original".into(),
            reason: VersionReason::Manual,
        },
    );
    let root = session.versions().current().head().unwrap();
    for name in ["A", "B"] {
        apply(
            &mut session,
            VersionOp::CreateBranch {
                name: name.into(),
                from: VersionFrom::Working,
                switch: false,
            },
        );
        let branch = session.versions().branches().next_back().unwrap();
        assert_eq!(branch.base(), Some(root));
        assert_eq!(branch.head(), Some(root));
    }
    assert_eq!(session.versions().checkpoints().len(), 1);
    assert!(matches!(
        session.prepare_version(VersionOp::CreateBranch {
            name: " A ".into(),
            from: VersionFrom::Working,
            switch: true
        }),
        Err(VersionError::DuplicateBranch)
    ));
    let pending = session
        .prepare_version(VersionOp::Switch(
            session.versions().branches().next_back().unwrap().id(),
        ))
        .unwrap();
    session.execute(Command::Mute(ChannelId::Master)).unwrap();
    let main = session.versions().active_branch();
    assert_eq!(session.commit_version(pending), Err(VersionError::Stale));
    assert_eq!(session.versions().active_branch(), main);
}

#[test]
fn versions_save_point_covers_later_changes_on_inactive_branches() {
    let mut session = Session::empty();
    let main = session.versions().active_branch();
    apply(
        &mut session,
        VersionOp::CreateBranch {
            name: "Alternate".into(),
            from: VersionFrom::Working,
            switch: true,
        },
    );
    let alternate = session.versions().active_branch();
    let point = session.save_point();
    session.execute(Command::Mute(ChannelId::Master)).unwrap();
    apply(&mut session, VersionOp::Switch(main));
    session.mark_saved(point);
    assert!(session.dirty());
    assert!(
        session
            .versions()
            .branch(alternate)
            .unwrap()
            .working()
            .unwrap()
            .muted(ChannelId::Master)
    );
    assert!(
        !session.checkpoint_is_saved(session.versions().checkpoints().next_back().unwrap().id())
    );
    apply(&mut session, VersionOp::Switch(alternate));
    session.execute(Command::Undo).unwrap();
    assert!(!session.muted(ChannelId::Master));
    session.mark_saved(session.save_point());
    assert!(!session.dirty());
}

#[test]
fn versions_safety_checkpoints_are_deduplicated_without_dirtying_music() {
    let mut session = Session::empty();
    for _ in 0..2 {
        apply(
            &mut session,
            VersionOp::Checkpoint {
                label: "Safety".into(),
                reason: VersionReason::BeforeAgent,
            },
        );
        assert!(!session.dirty());
        assert_eq!(session.versions().current().head(), None);
    }
    assert_eq!(session.versions().checkpoints().len(), 1);
    assert!(!session.checkpoint_is_saved(session.versions().checkpoints().next().unwrap().id()));
}

#[test]
fn au_instrument_checkpoint_and_inactive_branch_survive_project_and_recovery() {
    use crate::review::music::{ChannelProperty, MusicChangeKey, MusicValue, compare};

    let mut session = Session::empty();
    let main = session.versions().active_branch();
    let key = AuKey::new(
        u32::from_be_bytes(*b"aumu"),
        u32::from_be_bytes(*b"test"),
        u32::from_be_bytes(*b"foil"),
    );
    let original = [0, 255, 128, 1];
    let alternate = [0, 128, 255, 2];
    let key = PluginKey::AudioUnit {
        component: key,
        version: 123,
    };
    let unit = PluginState::new(key.clone(), "Synth", Arc::from(original));
    let clip = MidiClipInput::new(
        "Phrase",
        0,
        1920,
        vec![NoteInput::new(0, 60, 0, 960, 90)],
        vec![CcInput::new(0, 64, 960, 127)],
    );
    session
        .execute(Command::Midi(MidiEdit::new_plugin_track(
            &session, unit, clip,
        )))
        .unwrap();
    let clip = &session.clips()[0];
    let track = clip.channel();
    let clip_id = clip.id();
    let device = session.channel(track).unwrap().instrument_device().unwrap();
    let original_song = session.song_snapshot();

    apply(
        &mut session,
        VersionOp::Checkpoint {
            label: "Original settings".into(),
            reason: VersionReason::Manual,
        },
    );
    let base = session.versions().current().head().unwrap();
    apply(
        &mut session,
        VersionOp::CreateBranch {
            name: "Alternate settings".into(),
            from: VersionFrom::Checkpoint(base),
            switch: true,
        },
    );
    let branch = session.versions().active_branch();
    let route = |session: &mut Session, op| {
        session
            .execute(Command::Routing(RoutingEdit::new(session, op)))
            .unwrap();
    };
    route(
        &mut session,
        RoutingOp::State {
            channel: track,
            device,
            state: Arc::from(alternate),
            own: Arc::default(),
            version: None,
        },
    );
    apply(&mut session, VersionOp::Switch(main));
    route(
        &mut session,
        RoutingOp::SetInstrument {
            channel: track,
            unit: None,
        },
    );

    let dir = tempfile::tempdir().unwrap();
    let file = session.to_project_file().unwrap();
    let path = save_project(file.clone(), SaveTarget::New(dir.path().join("Song"))).unwrap();
    let recovery = recovery_path(&path);
    write_recovery(file, &recovery, path.parent()).unwrap();

    for path in [path, recovery] {
        let mut opened = read_project(&path)
            .unwrap()
            .open(path.parent(), |_| None)
            .unwrap();
        assert_eq!(opened.versions().active_branch(), main);
        assert_eq!(
            opened.channel(track).unwrap().instrument(),
            Some(PIANO_NAME)
        );
        assert!(opened.plugin_state(device).is_none());

        let checkpoint = opened.versions().checkpoint(base).unwrap().song();
        let inactive = opened.versions().branch(branch).unwrap().working().unwrap();
        assert_eq!(
            checkpoint.plugin_state(device).unwrap().state().as_ref(),
            &original
        );
        assert_eq!(
            inactive.plugin_state(device).unwrap().state().as_ref(),
            &alternate
        );
        assert!(compare(&original_song, checkpoint).is_empty());
        let changes = compare(checkpoint, inactive);
        let [row] = changes.as_slice() else {
            panic!("one instrument row: {changes:?}");
        };
        assert_eq!(
            row.key(),
            MusicChangeKey::Channel(track, ChannelProperty::Instrument)
        );
        for side in [row.before().unwrap(), row.after().unwrap()] {
            assert_eq!(
                side.value,
                MusicValue::Instrument {
                    name: Some(Arc::from("Synth (v123)")),
                    state_changed: true,
                }
            );
        }

        let assert_settings = |session: &Session, state: &[u8]| {
            let channel = session.channel(track).unwrap();
            assert_eq!(channel.instrument_device(), Some(device));
            assert!(channel.inserts().is_empty());
            let unit = session.plugin_state(device).unwrap();
            assert_eq!(unit.key(), &key);
            assert_eq!(unit.state().as_ref(), state);
            let Material::Midi(phrase) = session.clip(clip_id).unwrap().material() else {
                panic!("expected preserved MIDI clip");
            };
            assert_eq!(phrase.notes()[0].pitch, 60);
            assert_eq!(phrase.cc()[0].controller, 64);
        };
        apply(&mut opened, VersionOp::Switch(branch));
        assert_settings(&opened, &alternate);
        apply(&mut opened, VersionOp::Restore(base));
        assert_settings(&opened, &original);
        opened.execute(Command::Undo).unwrap();
        assert_settings(&opened, &alternate);
        opened.execute(Command::Redo).unwrap();
        assert_settings(&opened, &original);
    }
}

#[test]
fn versions_switch_and_undo_keep_media_needed_by_deleted_clips() {
    let mut session = Session::empty();
    let source = source("take.wav", 48_000, 48_000);
    add(&mut session, vec![source.clone()], Time::ZERO, NEW_TRACK);
    let id = session.clips()[0].id();
    let media_id = media(&session.clips()[0]);
    let main = session.versions().active_branch();
    session
        .execute(Command::EditClips(ClipEdit::new(
            &session,
            Operation::Delete(Selection::Clips(vec![id])),
        )))
        .unwrap();
    apply(
        &mut session,
        VersionOp::CreateBranch {
            name: "Fork".into(),
            from: VersionFrom::Working,
            switch: true,
        },
    );
    assert!(session.clips().is_empty());
    apply(&mut session, VersionOp::Switch(main));
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.clip(id).map(|clip| media(clip)), Some(media_id));
    assert_eq!(session.media(media_id).unwrap().fingerprint(), &source);
}
