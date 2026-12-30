use std::{ops::Range, sync::Arc};

use crate::{
    history::Edit,
    session::{
        Channel, ChannelId, ClipId, Command, EditError, MediaId, MediaSource, Param, Placement,
        Session, SourceInfo,
        fixtures::{NEW_TRACK, add, at, media, source},
    },
    time::Time,
};

use super::{ClipAction, ClipDelta, ClipEdit, Edge, Operation, Selection};
use crate::session::{
    MAX_WAV_VOICES_PER_TRACK,
    timing::{AudioTempo, FileTiming, TimingChange, TimingEdit},
};
use crate::time::{MeterChange, TempoMap, TempoPoint, TempoRate, Transition};

fn layered(session: &mut Session, operation: Operation) -> Result<(), EditError> {
    let edit = ClipEdit::new(session, operation).with_layers(true);
    session.execute(Command::EditClips(edit))
}

fn paste(session: &Session, ids: &[ClipId], track: ChannelId, second: u64) -> Operation {
    Operation::Paste {
        content: Arc::new(session.copy_clips(&whole(ids)).unwrap()),
        at: at(second),
        track,
    }
}

/// Each clip of the track as `(start, end, layer)` in whole seconds.
fn stack(session: &Session, track: ChannelId) -> Vec<(u64, u64, u64)> {
    let second = at(1).ticks();
    let mut clips: Vec<_> = session
        .clips()
        .iter()
        .filter(|clip| clip.channel() == track)
        .map(|clip| {
            let time = clip.time_range().unwrap();
            (
                time.start.ticks() / second,
                time.end.ticks() / second,
                clip.layer(),
            )
        })
        .collect();
    clips.sort_unstable();
    clips
}

#[test]
fn tempo_map_layered_move_keeps_the_destination_and_default_move_cuts_every_layer() {
    let (mut session, a, track) = audio(10);
    add(&mut session, vec![wav("B.wav", 4)], at(20), NEW_TRACK);
    let b = session.clips()[1].id();
    let operation = move_to(whole(&[b]), track, 2);

    let edit = ClipEdit::new(&session, operation.clone()).with_layers(true);
    let preview = session.preview_clips(&edit).unwrap();
    assert!(preview.replaced().is_empty());
    assert_eq!(preview.replacement_count(), 0);
    session.execute(Command::EditClips(edit)).unwrap();
    assert_eq!(stack(&session, track), [(0, 10, 0), (2, 6, 1)]);
    assert_clip(&session, a, 0..10, 0..10, 0.);

    // Replacing across the stack trims both layers where they are covered.
    add(&mut session, vec![wav("C.wav", 2)], at(30), NEW_TRACK);
    let c = session.clips().last().unwrap().id();
    commit(
        &mut session,
        move_to(whole(&[c]), track, 3),
        ClipAction::Move,
    );
    assert_eq!(
        stack(&session, track),
        [(0, 3, 0), (2, 3, 1), (3, 5, 0), (5, 6, 1), (5, 10, 0)]
    );
}

#[test]
fn tempo_map_range_delete_reaches_a_long_clip_past_shorter_ones_above_it() {
    let (mut session, _, track) = audio(10);
    let second = Arc::new(session.copy_clips(&range(&[track], 0, 1)).unwrap());
    for start in [1, 5] {
        layered(
            &mut session,
            Operation::Paste {
                content: Arc::clone(&second),
                at: at(start),
                track,
            },
        )
        .unwrap();
    }
    commit(
        &mut session,
        Operation::Delete(range(&[track], 7, 8)),
        ClipAction::Delete,
    );
    assert_eq!(
        stack(&session, track),
        [(0, 7, 0), (1, 2, 1), (5, 6, 1), (8, 10, 0)]
    );
}

#[test]
fn tempo_map_layered_group_keeps_its_order_above_the_destination() {
    let (mut session, a, track) = audio(4);
    let top = paste(&session, &[a], track, 2);
    layered(&mut session, top).unwrap();
    let b = session.clips()[1].id();
    // Duplicating 0..6 lands at 6..12, where only an unrelated clip waits.
    add(
        &mut session,
        vec![wav("C.wav", 4)],
        at(7),
        Placement::Sequence {
            target: Some(track),
        },
    );
    layered(&mut session, Operation::Duplicate(whole(&[a, b]))).unwrap();
    assert_eq!(
        stack(&session, track),
        [(0, 4, 0), (2, 6, 1), (6, 10, 1), (7, 11, 0), (8, 12, 2)]
    );
}

#[test]
fn tempo_map_layered_trim_rises_only_over_audio_that_would_hide_it() {
    let (mut session, a, track) = audio(10);
    commit(&mut session, trim(a, Edge::End, 4), ClipAction::Trim);
    add(
        &mut session,
        vec![wav("B.wav", 4)],
        at(6),
        Placement::Sequence {
            target: Some(track),
        },
    );
    let b = session.clips()[1].id();
    layered(&mut session, trim(a, Edge::End, 8)).unwrap();
    assert_eq!(stack(&session, track), [(0, 8, 1), (6, 10, 0)]);
    layered(&mut session, trim(b, Edge::End, 9)).unwrap();
    assert_eq!(stack(&session, track), [(0, 8, 1), (6, 9, 0)]);
}

#[test]
fn tempo_map_a_stacked_clip_does_not_break_the_crossfade_beneath_it() {
    let (mut session, a, track) = audio(10);
    commit(&mut session, split(&[a], 4), ClipAction::Split);
    let b = session.clips()[1].id();
    session
        .execute(command(
            &session,
            Operation::SetCrossfade {
                left: a,
                right: b,
                duration: at(1),
            },
        ))
        .unwrap();
    let before = session.crossfades().to_vec();
    let cover = paste(&session, &[a], track, 0);
    layered(&mut session, cover).unwrap();
    assert_eq!(session.crossfades(), before);
}

#[test]
fn tempo_map_sounding_overlaps_stop_at_the_voice_limit() {
    let (mut session, a, track) = audio(2);
    let overlaps = TimingEdit::new(&session, TimingChange::PlayOverlaps(track, true)).unwrap();
    session
        .execute(Command::Timing(Box::new(overlaps)))
        .unwrap();
    for _ in 1..MAX_WAV_VOICES_PER_TRACK {
        let operation = paste(&session, &[a], track, 0);
        layered(&mut session, operation).unwrap();
    }
    let extra = paste(&session, &[a], track, 0);
    let edit = ClipEdit::new(&session, extra).with_layers(true);
    let unchanged = atomic_state(&session);
    assert_eq!(
        session.preview_clips(&edit),
        Err(EditError::TooManyLayers(track))
    );
    assert_eq!(
        session.execute(Command::EditClips(edit)),
        Err(EditError::TooManyLayers(track))
    );
    assert_eq!(atomic_state(&session), unchanged);
}

fn timing(session: &mut Session, change: TimingChange) {
    let edit = TimingEdit::new(session, change).unwrap();
    session.execute(Command::Timing(Box::new(edit))).unwrap();
}

/// 120 BPM for the first eight quarters (4 s), then 60 BPM.
fn slowing() -> TempoMap {
    let point =
        |pulse, bpm| TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), Transition::Hold);
    TempoMap::new(
        vec![point(0, 120.), point(7_680, 60.)],
        vec![MeterChange::new(1, 4, 4).unwrap()],
    )
    .unwrap()
}

fn set_mode(session: &mut Session, track: ChannelId, mode: AudioTempo) {
    timing(session, TimingChange::TrackMode(track, mode));
    if mode == AudioTempo::Stretch {
        let id = media(&session.clips()[0]);
        let rate = TempoRate::from_bpm(120.).unwrap();
        timing(
            session,
            TimingChange::File(id, Some(FileTiming::Constant(rate))),
        );
    }
}

#[test]
fn tempo_map_split_and_trim_keep_one_warp_through_a_tempo_change() {
    let (mut session, a, track) = audio(8);
    set_mode(&mut session, track, AudioTempo::Stretch);
    timing(&mut session, TimingChange::Map(slowing()));
    // Eight quarters take the first 4 s, the other eight take 8 s.
    assert_clip(&session, a, 0..12, 0..8, 0.);
    let warp = session.clip(a).unwrap().audio_warp().unwrap().clone();

    commit(&mut session, split(&[a], 6), ClipAction::Split);
    let b = session.clips()[1].id();
    assert_clip(&session, a, 0..6, 0..5, 0.);
    assert_clip(&session, b, 6..12, 5..8, 0.);
    for id in [a, b] {
        assert_eq!(session.clip(id).unwrap().audio_warp(), Some(&warp));
    }

    commit(&mut session, trim(b, Edge::Start, 8), ClipAction::Trim);
    assert_clip(&session, b, 8..12, 6..8, 0.);
    assert_eq!(session.clip(b).unwrap().audio_warp(), Some(&warp));
    commit(&mut session, trim(b, Edge::Start, 6), ClipAction::Trim);
    assert_clip(&session, b, 6..12, 5..8, 0.);
}

#[test]
fn tempo_map_moving_a_group_keeps_seconds_or_quarters_by_track_mode() {
    // Two 2 s clips moved from 0 s to quarter eight, where the tempo halves.
    for (mode, spans) in [
        (AudioTempo::Fixed, [4..6, 6..8]),
        (AudioTempo::Follow, [4..6, 8..10]),
        (AudioTempo::Stretch, [4..8, 8..12]),
    ] {
        let (mut session, a, track) = audio(2);
        set_mode(&mut session, track, mode);
        commit(
            &mut session,
            Operation::Duplicate(whole(&[a])),
            ClipAction::Duplicate,
        );
        let b = session.clips()[1].id();
        timing(&mut session, TimingChange::Map(slowing()));
        commit(
            &mut session,
            move_to(whole(&[a, b]), track, 4),
            ClipAction::Move,
        );
        let [first, second] = spans;
        assert_clip(&session, a, first, 0..2, 0.);
        assert_clip(&session, b, second, 0..2, 0.);
    }
}

#[test]
fn tempo_map_unlinking_anchors_the_held_clip_where_it_sounds() {
    let (mut session, a, track) = audio(10);
    set_mode(&mut session, track, AudioTempo::Follow);
    commit(&mut session, split(&[a], 2), ClipAction::Split);
    let b = session.clips()[1].id();
    commit(
        &mut session,
        Operation::SetCrossfade {
            left: a,
            right: b,
            duration: at(1),
        },
        ClipAction::Crossfade,
    );
    // Following alone, the right clip would start at quarter four, not after its partner.
    timing(
        &mut session,
        TimingChange::Map(
            TempoMap::new(
                vec![TempoPoint::new(
                    0,
                    TempoRate::from_bpm(60.).unwrap(),
                    Transition::Hold,
                )],
                vec![MeterChange::new(1, 4, 4).unwrap()],
            )
            .unwrap(),
        ),
    );
    assert_clip(&session, b, 2..10, 2..10, 0.);

    commit(
        &mut session,
        Operation::Delete(whole(&[a])),
        ClipAction::Delete,
    );
    assert_clip(&session, b, 2..10, 2..10, 0.);
    timing(&mut session, TimingChange::Map(slowing()));
    // Quarter two is at 1 s under the new map.
    assert_clip(&session, b, 1..9, 2..10, 0.);
}

#[test]
fn tempo_map_moved_and_pasted_crossfades_stay_joined_across_a_tempo_change() {
    for mode in [AudioTempo::Follow, AudioTempo::Stretch] {
        let (mut session, a, track) = audio(10);
        set_mode(&mut session, track, mode);
        commit(&mut session, split(&[a], 2), ClipAction::Split);
        let b = session.clips()[1].id();
        commit(
            &mut session,
            Operation::SetCrossfade {
                left: a,
                right: b,
                duration: at(1),
            },
            ClipAction::Crossfade,
        );
        timing(&mut session, TimingChange::Map(slowing()));
        let pair = whole(&[a, b]);
        let content = Arc::new(session.copy_clips(&pair).unwrap());

        commit(&mut session, move_to(pair, track, 3), ClipAction::Move);
        assert_eq!(session.crossfades().len(), 1);
        commit(
            &mut session,
            Operation::Paste {
                content,
                at: at(30),
                track,
            },
            ClipAction::Paste,
        );
        assert_eq!(session.crossfades().len(), 2);
        for fade in session.crossfades() {
            let end = |id| session.clip(id).unwrap().time_range().unwrap();
            assert_eq!(end(fade.left).end, end(fade.right).start, "{mode:?}");
        }
    }
}

#[test]
fn tempo_map_review_pasting_into_another_tempo_keeps_the_beats_between_clips() {
    // Two 2 s clips, four beats apart at 120 BPM, pasted at 60 BPM.
    for (mode, pasted) in [
        (AudioTempo::Fixed, [(20, 22, 0), (22, 24, 0)]),
        (AudioTempo::Follow, [(20, 22, 0), (24, 26, 0)]),
        (AudioTempo::Stretch, [(20, 24, 0), (24, 28, 0)]),
    ] {
        let (mut session, a, track) = audio(2);
        set_mode(&mut session, track, mode);
        commit(
            &mut session,
            Operation::Duplicate(whole(&[a])),
            ClipAction::Duplicate,
        );
        let b = session.clips()[1].id();
        let content = Arc::new(session.copy_clips(&whole(&[a, b])).unwrap());
        timing(&mut session, TimingChange::Map(TempoMap::with_bpm(60)));
        commit(
            &mut session,
            Operation::Paste {
                content,
                at: at(20),
                track,
            },
            ClipAction::Paste,
        );
        assert_eq!(stack(&session, track)[2..], pasted, "{mode:?}");
    }
}

#[test]
fn tempo_map_review_a_pasted_rectangle_replaces_as_long_as_its_track_keeps_it() {
    // Four beats copied at 60 BPM hold 1 s of audio and silence, and take 2 s at 120 BPM.
    for (mode, resumes) in [(AudioTempo::Follow, 16), (AudioTempo::Fixed, 18)] {
        let (mut session, _, track) = audio(1);
        set_mode(&mut session, track, mode);
        timing(&mut session, TimingChange::Map(TempoMap::with_bpm(60)));
        let content = Arc::new(session.copy_clips(&range(&[track], 0, 4)).unwrap());
        timing(&mut session, TimingChange::Map(TempoMap::with_bpm(120)));
        add(
            &mut session,
            vec![wav("B.wav", 20)],
            at(10),
            Placement::Sequence {
                target: Some(track),
            },
        );
        commit(
            &mut session,
            Operation::Paste {
                content,
                at: at(14),
                track,
            },
            ClipAction::Paste,
        );
        assert_eq!(
            stack(&session, track),
            [(0, 1, 0), (10, 14, 0), (14, 15, 0), (resumes, 30, 0)],
            "{mode:?}"
        );
    }
}

#[test]
fn tempo_map_review_overlapping_placements_replace_a_clip_once() {
    let (mut session, _, track) = audio(20);
    for (name, second) in [("B.wav", 30), ("C.wav", 40)] {
        add(
            &mut session,
            vec![wav(name, 4)],
            at(second),
            Placement::Sequence {
                target: Some(track),
            },
        );
    }
    let [b, c] = [1, 2].map(|ix| session.clips()[ix].id());
    layered(&mut session, move_to(whole(&[c]), track, 32)).unwrap();

    let operation = move_to(whole(&[b, c]), track, 5);
    let preview = session
        .preview_clips(&ClipEdit::new(&session, operation.clone()))
        .unwrap();
    assert_eq!(preview.replaced(), &[(track, at(5)..at(11))]);
    commit(&mut session, operation, ClipAction::Move);
    assert_eq!(
        stack(&session, track),
        [(0, 5, 0), (5, 9, 0), (7, 11, 1), (11, 20, 0)]
    );
}

#[test]
fn tempo_map_review_unlinking_the_last_clip_keeps_the_song_end() {
    let (mut session, a, track) = audio(10);
    set_mode(&mut session, track, AudioTempo::Follow);
    commit(&mut session, split(&[a], 2), ClipAction::Split);
    let b = session.clips()[1].id();
    commit(
        &mut session,
        Operation::SetCrossfade {
            left: a,
            right: b,
            duration: at(1),
        },
        ClipAction::Crossfade,
    );
    // The transition holds the right clip away from its anchor, so deleting the left one
    // rewrites it even though the edit never selected it.
    timing(&mut session, TimingChange::Map(TempoMap::with_bpm(60)));
    commit(
        &mut session,
        Operation::Delete(whole(&[a])),
        ClipAction::Delete,
    );
    assert_clip(&session, b, 2..10, 2..10, 0.);
    assert_eq!(session.end_time(), at(10));
}

fn wav(path: &str, seconds: u64) -> SourceInfo {
    source(path, 48_000, 48_000 * seconds)
}

fn audio(seconds: u64) -> (Session, ClipId, ChannelId) {
    let mut session = Session::empty();
    add(&mut session, vec![wav("A.wav", seconds)], at(0), NEW_TRACK);
    let (clip, track) = (session.clips()[0].id(), session.channels()[0].id());
    (session, clip, track)
}

fn whole(ids: &[ClipId]) -> Selection {
    Selection::Clips(ids.to_vec())
}

fn range(tracks: &[ChannelId], start: u64, end: u64) -> Selection {
    Selection::Range {
        tracks: tracks.to_vec(),
        time: at(start)..at(end),
    }
}

fn move_to(selection: Selection, track: ChannelId, second: u64) -> Operation {
    Operation::Move {
        selection,
        at: at(second),
        track,
    }
}

fn trim(clip: ClipId, edge: Edge, second: u64) -> Operation {
    Operation::Trim {
        clip,
        edge,
        at: at(second),
    }
}

fn split(clips: &[ClipId], second: u64) -> Operation {
    Operation::Split {
        clips: clips.to_vec(),
        at: at(second),
    }
}

fn command(session: &Session, operation: Operation) -> Command {
    Command::EditClips(ClipEdit::new(session, operation))
}

fn versions(session: &Session) -> (u64, u64) {
    (session.revision(), session.structure_revision())
}

fn commit(session: &mut Session, operation: Operation, action: ClipAction) -> Arc<ClipDelta> {
    let edit = ClipEdit::new(session, operation);
    let (revision, structure) = versions(session);
    let len = session.history().past().len();
    let preview = session.preview_clips(&edit).unwrap();
    assert!(!preview.is_empty());
    session.execute(Command::EditClips(edit)).unwrap();
    assert_eq!(versions(session), (revision + 1, structure + 1));
    assert_eq!(session.history().past().len(), len + 1);
    assert!(session.history().future().is_empty());
    let Some(Edit::Clips(delta)) = session.history().past().last() else {
        panic!("expected one clip history entry")
    };
    assert_eq!(delta.action(), action);
    assert_eq!(delta.replacement_count(), preview.replacement_count());
    Arc::clone(delta)
}

fn lane(session: &Session, track: ChannelId) -> Vec<Range<Time>> {
    let mut spans: Vec<_> = session
        .clips()
        .iter()
        .filter(|clip| clip.channel() == track)
        .map(|clip| clip.time_range().unwrap())
        .collect();
    spans.sort_unstable_by_key(|span| span.start);
    spans
}

fn clip_at(session: &Session, track: ChannelId, second: u64) -> ClipId {
    session
        .clips()
        .iter()
        .find(|clip| clip.channel() == track && clip.time_range().unwrap().start == at(second))
        .expect("clip starts at this position")
        .id()
}

fn assert_clip(session: &Session, id: ClipId, time: Range<u64>, original: Range<u64>, gain: f32) {
    let clip = session.clip(id).expect("expected live clip");
    assert_eq!(clip.time_range(), Some(at(time.start)..at(time.end)));
    assert_eq!(
        clip.source_time_range(),
        Some(at(original.start)..at(original.end))
    );
    assert_eq!(session.value(Param::ClipGain(id)), Some(gain));
}

#[derive(Debug, PartialEq)]
struct ClipState {
    id: ClipId,
    track: ChannelId,
    name: String,
    media: MediaId,
    time: Range<Time>,
    source: Range<Time>,
    gain: f32,
}

#[derive(Debug, PartialEq)]
struct TrackState {
    id: ChannelId,
    name: String,
    gain: f32,
    pan: f32,
    muted: bool,
    solo: bool,
}

#[derive(Debug, PartialEq)]
struct ProjectState {
    clips: Vec<ClipState>,
    tracks: Vec<TrackState>,
    media: Vec<MediaId>,
    end: Time,
    dirty: bool,
}

fn project(session: &Session) -> ProjectState {
    ProjectState {
        clips: session
            .clips()
            .iter()
            .map(|clip| ClipState {
                id: clip.id(),
                track: clip.channel(),
                name: clip.name().into(),
                media: media(clip),
                time: clip.time_range().unwrap(),
                source: clip.source_time_range().unwrap(),
                gain: session.value(clip.param()).unwrap(),
            })
            .collect(),
        tracks: session
            .channels()
            .iter()
            .filter(|channel| channel.id().is_source())
            .map(|channel| {
                let id = channel.id();
                TrackState {
                    id,
                    name: channel.name().into(),
                    gain: session.value(Param::Gain(id)).unwrap(),
                    pan: session.value(Param::Pan(id)).unwrap(),
                    muted: session.muted(id),
                    solo: session.solo(id),
                }
            })
            .collect(),
        media: session
            .media_sources()
            .iter()
            .map(MediaSource::id)
            .collect(),
        end: session.end_time(),
        dirty: session.dirty(),
    }
}

#[derive(Debug, PartialEq)]
struct AtomicState {
    project: ProjectState,
    versions: (u64, u64),
    history: (usize, usize),
    next_ids: (u64, u64, u64),
}

fn atomic_state(session: &Session) -> AtomicState {
    AtomicState {
        project: project(session),
        versions: versions(session),
        history: (
            session.history().past().len(),
            session.history().future().len(),
        ),
        next_ids: (session.next_clip, session.next_channel, session.next_media),
    }
}

#[test]
fn trim_move_and_split_preserve_source_offsets_names_and_independent_gain() {
    let (mut session, a, origin) = audio(10);
    add(&mut session, vec![wav("B.wav", 1)], at(20), NEW_TRACK);
    let target = session.channels()[1].id();
    for operation in [
        Command::Set(Param::ClipGain(a), -6.),
        Command::Set(Param::Gain(origin), -3.),
        Command::Set(Param::Pan(origin), 20.),
        Command::Mute(origin),
        Command::Solo(target),
    ] {
        session.execute(operation).unwrap();
    }
    let tracks = project(&session).tracks;
    let original_media = media(session.clip(a).unwrap());
    commit(&mut session, trim(a, Edge::Start, 2), ClipAction::Trim);
    commit(&mut session, trim(a, Edge::End, 8), ClipAction::Trim);
    assert_clip(&session, a, 2..8, 2..8, -6.);
    assert_eq!(
        session.clip(a).unwrap().source_frames(),
        Some(96_000..384_000)
    );

    let moved = commit(
        &mut session,
        move_to(whole(&[a]), target, 0),
        ClipAction::Move,
    );
    assert_eq!(moved.input_ids(), &[a]);
    assert_eq!(moved.result_ids(), &[a]);
    assert_clip(&session, a, 0..6, 2..8, -6.);
    assert!(lane(&session, origin).is_empty());
    assert_eq!(session.clip(a).unwrap().channel(), target);
    assert_eq!(session.clip(a).unwrap().name(), "A");
    assert_eq!(project(&session).tracks, tracks);

    let delta = commit(&mut session, split(&[a], 3), ClipAction::Split);
    let &[right] = delta.result_ids() else {
        panic!("expected right split piece")
    };
    assert_eq!(delta.input_ids(), &[a]);
    assert_clip(&session, a, 0..3, 2..5, -6.);
    assert_clip(&session, right, 3..6, 5..8, -6.);
    assert_eq!(session.clip(a).unwrap().name(), "A");
    assert_eq!(session.clip(right).unwrap().name(), "A (2)");
    assert_eq!(media(session.clip(right).unwrap()), original_media);
    session
        .execute(Command::Set(Param::ClipGain(right), -12.))
        .unwrap();
    assert_eq!(session.value(Param::ClipGain(a)), Some(-6.));
    assert_eq!(session.value(Param::ClipGain(right)), Some(-12.));

    session.execute(Command::Undo).unwrap();
    let unchanged = atomic_state(&session);
    for operation in [
        split(&[a, right], 0),
        split(&[a, right], 3),
        split(&[a, right], 6),
        split(&[a, right], 20),
        trim(right, Edge::End, 6),
        move_to(whole(&[right, a]), target, 0),
    ] {
        let edit = ClipEdit::new(&session, operation);
        assert!(session.preview_clips(&edit).unwrap().is_empty());
        session.execute(Command::EditClips(edit)).unwrap();
        assert_eq!(atomic_state(&session), unchanged);
    }
    session.execute(Command::Redo).unwrap();
    assert_eq!(session.value(Param::ClipGain(right)), Some(-12.));
}

#[test]
fn trim_can_restore_source_but_cannot_reverse_or_extend_beyond_it() {
    let (mut session, a, track) = audio(10);
    commit(
        &mut session,
        move_to(whole(&[a]), track, 3),
        ClipAction::Move,
    );
    commit(&mut session, trim(a, Edge::Start, 5), ClipAction::Trim);
    commit(&mut session, trim(a, Edge::End, 11), ClipAction::Trim);
    assert_clip(&session, a, 5..11, 2..8, 0.);
    let unchanged = atomic_state(&session);
    for (edge, at) in [
        (Edge::Start, 2),
        (Edge::Start, 11),
        (Edge::Start, 12),
        (Edge::End, 4),
        (Edge::End, 5),
        (Edge::End, 14),
    ] {
        let cmd = command(&session, trim(a, edge, at));
        assert_eq!(session.execute(cmd), Err(EditError::ClipBounds));
        assert_eq!(atomic_state(&session), unchanged);
    }
    commit(&mut session, trim(a, Edge::Start, 3), ClipAction::Trim);
    commit(&mut session, trim(a, Edge::End, 13), ClipAction::Trim);
    assert_clip(&session, a, 3..13, 0..10, 0.);
    assert_eq!(session.end_time(), at(13));
}

#[test]
fn paste_through_the_middle_keeps_both_ends_and_reports_the_replacement() {
    let (mut session, a, track) = audio(10);
    add(&mut session, vec![wav("B.wav", 2)], at(2), NEW_TRACK);
    let b = session.clips()[1].id();
    let source_b = Arc::clone(session.clip(b).unwrap());
    let source_a = media(session.clip(a).unwrap());
    session
        .execute(Command::Set(Param::ClipGain(a), -6.))
        .unwrap();
    let content = Arc::new(session.copy_clips(&whole(&[b])).unwrap());
    let operation = Operation::Paste {
        content,
        at: at(2),
        track,
    };
    let edit = ClipEdit::new(&session, operation.clone());
    let preview = session.preview_clips(&edit).unwrap();
    assert_eq!(preview.destinations(), &[(track, at(2)..at(4))]);
    assert_eq!(preview.replaced(), &[(track, at(2)..at(4))]);
    assert_eq!(preview.replacement_count(), 1);

    let delta = commit(&mut session, operation, ClipAction::Paste);
    let &[pasted] = delta.result_ids() else {
        panic!("expected pasted clip")
    };
    let tail = clip_at(&session, track, 4);
    assert!(delta.input_ids().is_empty());
    assert_eq!(
        delta
            .before()
            .iter()
            .map(|(clip, gain)| (clip.id(), *gain))
            .collect::<Vec<_>>(),
        [(a, -6.)]
    );
    assert_eq!(
        delta
            .after()
            .iter()
            .map(|(clip, gain)| (clip.id(), *gain))
            .collect::<Vec<_>>(),
        [(a, -6.), (pasted, 0.), (tail, -6.)]
    );
    assert_eq!(
        lane(&session, track),
        [at(0)..at(2), at(2)..at(4), at(4)..at(10)]
    );
    assert_clip(&session, a, 0..2, 0..2, -6.);
    assert_clip(&session, pasted, 2..4, 0..2, 0.);
    assert_clip(&session, tail, 4..10, 4..10, -6.);
    assert_eq!(media(session.clip(tail).unwrap()), source_a);
    assert_eq!(media(session.clip(pasted).unwrap()), media(&source_b));
    assert!(Arc::ptr_eq(session.clip(b).unwrap(), &source_b));
}

#[test]
fn moving_across_edges_keeps_only_uncovered_audio_and_adjacent_is_not_overlap() {
    for (destination, duration, survivor, overwritten) in [
        (1, 3, Some((4..8, 1..5)), Some(3..4)),
        (7, 3, Some((3..7, 0..4)), Some(7..8)),
        (2, 8, None, Some(3..8)),
        (1, 2, Some((3..8, 0..5)), None),
        (8, 2, Some((3..8, 0..5)), None),
    ] {
        let (mut session, a, track) = audio(5);
        commit(
            &mut session,
            move_to(whole(&[a]), track, 3),
            ClipAction::Move,
        );
        add(&mut session, vec![wav("B.wav", duration)], at(0), NEW_TRACK);
        let b = session.clips()[1].id();
        let operation = move_to(whole(&[b]), track, destination);
        let preview = session
            .preview_clips(&ClipEdit::new(&session, operation.clone()))
            .unwrap();
        let expected: Vec<_> = overwritten
            .into_iter()
            .map(|span| (track, at(span.start)..at(span.end)))
            .collect();
        assert_eq!(preview.replaced(), expected);
        let delta = commit(&mut session, operation, ClipAction::Move);
        assert_eq!(delta.result_ids(), &[b]);
        assert_eq!(delta.replacement_count(), expected.len());
        assert_clip(
            &session,
            b,
            destination..destination + duration,
            0..duration,
            0.,
        );
        if let Some((time, source)) = survivor {
            assert_clip(&session, a, time, source, 0.);
            assert_eq!(session.clip(a).unwrap().name(), "A");
        } else {
            assert!(session.clip(a).is_none());
            assert_eq!(session.value(Param::ClipGain(a)), None);
        }
    }
}

#[test]
fn several_destination_masks_cut_one_clip_and_count_it_once() {
    let (mut session, a, track) = audio(10);
    add(&mut session, vec![wav("B.wav", 2)], at(2), NEW_TRACK);
    let source_track = session.channels()[1].id();
    add(
        &mut session,
        vec![wav("C.wav", 2)],
        at(6),
        Placement::Sequence {
            target: Some(source_track),
        },
    );
    let (b, c) = (session.clips()[1].id(), session.clips()[2].id());
    let operation = move_to(whole(&[c, b]), track, 2);
    let preview = session
        .preview_clips(&ClipEdit::new(&session, operation.clone()))
        .unwrap();
    assert_eq!(
        preview.replaced(),
        &[(track, at(2)..at(4)), (track, at(6)..at(8))]
    );
    assert_eq!(preview.replacement_count(), 1);
    let delta = commit(&mut session, operation, ClipAction::Move);
    assert_eq!(delta.result_ids(), &[b, c]);
    assert_clip(&session, a, 0..2, 0..2, 0.);
    let first_tail = clip_at(&session, track, 4);
    let second_tail = clip_at(&session, track, 8);
    assert_clip(&session, first_tail, 4..6, 4..6, 0.);
    assert_clip(&session, second_tail, 8..10, 8..10, 0.);
    assert!(first_tail < second_tail);
    assert_eq!(
        lane(&session, track),
        [
            at(0)..at(2),
            at(2)..at(4),
            at(4)..at(6),
            at(6)..at(8),
            at(8)..at(10)
        ]
    );
    assert!(lane(&session, source_track).is_empty());
}

#[test]
fn extending_a_trim_replaces_only_newly_occupied_audio_and_reserves_removed_names() {
    let (mut session, a, track) = audio(10);
    commit(&mut session, trim(a, Edge::Start, 4), ClipAction::Trim);
    add(
        &mut session,
        vec![wav("A.wav", 1)],
        at(3),
        Placement::Sequence {
            target: Some(track),
        },
    );
    add(
        &mut session,
        vec![wav("left.wav", 2)],
        at(1),
        Placement::Sequence {
            target: Some(track),
        },
    );
    let (covered, left) = (session.clips()[1].id(), session.clips()[2].id());
    assert_eq!(session.clip(covered).unwrap().name(), "A (2)");
    let operation = trim(a, Edge::Start, 2);
    let preview = session
        .preview_clips(&ClipEdit::new(&session, operation.clone()))
        .unwrap();
    assert_eq!(
        preview.replaced(),
        &[(track, at(2)..at(3)), (track, at(3)..at(4))]
    );
    let delta = commit(&mut session, operation, ClipAction::Trim);
    assert_eq!(delta.replacement_count(), 2);
    assert_clip(&session, left, 1..2, 0..1, 0.);
    assert_clip(&session, a, 2..10, 2..10, 0.);
    assert!(session.clip(covered).is_none());

    // An object removed by this very command must not lend its name to a new clip.
    session.execute(Command::Undo).unwrap();
    let operation = Operation::Paste {
        content: Arc::new(session.copy_clips(&whole(&[a])).unwrap()),
        at: at(3),
        track,
    };
    let delta = commit(&mut session, operation, ClipAction::Paste);
    assert!(session.clip(covered).is_none());
    assert_eq!(session.clip(delta.result_ids()[0]).unwrap().name(), "A (3)");
}

#[test]
fn partial_move_inspects_only_surviving_audio_and_keeps_original_id_at_origin() {
    let (mut session, a, track) = audio(10);
    let selection = range(&[track], 2, 5);
    let unchanged = atomic_state(&session);
    let stay = ClipEdit::new(&session, move_to(selection.clone(), track, 2));
    assert!(session.preview_clips(&stay).unwrap().is_empty());
    session.execute(Command::EditClips(stay)).unwrap();
    assert_eq!(atomic_state(&session), unchanged);

    let operation = move_to(selection, track, 3);
    let preview = session
        .preview_clips(&ClipEdit::new(&session, operation.clone()))
        .unwrap();
    assert_eq!(preview.replaced(), &[(track, at(5)..at(6))]);
    let delta = commit(&mut session, operation, ClipAction::Move);
    assert_eq!(delta.input_ids(), &[a]);
    assert_eq!(delta.result_range(), Some(&range(&[track], 3, 6)));
    let &[moved] = delta.result_ids() else {
        panic!("expected moved part")
    };
    let tail = clip_at(&session, track, 6);
    assert!(a < moved && moved < tail);
    assert_clip(&session, a, 0..2, 0..2, 0.);
    assert_clip(&session, moved, 3..6, 2..5, 0.);
    assert_clip(&session, tail, 6..10, 6..10, 0.);
    assert_eq!(
        lane(&session, track),
        [at(0)..at(2), at(3)..at(6), at(6)..at(10)]
    );

    // If every remnant is covered, the moved part inherits the original ID.
    let (mut short, kept, row) = audio(4);
    let delta = commit(
        &mut short,
        move_to(range(&[row], 0, 2), row, 2),
        ClipAction::Move,
    );
    assert_eq!(delta.result_ids(), &[kept]);
    assert_clip(&short, kept, 2..4, 0..2, 0.);
}

#[test]
fn moving_a_range_to_adjacent_rows_does_not_replace_its_own_departing_fragments() {
    let mut session = Session::empty();
    add(
        &mut session,
        vec![wav("A.wav", 6), wav("B.wav", 6), wav("C.wav", 6)],
        at(0),
        Placement::SeparateTracks,
    );
    let tracks: Vec<_> = session.channels()[..3].iter().map(Channel::id).collect();
    let (a, b, c) = (
        session.clips()[0].id(),
        session.clips()[1].id(),
        session.clips()[2].id(),
    );
    let operation = move_to(range(&tracks[..2], 1, 4), tracks[1], 2);
    let preview = session
        .preview_clips(&ClipEdit::new(&session, operation.clone()))
        .unwrap();
    assert_eq!(
        preview.replaced(),
        &[(tracks[1], at(4)..at(5)), (tracks[2], at(2)..at(5))]
    );
    assert_eq!(preview.replacement_count(), 2);
    let delta = commit(&mut session, operation, ClipAction::Move);
    assert_eq!(delta.input_ids(), &[a, b]);
    assert_eq!(delta.result_range(), Some(&range(&tracks[1..], 2, 5)));
    assert_eq!(lane(&session, tracks[0]), [at(0)..at(1), at(4)..at(6)]);
    assert_eq!(
        lane(&session, tracks[1]),
        [at(0)..at(1), at(2)..at(5), at(5)..at(6)]
    );
    assert_eq!(
        lane(&session, tracks[2]),
        [at(0)..at(2), at(2)..at(5), at(5)..at(6)]
    );
    assert_clip(&session, a, 0..1, 0..1, 0.);
    assert_clip(&session, b, 0..1, 0..1, 0.);
    assert_clip(&session, c, 0..2, 0..2, 0.);
    for (result, input) in delta.result_ids().iter().zip([a, b]) {
        assert_clip(&session, *result, 2..5, 1..4, 0.);
        assert_eq!(
            media(session.clip(*result).unwrap()),
            media(session.clip(input).unwrap())
        );
    }
}

fn sparse_rows() -> (Session, [ChannelId; 3], [ClipId; 2]) {
    let mut session = Session::empty();
    add(
        &mut session,
        vec![wav("A.wav", 2), wav("seed.wav", 1)],
        at(1),
        Placement::SeparateTracks,
    );
    add(
        &mut session,
        vec![source("C.wav", 44_100, 132_300)],
        at(2),
        NEW_TRACK,
    );
    let tracks = std::array::from_fn(|index| session.channels()[index].id());
    let [a, seed, c] = std::array::from_fn(|index| session.clips()[index].id());
    commit(
        &mut session,
        Operation::Delete(whole(&[seed])),
        ClipAction::Delete,
    );
    (session, tracks, [a, c])
}

#[test]
fn clipboard_range_replaces_a_rectangle_but_clip_set_preserves_destination_gaps() {
    let (mut session, rows, ids) = sparse_rows();
    for (index, track) in rows.into_iter().enumerate() {
        add(
            &mut session,
            vec![wav(&format!("destination-{index}.wav"), 5)],
            at(10),
            Placement::Sequence {
                target: Some(track),
            },
        );
    }
    let before = project(&session);
    let unchanged = atomic_state(&session);
    let rectangle = Arc::new(session.copy_clips(&range(&rows, 0, 4)).unwrap());
    let clips = Arc::new(session.copy_clips(&whole(&[ids[1], ids[0]])).unwrap());
    assert_eq!(atomic_state(&session), unchanged);
    assert!(rectangle.can_paste(&session, rows[0]));
    assert!(!rectangle.can_paste(&session, rows[1]));

    let delta = commit(
        &mut session,
        Operation::Paste {
            content: rectangle,
            at: at(10),
            track: rows[0],
        },
        ClipAction::Paste,
    );
    assert_eq!(delta.replacement_count(), 3);
    assert_eq!(delta.result_range(), Some(&range(&rows, 10, 14)));
    assert_eq!(
        lane(&session, rows[0]),
        [at(1)..at(3), at(11)..at(13), at(14)..at(15)]
    );
    assert_eq!(lane(&session, rows[1]), [at(14)..at(15)]);
    assert_eq!(
        lane(&session, rows[2]),
        [at(2)..at(5), at(12)..at(14), at(14)..at(15)]
    );
    assert_clip(&session, clip_at(&session, rows[2], 12), 12..14, 0..2, 0.);
    assert_clip(&session, clip_at(&session, rows[1], 14), 14..15, 4..5, 0.);
    session.execute(Command::Undo).unwrap();
    assert_eq!(project(&session), before);

    let delta = commit(
        &mut session,
        Operation::Paste {
            content: clips,
            at: at(10),
            track: rows[0],
        },
        ClipAction::Paste,
    );
    assert_eq!(delta.replacement_count(), 2);
    assert_eq!(delta.result_range(), None);
    assert_eq!(
        lane(&session, rows[0]),
        [at(1)..at(3), at(10)..at(12), at(12)..at(15)]
    );
    assert_eq!(lane(&session, rows[1]), [at(10)..at(15)]);
    assert_eq!(
        lane(&session, rows[2]),
        [at(2)..at(5), at(10)..at(11), at(11)..at(14), at(14)..at(15)]
    );
    assert_clip(&session, clip_at(&session, rows[2], 11), 11..14, 0..3, 0.);
}

#[test]
fn duplicating_a_range_twice_uses_its_width_and_deleting_one_leaves_its_outside_tail() {
    let (mut session, rows, ids) = sparse_rows();
    let selection = range(&rows, 0, 4);
    let delta = commit(
        &mut session,
        Operation::Delete(selection.clone()),
        ClipAction::Delete,
    );
    assert_eq!(delta.input_ids(), &ids);
    assert!(delta.result_ids().is_empty());
    assert!(delta.result_range().is_none());
    assert!(lane(&session, rows[0]).is_empty());
    assert!(lane(&session, rows[1]).is_empty());
    assert_eq!(lane(&session, rows[2]), [at(4)..at(5)]);
    assert_clip(&session, ids[1], 4..5, 2..3, 0.);
    session.execute(Command::Undo).unwrap();

    let first = commit(
        &mut session,
        Operation::Duplicate(selection),
        ClipAction::Duplicate,
    );
    assert_eq!(first.input_ids(), &ids);
    assert_eq!(first.result_range(), Some(&range(&rows, 4, 8)));
    let next = commit(
        &mut session,
        Operation::Duplicate(first.result_range().unwrap().clone()),
        ClipAction::Duplicate,
    );
    assert_eq!(next.input_ids(), first.result_ids());
    assert_eq!(next.result_range(), Some(&range(&rows, 8, 12)));
    assert_eq!(
        lane(&session, rows[0]),
        [at(1)..at(3), at(5)..at(7), at(9)..at(11)]
    );
    assert!(lane(&session, rows[1]).is_empty());
    assert_eq!(
        lane(&session, rows[2]),
        [at(2)..at(4), at(6)..at(8), at(10)..at(12)]
    );
    assert_clip(&session, clip_at(&session, rows[2], 10), 10..12, 0..2, 0.);
    assert!(
        next.result_ids()
            .iter()
            .all(|id| !first.result_ids().contains(id) && !ids.contains(id))
    );
}

#[test]
fn split_range_returns_only_the_inside_pieces_and_does_not_split_aligned_clips_again() {
    let (mut session, a, track) = audio(5);
    add(
        &mut session,
        vec![wav("already-aligned.wav", 2)],
        at(1),
        NEW_TRACK,
    );
    let aligned = Arc::clone(&session.clips()[1]);
    let operation = Operation::SplitRange {
        tracks: vec![track, aligned.channel()],
        time: at(1)..at(3),
    };
    let delta = commit(&mut session, operation.clone(), ClipAction::SplitRange);
    let mid = clip_at(&session, track, 1);
    let tail = clip_at(&session, track, 3);
    assert_eq!(delta.result_ids(), &[mid, aligned.id()]);
    assert_clip(&session, a, 0..1, 0..1, 0.);
    assert_clip(&session, mid, 1..3, 1..3, 0.);
    assert_clip(&session, tail, 3..5, 3..5, 0.);
    assert_eq!(session.end_time(), at(5));
    assert!(Arc::ptr_eq(session.clip(aligned.id()).unwrap(), &aligned));
    let unchanged = atomic_state(&session);
    let edit = ClipEdit::new(&session, operation);
    assert!(session.preview_clips(&edit).unwrap().is_empty());
    session.execute(Command::EditClips(edit)).unwrap();
    assert_eq!(atomic_state(&session), unchanged);
}

#[test]
fn clipboard_copy_is_read_only_and_validates_the_entire_selection() {
    let (session, rows, ids) = sparse_rows();
    let unchanged = atomic_state(&session);
    let missing = ChannelId::Track(99);
    let absent = ClipId::Project(99);
    for (selection, expected) in [
        (whole(&[]), EditError::EmptySelection),
        (whole(&[ids[0], ids[0]]), EditError::Invalid),
        (whole(&[ids[0], absent]), EditError::Invalid),
        (range(&rows, 5, 7), EditError::EmptySelection),
        (range(&rows[1..2], 1, 3), EditError::EmptySelection),
        (range(&[ChannelId::Master], 1, 3), EditError::TrackBounds),
        (range(&[missing], 1, 3), EditError::TrackBounds),
        (range(&[rows[0], rows[2]], 1, 3), EditError::TrackBounds),
        (range(&[rows[1], rows[0]], 1, 3), EditError::TrackBounds),
        (range(&[rows[0], rows[0]], 1, 3), EditError::Invalid),
        (range(&rows, 2, 2), EditError::ClipBounds),
        (range(&rows, 3, 2), EditError::ClipBounds),
        (range(&[], 1, 3), EditError::TrackBounds),
    ] {
        assert!(
            matches!(session.copy_clips(&selection), Err(error) if error == expected),
            "{selection:?}: expected {expected:?}"
        );
        assert_eq!(atomic_state(&session), unchanged);
    }
    let content = session.copy_clips(&range(&rows, 0, 4)).unwrap();
    assert_eq!(atomic_state(&session), unchanged);
    assert!(content.can_paste(&session, rows[0]));
    for target in [rows[1], missing, ChannelId::Master] {
        assert!(!content.can_paste(&session, target));
    }
    assert!(matches!(
        Session::demo().copy_clips(&whole(&ids)),
        Err(EditError::Unavailable)
    ));
}

#[test]
fn clipboard_keeps_empty_outer_rows_in_the_paste_anchor_and_height() {
    let (mut session, rows, ids) = sparse_rows();
    let leading_silence = Arc::new(session.copy_clips(&range(&rows, 3, 4)).unwrap());
    let trailing_silence = session.copy_clips(&range(&rows, 1, 2)).unwrap();
    assert!(trailing_silence.can_paste(&session, rows[0]));
    assert!(!trailing_silence.can_paste(&session, rows[1]));
    for (index, track) in rows.into_iter().enumerate() {
        add(
            &mut session,
            vec![wav(&format!("existing-{index}.wav"), 2)],
            at(10),
            Placement::Sequence {
                target: Some(track),
            },
        );
    }
    let delta = commit(
        &mut session,
        Operation::Paste {
            content: leading_silence,
            at: at(10),
            track: rows[0],
        },
        ClipAction::Paste,
    );
    assert_eq!(delta.replacement_count(), 3);
    assert_eq!(delta.result_range(), Some(&range(&rows, 10, 11)));
    let &[pasted] = delta.result_ids() else {
        panic!("expected only the bottom row's audio")
    };
    assert_eq!(session.clip(pasted).unwrap().channel(), rows[2]);
    assert_eq!(
        media(session.clip(pasted).unwrap()),
        media(session.clip(ids[1]).unwrap())
    );
    assert_clip(&session, pasted, 10..11, 1..2, 0.);
    assert_eq!(lane(&session, rows[0]), [at(1)..at(3), at(11)..at(12)]);
    assert_eq!(lane(&session, rows[1]), [at(11)..at(12)]);
}

#[test]
fn clipboard_uses_snapshot_gain_and_original_media_identity_across_delete_and_undo() {
    let (mut session, _anchor, track) = audio(1);
    let take = wav("B.wav", 4);
    add(&mut session, vec![take.clone()], at(2), NEW_TRACK);
    let b = session.clips()[1].id();
    let source_media = media(session.clip(b).unwrap());
    session
        .execute(Command::Set(Param::ClipGain(b), -6.))
        .unwrap();
    let content = Arc::new(
        session
            .copy_clips(&range(&[session.channels()[1].id()], 3, 5))
            .unwrap(),
    );
    session
        .execute(Command::Set(Param::ClipGain(b), -12.))
        .unwrap();
    commit(
        &mut session,
        Operation::Delete(whole(&[b])),
        ClipAction::Delete,
    );
    let paste = || Operation::Paste {
        content: Arc::clone(&content),
        at: at(4),
        track,
    };
    let delta = commit(&mut session, paste(), ClipAction::Paste);
    let pasted = delta.result_ids()[0];
    assert_clip(&session, pasted, 4..6, 1..3, -6.);
    assert_eq!(media(session.clip(pasted).unwrap()), source_media);

    for _ in 0..5 {
        session.execute(Command::Undo).unwrap();
    }
    assert!(session.channel(track).is_some());
    assert!(session.media(source_media).is_none());
    assert!(!content.can_paste(&session, track));
    let unchanged = atomic_state(&session);
    let edit = ClipEdit::new(&session, paste());
    assert!(matches!(
        session.preview_clips(&edit),
        Err(EditError::ClipboardUnavailable)
    ));
    assert_eq!(
        session.execute(Command::EditClips(edit)),
        Err(EditError::ClipboardUnavailable)
    );
    assert_eq!(atomic_state(&session), unchanged);
    session.execute(Command::Redo).unwrap();
    assert!(session.media(source_media).is_some());
    assert!(content.can_paste(&session, track));
    assert!(
        session
            .preview_clips(&ClipEdit::new(&session, paste()))
            .is_ok()
    );

    session.execute(Command::Undo).unwrap();
    add(&mut session, vec![take], at(2), NEW_TRACK);
    assert!(session.media(source_media).is_none());
    assert!(!content.can_paste(&session, track));
    let mut other = audio(1).0;
    add(&mut other, vec![wav("B.wav", 4)], at(2), NEW_TRACK);
    assert!(other.media(source_media).is_some());
    assert!(!content.can_paste(&other, track));
    let cmd = command(&other, paste());
    assert_eq!(other.execute(cmd), Err(EditError::ClipboardUnavailable));
}

#[test]
fn rejected_edits_and_stale_previews_leave_redo_and_next_identifiers_intact() {
    let (mut session, a, track) = audio(10);
    add(&mut session, vec![wav("B.wav", 2)], at(0), NEW_TRACK);
    let b = session.clips()[1].id();
    let row_b = session.channels()[1].id();
    let selected = range(&[track, row_b], 0, 2);
    let content = Arc::new(session.copy_clips(&selected).unwrap());
    let stale = ClipEdit::new(&session, split(&[a], 2));
    let basis = session.edit_basis();
    assert_eq!(
        basis.preview(&session, &stale).unwrap().destinations(),
        session.preview_clips(&stale).unwrap().destinations()
    );
    session
        .execute(Command::Set(Param::ClipGain(a), -6.))
        .unwrap();
    session.execute(Command::Undo).unwrap();
    let unchanged = atomic_state(&session);
    let fresh = ClipEdit::new(&session, split(&[a], 2));
    assert!(matches!(
        basis.preview(&session, &fresh),
        Err(EditError::StaleClipEdit)
    ));
    let foreign = ClipEdit::new(&Session::empty(), split(&[a], 2));
    for (edit, expected) in [
        (stale, EditError::StaleClipEdit),
        (foreign, EditError::StaleClipEdit),
        (
            ClipEdit::new(&session, split(&[a, ClipId::Project(99)], 2)),
            EditError::Invalid,
        ),
        (
            ClipEdit::new(&session, Operation::Delete(whole(&[a, a]))),
            EditError::Invalid,
        ),
        (
            ClipEdit::new(&session, Operation::Delete(range(&[row_b], 9, 10))),
            EditError::EmptySelection,
        ),
        (
            ClipEdit::new(&session, Operation::Duplicate(range(&[row_b], 9, 10))),
            EditError::EmptySelection,
        ),
        (
            ClipEdit::new(&session, move_to(range(&[track], 10, 12), row_b, 0)),
            EditError::EmptySelection,
        ),
        (
            ClipEdit::new(&session, move_to(whole(&[a]), ChannelId::Master, 2)),
            EditError::TrackBounds,
        ),
        (
            ClipEdit::new(&session, move_to(whole(&[a]), ChannelId::Track(99), 2)),
            EditError::TrackBounds,
        ),
        (
            ClipEdit::new(&session, move_to(selected, row_b, 3)),
            EditError::TrackBounds,
        ),
        (
            ClipEdit::new(
                &session,
                Operation::Paste {
                    content,
                    at: at(3),
                    track: row_b,
                },
            ),
            EditError::TrackBounds,
        ),
        (
            ClipEdit::new(
                &session,
                Operation::Move {
                    selection: whole(&[a]),
                    at: Time::from_ticks(u64::MAX),
                    track,
                },
            ),
            EditError::ClipBounds,
        ),
    ] {
        assert!(
            matches!(session.preview_clips(&edit), Err(error) if error == expected),
            "{edit:?}: expected {expected:?}"
        );
        assert_eq!(session.execute(Command::EditClips(edit)), Err(expected));
        assert_eq!(atomic_state(&session), unchanged);
    }
    let valid = commit(&mut session, split(&[a], 2), ClipAction::Split);
    assert_eq!(valid.result_ids(), &[ClipId::Project(2)]);
    assert!(session.clip(b).is_some());
    assert_eq!(session.execute(Command::Redo), Err(EditError::Unavailable));
    let mut demo = Session::demo();
    let edit = ClipEdit::new(&demo, Operation::Delete(whole(&[a])));
    assert!(matches!(
        demo.preview_clips(&edit),
        Err(EditError::Unavailable)
    ));
    assert_eq!(
        demo.execute(Command::EditClips(edit)),
        Err(EditError::Unavailable)
    );
    assert_eq!(versions(&demo), (0, 0));
}

#[test]
fn exhausted_clip_id_and_revision_cannot_commit_or_consume_history() {
    let (mut session, a, track) = audio(4);
    session
        .execute(Command::Set(Param::ClipGain(a), -6.))
        .unwrap();
    session.execute(Command::Undo).unwrap();
    session.next_clip = u64::MAX;
    let unchanged = atomic_state(&session);
    let cmd = command(&session, split(&[a], 2));
    assert_eq!(session.execute(cmd), Err(EditError::Exhausted));
    assert_eq!(atomic_state(&session), unchanged);
    commit(
        &mut session,
        move_to(whole(&[a]), track, 1),
        ClipAction::Move,
    );

    session.execute(Command::Undo).unwrap();
    session.revision = u64::MAX;
    let unchanged = atomic_state(&session);
    for cmd in [
        command(&session, trim(a, Edge::End, 3)),
        Command::Undo,
        Command::Redo,
    ] {
        assert_eq!(session.execute(cmd), Err(EditError::Exhausted));
        assert_eq!(atomic_state(&session), unchanged);
    }
}

#[test]
fn history_replays_import_gain_split_range_move_and_last_clip_deletion_in_id_order() {
    let mut session = Session::empty();
    let empty = project(&session);
    add(&mut session, vec![wav("A.wav", 10)], at(0), NEW_TRACK);
    let imported = project(&session);
    let a = session.clips()[0].id();
    let track = session.channels()[0].id();
    session
        .execute(Command::Set(Param::ClipGain(a), -6.))
        .unwrap();
    let gained = project(&session);
    commit(&mut session, split(&[a], 4), ClipAction::Split);
    let split_state = project(&session);
    let delta = commit(
        &mut session,
        move_to(range(&[track], 1, 3), track, 4),
        ClipAction::Move,
    );
    assert_eq!(delta.replacement_count(), 1);
    let moved = project(&session);
    let ids: Vec<_> = moved.clips.iter().map(|clip| clip.id).collect();
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    let delta = commit(
        &mut session,
        Operation::Delete(whole(&ids)),
        ClipAction::Delete,
    );
    assert_eq!(delta.input_ids().len(), ids.len());
    assert!(ids.iter().all(|id| delta.input_ids().contains(id)));
    assert!(delta.result_ids().is_empty());
    let deleted = project(&session);
    assert!(deleted.clips.is_empty());
    assert_eq!(deleted.tracks, imported.tracks);
    assert_eq!(deleted.media, imported.media);
    assert_eq!(deleted.end, Time::ZERO);
    assert!(deleted.dirty);
    for id in &ids {
        assert_eq!(session.value(Param::ClipGain(*id)), None);
    }

    let states = [empty, imported, gained, split_state, moved, deleted];
    for (index, state) in states[..5].iter().enumerate().rev() {
        let (revision, structure) = versions(&session);
        session.execute(Command::Undo).unwrap();
        assert_eq!(
            versions(&session),
            (revision + 1, structure + u64::from(index != 1))
        );
        assert_eq!(&project(&session), state);
    }
    for (index, state) in states[1..].iter().enumerate() {
        let (revision, structure) = versions(&session);
        session.execute(Command::Redo).unwrap();
        assert_eq!(
            versions(&session),
            (revision + 1, structure + u64::from(index != 1))
        );
        assert_eq!(&project(&session), state);
    }
    session.execute(Command::Undo).unwrap();
    session.execute(Command::Undo).unwrap();
    let next = commit(
        &mut session,
        Operation::Duplicate(whole(&[a])),
        ClipAction::Duplicate,
    );
    assert!(next.result_ids()[0] > *ids.last().unwrap());
    assert!(session.history().future().is_empty());
}

#[test]
fn splitting_mixed_rates_on_the_same_tick_preserves_even_sub_frame_fragments() {
    let mut session = Session::empty();
    let start = Time::from_ticks(319);
    add(
        &mut session,
        vec![source("44k.wav", 44_100, 44_100), wav("48k.wav", 1)],
        start,
        Placement::SeparateTracks,
    );
    let ids: Vec<_> = session.clips().iter().map(|clip| clip.id()).collect();
    let point = Time::from_ticks(start.ticks() + 1);
    let delta = commit(
        &mut session,
        Operation::Split {
            clips: ids.clone(),
            at: point,
        },
        ClipAction::Split,
    );
    for (left, right) in ids.into_iter().zip(delta.result_ids()) {
        let left = session.clip(left).unwrap();
        let right = session.clip(*right).unwrap();
        assert_eq!(left.time_range(), Some(start..point));
        assert_eq!(right.time_range().unwrap().start, point);
        assert_eq!(
            left.source_time_range(),
            Some(Time::ZERO..Time::from_ticks(1))
        );
        assert_eq!(right.source_time_range(), Some(Time::from_ticks(1)..at(1)));
        assert_eq!(left.source_frames(), Some(0..1));
        assert_eq!(right.source_frames().unwrap().start, 0);
    }
}
