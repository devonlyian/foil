use crate::session::fixtures::{NEW_TRACK, add, at, batch, media, source};

use super::*;
use crate::session::timing::{AudioTempo, FileTiming, TimingChange, TimingEdit};
use crate::time::TempoRate;

fn wav(path: &str) -> SourceInfo {
    source(path, 48_000, 48_000)
}

#[test]
fn empty_session_only_has_master_and_rejects_edits_to_unknown_objects() {
    let mut session = Session::empty();
    assert_eq!(
        session
            .channels()
            .iter()
            .map(Channel::id)
            .collect::<Vec<_>>(),
        [ChannelId::Master]
    );
    assert_eq!(session.end_time(), Time::ZERO);
    assert_eq!(session.tempo().initial_rate().bpm(), 120.);
    assert!(!session.dirty());
    let missing = ChannelId::Track(42);
    assert!(session.channel(missing).is_none());
    assert!(session.clip(ClipId::Project(42)).is_none());
    assert!(session.value(Param::Gain(missing)).is_none());
    session.set_checked(ChangeId::VocalEq, true);
    session.set_preview(true);
    assert!(session.review(0.).is_none());
    for command in [Command::ApplySelected, Command::Discard] {
        assert_eq!(session.execute(command), Err(EditError::Unavailable));
    }
    for command in [
        Command::Set(Param::Gain(missing), 0.),
        Command::Set(Param::Gain(ChannelId::Master), f32::NAN),
        Command::Set(Param::ClipGain(ClipId::Project(42)), 0.),
        Command::Set(Param::Send(ChannelId::Master, missing), -12.),
        Command::Mute(missing),
        Command::Solo(missing),
        Command::Bypass(missing, DeviceId::Eq),
        Command::Bypass(ChannelId::Master, DeviceId::Eq),
    ] {
        assert_eq!(session.execute(command), Err(EditError::Invalid));
    }
    session
        .execute(Command::Set(Param::Gain(ChannelId::Master), 0.))
        .unwrap();
    assert_eq!(session.revision(), 0);
    assert!(session.history().past().is_empty());
    assert_eq!(session.automation(ChangeId::VocalEq), None);
    let mut demo = Session::demo();
    assert_eq!(
        demo.execute(batch(&demo, vec![wav("take.wav")], Time::ZERO, NEW_TRACK)),
        Err(EditError::Unavailable)
    );
}

#[test]
fn aligned_files_have_unique_names_and_shared_media_but_independent_clip_gain() {
    let mut session = Session::empty();
    let first = wav("one/밤의 편지.wav");
    let other = wav("two/밤의 편지.wav");
    let occupied_suffix = wav("one/밤의 편지 (2).wav");
    add(
        &mut session,
        vec![first.clone(), occupied_suffix, other, first],
        at(2),
        Placement::SeparateTracks,
    );
    let expected = [
        "밤의 편지",
        "밤의 편지 (2)",
        "밤의 편지 (3)",
        "밤의 편지 (4)",
    ];
    assert_eq!(
        session
            .channels()
            .iter()
            .map(Channel::name)
            .collect::<Vec<_>>(),
        [&expected[..], &["Master"]].concat()
    );
    assert_eq!(
        session
            .clips()
            .iter()
            .map(|clip| clip.name())
            .collect::<Vec<_>>(),
        expected
    );
    let ids: HashSet<_> = session.clips().iter().map(|clip| clip.channel()).collect();
    assert_eq!(ids.len(), 4);
    let clips = session.clips();
    assert_eq!(media(&clips[0]), media(&clips[3]));
    assert_ne!(media(&clips[0]), media(&clips[2]));
    for clip in clips {
        assert_eq!(clip.time_range(), Some(at(2)..at(3)));
        assert_eq!(session.value(Param::Gain(clip.channel())), Some(0.));
        assert_eq!(session.value(Param::Pan(clip.channel())), Some(0.));
        assert!(!session.solo(clip.channel()) && !session.muted(clip.channel()));
    }
    let (a, b) = (clips[0].param(), clips[3].param());
    session.execute(Command::Set(a, -6.)).unwrap();
    assert_eq!(session.value(a), Some(-6.));
    assert_eq!(session.value(b), Some(0.));
    assert_eq!(session.structure_revision(), 1);
}

#[test]
fn mixed_rate_sequences_are_adjacent_and_can_extend_existing_tracks() {
    let mut session = Session::empty();
    let first = source("44k.wav", 44_100, 44_100);
    add(
        &mut session,
        vec![first.clone(), source("48k.wav", 48_000, 96_000)],
        at(2),
        NEW_TRACK,
    );
    let [a, b] = session.clips() else {
        panic!("expected two clips")
    };
    let id = a.channel();
    assert_eq!(b.channel(), id);
    assert_eq!(a.beat_range(session.tempo()), 4.0..6.0);
    assert_eq!(a.source_frames(), Some(0..44_100));
    let (a_span, b_span) = (a.time_range().unwrap(), b.time_range().unwrap());
    assert_eq!(a_span, at(2)..at(3));
    assert_eq!(b_span, at(3)..at(5));
    for rate_hz in [44_100, 48_000] {
        assert_eq!(a_span.end.frame_at(rate_hz), b_span.start.frame_at(rate_hz));
    }
    let first_id = media(a);
    let lane = Placement::Sequence { target: Some(id) };
    add(&mut session, vec![first.clone()], at(1), lane);
    add(&mut session, vec![first], at(5), lane);
    assert_eq!(session.channels().len(), 2);
    assert_eq!(session.end_time(), at(6));
    assert_eq!(media(session.clips().last().unwrap()), first_id);
    session.execute(Command::Undo).unwrap();
    assert_eq!(
        session.media(first_id).unwrap().fingerprint().rate_hz(),
        44_100
    );
    assert_eq!(session.end_time(), at(5));
    assert_eq!(session.clips()[2].time_range(), Some(at(1)..at(2)));
}

fn layered(session: &Session, sources: Vec<SourceInfo>, at: Time, target: ChannelId) -> Command {
    let placement = Placement::Sequence {
        target: Some(target),
    };
    let (origin, revision) = (session.origin(), session.revision());
    Command::Import(ImportBatch::new(origin, revision, sources, at, placement).with_layers(true))
}

#[test]
fn tempo_map_layered_import_stacks_above_covered_audio_and_keeps_it() {
    let mut session = Session::empty();
    add(&mut session, vec![wav("below.wav")], at(1), NEW_TRACK);
    let below = Arc::clone(&session.clips()[0]);
    let target = below.channel();
    for start in [at(1), at(1), at(5)] {
        let command = layered(&session, vec![wav("top.wav")], start, target);
        session.execute(command).unwrap();
    }
    let layers: Vec<_> = session.clips().iter().map(|clip| clip.layer()).collect();
    assert_eq!(layers, [0, 1, 2, 0]);
    assert_eq!(session.clips()[0].time_range(), below.time_range());
}

#[test]
fn tempo_map_layered_import_refuses_more_voices_than_a_track_can_play() {
    let mut session = Session::empty();
    add(&mut session, vec![wav("first.wav")], Time::ZERO, NEW_TRACK);
    let target = session.clips()[0].channel();
    let change = TimingChange::PlayOverlaps(target, true);
    let edit = TimingEdit::new(&session, change).unwrap();
    session.execute(Command::Timing(Box::new(edit))).unwrap();
    for _ in 1..MAX_WAV_VOICES_PER_TRACK {
        let command = layered(&session, vec![wav("more.wav")], Time::ZERO, target);
        session.execute(command).unwrap();
    }
    let revision = session.revision();
    let command = layered(&session, vec![wav("over.wav")], Time::ZERO, target);
    assert_eq!(
        session.execute(command),
        Err(EditError::TooManyLayers(target))
    );
    assert_eq!(session.revision(), revision);
    assert_eq!(session.clips().len(), MAX_WAV_VOICES_PER_TRACK);
}

fn rate(bpm: f64) -> TempoRate {
    TempoRate::from_bpm(bpm).unwrap()
}

fn change(session: &mut Session, change: TimingChange) {
    let edit = TimingEdit::new(session, change).unwrap();
    session.execute(Command::Timing(Box::new(edit))).unwrap();
}

fn import_at_tempo(session: &mut Session, sources: &[SourceInfo], at: Time, to: Placement) {
    let tempos = vec![Some(rate(120.)); sources.len()];
    let (origin, revision) = (session.origin(), session.revision());
    let batch = ImportBatch::new(origin, revision, sources.to_vec(), at, to)
        .with_tempos(tempos)
        .unwrap();
    session.execute(Command::Import(batch)).unwrap();
}

#[test]
fn tempo_map_new_tracks_follow_or_stretch_and_sequences_start_at_the_heard_end() {
    let files = [wav("a.wav"), wav("b.wav")];
    for (stretch, mode, ranges) in [
        (false, AudioTempo::Follow, [at(0)..at(1), at(1)..at(2)]),
        (true, AudioTempo::Stretch, [at(0)..at(2), at(2)..at(4)]),
    ] {
        let mut session = Session::empty();
        session.execute(Command::SetTempo(60)).unwrap();
        change(&mut session, TimingChange::StretchNewTracks(stretch));
        import_at_tempo(&mut session, &files, Time::ZERO, NEW_TRACK);
        let target = session.clips()[0].channel();
        assert_eq!(session.channel(target).unwrap().tempo_mode(), mode);
        let heard: Vec<_> = session
            .clips()
            .iter()
            .map(|clip| clip.time_range().unwrap())
            .collect();
        assert_eq!(heard, ranges);
        assert_eq!(session.end_time(), ranges[1].end);

        // The track keeps its own mode when the setting for new tracks changes.
        change(&mut session, TimingChange::StretchNewTracks(!stretch));
        let lane = Placement::Sequence {
            target: Some(target),
        };
        import_at_tempo(&mut session, &files[..1], at(8), lane);
        let added = session.clips()[2].time_range().unwrap();
        assert_eq!(
            added.end.ticks() - added.start.ticks(),
            ranges[0].end.ticks()
        );

        session.execute(Command::Undo).unwrap();
        session.execute(Command::Undo).unwrap();
        session.execute(Command::Undo).unwrap();
        assert!(session.clips().is_empty());
        assert!(session.media_sources().is_empty());
        assert_eq!(session.channels().len(), 1);
        session.execute(Command::Redo).unwrap();
        assert_eq!(session.clips()[1].time_range(), Some(ranges[1].clone()));
    }
}

#[test]
fn tempo_map_reimport_shares_media_and_keeps_the_tempo_given_by_the_user() {
    let mut session = Session::empty();
    let file = [wav("loop.wav")];
    import_at_tempo(&mut session, &file, Time::ZERO, NEW_TRACK);
    let id = media(&session.clips()[0]);
    let timing = |session: &Session| session.media(id).unwrap().file_timing().cloned();
    assert_eq!(timing(&session), Some(FileTiming::Constant(rate(120.))));

    let chosen = Some(FileTiming::Constant(rate(90.)));
    change(&mut session, TimingChange::File(id, chosen.clone()));
    import_at_tempo(&mut session, &file, at(2), NEW_TRACK);
    assert_eq!(media(&session.clips()[1]), id);
    assert_eq!(session.media_sources().len(), 1);
    assert_eq!(timing(&session), chosen);

    session.execute(Command::Undo).unwrap();
    assert_eq!(timing(&session), chosen);
    session.execute(Command::Undo).unwrap();
    assert_eq!(timing(&session), Some(FileTiming::Constant(rate(120.))));
}

#[test]
fn invalid_batches_leave_prior_values_history_and_identifiers_intact() {
    let mut session = Session::empty();
    add(&mut session, vec![wav("kept.wav")], at(2), NEW_TRACK);
    let target = session.clips()[0].channel();
    let lane = Placement::Sequence {
        target: Some(target),
    };
    let stale = batch(&session, vec![wav("stale.wav")], Time::ZERO, lane);
    let gain = Param::Gain(target);
    session.execute(Command::Set(gain, -3.)).unwrap();
    let stale_origin = batch(
        &Session::empty(),
        vec![wav("other.wav")],
        Time::ZERO,
        NEW_TRACK,
    );
    let mut truncated = wav("truncated.wav");
    truncated.byte_len = 44;
    let mut bad_channels = wav("surround.wav");
    bad_channels.channels = 4;
    let unsupported_rate = source("bad-rate.wav", 45_000, 48_000);
    let too_many = vec![wav("too-many.wav"); MAX_SOURCE_TRACKS];
    let nonexistent = ChannelId::Track(99);
    let overlap = wav("overlap.wav");
    let empty_source = source("empty.wav", 48_000, 0);
    let overflow = wav("overflow.wav");
    let failures = [
        (stale, EditError::StaleImport),
        (stale_origin, EditError::StaleImport),
        (
            batch(&session, vec![], Time::ZERO, lane),
            EditError::EmptyImport,
        ),
        (
            batch(
                &session,
                vec![wav("fits.wav"), overlap.clone()],
                Time::from_ticks(TICKS_PER_SECOND / 2),
                lane,
            ),
            EditError::Overlap(overlap.canonical_path.clone()),
        ),
        (
            batch(
                &session,
                vec![wav("valid.wav"), overlap.clone()],
                at(1),
                lane,
            ),
            EditError::Overlap(overlap.canonical_path),
        ),
        (
            batch(
                &session,
                vec![wav("unknown.wav")],
                Time::ZERO,
                Placement::Sequence {
                    target: Some(nonexistent),
                },
            ),
            EditError::InvalidTarget(nonexistent),
        ),
        (
            batch(
                &session,
                vec![wav("master.wav")],
                Time::ZERO,
                Placement::Sequence {
                    target: Some(ChannelId::Master),
                },
            ),
            EditError::InvalidTarget(ChannelId::Master),
        ),
        (
            batch(
                &session,
                vec![wav("first.wav"), empty_source.clone()],
                Time::ZERO,
                NEW_TRACK,
            ),
            EditError::InvalidSource(empty_source.canonical_path),
        ),
        (
            batch(&session, vec![truncated.clone()], Time::ZERO, NEW_TRACK),
            EditError::InvalidSource(truncated.canonical_path),
        ),
        (
            batch(&session, vec![bad_channels.clone()], Time::ZERO, NEW_TRACK),
            EditError::InvalidSource(bad_channels.canonical_path),
        ),
        (
            batch(
                &session,
                vec![unsupported_rate.clone()],
                Time::ZERO,
                NEW_TRACK,
            ),
            EditError::InvalidSource(unsupported_rate.canonical_path),
        ),
        (
            batch(
                &session,
                vec![overflow.clone()],
                Time::from_ticks(u64::MAX),
                NEW_TRACK,
            ),
            EditError::TimeOverflow(overflow.canonical_path),
        ),
        (
            batch(&session, too_many, Time::ZERO, Placement::SeparateTracks),
            EditError::TrackLimit {
                required: 129,
                limit: MAX_SOURCE_TRACKS,
            },
        ),
    ];
    for (command, expected_error) in failures {
        assert_eq!(session.execute(command), Err(expected_error));
        assert_eq!((session.revision(), session.structure_revision()), (2, 1));
        assert_eq!(session.history().past().len(), 2);
        assert!(session.history().future().is_empty());
        assert_eq!(session.clips().len(), 1);
        assert_eq!(session.channels().len(), 2);
        assert_eq!(session.media_sources().len(), 1);
        assert_eq!(session.value(gain), Some(-3.));
    }
    add(
        &mut session,
        vec![wav("fit.wav"); MAX_SOURCE_TRACKS - 1],
        at(3),
        Placement::SeparateTracks,
    );
    assert_eq!(session.channels().len(), MAX_SOURCE_TRACKS + 1);
    assert_eq!(session.channels()[1].id(), ChannelId::Track(1));
    assert_eq!(session.clips()[1].id(), ClipId::Project(1));
}

#[test]
fn undo_restores_clean_state_redo_replays_ids_and_new_import_never_reuses_them() {
    let mut session = Session::empty();
    let take = wav("take.wav");
    add(&mut session, vec![take.clone()], Time::ZERO, NEW_TRACK);
    let clip = Arc::clone(&session.clips()[0]);
    let track = clip.channel();
    let gain = Param::Gain(track);
    session.execute(Command::Set(gain, -6.)).unwrap();
    session.execute(Command::Solo(track)).unwrap();
    for _ in 0..3 {
        session.execute(Command::Undo).unwrap();
    }
    assert!(!session.dirty());
    assert!(session.channel(track).is_none());
    assert!(session.clip(clip.id()).is_none());
    assert!(session.media(media(&clip)).is_none());
    assert_eq!(session.value(gain), None);
    assert_eq!((session.revision(), session.structure_revision()), (6, 2));
    let Some(Edit::Import(delta)) = session.history().future().first() else {
        panic!("expected import in redo stack")
    };
    assert_eq!(delta.channels()[0].name(), "take");
    assert_eq!(delta.clips()[0].name(), "take");
    for _ in 0..3 {
        session.execute(Command::Redo).unwrap();
    }
    assert!(session.dirty());
    assert_eq!(session.channels()[0].id(), track);
    assert_eq!(session.clips()[0].id(), clip.id());
    assert_eq!(media(&session.clips()[0]), media(&clip));
    assert_eq!(session.value(gain), Some(-6.));
    assert!(session.solo(track));
    assert_eq!((session.revision(), session.structure_revision()), (9, 3));
    for _ in 0..3 {
        session.execute(Command::Undo).unwrap();
    }
    add(&mut session, vec![take], at(1), NEW_TRACK);
    let new = &session.clips()[0];
    assert_ne!(new.id(), clip.id());
    assert_ne!(new.channel(), track);
    assert_ne!(media(new), media(&clip));
    assert!(session.history().future().is_empty());
    assert_eq!(session.execute(Command::Redo), Err(EditError::Unavailable));
}

#[test]
fn changed_fingerprint_does_not_alias_an_earlier_import() {
    let mut session = Session::empty();
    let mut take = wav("take.wav");
    add(&mut session, vec![take.clone()], Time::ZERO, NEW_TRACK);
    take.modified += std::time::Duration::from_secs(1);
    add(&mut session, vec![take], Time::ZERO, NEW_TRACK);
    let [a, b] = session.clips() else {
        panic!("expected two clips")
    };
    assert_ne!(media(a), media(b));
    let a = a.channel();
    let b = b.channel();
    session.execute(Command::Solo(a)).unwrap();
    assert!(session.is_audible(a));
    assert!(!session.is_audible(b));
    assert!(session.is_audible(ChannelId::Master));
    session.execute(Command::Solo(b)).unwrap();
    session.execute(Command::Mute(a)).unwrap();
    assert!(!session.is_audible(a));
    assert!(session.is_audible(b));
    session.execute(Command::Mute(ChannelId::Master)).unwrap();
    assert!(!session.is_audible(b));
    assert!(!session.is_audible(ChannelId::Master));
}
