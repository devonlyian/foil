use super::{
    super::restore::tests::{
        apply, arrangements, checkpoint, clip_edit, keys, midi, note, note_at, patch, phrase,
        piano, reopen, route, run, unit,
    },
    *,
};
use crate::{
    history::Edit,
    session::{
        editing::{Edge, Operation, Selection},
        fixtures::{NEW_TRACK, add, at, source},
        media::{MediaRelink, RelinkAction},
        midi::{MidiChange, MidiClipInput, MidiOp, NoteInput},
        routing::RoutingOp,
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
            .map(|(ix, conflict)| (ix, conflict.incoming_blocked().is_some()));
        let Some((ix, blocked)) = open else {
            return;
        };
        let choice = if blocked {
            MergeChoice::Current
        } else {
            choice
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
    let cases: [(&str, Change, Change); 5] = [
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
                ancestors: ancestors.clone(),
                songs: songs.map(Clone::clone),
            };
            let fresh = request.plan().unwrap();
            reopen(fresh.song());
            let rows: BTreeSet<_> = fresh.units.iter().flat_map(|unit| &unit.rows).collect();
            assert_eq!(rows.len(), keys(songs[0], songs[1]).len());

            for (ix, _) in fresh.conflicts() {
                let mut one = fresh.clone();
                one.choose(ix, MergeChoice::Incoming).unwrap();
                reopen(one.song());
            }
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
