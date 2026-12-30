use super::*;
use crate::session::{
    editing::{ClipEdit, Edge, Operation, Selection},
    fixtures::{NEW_TRACK, add, at, media, recording_source, source},
    timing::{AudioAnchor, AudioTempo, BeatAnchor, PinnedWarp, TimingChange, TimingEdit},
};

fn pass(session: &Session, range: Range<u64>, tracks: Vec<RecordedTrack>) -> RecordedPass {
    RecordedPass::new(
        session.origin(),
        session.revision(),
        at(range.start)..at(range.end),
        tracks,
    )
}

fn record(
    session: &mut Session,
    track: ChannelId,
    file: &str,
    offset: u64,
    length: u64,
    active: bool,
) {
    let source = recording_source(file, 48_000 * 10);
    let pass = pass(
        session,
        2..2 + length,
        vec![RecordedTrack::new(track, source, at(offset))],
    );
    session
        .execute(Command::RecordPass(pass.with_activation(active)))
        .unwrap();
}

fn track(session: &Session, ix: usize) -> ChannelId {
    session.channels()[ix].id()
}

fn clip_at(session: &Session, track: ChannelId, time: Time) -> &Arc<Clip> {
    session
        .clips()
        .iter()
        .find(|clip| clip.channel() == track && clip.time_range().unwrap().contains(&time))
        .unwrap()
}

fn edit(session: &mut Session, operation: Operation) -> Result<(), EditError> {
    session.execute(Command::EditClips(ClipEdit::new(session, operation)))
}

#[test]
fn tempo_map_review_a_take_is_not_heard_through_other_inner_motion() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let id = track(&session, 0);
    // Source 0..2 s is heard over 2..4 s.
    record(&mut session, id, "A.wav", 0, 2, true);
    let take = session.takes()[0].id();
    // A clip pinned to the same ends, with its second second of source after `quarters`.
    for (quarters, range) in [(2, Some(at(2)..at(4))), (1, None)] {
        let beats = [(0, 0), (1, quarters), (2, 4)]
            .map(|(second, quarter)| BeatAnchor::new(at(second), quarter * 960));
        let pinned = PinnedWarp::new(
            session.tempo().clone(),
            at(2),
            Some(FileTiming::Grid(beats.into())),
            1_000_000,
        )
        .unwrap();
        let anchor = AudioAnchor::Pinned {
            start: at(2),
            warp: Arc::new(pinned),
        };
        let next = AudioPlacement::new(at(0)..at(2), anchor, None, 1_000_000).unwrap();
        let mapping = AudioWarp::new(&next, AudioTempo::Follow, None, session.tempo()).unwrap();
        let clips = Arc::make_mut(&mut session.clips);
        let ClipSpan::Wav {
            placement, warp, ..
        } = &mut Arc::make_mut(&mut clips[0]).span
        else {
            panic!("an audio clip");
        };
        (*placement, *warp) = (next, mapping);
        assert_eq!(
            session
                .take(take)
                .unwrap()
                .active_range(&session.clips()[0]),
            range
        );
    }
}

#[test]
fn tempo_map_recorded_takes_follow_and_stretch_by_their_recording_clock() {
    for (mode, comped_time, comped_source) in [
        (AudioTempo::Stretch, 6..8, 1..2),
        // Only the start follows: the take moves to 4s and keeps its 4s length.
        (AudioTempo::Follow, 5..6, 1..2),
    ] {
        let mut session = Session::empty();
        session.execute(Command::AddAudioTrack).unwrap();
        let id = track(&session, 0);
        let edit = TimingEdit::new(&session, TimingChange::TrackMode(id, mode)).unwrap();
        session.execute(Command::Timing(Box::new(edit))).unwrap();
        // Two passes over 2s..6s at 120 BPM; only the first one plays.
        record(&mut session, id, "A.wav", 0, 4, true);
        record(&mut session, id, "B.wav", 0, 4, false);
        let inactive = session.takes().last().unwrap().id();
        assert!(
            clip_at(&session, id, at(3))
                .audio_warp()
                .unwrap()
                .is_identity()
        );

        session.execute(Command::SetTempo(60)).unwrap();
        let take = session.take(inactive).unwrap();
        let end = if mode == AudioTempo::Stretch { 12 } else { 8 };
        assert_eq!(take.time_range(), at(4)..at(end));
        assert_eq!(take.source_time_range(), at(0)..at(4));

        let range = at(comped_time.start)..at(comped_time.end);
        let comp = CompSelection::new(&session, inactive, range.clone());
        session.execute(Command::Comp(comp)).unwrap();
        let clip = clip_at(&session, id, range.start);
        assert_eq!(clip.time_range(), Some(range.clone()));
        assert_eq!(
            clip.source_time_range(),
            Some(at(comped_source.start)..at(comped_source.end))
        );
        let take = session.take(inactive).unwrap();
        assert_eq!(take.active_range(clip), Some(range));
    }
}

#[test]
fn empty_tracks_round_trip_and_history_does_not_recycle_ids() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    session.execute(Command::AddAudioTrack).unwrap();
    assert_eq!(
        session
            .channels()
            .iter()
            .map(Channel::name)
            .collect::<Vec<_>>(),
        ["Audio 1", "Audio 2", "Master"]
    );
    let abandoned = track(&session, 1);
    let save = session.to_project_file().unwrap();
    let reopened = Session::from_project_file(save, None, vec![]).unwrap();
    assert!(reopened.clips().is_empty());
    assert_eq!(reopened.value(Param::Gain(abandoned)), Some(0.));
    assert_eq!(reopened.value(Param::Pan(abandoned)), Some(0.));

    session.mark_saved(session.save_point());
    session.execute(Command::Undo).unwrap();
    assert!(session.dirty());
    assert_eq!(session.value(Param::Gain(abandoned)), None);
    session.execute(Command::Redo).unwrap();
    assert_eq!(track(&session, 1), abandoned);
    assert!(!session.dirty());
    session.execute(Command::Undo).unwrap();
    session.execute(Command::AddAudioTrack).unwrap();
    assert_ne!(track(&session, 1), abandoned);
    assert_eq!(session.channels()[1].name(), "Audio 2");

    session.next_channel = u64::MAX;
    assert_eq!(
        session.execute(Command::AddAudioTrack),
        Err(EditError::Exhausted)
    );
    assert_eq!(
        Session::demo().execute(Command::AddAudioTrack),
        Err(EditError::Unavailable)
    );
    let mut full = Session::empty();
    for _ in 0..MAX_SOURCE_TRACKS {
        full.execute(Command::AddAudioTrack).unwrap();
    }
    assert_eq!(
        full.execute(Command::AddAudioTrack),
        Err(EditError::TrackLimit {
            required: MAX_SOURCE_TRACKS + 1,
            limit: MAX_SOURCE_TRACKS,
        })
    );
}

#[test]
fn a_pass_replaces_only_its_tracks_and_preserves_original_gain_and_source() {
    let mut session = Session::empty();
    add(
        &mut session,
        ["A.wav", "B.wav", "C.wav"]
            .map(|name| source(name, 48_000, 288_000))
            .into(),
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let [a, b, c] = [0, 1, 2].map(|ix| track(&session, ix));
    let a_clip = session.clips[0].id();
    session
        .execute(Command::Set(Param::ClipGain(a_clip), -6.))
        .unwrap();
    let initial = session.to_project_file().unwrap();
    let untouched = Arc::clone(&session.clips[1]);
    let revision = session.structure_revision();
    let pass = pass(
        &session,
        2..4,
        vec![
            RecordedTrack::new(c, recording_source("right.wav", 96_000), Time::ZERO),
            RecordedTrack::new(a, recording_source("left.wav", 96_000), Time::ZERO),
        ],
    );
    session.execute(Command::RecordPass(pass)).unwrap();
    assert_eq!(session.structure_revision(), revision + 1);
    assert!(Arc::ptr_eq(&untouched, clip_at(&session, b, at(3))));
    assert_eq!(session.end_time(), at(6));
    for (track, gain) in [(a, -6.), (c, 0.)] {
        let before = clip_at(&session, track, at(1));
        let after = clip_at(&session, track, at(4));
        assert_eq!(before.time_range(), Some(at(0)..at(2)));
        assert_eq!(before.source_time_range(), Some(at(0)..at(2)));
        assert_eq!(after.time_range(), Some(at(4)..at(6)));
        assert_eq!(after.source_time_range(), Some(at(4)..at(6)));
        assert_eq!(session.value(before.param()), Some(gain));
        assert_eq!(session.value(after.param()), Some(gain));
        let active = clip_at(&session, track, at(3));
        let take = session.take(active.take_id().unwrap()).unwrap();
        assert_eq!(take.active_range(active), Some(at(2)..at(4)));
        let original = session
            .takes()
            .iter()
            .find(|take| take.kind() == TakeKind::Original && take.track() == track)
            .unwrap();
        assert_eq!(
            (
                original.time_range(),
                original.source_start(),
                original.gain_db()
            ),
            (at(2)..at(4), at(2), gain)
        );
        assert_eq!(original.media(), media(before));
    }
    let snapshot = session.to_project_file().unwrap();
    let lanes = session.takes().to_vec();
    session.execute(Command::Undo).unwrap();
    let undone = Session::from_project_file(initial, None, vec![None; 3]).unwrap();
    assert_eq!(
        session
            .clips()
            .iter()
            .map(|clip| (clip.id(), clip.time_range(), session.value(clip.param())))
            .collect::<Vec<_>>(),
        undone
            .clips()
            .iter()
            .map(|clip| (clip.id(), clip.time_range(), undone.value(clip.param())))
            .collect::<Vec<_>>()
    );
    assert!(session.takes().is_empty());
    assert_eq!(session.media_sources().len(), 3);
    session.execute(Command::Redo).unwrap();
    assert_eq!(session.takes(), lanes);
    assert_eq!(session.to_project_file().unwrap(), snapshot);

    let original = lanes
        .iter()
        .find(|take| take.track() == a && take.kind() == TakeKind::Original)
        .unwrap();
    let selection = CompSelection::new(&session, original.id(), at(2)..at(4));
    session.execute(Command::Comp(selection)).unwrap();
    let restored = clip_at(&session, a, at(3));
    assert_eq!(restored.take_id(), Some(original.id()));
    assert_eq!(restored.source_time_range(), Some(at(2)..at(4)));
    assert_eq!(session.value(restored.param()), Some(-6.));
}

#[test]
fn invalid_or_stale_second_track_cannot_commit_any_part_of_a_pass() {
    let mut session = Session::empty();
    for _ in 0..2 {
        session.execute(Command::AddAudioTrack).unwrap();
    }
    let a = track(&session, 0);
    let b = track(&session, 1);
    let valid = recording_source("pass.wav", 96_000);
    let first = || RecordedTrack::new(a, valid.clone(), Time::ZERO);
    let snapshot = session.to_project_file().unwrap();
    let revision = session.revision();
    for (second, expected) in [
        (
            RecordedTrack::new(a, valid.clone(), at(0)),
            EditError::InvalidRecordingTrack(a),
        ),
        (
            RecordedTrack::new(ChannelId::Master, valid.clone(), at(0)),
            EditError::InvalidRecordingTrack(ChannelId::Master),
        ),
        (
            RecordedTrack::new(ChannelId::Track(999), valid.clone(), at(0)),
            EditError::InvalidRecordingTrack(ChannelId::Track(999)),
        ),
        (
            RecordedTrack::new(b, valid.clone(), at(1)),
            EditError::ClipBounds,
        ),
        (
            RecordedTrack::new(b, valid.clone(), Time::from_ticks(u64::MAX)),
            EditError::ClipBounds,
        ),
        (
            RecordedTrack::new(b, source("wrong.wav", 48_000, 96_000), at(0)),
            EditError::InvalidSource(source("wrong.wav", 48_000, 96_000).canonical_path),
        ),
    ] {
        let request = pass(&session, 2..4, vec![first(), second]);
        assert_eq!(session.execute(Command::RecordPass(request)), Err(expected));
    }
    let stale = pass(&session, 2..4, vec![first()]);
    let other = pass(&Session::empty(), 2..4, vec![first()]);
    assert_eq!(
        session.execute(Command::RecordPass(other)),
        Err(EditError::StaleRecording)
    );
    let empty = pass(&session, 2..4, vec![]);
    assert_eq!(
        session.execute(Command::RecordPass(empty)),
        Err(EditError::EmptyRecording)
    );
    for range in [4..4, Range { start: 4, end: 3 }] {
        let empty = pass(&session, range, vec![first()]);
        assert_eq!(
            session.execute(Command::RecordPass(empty)),
            Err(EditError::ClipBounds)
        );
    }
    assert_eq!(session.revision(), revision);
    assert_eq!(session.to_project_file().unwrap(), snapshot);
    session.execute(Command::Mute(ChannelId::Master)).unwrap();
    let snapshot = session.to_project_file().unwrap();
    assert_eq!(
        session.execute(Command::RecordPass(stale)),
        Err(EditError::StaleRecording)
    );
    assert_eq!(session.to_project_file().unwrap(), snapshot);
}

#[test]
fn malformed_link_sets_and_take_id_exhaustion_change_nothing() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    session.execute(Command::AddAudioTrack).unwrap();
    let [a, b] = [0, 1].map(|ix| track(&session, ix));
    record(&mut session, a, "a-pass.wav", 0, 2, true);
    record(&mut session, b, "b-pass.wav", 0, 2, true);
    let take = session.recorded_takes(a).next().unwrap().id();
    let before = session.to_project_file().unwrap();
    let revision = session.revision();
    let next_take = session.next_take;

    for (links, invalid_link) in [
        (vec![b], true),
        (vec![a], true),
        (vec![a, b, a], false),
        (vec![a, ChannelId::Master], true),
        (vec![a, ChannelId::Track(u64::MAX)], true),
    ] {
        let expected = || {
            if invalid_link {
                EditError::TrackBounds
            } else {
                EditError::Invalid
            }
        };
        let selection =
            CompSelection::new(&session, take, at(2)..at(3)).with_linked_tracks(links.clone());
        assert_eq!(
            session.preview_comp(&selection),
            Err(expected()),
            "{links:?}"
        );
        assert_eq!(
            session.execute(Command::Comp(selection)),
            Err(expected()),
            "{links:?}"
        );
    }

    session.next_take = u64::MAX;
    let exhausted = pass(
        &session,
        4..5,
        vec![RecordedTrack::new(
            a,
            recording_source("late.wav", 48_000),
            Time::ZERO,
        )],
    );
    assert_eq!(
        session.execute(Command::RecordPass(exhausted)),
        Err(EditError::Exhausted)
    );
    session.next_take = next_take;
    assert_eq!(session.revision(), revision);
    assert_eq!(session.to_project_file().unwrap(), before);
}

#[test]
fn linked_comp_uses_ordinals_in_creation_order_and_rejects_every_incomplete_target() {
    let mut session = Session::empty();
    add(
        &mut session,
        ["A.wav", "B.wav", "C.wav"]
            .map(|name| source(name, 48_000, 288_000))
            .into(),
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let [a, b, c] = [0, 1, 2].map(|ix| track(&session, ix));
    record(&mut session, a, "a-pass.wav", 0, 2, true);
    record(&mut session, c, "c-pass.wav", 0, 2, true);
    record(&mut session, a, "a-pass.wav", 3, 2, true);
    record(&mut session, a, "a-pass.wav", 6, 2, false);
    record(&mut session, c, "c-pass.wav", 5, 1, false);
    assert_eq!(session.media_sources().len(), 5);
    let a2 = session.recorded_takes(a).nth(1).unwrap().id();
    let a3 = session.recorded_takes(a).nth(2).unwrap().id();
    let original = session
        .takes()
        .iter()
        .find(|take| take.kind() == TakeKind::Original)
        .unwrap()
        .id();
    assert_eq!(session.take_ordinal(original), None);
    assert_eq!(session.take_ordinal(a2), Some(2));
    let c2 = session.recorded_takes(c).nth(1).unwrap().id();
    let linked = |session: &Session, take, time| {
        CompSelection::new(session, take, time).with_linked_tracks(vec![a, c])
    };
    let original = linked(&session, original, at(2)..at(3));
    assert_eq!(
        session.preview_comp(&original),
        Err(EditError::LinkedOriginal)
    );
    let snapshot = session.to_project_file().unwrap();
    let revision = session.revision();
    for (id, range, ordinal) in [(a3, at(2)..at(3), 3), (a2, at(2)..at(4), 2)] {
        let select = linked(&session, id, range);
        let error = session.preview_comp(&select).unwrap_err();
        let message = error.to_string();
        assert!(message.contains(&format!("Take {ordinal} on C")));
        assert!(message.ends_with("Shorten the range or unlink the tracks."));
        assert_eq!(session.execute(Command::Comp(select)), Err(error));
    }
    let offline = session.take(c2).unwrap().media();
    let ix = session
        .media
        .iter()
        .position(|media| media.id() == offline)
        .unwrap();
    Arc::make_mut(&mut session.media)[ix].offline = true;
    let select = linked(&session, a2, at(2)..at(3));
    let error = session.preview_comp(&select).unwrap_err();
    assert!(error.to_string().contains("Take 2 on C is offline"));
    assert_eq!(session.execute(Command::Comp(select)), Err(error));
    Arc::make_mut(&mut session.media)[ix].offline = false;
    assert_eq!(session.to_project_file().unwrap(), snapshot);
    assert_eq!(session.revision(), revision);

    let keep_a = Arc::clone(clip_at(&session, a, at(2)));
    let keep_b = Arc::clone(clip_at(&session, b, at(2)));
    let select = linked(&session, a2, at(2)..at(3));
    assert_eq!(
        session.preview_comp(&select).unwrap(),
        [(a, a2, at(2)..at(3)), (c, c2, at(2)..at(3))]
    );
    session.execute(Command::Comp(select.clone())).unwrap();
    assert!(Arc::ptr_eq(&keep_a, clip_at(&session, a, at(2))));
    assert!(Arc::ptr_eq(&keep_b, clip_at(&session, b, at(2))));
    assert_eq!(
        clip_at(&session, c, at(2)).source_time_range(),
        Some(at(5)..at(6))
    );
    assert_eq!(
        session.execute(Command::Comp(select)),
        Err(EditError::StaleComp)
    );
    let same = linked(&session, a2, at(2)..at(3));
    session.execute(Command::Comp(same)).unwrap();
    assert_eq!(session.revision(), revision + 1);
    session.execute(Command::Undo).unwrap();
    assert_ne!(clip_at(&session, c, at(2)).take_id(), Some(c2));
    assert!(Arc::ptr_eq(&keep_a, clip_at(&session, a, at(2))));

    let a1 = session.recorded_takes(a).next().unwrap().id();
    let single = CompSelection::new(&session, a1, at(2)..at(3));
    session.execute(Command::Comp(single)).unwrap();
    let c1 = clip_at(&session, c, at(2)).take_id();
    let select = linked(&session, a2, at(2)..at(3));
    session.execute(Command::Comp(select)).unwrap();
    assert_eq!(
        clip_at(&session, a, at(2)).source_time_range(),
        Some(at(3)..at(4))
    );
    assert_eq!(
        clip_at(&session, c, at(2)).source_time_range(),
        Some(at(5)..at(6))
    );
    session.execute(Command::Undo).unwrap();
    assert_eq!(clip_at(&session, a, at(2)).take_id(), Some(a1));
    assert_eq!(clip_at(&session, c, at(2)).take_id(), c1);
}

#[test]
fn comp_preserves_an_edited_displaced_take_and_a_partially_identical_selection() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = track(&session, 0);
    record(&mut session, track, "a.wav", 2, 2, true);
    let a = session.takes()[0].id();
    let clip = session.clips()[0].id();
    edit(
        &mut session,
        Operation::Move {
            selection: Selection::Clips(vec![clip]),
            at: at(3),
            track,
        },
    )
    .unwrap();
    session
        .execute(Command::Set(Param::ClipGain(clip), -9.))
        .unwrap();
    assert_eq!(
        session
            .take(a)
            .unwrap()
            .active_range(clip_at(&session, track, at(3))),
        None
    );
    record(&mut session, track, "b.wav", 0, 2, false);
    let b = session.takes()[1].id();
    for end in [3, 4] {
        let selection = CompSelection::new(&session, b, at(2)..at(end));
        session.execute(Command::Comp(selection)).unwrap();
    }
    let original = session
        .takes()
        .iter()
        .find(|take| take.kind() == TakeKind::Original)
        .unwrap();
    assert_eq!(
        (
            original.time_range(),
            original.source_start(),
            original.gain_db()
        ),
        (at(3)..at(4), at(2), -9.)
    );
    assert_eq!(
        clip_at(&session, track, at(4)).source_time_range(),
        Some(at(3)..at(4))
    );
    let first = Arc::clone(clip_at(&session, track, at(2)));
    let count = session.revision();
    let selection = CompSelection::new(&session, b, at(2)..at(4));
    session.execute(Command::Comp(selection)).unwrap();
    assert_eq!(session.revision(), count);
    assert!(Arc::ptr_eq(&first, clip_at(&session, track, at(2))));
}

#[test]
fn provenance_survives_clip_edits_and_caps_trim_inside_one_pass() {
    let mut session = Session::empty();
    for _ in 0..2 {
        session.execute(Command::AddAudioTrack).unwrap();
    }
    let a = track(&session, 0);
    let b = track(&session, 1);
    record(&mut session, a, "run.wav", 2, 2, true);
    record(&mut session, a, "run.wav", 4, 2, false);
    let take = session.takes()[0].id();
    let clip = session.clips()[0].id();
    for (edge, at) in [(Edge::Start, at(1)), (Edge::End, at(5))] {
        assert_eq!(
            edit(&mut session, Operation::Trim { clip, edge, at }),
            Err(EditError::ClipBounds)
        );
    }
    edit(
        &mut session,
        Operation::Split {
            clips: vec![clip],
            at: at(3),
        },
    )
    .unwrap();
    assert_eq!(
        session
            .take(take)
            .unwrap()
            .active_range(clip_at(&session, a, at(3))),
        Some(at(3)..at(4))
    );
    edit(
        &mut session,
        Operation::Duplicate(Selection::Clips(vec![clip])),
    )
    .unwrap();
    assert_eq!(clip_at(&session, a, at(3)).take_id(), Some(take));
    assert_eq!(
        session
            .take(take)
            .unwrap()
            .active_range(clip_at(&session, a, at(3))),
        None
    );
    let content = session
        .copy_clips(&Selection::Clips(vec![clip]))
        .unwrap()
        .into();
    edit(
        &mut session,
        Operation::Paste {
            content,
            at: at(2),
            track: b,
        },
    )
    .unwrap();
    let pasted = clip_at(&session, b, at(2));
    assert_eq!(pasted.take_id(), Some(take));
    assert_eq!(session.take(take).unwrap().active_range(pasted), None);
    edit(
        &mut session,
        Operation::Move {
            selection: Selection::Clips(vec![clip]),
            at: at(5),
            track: b,
        },
    )
    .unwrap();
    let moved = clip_at(&session, b, at(5));
    assert_eq!(
        (moved.take_id(), moved.source_time_range()),
        (Some(take), Some(at(2)..at(3)))
    );
    assert_eq!(session.take(take).unwrap().time_range(), at(2)..at(4));
}

#[test]
fn clipboard_rejects_an_undone_take_even_when_its_media_still_exists() {
    let mut session = Session::empty();
    let source = recording_source("shared.wav", 480_000);
    add(&mut session, vec![source], Time::ZERO, NEW_TRACK);
    let a = track(&session, 0);
    record(&mut session, a, "shared.wav", 0, 2, true);
    let recorded = clip_at(&session, a, at(2));
    let id = recorded.take_id().unwrap();
    let media = media(recorded);
    let content = Arc::new(
        session
            .copy_clips(&Selection::Clips(vec![recorded.id()]))
            .unwrap(),
    );
    session.execute(Command::Undo).unwrap();
    assert!(session.media(media).is_some());
    assert!(!content.can_paste(&session, a));
    assert_eq!(
        edit(
            &mut session,
            Operation::Paste {
                content,
                at: at(0),
                track: a
            }
        ),
        Err(EditError::ClipboardUnavailable)
    );
    record(&mut session, a, "shared.wav", 4, 2, false);
    assert!(session.takes()[0].id() > id);
    assert_eq!(session.takes()[0].media(), media);
    assert!(session.clips().iter().all(|clip| clip.take_id().is_none()));
}
