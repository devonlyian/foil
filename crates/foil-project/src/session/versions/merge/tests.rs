use super::{
    super::restore::tests::{
        apply, arrangements, checkpoint, clip_edit, draw, keys, map, marker, midi, note, note_at,
        parameter, patch, phrase, piano, reopen, route, run, synth, timing, unit,
    },
    *,
};
use crate::{
    history::Edit,
    session::{
        automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
        editing::{Edge, Operation, Selection},
        effects::BuiltInEffect,
        fixtures::{NEW_TRACK, add, at, source},
        media::{MediaRelink, RelinkAction},
        midi::{MidiChange, MidiClipInput, MidiOp, NoteInput},
        print::{
            PrintEdit,
            tests::{band, freeze},
        },
        routing::RoutingOp,
        timing::TimingChange,
    },
};

const MASTER: Param = Param::Gain(ChannelId::Master);

fn fork(session: &mut Session, name: &str) -> BranchId {
    apply(
        session,
        VersionOp::CreateBranch {
            name: name.into(),
            from: VersionFrom::Working,
            switch: false,
        },
    );
    session.versions().branches().next_back().unwrap().id()
}

/// Edits an inactive branch and returns to the current one.
fn edit(session: &mut Session, branch: BranchId, change: impl FnOnce(&mut Session)) {
    let active = session.versions().active_branch();
    apply(session, VersionOp::Switch(branch));
    change(session);
    apply(session, VersionOp::Switch(active));
}

fn set(session: &mut Session, param: Param, value: f32) {
    session.execute(Command::Set(param, value)).unwrap();
}

fn plan(session: &Session, branch: BranchId) -> MergePlan {
    session.merge_request(branch).unwrap().plan().unwrap()
}

fn merge(plan: &MergePlan) -> VersionOp {
    VersionOp::Merge(Box::new(plan.clone()))
}

fn only_conflict(plan: &MergePlan) -> (usize, &MergeConflict) {
    let conflicts: Vec<_> = plan.conflicts().collect();
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    conflicts[0]
}

fn decide_all(plan: &mut MergePlan, choice: MergeChoice) {
    loop {
        let open = plan
            .conflicts()
            .find(|(_, conflict)| conflict.choice().is_none())
            .map(|(ix, conflict)| (ix, conflict.accepts(choice)));
        let Some((ix, accepted)) = open else {
            return;
        };
        let choice = if accepted {
            choice
        } else {
            MergeChoice::Current
        };
        plan.choose(ix, choice).unwrap();
    }
}

fn values(session: &Session, clip: ClipId) -> Vec<(u8, u8)> {
    phrase(session.clip(clip).unwrap())
        .notes()
        .iter()
        .map(|note| (note.pitch, note.velocity))
        .collect()
}

#[test]
fn separate_edits_merge_without_a_question_and_undo_together() {
    let mut session = Session::empty();
    let clip = piano(&mut session, 0, vec![note(60, 0), note(62, 960)], vec![]);
    let track = session.channels()[0].id();
    let [first, second] = [0, 1].map(|ix| note_at(&session, clip, ix).id);
    let base = checkpoint(&mut session);
    let other = fork(&mut session, "Alternate");
    edit(&mut session, other, |session| {
        patch(
            session,
            clip,
            vec![MidiChange::UpdateNote(first, note(48, 0))],
        );
        piano(session, 0, vec![note(40, 0)], vec![]);
    });
    let louder = NoteInput::new(0, 60, 0, 240, 120);
    patch(
        &mut session,
        clip,
        vec![
            MidiChange::UpdateNote(first, louder),
            MidiChange::Delete(second),
        ],
    );
    set(&mut session, Param::Gain(track), -6.);
    let before = session.song_snapshot();
    let edits = session.history().past().len();

    let ready = plan(&session, other);
    assert_eq!((ready.conflicts().count(), ready.unresolved()), (0, 0));
    assert_eq!(ready.incoming(), ready.taken());
    assert!(
        ready
            .incoming()
            .contains(&Key::Note(first, NoteProperty::Pitch))
    );
    apply(&mut session, merge(&ready));
    // The pitch comes from one branch and the velocity from the other.
    assert_eq!(values(&session, clip), [(48, 120)]);
    assert_eq!(session.channels().len(), before.channels().len() + 1);
    assert_eq!(session.value(Param::Gain(track)), Some(-6.));
    assert_eq!(session.history().past().len(), edits + 1);
    assert!(matches!(
        session.history().past().last(),
        Some(Edit::Restore(delta))
            if delta.scope() == RestoreScope::Merge && delta.source() == RestoreSource::Branch(other)
    ));

    let book = session.versions();
    let reasons: Vec<_> = book.checkpoints().map(Checkpoint::reason).collect();
    assert_eq!(
        reasons[reasons.len() - 3..],
        [
            VersionReason::BeforeSwitch,
            VersionReason::BeforeMerge,
            VersionReason::Merge
        ]
    );
    let merged = book.checkpoint(book.current().head().unwrap()).unwrap();
    let source = book.merge_parents(merged.id());
    assert_eq!((merged.label(), merged.parent()), ("Alternate", Some(base)));
    assert_eq!(source.len(), 1);
    assert_eq!(book.checkpoint(source[0]).unwrap().branch(), other);
    assert!(
        keys(
            book.branch(other).unwrap().working().unwrap(),
            &ready.songs()[0]
        )
        .is_empty()
    );
    assert_eq!(book.branch(other).unwrap().head(), Some(base));

    // Nothing is left to merge, even in a reopened project, until Undo takes the music
    // and its record back.
    assert!(plan(&session, other).is_empty());
    let file = session.to_project_file().unwrap();
    let reopened = file.open(None, |_| None).unwrap();
    assert!(plan(&reopened, other).is_empty());
    assert!(matches!(
        session.prepare_version(merge(&ready)),
        Err(VersionError::Stale)
    ));
    session.execute(Command::Undo).unwrap();
    assert!(before.matches(&session));
    let again = plan(&session, other);
    assert_eq!(again.incoming(), ready.incoming());
    apply(&mut session, merge(&again));
    assert_eq!(values(&session, clip), [(48, 120)]);
}

#[test]
fn a_branch_state_without_a_checkpoint_is_recorded_as_it_was_merged() {
    let mut session = Session::empty();
    let other = fork(&mut session, "Alternate");
    edit(&mut session, other, |session| set(session, MASTER, -6.));
    edit(&mut session, other, |session| set(session, MASTER, -9.));
    // Undo leads back to music that an older checkpoint already holds.
    edit(&mut session, other, |session| {
        session.execute(Command::Undo).unwrap();
    });
    let head = session.versions().branch(other).unwrap().head();
    let ready = plan(&session, other);
    apply(&mut session, merge(&ready));
    assert_eq!(session.value(MASTER), Some(-6.));

    let book = session.versions();
    let parents = book.merge_parents(book.current().head().unwrap());
    let source = book.checkpoint(parents[0]).unwrap();
    assert_eq!((parents.len(), source.branch()), (1, other));
    assert_eq!(source.reason(), VersionReason::MergeSource);
    assert_eq!(source.label(), "Merged into main");
    assert_eq!(source.song().value(MASTER), Some(-6.));
    assert_eq!(book.branch(other).unwrap().head(), head);
}

#[test]
fn the_same_volume_changed_twice_waits_for_a_decision() {
    let mut session = Session::empty();
    let other = fork(&mut session, "Quiet");
    edit(&mut session, other, |session| set(session, MASTER, -6.));
    set(&mut session, MASTER, -3.);
    let before = session.song_snapshot();
    let mut ready = plan(&session, other);
    let (ix, conflict) = only_conflict(&ready);
    assert_eq!(
        conflict.rows(),
        [Key::Channel(
            ChannelId::Master,
            ChannelProperty::Value(MASTER)
        )]
    );
    assert_eq!((conflict.reason(), conflict.choice()), (None, None));
    assert!(ready.incoming().is_empty() && !ready.is_empty());
    assert_eq!(ready.song().value(MASTER), Some(-3.));
    assert_eq!(
        session.prepare_version(merge(&ready)).unwrap_err(),
        VersionError::Unresolved(1)
    );
    assert!(before.matches(&session));
    let quiet = session.versions().branch(other).unwrap().working().unwrap();
    assert_eq!(quiet.value(MASTER), Some(-6.));

    for (choice, value) in [(MergeChoice::Incoming, -6.), (MergeChoice::Current, -3.)] {
        ready.choose(ix, choice).unwrap();
        assert_eq!(ready.unresolved(), 0);
        assert_eq!(
            ready.taken().is_empty(),
            choice == MergeChoice::Current,
            "{choice:?}"
        );
        apply(&mut session, merge(&ready));
        assert_eq!(session.value(MASTER), Some(value));
        // Even a decision to keep everything is remembered.
        assert!(plan(&session, other).is_empty());
        session.execute(Command::Undo).unwrap();
        ready = plan(&session, other);
    }
}

#[test]
fn removing_something_the_other_side_edited_is_one_conflict() {
    type Change = fn(&mut Session);
    let clip = |session: &Session| session.clips()[0].id();
    fn first(session: &Session) -> (ClipId, midi::EventId) {
        let clip = session.clips()[0].id();
        (clip, note_at(session, clip, 0).id)
    }
    fn fx(session: &Session) -> ChannelId {
        let returns = session.channels().iter();
        returns.map(Channel::id).nth(1).unwrap()
    }
    let cases: [(&str, Change, Change); 7] = [
        (
            "clip and an edited note",
            |session| {
                let clips = Selection::Clips(vec![first(session).0]);
                clip_edit(session, Operation::Delete(clips));
            },
            |session| {
                let (clip, id) = first(session);
                patch(session, clip, vec![MidiChange::UpdateNote(id, note(48, 0))]);
            },
        ),
        (
            "clip and an added note",
            |session| {
                let clips = Selection::Clips(vec![first(session).0]);
                clip_edit(session, Operation::Delete(clips));
            },
            |session| {
                let clip = first(session).0;
                patch(session, clip, vec![MidiChange::InsertNote(note(72, 1920))]);
            },
        ),
        (
            "clip and a deleted note",
            |session| {
                let clips = Selection::Clips(vec![first(session).0]);
                clip_edit(session, Operation::Delete(clips));
            },
            |session| {
                let (clip, id) = first(session);
                patch(session, clip, vec![MidiChange::Delete(id)]);
            },
        ),
        (
            "return and its level",
            |session| {
                let fx = fx(session);
                route(session, RoutingOp::RemoveReturn(fx));
            },
            |session| {
                let fx = fx(session);
                set(session, Param::Gain(fx), -9.);
            },
        ),
        (
            "insert and its bypass",
            |session| {
                let channel = session.channels()[0].id();
                let device = session.channels()[0].inserts()[0];
                route(session, RoutingOp::Remove { channel, device });
            },
            |session| {
                let channel = session.channels()[0].id();
                let device = session.channels()[0].inserts()[0];
                session.execute(Command::Bypass(channel, device)).unwrap();
            },
        ),
        (
            "insert and its automation",
            |session| {
                let channel = session.channels()[0].id();
                let device = session.channels()[0].inserts()[0];
                route(session, RoutingOp::Remove { channel, device });
            },
            |session| {
                let device = session.channels()[0].inserts()[0];
                draw(session, parameter(device, 2), 0, 0.5);
            },
        ),
        (
            "instrument and its deleted automation",
            |session| {
                let channel = session.channels()[0].id();
                let unit = None;
                route(session, RoutingOp::SetInstrument { channel, unit });
            },
            |session| {
                let device = session.channels()[0].instrument_device().unwrap();
                let op = AutomationOp::Remove { pulse: 0 };
                let edit = AutomationEdit::new(session, parameter(device, 2), op);
                session.execute(Command::Automation(edit)).unwrap();
            },
        ),
    ];
    for (name, remove, change) in cases {
        for removed_here in [true, false] {
            let mut session = Session::empty();
            piano(&mut session, 0, vec![note(60, 0), note(62, 960)], vec![]);
            let channel = session.clip(clip(&session)).unwrap().channel();
            route(
                &mut session,
                RoutingOp::Insert {
                    channel,
                    index: 0,
                    unit: unit("Gate"),
                },
            );
            route(
                &mut session,
                RoutingOp::AddReturn {
                    source: Some(channel),
                    unit: unit("Delay"),
                },
            );
            route(
                &mut session,
                RoutingOp::SetInstrument {
                    channel,
                    unit: Some(synth("Synth")),
                },
            );
            let device = session.channels()[0].instrument_device().unwrap();
            draw(&mut session, parameter(device, 2), 0, 0.5);
            let other = fork(&mut session, "Alternate");
            let (here, there) = if removed_here {
                (remove, change)
            } else {
                (change, remove)
            };
            edit(&mut session, other, there);
            here(&mut session);
            let ready = plan(&session, other);
            let (ix, _) = only_conflict(&ready);
            for (choice, side) in [(MergeChoice::Incoming, 0), (MergeChoice::Current, 1)] {
                let mut ready = ready.clone();
                ready.choose(ix, choice).unwrap();
                assert_eq!(ready.unresolved(), 0, "{name}");
                let differences = keys(&ready.songs()[side], ready.song());
                assert!(differences.is_empty(), "{name}: {differences:?}");
                reopen(ready.song());
            }
        }
    }
}

#[test]
fn clips_added_in_the_same_place_become_one_conflict() {
    let mut session = Session::empty();
    piano(&mut session, 0, vec![note(60, 0)], vec![]);
    let track = session.channels()[0].id();
    let other = fork(&mut session, "Alternate");
    let phrase = |session: &mut Session, name: &str, pitch| {
        midi(
            session,
            vec![MidiOp::AddClip {
                track,
                clip: MidiClipInput::new(name, 7680, 3840, vec![note(pitch, 0)], vec![]),
            }],
        );
        session.clips().last().unwrap().id()
    };
    let mut theirs = None;
    edit(&mut session, other, |session| {
        theirs = Some(phrase(session, "Theirs", 50));
        set(session, MASTER, -6.);
    });
    let theirs = theirs.unwrap();
    let ours = phrase(&mut session, "Ours", 55);
    let ready = plan(&session, other);
    let (ix, conflict) = only_conflict(&ready);
    assert_eq!(
        conflict.reason(),
        Some(RestoreReason::ClipOverlap(theirs, ours))
    );
    // Both clips with their notes; the volume still merges on its own.
    assert_eq!(conflict.rows().len(), 4);
    assert_eq!(ready.incoming().len(), 1);
    for (choice, kept) in [
        (MergeChoice::Incoming, theirs),
        (MergeChoice::Current, ours),
    ] {
        let mut ready = ready.clone();
        ready.choose(ix, choice).unwrap();
        let clips: Vec<_> = ready.song().clips().iter().map(|clip| clip.id()).collect();
        assert_eq!(clips.len(), 2);
        assert!(clips.contains(&kept));
        assert_eq!(ready.song().value(MASTER), Some(-6.));
        reopen(ready.song());
    }
}

#[test]
fn a_relinked_file_leaves_only_the_current_choice() {
    let mut session = Session::empty();
    add(
        &mut session,
        vec![source("take.wav", 48_000, 48_000 * 4)],
        Time::ZERO,
        NEW_TRACK,
    );
    let clip = session.clips()[0].id();
    let Material::Wav(media) = *session.clips()[0].material() else {
        unreachable!()
    };
    let other = fork(&mut session, "Alternate");
    edit(&mut session, other, |session| {
        clip_edit(
            session,
            Operation::Trim {
                clip,
                edge: Edge::Start,
                at: at(1),
            },
        );
    });
    let mut moved = source("moved.wav", 48_000, 48_000 * 4);
    moved.modified += std::time::Duration::from_secs(1);
    run(&mut session, |session| {
        Command::RelinkMedia(MediaRelink::new(
            session,
            RelinkAction::Locate,
            vec![(media, moved)],
        ))
    });
    let mut ready = plan(&session, other);
    let (ix, conflict) = only_conflict(&ready);
    assert_eq!(conflict.incoming_blocked(), None);
    ready.choose(ix, MergeChoice::Incoming).unwrap();
    let (ix, conflict) = only_conflict(&ready);
    assert_eq!(
        conflict.incoming_blocked(),
        Some(RestoreReason::Media(media))
    );
    assert_eq!(conflict.choice(), None);
    assert_eq!(
        ready.choose(ix, MergeChoice::Incoming),
        Err(VersionError::Unresolved(1))
    );
    ready.choose(ix, MergeChoice::Current).unwrap();
    apply(&mut session, merge(&ready));
}

#[test]
fn later_merges_ask_only_about_later_changes() {
    let mut session = Session::empty();
    piano(&mut session, 0, vec![note(60, 0)], vec![]);
    let track = session.channels()[0].id();
    let [gain, pan] = [Param::Gain(track), Param::Pan(track)];
    let main = session.versions().active_branch();
    let other = fork(&mut session, "Alternate");
    edit(&mut session, other, |session| {
        set(session, MASTER, -6.);
        set(session, gain, -9.);
    });
    set(&mut session, MASTER, -3.);
    let mut ready = plan(&session, other);
    let (ix, _) = only_conflict(&ready);
    ready.choose(ix, MergeChoice::Current).unwrap();
    apply(&mut session, merge(&ready));

    edit(&mut session, other, |session| set(session, pan, 20.));
    let second = plan(&session, other);
    let changed = |param| Key::Channel(track, ChannelProperty::Value(param));
    assert_eq!(second.incoming(), [changed(pan)].into());
    assert_eq!(second.unresolved(), 0);
    apply(&mut session, merge(&second));
    let merged = session.versions().current().head().unwrap();
    assert_eq!(session.versions().merge_parents(merged).len(), 1);

    // The way back brings the decision along without asking again.
    apply(&mut session, VersionOp::Switch(other));
    let back = plan(&session, main);
    assert_eq!(back.unresolved(), 0);
    apply(&mut session, merge(&back));
    let [ours, theirs] = [MASTER, gain].map(|param| session.value(param));
    assert_eq!((ours, theirs), (Some(-3.), Some(-9.)));
    let main_song = session.versions().branch(main).unwrap().working().unwrap();
    assert!(keys(main_song, &session.song_snapshot()).is_empty());
    assert!(plan(&session, main).is_empty());
}

#[test]
fn a_change_undone_after_a_crossed_merge_does_not_return_silently() {
    let mut session = Session::empty();
    let main = session.versions().active_branch();
    let first = fork(&mut session, "First");
    edit(&mut session, first, |session| set(session, MASTER, -6.));
    session.execute(Command::AddAudioTrack).unwrap();
    let second = fork(&mut session, "Second");
    // Main takes the first branch, which then takes main's older music through the second.
    let ready = plan(&session, first);
    apply(&mut session, merge(&ready));
    apply(&mut session, VersionOp::Switch(first));
    let ready = plan(&session, second);
    apply(&mut session, merge(&ready));
    set(&mut session, MASTER, 0.);

    let request = session.merge_request(main).unwrap();
    assert_eq!(request.ancestors.len(), 2);
    let ready = request.plan().unwrap();
    let (_, conflict) = only_conflict(&ready);
    assert_eq!(
        conflict.rows(),
        [Key::Channel(
            ChannelId::Master,
            ChannelProperty::Value(MASTER)
        )]
    );
    assert_eq!(ready.song().value(MASTER), Some(0.));
}

#[test]
fn choices_carry_over_to_a_plan_for_the_same_conflict() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let gain = Param::Gain(session.channels()[0].id());
    let other = fork(&mut session, "Alternate");
    edit(&mut session, other, |session| {
        set(session, MASTER, -6.);
        set(session, gain, -9.);
    });
    set(&mut session, MASTER, -3.);
    let mut earlier = plan(&session, other);
    let (ix, _) = only_conflict(&earlier);
    earlier.choose(ix, MergeChoice::Incoming).unwrap();

    // This edit turns an automatic change into a second conflict.
    set(&mut session, gain, -1.);
    let mut later = plan(&session, other);
    later.adopt(&earlier).unwrap();
    assert_eq!(later.unresolved(), 1);
    assert_eq!(later.song().value(MASTER), Some(-6.));
    assert_eq!(later.song().value(gain), Some(-1.));
}

#[test]
fn tempo_map_columns_merge_alone_and_conflict_with_themselves() {
    let mut session = Session::empty();
    let other = fork(&mut session, "Alternate");
    edit(&mut session, other, |session| {
        timing(session, TimingChange::Map(map(90., 4)));
        timing(session, TimingChange::Markers(marker(3840)));
    });
    timing(&mut session, TimingChange::Map(map(120., 3)));

    let ready = plan(&session, other);
    assert_eq!(ready.unresolved(), 0);
    assert_eq!(ready.song().tempo(), &map(90., 3));
    assert_eq!(ready.song().markers().items().len(), 1);

    timing(&mut session, TimingChange::Map(map(100., 3)));
    let mut ready = plan(&session, other);
    let (ix, conflict) = only_conflict(&ready);
    assert_eq!(conflict.rows(), [Key::Tempo]);
    assert!(!conflict.accepts(MergeChoice::Both));
    ready.choose(ix, MergeChoice::Incoming).unwrap();
    assert_eq!(ready.song().tempo(), &map(90., 3));
}

/// A phrase at bar 3 of the first track in both branches, and a slower tempo here.
fn competing_phrases(prepare: impl FnOnce(&mut Session, ChannelId)) -> (Session, BranchId) {
    let mut session = Session::empty();
    piano(&mut session, 0, vec![note(60, 0)], vec![]);
    let track = session.channels()[0].id();
    prepare(&mut session, track);
    let other = fork(&mut session, "Alternate");
    let add = |session: &mut Session, name: &str, pitch| {
        let clip = MidiClipInput::new(name, 7680, 3840, vec![note(pitch, 960)], vec![]);
        midi(session, vec![MidiOp::AddClip { track, clip }]);
    };
    edit(&mut session, other, |session| add(session, "Theirs", 50));
    add(&mut session, "Ours", 55);
    session.execute(Command::SetTempo(92)).unwrap();
    (session, other)
}

fn keep_both(session: &Session, other: BranchId) -> MergePlan {
    let mut ready = plan(session, other);
    let (ix, conflict) = only_conflict(&ready);
    assert!(conflict.is_separable());
    ready.choose(ix, MergeChoice::Both).unwrap();
    ready
}

#[test]
fn keeping_both_puts_the_other_clip_on_a_new_track_at_the_same_beat() {
    let gate = unit("Gate");
    let synth = {
        use crate::session::routing::{AuKey, PluginKey};
        let code = |name: &[u8; 4]| u32::from_be_bytes(*name);
        PluginState::new(
            PluginKey::AudioUnit {
                component: AuKey::new(code(b"aumu"), code(b"test"), code(b"foil")),
                version: 1,
            },
            "Test Synth",
            Arc::from([7]),
        )
    };
    let (mut session, other) = competing_phrases(|session, track| {
        let device = |session: &Session| session.channel(track).unwrap().inserts()[0];
        route(
            session,
            RoutingOp::Insert {
                channel: track,
                index: 0,
                unit: gate.clone(),
            },
        );
        let gate = device(session);
        session.execute(Command::Bypass(track, gate)).unwrap();
        draw(session, parameter(gate, 2), 0, 0.5);
        route(
            session,
            RoutingOp::SetInstrument {
                channel: track,
                unit: Some(synth.clone()),
            },
        );
        route(
            session,
            RoutingOp::AddReturn {
                source: Some(track),
                unit: unit("Delay"),
            },
        );
        set(session, Param::Gain(track), -7.);
        session.execute(Command::Solo(track)).unwrap();
        session.execute(Command::AddAudioTrack).unwrap();
    });
    let before = session.song_snapshot();
    let ready = keep_both(&session, other);
    assert_eq!(ready.unresolved(), 0);
    assert!(ready.taken().is_empty());
    reopen(ready.song());
    apply(&mut session, merge(&ready));

    let names: Vec<_> = session.channels().iter().map(Channel::name).collect();
    assert_eq!(names[..2], ["Guitar", "Guitar (Alternate)"]);
    let [old, new] = [0, 1].map(|ix| &session.channels()[ix]);
    let added: Vec<_> = session
        .clips()
        .iter()
        .filter(|clip| clip.channel() == new.id())
        .collect();
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].pulse_range(), Some(7680..11520));
    let copied = phrase(added[0]).notes()[0];
    assert_eq!((copied.pitch, copied.start_pulse), (50, 960));
    for clip in before.clips() {
        assert_eq!(session.clip(clip.id()), Some(clip));
    }

    // The new track sounds like the old one without sharing its plug-ins or its solo.
    for (old, new) in [
        (old.inserts()[0], new.inserts()[0]),
        (
            old.instrument_device().unwrap(),
            new.instrument_device().unwrap(),
        ),
    ] {
        assert_ne!(old, new);
        assert_eq!(session.plugin_state(old), session.plugin_state(new));
    }
    assert!(session.bypassed(new.id(), new.inserts()[0]));
    let curve = |channel: &Channel| session.envelope(parameter(channel.inserts()[0], 2));
    assert!(curve(old).is_some());
    assert_eq!(curve(old), curve(new));
    assert_eq!(old.sends(), new.sends());
    assert_eq!(session.value(Param::Gain(new.id())), Some(-7.));
    assert!(session.solo(old.id()) && !session.solo(new.id()));

    session.execute(Command::Undo).unwrap();
    assert!(before.matches(&session));
}

#[test]
fn keeping_both_copies_a_built_in_effect_with_its_settings_and_curves() {
    let effect = BuiltInEffect::Equalizer;
    let [frequency, gain] = [34, 35].map(|address| effect.parameter(address).unwrap());
    let (mut session, other) = competing_phrases(|session, track| {
        route(
            session,
            RoutingOp::Insert {
                channel: track,
                index: 0,
                unit: effect.unit(),
            },
        );
        let device = session.channel(track).unwrap().inserts()[0];
        session
            .execute(Command::SetEffect {
                device,
                values: vec![(gain, 6.)],
            })
            .unwrap();
        run(session, |session| {
            let point = AutomationPoint::new(960, 0.25, Interpolation::Linear);
            let described = frequency.description().unwrap();
            let op = AutomationOp::Insert(point);
            Command::Automation(AutomationEdit::plugin(
                session,
                parameter(device, frequency.address()),
                described.into(),
                op,
            ))
        });
    });
    let ready = keep_both(&session, other);
    apply(&mut session, merge(&ready));

    let [old, new] = [0, 1].map(|ix| session.channels()[ix].inserts()[0]);
    assert_ne!(old, new);
    assert_eq!(session.plugin_state(old), session.plugin_state(new));
    let curve = |device| session.envelope(parameter(device, frequency.address()));
    assert!(curve(old).is_some());
    assert_eq!(curve(old), curve(new));
}

#[test]
fn keeping_both_needs_two_clips_and_room_for_a_track() {
    let mut session = Session::empty();
    let other = fork(&mut session, "Alternate");
    edit(&mut session, other, |session| set(session, MASTER, -6.));
    set(&mut session, MASTER, -3.);
    let mut ready = plan(&session, other);
    let (ix, conflict) = only_conflict(&ready);
    assert!(!conflict.is_separable());
    assert_eq!(
        ready.choose(ix, MergeChoice::Both),
        Err(VersionError::Unresolved(1))
    );

    let (session, other) = competing_phrases(|session, _| {
        for _ in 1..MAX_SOURCE_TRACKS {
            session.execute(Command::AddAudioTrack).unwrap();
        }
    });
    let mut ready = keep_both(&session, other);
    let (ix, conflict) = only_conflict(&ready);
    assert_eq!(conflict.both_blocked(), Some(RestoreReason::TrackLimit));
    assert_eq!((conflict.choice(), ready.unresolved()), (None, 1));
    assert!(session.song_snapshot().0.channels.len() == ready.song().channels().len());
    ready.choose(ix, MergeChoice::Incoming).unwrap();
}

#[test]
fn keeping_both_copies_audio_with_its_crossfade_and_takes_its_time() {
    let mut session = Session::empty();
    add(
        &mut session,
        vec![source("loop.wav", 48_000, 48_000 * 8)],
        Time::ZERO,
        NEW_TRACK,
    );
    let left = session.clips()[0].id();
    let track = session.channels()[0].id();
    // The expected times below are those of audio that does not follow the tempo.
    let fixed = TimingChange::TrackMode(track, crate::session::timing::AudioTempo::Fixed);
    let edit_mode = crate::session::timing::TimingEdit::new(&session, fixed).unwrap();
    session
        .execute(Command::Timing(Box::new(edit_mode)))
        .unwrap();
    let clips = vec![left];
    clip_edit(&mut session, Operation::Split { clips, at: at(4) });
    let right = session.clips()[1].id();
    let other = fork(&mut session, "Alternate");
    let edge = |clip, edge, at| Operation::Trim { clip, edge, at };
    edit(&mut session, other, |session| {
        clip_edit(session, edge(left, Edge::Start, at(1)));
        clip_edit(session, edge(right, Edge::End, at(7)));
        clip_edit(
            session,
            Operation::SetCrossfade {
                left,
                right,
                duration: Time::from_ticks(crate::time::TICKS_PER_SECOND / 10),
            },
        );
    });
    clip_edit(&mut session, edge(left, Edge::Start, at(2)));
    clip_edit(&mut session, edge(right, Edge::End, at(6)));
    session.execute(Command::SetTempo(92)).unwrap();

    let mut ready = plan(&session, other);
    decide_all(&mut ready, MergeChoice::Both);
    reopen(ready.song());
    apply(&mut session, merge(&ready));
    let on = |track| -> Vec<_> {
        let mut times: Vec<_> = session
            .clips()
            .iter()
            .filter(|clip| clip.channel() == track)
            .map(|clip| clip.time_range().unwrap())
            .collect();
        times.sort_unstable_by_key(|time| time.start);
        times
    };
    assert_eq!(on(track), [at(2)..at(4), at(4)..at(6)]);
    let added = session.channels()[1].id();
    assert_eq!(on(added), [at(1)..at(4), at(4)..at(7)]);
    let faded = |fade: &Crossfade| session.clip(fade.left).unwrap().channel() == added;
    assert_eq!(
        session
            .crossfades()
            .iter()
            .filter(|fade| faded(fade))
            .count(),
        1
    );
}

/// Whatever the history says and whichever way conflicts are decided, the song stays valid.
#[test]
fn every_decision_leaves_a_song_that_opens_again() {
    let [a, b] = arrangements();
    let empty = Session::empty().song_snapshot();
    for ancestors in [vec![], vec![a.clone()], vec![b.clone()], vec![empty]] {
        for songs in [[&a, &b], [&b, &a]] {
            let request = MergeRequest {
                origin: 0,
                revision: 0,
                generation: 0,
                branch: BranchId(2),
                name: "Alternate".into(),
                ancestors: ancestors.clone(),
                songs: songs.map(Clone::clone),
            };
            let fresh = request.plan().unwrap();
            reopen(fresh.song());
            let rows: BTreeSet<_> = fresh.units.iter().flat_map(|unit| &unit.rows).collect();
            assert_eq!(rows.len(), keys(songs[0], songs[1]).len());

            for (ix, conflict) in fresh.conflicts() {
                for choice in [MergeChoice::Incoming, MergeChoice::Both] {
                    if conflict.accepts(choice) {
                        let mut one = fresh.clone();
                        one.choose(ix, choice).unwrap();
                        reopen(one.song());
                    }
                }
            }
            let mut both = fresh.clone();
            decide_all(&mut both, MergeChoice::Both);
            assert_eq!(both.taken(), fresh.incoming());
            reopen(both.song());

            let mut current = fresh.clone();
            decide_all(&mut current, MergeChoice::Current);
            assert_eq!(current.taken(), fresh.incoming());
            reopen(current.song());

            let mut incoming = fresh.clone();
            decide_all(&mut incoming, MergeChoice::Incoming);
            reopen(incoming.song());
            if ancestors.is_empty() {
                assert!(keys(songs[0], incoming.song()).is_empty());
            }
        }
    }
}

#[test]
fn outputs_that_would_feed_back_together_become_one_conflict() {
    let mut session = Session::empty();
    for name in ["Inner", "Outer"] {
        route(
            &mut session,
            RoutingOp::AddGroup {
                name: name.into(),
                members: Vec::new(),
            },
        );
    }
    let [inner, outer] = [0, 1].map(|ix| session.channels()[ix].id());
    let play = |session: &mut Session, channel, output| {
        route(session, RoutingOp::SetOutput { channel, output });
    };
    checkpoint(&mut session);
    let other = fork(&mut session, "Alternate");
    edit(&mut session, other, |session| play(session, outer, inner));
    play(&mut session, inner, outer);

    let mut merging = plan(&session, other);
    let (ix, conflict) = only_conflict(&merging);
    assert_eq!(conflict.reason(), Some(RestoreReason::RoutingCycle));
    merging.choose(ix, MergeChoice::Incoming).unwrap();
    apply(&mut session, merge(&merging));
    assert_eq!(session.channel(outer).unwrap().output(), inner);
    assert_eq!(session.channel(inner).unwrap().output(), ChannelId::Master);
}

#[test]
fn keeping_both_copies_output_and_sidechain() {
    let (mut session, other) = competing_phrases(|session, track| {
        route(
            session,
            RoutingOp::AddGroup {
                name: "Keys".into(),
                members: vec![track],
            },
        );
        session.execute(Command::AddAudioTrack).unwrap();
        let key = session.channels()[1].id();
        route(
            session,
            RoutingOp::Insert {
                channel: track,
                index: 0,
                unit: unit("Gate").with_sidechain(Some(key)),
            },
        );
    });
    let ready = keep_both(&session, other);
    apply(&mut session, merge(&ready));

    let [old, new, key, group] = [0, 1, 2, 3].map(|ix| &session.channels()[ix]);
    assert!(group.id().is_group());
    assert_eq!(old.output(), group.id());
    assert_eq!(new.output(), group.id());
    assert_ne!(old.inserts()[0], new.inserts()[0]);
    let copied = session.plugin_state(new.inserts()[0]).unwrap();
    assert_eq!(copied.sidechain(), Some(key.id()));
}

#[test]
fn keeping_both_is_refused_when_the_copy_would_feed_back() {
    let (mut session, other) = competing_phrases(|session, _| {
        for name in ["K", "G", "H"] {
            route(
                session,
                RoutingOp::AddGroup {
                    name: name.into(),
                    members: Vec::new(),
                },
            );
        }
    });
    let [piano, k, g, h] = [0, 1, 2, 3].map(|ix| session.channels()[ix].id());
    let play = |session: &mut Session, channel, output| {
        route(session, RoutingOp::SetOutput { channel, output });
    };
    edit(&mut session, other, |session| {
        play(session, piano, g);
        route(
            session,
            RoutingOp::Insert {
                channel: piano,
                index: 0,
                unit: unit("Duck").with_sidechain(Some(h)),
            },
        );
    });
    play(&mut session, g, h);
    play(&mut session, piano, k);

    let mut merging = plan(&session, other);
    let output = Key::Channel(piano, ChannelProperty::Output);
    let conflict = |plan: &MergePlan, of_output: bool| {
        plan.conflicts()
            .find(|(_, conflict)| conflict.rows().contains(&output) == of_output)
            .unwrap()
            .0
    };
    let ix = conflict(&merging, true);
    merging.choose(ix, MergeChoice::Current).unwrap();
    let clips = conflict(&merging, false);
    merging.choose(clips, MergeChoice::Both).unwrap();
    assert_eq!(
        merging.conflict(clips).unwrap().both_blocked(),
        Some(RestoreReason::RoutingCycle)
    );
}

#[test]
fn mastering_turned_on_in_one_branch_merges_without_a_question() {
    let mut session = Session::empty();
    let other = fork(&mut session, "Alternate");
    edit(&mut session, other, |session| {
        route(session, RoutingOp::Mastering(true));
        set(session, Param::MasteringTarget, -9.);
    });
    set(&mut session, MASTER, -6.);

    let ready = plan(&session, other);
    assert_eq!(ready.conflicts().count(), 0);
    apply(&mut session, merge(&ready));
    assert!(session.mastering_on());
    assert_eq!(session.mastering().unwrap().inserts().len(), 1);
    assert_eq!(session.value(Param::MasteringTarget), Some(-9.));
    assert_eq!(session.value(MASTER), Some(-6.));
}

#[test]
fn branches_that_turn_mastering_on_apart_differ_only_in_their_target() {
    let mut session = Session::empty();
    let other = fork(&mut session, "Alternate");
    edit(&mut session, other, |session| {
        route(session, RoutingOp::Mastering(true));
        set(session, Param::MasteringTarget, -9.);
    });
    route(&mut session, RoutingOp::Mastering(true));
    set(&mut session, Param::MasteringTarget, -20.);

    let mut ready = plan(&session, other);
    let (conflict, unit) = only_conflict(&ready);
    assert_eq!(
        unit.rows(),
        [Key::Channel(
            ChannelId::Mastering,
            ChannelProperty::Value(Param::MasteringTarget)
        )]
    );
    ready.choose(conflict, MergeChoice::Incoming).unwrap();
    apply(&mut session, merge(&ready));
    assert_eq!(session.value(Param::MasteringTarget), Some(-9.));
    assert_eq!(session.mastering().unwrap().inserts().len(), 1);
}

#[test]
fn different_mastering_targets_are_one_conflict() {
    let mut session = Session::empty();
    route(&mut session, RoutingOp::Mastering(true));
    checkpoint(&mut session);
    let other = fork(&mut session, "Alternate");
    edit(&mut session, other, |session| {
        set(session, Param::MasteringTarget, -9.);
    });
    set(&mut session, Param::MasteringTarget, -20.);

    let mut ready = plan(&session, other);
    let (conflict, unit) = only_conflict(&ready);
    assert_eq!(
        unit.rows(),
        [Key::Channel(
            ChannelId::Mastering,
            ChannelProperty::Value(Param::MasteringTarget)
        )]
    );
    ready.choose(conflict, MergeChoice::Incoming).unwrap();
    apply(&mut session, merge(&ready));
    assert_eq!(session.value(Param::MasteringTarget), Some(-9.));
}

fn unfreeze(session: &mut Session, track: ChannelId) {
    let edit = PrintEdit::unfreeze(session, &[track]).unwrap();
    session.execute(Command::Print(Box::new(edit))).unwrap();
}

#[test]
fn a_track_that_one_branch_prints_merges_without_a_question() {
    let (mut session, [audio, keys]) = band();
    let base = checkpoint(&mut session);
    let original = session.song_snapshot();
    let other = fork(&mut session, "Alternate");
    edit(&mut session, other, |session| {
        freeze(session, &[audio, keys])
    });
    set(&mut session, Param::Gain(keys), -4.);
    let before = session.song_snapshot();
    let ready = plan(&session, other);
    assert_eq!(ready.conflicts().count(), 0);
    apply(&mut session, merge(&ready));
    assert!(session.is_frozen(audio) && session.is_frozen(keys));
    assert_eq!(session.value(Param::Gain(keys)), Some(-4.));
    reopen(ready.song());
    unfreeze(&mut session, keys);
    unfreeze(&mut session, audio);
    let changes = keys_of(&original, &session.song_snapshot());
    assert_eq!(
        changes,
        [Key::Channel(
            keys,
            ChannelProperty::Value(Param::Gain(keys))
        )]
    );
    for _ in 0..3 {
        session.execute(Command::Undo).unwrap();
    }
    assert!(before.matches(&session));

    // The other way round, unfreezing arrives as a whole too.
    apply(&mut session, VersionOp::Restore(base));
    freeze(&mut session, &[keys]);
    let other = fork(&mut session, "Thawed");
    edit(&mut session, other, |session| unfreeze(session, keys));
    let ready = plan(&session, other);
    assert_eq!(ready.conflicts().count(), 0);
    apply(&mut session, merge(&ready));
    assert!(!session.is_frozen(keys));
    assert_eq!(keys_of(&original, &session.song_snapshot()), []);
}

fn keys_of(before: &SongSnapshot, after: &SongSnapshot) -> Vec<Key> {
    keys(before, after).into_iter().collect()
}

#[test]
fn prints_on_both_sides_are_one_conflict_without_a_copy() {
    for theirs_first in [true, false] {
        let (mut session, [_, keys]) = band();
        let clip = session
            .clips()
            .iter()
            .find(|clip| clip.channel() == keys)
            .unwrap()
            .id();
        let id = note_at(&session, clip, 0).id;
        let other = fork(&mut session, "Alternate");
        let louder = |session: &mut Session| {
            let note = NoteInput::new(0, 60, 0, 960, 120);
            patch(session, clip, vec![MidiChange::UpdateNote(id, note)]);
        };
        // Both freeze, or one edits what the other freezes.
        edit(&mut session, other, |session| freeze(session, &[keys]));
        if theirs_first {
            louder(&mut session);
        } else {
            freeze(&mut session, &[keys]);
        }
        let mine = session.song_snapshot();
        let mut ready = plan(&session, other);
        let (ix, conflict) = only_conflict(&ready);
        assert_eq!(conflict.both_blocked(), Some(RestoreReason::Frozen(keys)));
        assert!(!conflict.accepts(MergeChoice::Both));
        let mut current = ready.clone();
        current.choose(ix, MergeChoice::Current).unwrap();
        assert!(current.song().matches(&session));
        ready.choose(ix, MergeChoice::Incoming).unwrap();
        apply(&mut session, merge(&ready));
        assert!(session.is_frozen(keys));
        let theirs = session.versions().branch(other).unwrap().working().unwrap();
        assert_eq!(keys_of(theirs, &session.song_snapshot()), []);
        reopen(ready.song());
        session.execute(Command::Undo).unwrap();
        assert!(mine.matches(&session));
    }
}

#[test]
fn a_printed_track_restores_as_a_whole_and_its_edits_alone() {
    let (mut session, [audio, keys]) = band();
    let base = checkpoint(&mut session);
    let source = session.song_snapshot();
    freeze(&mut session, &[keys]);
    let frozen = checkpoint(&mut session);
    set(&mut session, Param::Gain(keys), -4.);
    let restore = |session: &Session, from, rows: &[Key]| {
        session.prepare_version(VersionOp::RestoreChanges(ChangeSelection::new(
            session,
            RestoreSource::Checkpoint(from),
            rows.iter().copied().collect(),
        )))
    };
    let rows = keys_of(&source, &session.song_snapshot());
    let gain = Key::Channel(keys, ChannelProperty::Value(Param::Gain(keys)));
    let whole: Vec<_> = rows.iter().copied().filter(|&row| row != gain).collect();
    assert!(whole.contains(&Key::Channel(keys, ChannelProperty::Frozen)));
    for &row in &whole {
        let Err(VersionError::Blocked(issues)) = restore(&session, base, &[row]) else {
            panic!("{row:?} came back alone");
        };
        assert!(
            issues
                .iter()
                .any(|issue| issue.reason == RestoreReason::Frozen(keys)),
            "{row:?}: {issues:?}"
        );
    }
    let ready = restore(&session, base, &whole).unwrap();
    session.commit_version(ready).unwrap();
    assert!(!session.is_frozen(keys));
    assert_eq!(keys_of(&source, &session.song_snapshot()), [gain]);
    session.execute(Command::Undo).unwrap();

    // Within the same freeze, an edit of the printed clip returns on its own.
    let print = session
        .clips()
        .iter()
        .find(|clip| clip.channel() == keys)
        .unwrap()
        .id();
    clip_edit(
        &mut session,
        Operation::Trim {
            clip: print,
            edge: Edge::End,
            at: at(1),
        },
    );
    set(&mut session, Param::ClipGain(print), -2.);
    let level = Key::Clip(print, ClipProperty::Value(Param::ClipGain(print)));
    let ready = restore(&session, frozen, &[level]).unwrap();
    session.commit_version(ready).unwrap();
    assert_eq!(session.value(Param::ClipGain(print)), Some(0.));
    assert!(session.is_frozen(keys) && session.keeps_frozen_edits(keys));

    // A tempo that only one version has moves the hidden parts, not what they are.
    session.execute(Command::SetTempo(90)).unwrap();
    let slow = session.song_snapshot();
    let gone = keys_of(&slow, session.versions().checkpoint(frozen).unwrap().song());
    assert!(!gone.contains(&Key::Channel(keys, ChannelProperty::Frozen)));
    let ready = restore(&session, frozen, &[Key::Tempo]).unwrap();
    session.commit_version(ready).unwrap();
    unfreeze(&mut session, keys);
    let parts = |song: &SongSnapshot| -> Vec<_> {
        let clips = song.clips().iter().filter(|clip| clip.channel() == keys);
        clips.map(|clip| clip.time_range()).collect()
    };
    assert_eq!(parts(&session.song_snapshot()), parts(&source));
    assert!(!session.is_frozen(audio));
}

#[test]
fn a_printed_track_that_one_version_lacks_comes_back_whole() {
    let mut session = Session::empty();
    let base = checkpoint(&mut session);
    let clip = piano(&mut session, 0, vec![note(60, 0)], vec![]);
    let track = session.clip(clip).unwrap().channel();
    freeze(&mut session, &[track]);
    let full = checkpoint(&mut session);
    let song = session.song_snapshot();
    apply(&mut session, VersionOp::Restore(base));
    assert!(session.channel(track).is_none());
    let rows = keys_of(&song, &session.song_snapshot());
    let restore = |session: &Session, rows: Vec<Key>| {
        session.prepare_version(VersionOp::RestoreChanges(ChangeSelection::new(
            session,
            RestoreSource::Checkpoint(full),
            rows.into_iter().collect(),
        )))
    };
    let presence = Key::Channel(track, ChannelProperty::Presence);
    assert!(rows.contains(&presence));
    assert!(matches!(
        restore(&session, vec![presence]),
        Err(VersionError::Blocked(_))
    ));
    let ready = restore(&session, rows).unwrap();
    session.commit_version(ready).unwrap();
    assert!(session.is_frozen(track));
    unfreeze(&mut session, track);
    assert_eq!(session.clips()[0].id(), clip);
}

#[test]
fn muting_a_print_source_merges_beside_other_edits_of_the_part() {
    let (mut session, [_, keys]) = band();
    let part = session.clips().iter().find(|clip| clip.channel() == keys);
    let part = part.unwrap().id();
    checkpoint(&mut session);
    let other = fork(&mut session, "Alternate");
    let mute = |session: &mut Session| {
        let edit = PrintEdit::mute_parts(session, &[part], true).unwrap();
        session.execute(Command::Print(Box::new(edit))).unwrap();
    };
    edit(&mut session, other, mute);
    set(&mut session, Param::Velocity(part), 80.);
    let ready = plan(&session, other);
    assert_eq!(ready.conflicts().count(), 0);
    let before = session.song_snapshot();
    apply(&mut session, merge(&ready));
    assert!(session.clip(part).unwrap().muted());
    assert_eq!(session.value(Param::Velocity(part)), Some(80.));
    assert_eq!(
        keys_of(&before, &session.song_snapshot()),
        [Key::Clip(part, ClipProperty::Mute)]
    );
    reopen(ready.song());
}
