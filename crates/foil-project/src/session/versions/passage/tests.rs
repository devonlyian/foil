use super::*;
use crate::{
    session::{
        automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
        fixtures::{NEW_TRACK, add, at, recording_source, source},
        midi::{MidiClipInput, MidiEdit, MidiOp, NoteInput},
        storage::{read_project, write_recovery},
        timing::{AudioTempo, FileTiming, TimingChange, TimingEdit},
    },
    time::{MIDI_PPQ, MeterChange, TempoPoint, TempoRate, Transition},
};

const BAR: u64 = 4 * MIDI_PPQ;
/// Bars 49–56, up to but not including bar 57.
const BARS: Range<u64> = 48 * BAR..56 * BAR;

fn apply(session: &mut Session, op: VersionOp) {
    let prepared = session.prepare_version(op).unwrap();
    session.commit_version(prepared).unwrap();
}

/// Continues from the present song on a new branch and returns the branch left behind.
fn fork(session: &mut Session) -> RestoreSource {
    fork_as(session, "Other")
}

fn fork_as(session: &mut Session, name: &str) -> RestoreSource {
    let previous = session.versions().active_branch();
    apply(
        session,
        VersionOp::CreateBranch {
            name: name.into(),
            from: VersionFrom::Working,
            switch: true,
        },
    );
    RestoreSource::Branch(previous)
}

fn add_clip(session: &mut Session, track: ChannelId, start: u64, length: u64, pitch: u8) {
    let notes = vec![NoteInput::new(0, pitch, 0, MIDI_PPQ, 90)];
    let clip = MidiClipInput::new("Riff", start, length, notes, vec![]);
    let edit = MidiEdit::new(session, vec![MidiOp::AddClip { track, clip }]);
    session.execute(Command::Midi(edit)).unwrap();
}

/// A piano and an audio track at 96 BPM.
fn song() -> (Session, ChannelId, ChannelId) {
    let mut session = Session::empty();
    let piano = MidiOp::AddTrack {
        name: "Piano".into(),
        clips: vec![],
    };
    let edit = MidiEdit::new(&session, vec![piano]);
    session.execute(Command::Midi(edit)).unwrap();
    add(
        &mut session,
        vec![source("guitar.wav", 48_000, 48_000 * 200)],
        Time::ZERO,
        NEW_TRACK,
    );
    session.execute(Command::SetTempo(96)).unwrap();
    let [piano, guitar] = [0, 1].map(|ix| session.channels()[ix].id());
    (session, piano, guitar)
}

/// The clips on a track as beats for notes and ticks for audio.
fn spans(session: &Session, track: ChannelId) -> Vec<Range<u64>> {
    let mut spans: Vec<_> = session
        .clips()
        .iter()
        .filter(|clip| clip.channel() == track)
        .map(|clip| {
            clip.pulse_range().unwrap_or_else(|| {
                let time = clip.time_range().unwrap();
                time.start.ticks()..time.end.ticks()
            })
        })
        .collect();
    spans.sort_unstable_by_key(|span| span.start);
    spans
}

fn reopen(session: &Session) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("song.recovery");
    write_recovery(session.to_project_file().unwrap(), &path, None).unwrap();
    read_project(&path)
        .and_then(|file| file.open(None, |_| None))
        .unwrap();
}

#[test]
fn bars_from_a_faster_version_keep_beats_for_notes_and_duration_for_audio() {
    let (mut session, piano, guitar) = song();
    add_clip(&mut session, piano, BARS.start + MIDI_PPQ, BAR, 60);
    let source = fork(&mut session);
    let old = session.clips().last().unwrap().id();
    session
        .execute(Command::EditClips(ClipEdit::new(
            &session,
            Operation::Delete(Selection::Clips(vec![old])),
        )))
        .unwrap();
    session.execute(Command::SetTempo(92)).unwrap();
    // One clip reaches into the bars, one starts after them.
    add_clip(&mut session, piano, 47 * BAR, 2 * BAR, 72);
    add_clip(&mut session, piano, BARS.end, BAR, 74);
    let before = session.song_snapshot();
    let edits = session.history().past().len();

    let passage = Passage::new(&session, source, vec![piano, guitar], BARS, BARS.start);
    let tempo = [96, 92].map(TempoMap::with_bpm);
    let placement = passage.placement(&tempo[0], &tempo[1]).unwrap();
    assert_eq!(placement.source, at(120)..at(140));
    assert_eq!(placement.target_pulses, BARS);
    // Eight bars take 20 s at 96 BPM and about 20.87 s at 92 BPM.
    let start = placement.target.start.ticks();
    assert_eq!(placement.audio_end.ticks() - start, at(20).ticks());
    assert!(placement.audio_end < placement.target.end);

    let prepared = session
        .prepare_version(VersionOp::BringPassage(passage))
        .unwrap();
    assert!(before.matches(&session));
    session.commit_version(prepared).unwrap();

    let note = BARS.start + MIDI_PPQ;
    assert_eq!(
        spans(&session, piano),
        [
            47 * BAR..BARS.start,
            note..note + BAR,
            BARS.end..BARS.end + BAR
        ]
    );
    let end = placement.target.end.ticks();
    let whole = at(200).ticks();
    assert_eq!(
        spans(&session, guitar),
        [0..start, start..placement.audio_end.ticks(), end..whole]
    );
    let brought = session
        .clips()
        .iter()
        .find(|clip| clip.time_range().unwrap().start.ticks() == start && clip.is_audio())
        .unwrap();
    assert_eq!(brought.source_time_range(), Some(placement.source));
    assert_eq!(session.tempo().initial_rate().bpm(), 92.);
    assert_eq!(session.history().past().len(), edits + 1);
    reopen(&session);
    session.execute(Command::Undo).unwrap();
    assert!(before.matches(&session));
}

/// Brings bars 49–56 of a 96 BPM version into its 92 BPM continuation.
fn bring_guitar(fit: bool) -> (Session, ChannelId, PassagePlacement) {
    let (mut session, _, guitar) = song();
    let source = fork(&mut session);
    session.execute(Command::SetTempo(92)).unwrap();
    let passage =
        Passage::new(&session, source, vec![guitar], BARS, BARS.start).with_fit_audio(fit);
    let tempo = [96, 92].map(TempoMap::with_bpm);
    let placement = passage.placement(&tempo[0], &tempo[1]).unwrap();
    apply(&mut session, VersionOp::BringPassage(passage));
    (session, guitar, placement)
}

/// Time and source ticks of the audio clips that play the brought source range, in song order.
fn brought(session: &Session, source: &Range<Time>) -> Vec<[u64; 4]> {
    let mut pieces: Vec<_> = session
        .clips()
        .iter()
        .filter_map(|clip| {
            let (time, heard) = (clip.time_range()?, clip.source_time_range()?);
            (heard.start >= source.start && heard.end <= source.end)
                .then(|| [time.start, time.end, heard.start, heard.end].map(Time::ticks))
        })
        .collect();
    pieces.sort_unstable();
    pieces
}

/// Deletes the song range `cut`, counted in ticks from the start of the brought audio.
fn cut_out(session: &mut Session, track: ChannelId, cut: Range<u64>) {
    let time = Time::from_ticks(cut.start)..Time::from_ticks(cut.end);
    let edit = ClipEdit::new(
        session,
        Operation::Delete(Selection::Range {
            tracks: vec![track],
            time,
        }),
    );
    session.execute(Command::EditClips(edit)).unwrap();
}

fn assert_close(actual: &[[u64; 4]], expected: &[[u64; 4]]) {
    assert_eq!(actual.len(), expected.len(), "{actual:?}");
    for (actual, expected) in actual.iter().zip(expected) {
        for (a, b) in actual.iter().zip(expected) {
            assert!(a.abs_diff(*b) <= 100, "{actual:?} instead of {expected:?}");
        }
    }
}

#[test]
fn tempo_map_brought_audio_keeps_its_sound_through_tempo_changes_and_splits() {
    let (mut session, guitar, placement) = bring_guitar(false);
    let [from, to] = [placement.source.start, placement.source.end].map(Time::ticks);
    let start = placement.target.start.ticks();
    let second = at(1).ticks();
    assert_close(
        &brought(&session, &placement.source),
        &[[start, start + 20 * second, from, to]],
    );

    session.execute(Command::SetTempo(60)).unwrap();
    let [[start, end, ..]] = brought(&session, &placement.source)[..] else {
        panic!("one clip");
    };
    assert!((end - start).abs_diff(20 * second) <= 100);
    cut_out(&mut session, guitar, start + 5 * second..start + 6 * second);
    assert_close(
        &brought(&session, &placement.source),
        &[
            [start, start + 5 * second, from, from + 5 * second],
            [start + 6 * second, end, from + 6 * second, to],
        ],
    );
    reopen(&session);
}

#[test]
fn tempo_map_fitted_audio_ends_with_the_bars_and_splits_without_drifting() {
    let (mut session, guitar, placement) = bring_guitar(true);
    assert_eq!(placement.audio_end, placement.target.end);
    let [from, to] = [placement.source.start, placement.source.end].map(Time::ticks);
    let [start, end] = [placement.target.start, placement.target.end].map(Time::ticks);
    assert_close(
        &brought(&session, &placement.source),
        &[[start, end, from, to]],
    );

    let second = at(1).ticks();
    cut_out(&mut session, guitar, start + 5 * second..start + 6 * second);
    // At 92 BPM each second of the song plays 92/96 s of the 96 BPM file.
    let heard = |seconds: u64| from + seconds * second * 92 / 96;
    assert_close(
        &brought(&session, &placement.source),
        &[
            [start, start + 5 * second, from, heard(5)],
            [start + 6 * second, end, heard(6), to],
        ],
    );
    reopen(&session);
}

/// One audio track playing an 8 s file from the start at 120 BPM.
fn loop_song() -> (Session, ChannelId) {
    let mut session = Session::empty();
    let file = source("loop.wav", 48_000, 48_000 * 8);
    add(&mut session, vec![file], Time::ZERO, NEW_TRACK);
    let track = session.channels()[0].id();
    (session, track)
}

fn retime(session: &mut Session, change: TimingChange) {
    let edit = TimingEdit::new(session, change).unwrap();
    session.execute(Command::Timing(Box::new(edit))).unwrap();
}

/// Copies `pulses` of another version onto the start of the song.
fn bring_to_start(
    session: &mut Session,
    source: RestoreSource,
    track: ChannelId,
    pulses: Range<u64>,
    fit: bool,
) {
    let passage = Passage::new(session, source, vec![track], pulses, 0).with_fit_audio(fit);
    apply(session, VersionOp::BringPassage(passage));
}

fn first_clip(session: &Session, track: ChannelId) -> &Clip {
    session
        .clips()
        .iter()
        .find(|clip| {
            clip.channel() == track && clip.time_range().is_some_and(|t| t.start == Time::ZERO)
        })
        .unwrap()
}

#[test]
fn tempo_map_review_fitting_a_pasted_passage_keeps_the_beats_it_has_there() {
    let (mut session, track) = loop_song();
    let original = fork(&mut session);
    session.execute(Command::SetTempo(60)).unwrap();
    // Two bars at 120 BPM are 4 s, which stay 4 s, one bar, at 60 BPM.
    bring_to_start(&mut session, original, track, 0..2 * BAR, false);
    let pasted = fork_as(&mut session, "Third");
    bring_to_start(&mut session, pasted, track, 0..BAR, true);
    let clip = first_clip(&session, track);
    assert_eq!(clip.time_range(), Some(Time::ZERO..at(4)));
    assert_eq!(clip.source_time_range(), Some(Time::ZERO..at(4)));
}

#[test]
fn tempo_map_review_fitting_a_stretched_paste_follows_its_motion_in_the_copied_song() {
    let (mut session, track) = loop_song();
    let media = session.media_sources()[0].id();
    retime(
        &mut session,
        TimingChange::TrackMode(track, AudioTempo::Stretch),
    );
    let rate = |bpm| TempoRate::from_bpm(bpm).unwrap();
    let file = FileTiming::Constant(rate(120.));
    retime(&mut session, TimingChange::File(media, Some(file)));
    session.execute(Command::SetTempo(60)).unwrap();
    let original = fork(&mut session);

    // The paste keeps the 60 BPM sound while the song here speeds up under it.
    let ramp = Transition::Ramp { bend: 0, end: None };
    let map = TempoMap::new(
        vec![
            TempoPoint::new(0, rate(90.), ramp),
            TempoPoint::new(4 * BAR, rate(150.), Transition::Hold),
        ],
        session.tempo().meters().to_vec(),
    )
    .unwrap();
    retime(&mut session, TimingChange::Map(map));
    bring_to_start(&mut session, original, track, 0..2 * BAR, false);
    let heard = first_clip(&session, track).audio_warp().unwrap().clone();
    let map = session.tempo().clone();
    let pasted = fork_as(&mut session, "Third");

    retime(&mut session, TimingChange::Map(TempoMap::with_bpm(90)));
    bring_to_start(&mut session, pasted, track, 0..4 * BAR, true);
    let fitted = first_clip(&session, track).audio_warp().unwrap();
    for step in 0..=16 {
        let source = f64::from(step) * 0.25;
        let ticks = heard.song_seconds(source) * TICKS_PER_SECOND as f64;
        let tick = Time::from_ticks(ticks.round() as u64);
        let expected = map.beat_at(tick) * 60. / 90.;
        let actual = fitted.song_seconds(source);
        assert!(
            (actual - expected).abs() < 1e-3,
            "{source}: {actual} instead of {expected}"
        );
    }
    reopen(&session);
}

fn automate(session: &mut Session, param: Param, points: &[(u64, f32, Interpolation)]) {
    for &(pulse, value, shape) in points {
        let op = AutomationOp::Insert(AutomationPoint::new(pulse, value, shape));
        let edit = AutomationEdit::new(session, param, op);
        session.execute(Command::Automation(edit)).unwrap();
    }
}

#[test]
fn tempo_map_placement_reads_each_side_with_its_own_tempo() {
    let (mut session, piano, _) = song();
    let source = fork(&mut session);
    let from = TempoMap::with_bpm(96);
    // Two bars of 4/4, then 3/4: bar 49 starts after 146 quarter notes.
    let at_bar = 2 * BAR + 46 * 3 * MIDI_PPQ;
    let point =
        |pulse, bpm| TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), Transition::Hold);
    let to = TempoMap::new(
        vec![point(0, 120.), point(at_bar + 16 * MIDI_PPQ, 60.)],
        vec![
            MeterChange::new(1, 4, 4).unwrap(),
            MeterChange::new(3, 3, 4).unwrap(),
        ],
    )
    .unwrap();
    assert_eq!(to.bar_start(49), Ok(at_bar));

    let placement = Passage::new(&session, source, vec![piano], BARS, at_bar)
        .placement(&from, &to)
        .unwrap();
    assert_eq!(placement.source_pulses, BARS);
    assert_eq!(placement.source, at(120)..at(140));
    // The same 32 quarter notes, half at 120 BPM and half at 60.
    assert_eq!(placement.target_pulses, at_bar..at_bar + 32 * MIDI_PPQ);
    assert_eq!(placement.target, at(73)..at(97));
    assert_eq!(placement.audio_end, at(93));
}

#[test]
fn automation_changes_only_inside_the_bars() {
    use Interpolation::{Linear, Smooth};

    let (mut session, piano, _) = song();
    let gain = Param::Gain(piano);
    automate(
        &mut session,
        gain,
        &[
            (0, -20., Linear),
            (50 * BAR, 0., Smooth),
            (52 * BAR, -10., Linear),
        ],
    );
    let source = fork(&mut session);
    for pulse in [0, 50 * BAR, 52 * BAR] {
        let edit = AutomationEdit::new(&session, gain, AutomationOp::Remove { pulse });
        session.execute(Command::Automation(edit)).unwrap();
    }
    automate(
        &mut session,
        gain,
        &[(0, 0., Linear), (100 * BAR, -40., Linear)],
    );
    let before = session.envelope(gain).unwrap().clone();
    let version = session
        .versions()
        .song(source)
        .unwrap()
        .envelope(gain)
        .unwrap()
        .clone();
    let bring = |session: &Session, pulses: Range<u64>| {
        let at = pulses.start;
        VersionOp::BringPassage(
            Passage::new(session, source, vec![piano], pulses, at).with_automation(true),
        )
    };

    let op = bring(&session, BARS);
    apply(&mut session, op);
    let after = session.envelope(gain).unwrap();
    for pulse in (0..120 * BAR).step_by(240) {
        let expected = if BARS.contains(&pulse) {
            &version
        } else {
            &before
        };
        let [actual, expected] = [after, expected].map(|curve| curve.value_at(pulse as f64));
        assert!(
            (actual - expected).abs() < 1e-3,
            "pulse {pulse}: {actual} instead of {expected}"
        );
    }
    reopen(&session);
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.envelope(gain), Some(&before));

    // Bar 52 starts inside the smooth curve, which no single point can continue.
    let op = bring(&session, 51 * BAR..54 * BAR);
    assert_eq!(
        session.prepare_version(op).unwrap_err(),
        VersionError::Passage(PassageError::Automation(gain))
    );
    assert_eq!(session.envelope(gain), Some(&before));
}

#[test]
fn a_recording_comes_with_its_file_and_take_or_the_track_is_named() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let shared = session.channels()[0].id();
    let base = fork(&mut session);
    let RestoreSource::Branch(main) = base else {
        unreachable!()
    };
    session.execute(Command::AddAudioTrack).unwrap();
    let extra = session.channels()[1].id();
    session
        .execute(Command::RecordPass(RecordedPass::new(
            session.origin(),
            session.revision(),
            at(2)..at(6),
            vec![RecordedTrack::new(
                shared,
                recording_source("vocal.wav", 48_000 * 10),
                at(1),
            )],
        )))
        .unwrap();
    let source = RestoreSource::Branch(session.versions().active_branch());
    apply(&mut session, VersionOp::Switch(main));

    // Bar 2 at 120 BPM is 2 s to 4 s, the first half of the recording.
    let bring = |session: &Session, tracks: Vec<ChannelId>| {
        VersionOp::BringPassage(Passage::new(session, source, tracks, BAR..2 * BAR, 0))
    };
    for (tracks, error) in [
        (vec![shared, extra], PassageError::Track(extra)),
        (vec![], PassageError::Empty),
    ] {
        assert_eq!(
            session
                .prepare_version(bring(&session, tracks))
                .unwrap_err(),
            VersionError::Passage(error)
        );
    }
    let op = bring(&session, vec![shared]);
    let stale = op.clone();
    apply(&mut session, op);
    let [clip] = session.clips() else {
        panic!("one clip")
    };
    assert_eq!(clip.time_range(), Some(Time::ZERO..at(2)));
    assert_eq!(clip.source_time_range(), Some(at(1)..at(3)));
    let take = session.take(clip.take_id().unwrap()).unwrap();
    assert!(session.media(take.media()).is_some());
    assert_eq!(
        session.prepare_version(stale).unwrap_err(),
        VersionError::Stale
    );
    reopen(&session);
    session.execute(Command::Undo).unwrap();
    assert!(session.clips().is_empty() && session.takes().is_empty());
}

#[test]
fn plugin_automation_comes_along_where_both_versions_have_the_curve() {
    use crate::session::{
        automation::PluginParameter,
        versions::restore::tests::{parameter, route, unit},
    };

    let (mut session, piano, _) = song();
    let unit_of = |session: &Session| session.channel(piano).unwrap().inserts()[0];
    let insert = |session: &mut Session, name: &str| {
        let operation = crate::session::routing::RoutingOp::Insert {
            channel: piano,
            index: 0,
            unit: unit(name),
        };
        route(session, operation);
        unit_of(session)
    };
    let filter = insert(&mut session, "Filter");
    let gone = insert(&mut session, "Gone");
    let draw = |session: &mut Session, param, name: &str, range, stepped, points: &[(u64, f32)]| {
        let described = Arc::new(PluginParameter::new(name, "", range, stepped).unwrap());
        for &(pulse, value) in points {
            let point = AutomationPoint::new(pulse, value, Interpolation::Linear);
            let op = AutomationOp::Insert(point);
            let edit = AutomationEdit::plugin(session, param, Arc::clone(&described), op);
            session.execute(Command::Automation(edit)).unwrap();
        }
    };
    let [mode, resonance] = [1, 2].map(|address| parameter(filter, address));
    let lost = parameter(gone, 1);
    // The second point falls inside the bars, so the stepped value has to be held at both edges.
    let points = [(0, 0.25), (50 * BAR, 1.)];
    draw(&mut session, mode, "Mode", 0. ..4., true, &points);
    draw(
        &mut session,
        resonance,
        "Resonance",
        0. ..1.,
        false,
        &points,
    );
    draw(&mut session, lost, "Mix", 0. ..1., false, &points);

    let source = fork(&mut session);
    let device = gone;
    let channel = piano;
    let remove = crate::session::routing::RoutingOp::Remove { channel, device };
    route(&mut session, remove);
    for param in [mode, resonance] {
        for pulse in [0, 50 * BAR] {
            let edit = AutomationEdit::new(&session, param, AutomationOp::Remove { pulse });
            session.execute(Command::Automation(edit)).unwrap();
        }
    }
    // Here the plug-in reports twice the range, so the same setting is half as far along.
    let here = [(0, 0.5), (60 * BAR, 0.)];
    draw(&mut session, mode, "Mode", 0. ..8., true, &here);

    let song = session.versions().song(source).unwrap().clone();
    let passage = Passage::new(&session, source, vec![piano], BARS, BARS.start);
    assert!(passage.left_out(&song, &session).is_empty());
    let passage = passage.with_automation(true);
    let left: Vec<_> = passage
        .left_out(&song, &session)
        .into_iter()
        .map(|curve| (curve.track, curve.device, curve.parameter))
        .collect();
    assert_eq!(
        left,
        [
            (piano, "Gone".into(), "Mix".into()),
            (piano, "Filter".into(), "Resonance".into())
        ]
    );
    apply(&mut session, VersionOp::BringPassage(passage));
    let curve = session.envelope(mode).unwrap();
    let described = curve.parameter().unwrap();
    let plain = |pulse: u64| described.plain(curve.value_at(pulse as f64));
    assert_eq!(
        [
            BARS.start - 1,
            BARS.start,
            50 * BAR - 1,
            50 * BAR,
            BARS.end - 1,
            BARS.end,
            60 * BAR
        ]
        .map(plain),
        [4., 1., 1., 4., 4., 4., 0.]
    );
    assert!(session.envelope(resonance).is_none());
    reopen(&session);
}
