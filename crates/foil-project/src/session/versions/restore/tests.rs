use super::*;
use crate::{
    history::Edit,
    session::{
        automation::{
            AutomationEdit, AutomationOp, AutomationPoint, Interpolation, PluginParameter,
        },
        editing::{ClipEdit, Edge, Operation, Selection},
        effects::BuiltInEffect,
        fixtures::{NEW_TRACK, add, at, recording_source, source},
        media::{MediaRelink, RelinkAction},
        midi::{CcInput, MidiChange, MidiClipInput, MidiEdit, MidiOp, NoteInput},
        routing::{AuKey, PluginKey, RoutingEdit, RoutingOp},
        storage::{read_project, write_recovery},
        timing::{Marker, MarkerBase, MarkerTrack, TimingChange, TimingEdit},
    },
    time::{MeterChange, TempoMap, TempoPoint, TempoRate, Transition},
};
use uuid::Uuid;

pub(in crate::session::versions) fn run(
    session: &mut Session,
    command: impl FnOnce(&Session) -> Command,
) {
    let command = command(session);
    session.execute(command).unwrap();
}

pub(in crate::session::versions) fn clip_edit(session: &mut Session, operation: Operation) {
    run(session, |session| {
        Command::EditClips(ClipEdit::new(session, operation))
    });
}

pub(in crate::session::versions) fn midi(session: &mut Session, operations: Vec<MidiOp>) {
    run(session, |session| {
        Command::Midi(MidiEdit::new(session, operations))
    });
}

pub(in crate::session::versions) fn patch(
    session: &mut Session,
    clip: ClipId,
    changes: Vec<MidiChange>,
) {
    midi(session, vec![MidiOp::Patch { clip, changes }]);
}

pub(in crate::session::versions) fn route(session: &mut Session, op: RoutingOp) {
    run(session, |session| {
        Command::Routing(RoutingEdit::new(session, op))
    });
}

pub(in crate::session::versions) fn unit(name: &str) -> PluginState {
    let key = AuKey::new(
        u32::from_be_bytes(*b"aufx"),
        u32::from_be_bytes(*b"dely"),
        u32::from_be_bytes(*b"appl"),
    );
    PluginState::new(
        PluginKey::AudioUnit {
            component: key,
            version: 1,
        },
        name,
        Arc::from([1, 2]),
    )
}

pub(in crate::session::versions) fn synth(name: &str) -> PluginState {
    let key = PluginKey::Clap {
        id: format!("org.foil.{name}").into(),
        version: "1.0".into(),
        instrument: true,
    };
    PluginState::new(key, name, Arc::from([7]))
}

pub(in crate::session::versions) fn parameter(device: DeviceId, address: u64) -> Param {
    let DeviceId::Plugin(device) = device else {
        panic!("a plug-in device")
    };
    Param::Plugin { device, address }
}

/// Adds a point to a plug-in curve. Odd addresses are stepped.
pub(in crate::session::versions) fn draw(
    session: &mut Session,
    param: Param,
    pulse: u64,
    value: f32,
) {
    let Param::Plugin { address, .. } = param else {
        panic!("a plug-in parameter")
    };
    let stepped = address % 2 == 1;
    let described = PluginParameter::new(format!("P{address}"), "", 0. ..10., stepped).unwrap();
    run(session, |session| {
        let point = AutomationPoint::new(pulse, value, Interpolation::Linear);
        let op = AutomationOp::Insert(point);
        Command::Automation(AutomationEdit::plugin(session, param, described.into(), op))
    });
}

pub(in crate::session::versions) fn note(pitch: u8, start: u64) -> NoteInput {
    NoteInput::new(0, pitch, start, 240, 90)
}

pub(in crate::session::versions) fn piano(
    session: &mut Session,
    start: u64,
    notes: Vec<NoteInput>,
    cc: Vec<CcInput>,
) -> ClipId {
    let clip = MidiClipInput::new("Phrase", start, 3840, notes, cc);
    midi(
        session,
        vec![MidiOp::AddTrack {
            name: "Guitar".into(),
            clips: vec![clip],
        }],
    );
    session.clips().last().unwrap().id()
}

pub(in crate::session::versions) fn phrase(clip: &Clip) -> &MidiPhrase {
    match clip.material() {
        Material::Midi(phrase) => phrase,
        _ => panic!("expected a MIDI clip"),
    }
}

pub(in crate::session::versions) fn note_at(
    session: &Session,
    clip: ClipId,
    ix: usize,
) -> MidiNote {
    phrase(session.clip(clip).unwrap()).notes()[ix]
}

pub(in crate::session::versions) fn record(session: &mut Session, track: ChannelId, file: &str) {
    run(session, |session| {
        Command::RecordPass(RecordedPass::new(
            session.origin(),
            session.revision(),
            at(2)..at(4),
            vec![RecordedTrack::new(
                track,
                recording_source(file, 48_000 * 10),
                at(1),
            )],
        ))
    });
}

pub(in crate::session::versions) fn checkpoint(session: &mut Session) -> CheckpointId {
    apply(
        session,
        VersionOp::Checkpoint {
            label: "Original".into(),
            reason: VersionReason::Manual,
        },
    );
    session.versions().current().head().unwrap()
}

pub(in crate::session::versions) fn apply(session: &mut Session, op: VersionOp) {
    let prepared = session.prepare_version(op).unwrap();
    session.commit_version(prepared).unwrap();
}

fn restore(session: &Session, from: CheckpointId, changes: &[Key]) -> VersionOp {
    VersionOp::RestoreChanges(ChangeSelection::new(
        session,
        RestoreSource::Checkpoint(from),
        changes.iter().copied().collect(),
    ))
}

fn blocked(result: Result<VersionTransition, VersionError>) -> Vec<(RestoreReason, BTreeSet<Key>)> {
    match result {
        Err(VersionError::Blocked(issues)) => issues
            .into_iter()
            .map(|issue| (issue.reason, issue.changes))
            .collect(),
        other => panic!("expected a blocked restore: {other:?}"),
    }
}

pub(in crate::session::versions) fn timing(session: &mut Session, change: TimingChange) {
    let edit = TimingEdit::new(session, change).unwrap();
    session.execute(Command::Timing(Box::new(edit))).unwrap();
}

/// One held tempo and one time signature in quarter notes.
pub(in crate::session::versions) fn map(bpm: f64, numerator: u8) -> TempoMap {
    let rate = TempoRate::from_bpm(bpm).unwrap();
    TempoMap::new(
        vec![TempoPoint::new(0, rate, Transition::Hold)],
        vec![MeterChange::new(1, numerator, 4).unwrap()],
    )
    .unwrap()
}

pub(in crate::session::versions) fn marker(at: u64) -> MarkerTrack {
    let marker = Marker::new(Uuid::new_v4(), "Chorus".into(), at).unwrap();
    MarkerTrack::new(MarkerBase::Musical, vec![marker]).unwrap()
}

#[test]
fn tempo_map_restores_tempo_without_meter_markers_or_mix() {
    let mut session = Session::empty();
    let gain = Param::Gain(ChannelId::Master);
    let from = checkpoint(&mut session);
    timing(&mut session, TimingChange::Map(map(90., 3)));
    timing(&mut session, TimingChange::Markers(marker(3840)));
    session.execute(Command::Set(gain, -6.)).unwrap();
    let markers = session.markers().clone();

    let op = restore(&session, from, &[Key::Tempo]);
    apply(&mut session, op);

    assert_eq!(session.tempo(), &map(120., 3));
    assert_eq!(session.markers(), &markers);
    assert_eq!(session.song_snapshot().value(gain), Some(-6.));
}

#[test]
fn tempo_map_restore_refuses_a_tempo_that_puts_a_marker_out_of_range() {
    let mut session = Session::empty();
    timing(&mut session, TimingChange::Map(map(1., 4)));
    let from = checkpoint(&mut session);
    timing(&mut session, TimingChange::Map(map(120., 4)));
    // Representable at 120 BPM but not at 1 BPM.
    timing(
        &mut session,
        TimingChange::Markers(marker(20_000_000_000_000)),
    );

    let op = restore(&session, from, &[Key::Tempo]);
    assert_eq!(
        blocked(session.prepare_version(op)),
        [(RestoreReason::TimeRange, BTreeSet::from([Key::Markers]))]
    );
    let op = restore(&session, from, &[Key::Tempo, Key::Markers]);
    apply(&mut session, op);
    assert_eq!(session.tempo(), &map(1., 4));
    assert!(session.markers().items().is_empty());
}

#[test]
fn tempo_map_restores_overlap_switch_and_clip_layer_separately() {
    let mut session = Session::empty();
    let wav = |name| source(name, 48_000, 48_000 * 4);
    add(&mut session, vec![wav("under.wav")], at(0), NEW_TRACK);
    let track = session.channels()[0].id();
    let onto = Placement::Sequence {
        target: Some(track),
    };
    add(&mut session, vec![wav("over.wav")], at(10), onto);
    let over = session.clips()[1].id();
    let from = checkpoint(&mut session);
    timing(&mut session, TimingChange::PlayOverlaps(track, true));
    let operation = Operation::Move {
        selection: Selection::Clips(vec![over]),
        at: at(1),
        track,
    };
    run(&mut session, |session| {
        Command::EditClips(ClipEdit::new(session, operation).with_layers(true))
    });
    let switch = Key::Channel(track, ChannelProperty::PlayOverlaps);
    let layer = Key::Clip(over, ClipProperty::Layer);

    let op = restore(&session, from, &[layer]);
    apply(&mut session, op);
    let clip = session.clip(over).unwrap();
    assert_eq!(clip.layer(), 0);
    assert_eq!(clip.time_range().unwrap().start, at(1));
    assert!(session.channels()[0].play_overlaps());

    let op = restore(&session, from, &[switch]);
    apply(&mut session, op);
    assert!(!session.channels()[0].play_overlaps());
    assert_eq!(
        session.clip(over).unwrap().time_range().unwrap().start,
        at(1)
    );
}

pub(in crate::session::versions) fn keys(
    before: &SongSnapshot,
    after: &SongSnapshot,
) -> BTreeSet<Key> {
    music::compare(before, after)
        .iter()
        .map(MusicChange::key)
        .collect()
}

#[test]
fn two_separate_changes_return_in_one_undo_step_without_touching_later_work() {
    let mut session = Session::empty();
    let clip = piano(
        &mut session,
        0,
        vec![note(60, 0), note(62, 960), note(64, 1920)],
        vec![],
    );
    let [first, second, third] = [0, 1, 2].map(|ix| note_at(&session, clip, ix).id);
    let base = checkpoint(&mut session);
    patch(
        &mut session,
        clip,
        vec![
            MidiChange::UpdateNote(first, note(48, 0)),
            MidiChange::UpdateNote(second, note(50, 960)),
            MidiChange::Delete(third),
            MidiChange::InsertNote(note(72, 2880)),
        ],
    );
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[1].id();
    record(&mut session, track, "later.wav");
    let before = session.song_snapshot();
    let edits = session.history().past().len();

    let op = restore(
        &session,
        base,
        &[
            Key::Note(first, NoteProperty::Pitch),
            Key::Note(third, NoteProperty::Presence),
        ],
    );
    let stale = op.clone();
    apply(&mut session, op);
    let pitches = |session: &Session| {
        phrase(session.clip(clip).unwrap())
            .notes()
            .iter()
            .map(|note| note.pitch)
            .collect::<Vec<_>>()
    };
    assert_eq!(pitches(&session), [60, 50, 64, 72]);
    assert_eq!(session.takes(), before.takes());
    assert_eq!(session.history().past().len(), edits + 1);
    assert!(matches!(
        session.history().past().last(),
        Some(Edit::Restore(delta))
            if delta.scope() == RestoreScope::Changes(2) && delta.source() == RestoreSource::Checkpoint(base)
    ));
    let safety = session.versions().checkpoints().next_back().unwrap();
    assert_eq!(safety.reason(), VersionReason::BeforeRestore);
    assert!(keys(&before, safety.song()).is_empty());
    assert!(matches!(
        session.prepare_version(stale),
        Err(VersionError::Stale)
    ));

    session.execute(Command::Undo).unwrap();
    assert!(before.matches(&session));
    session.execute(Command::Redo).unwrap();
    assert_eq!(pitches(&session), [60, 50, 64, 72]);
}

#[test]
fn missing_track_and_notes_are_reported_and_leave_the_song_unchanged() {
    let mut session = Session::empty();
    let base = checkpoint(&mut session);
    let main = session.versions().active_branch();
    apply(
        &mut session,
        VersionOp::CreateBranch {
            name: "Solo".into(),
            from: VersionFrom::Checkpoint(base),
            switch: true,
        },
    );
    let clip = piano(&mut session, 0, vec![note(60, 0), note(62, 960)], vec![]);
    let track = session.channels()[0].id();
    let notes = [0, 1].map(|ix| Key::Note(note_at(&session, clip, ix).id, NoteProperty::Presence));
    let branch = session.versions().active_branch();
    apply(&mut session, VersionOp::Switch(main));

    let select = |session: &Session, changes: &[Key]| {
        VersionOp::RestoreChanges(ChangeSelection::new(
            session,
            RestoreSource::Branch(branch),
            changes.iter().copied().collect(),
        ))
    };
    let presence = Key::Clip(clip, ClipProperty::Presence);
    let track_row = Key::Channel(track, ChannelProperty::Presence);
    let revision = session.revision();
    assert_eq!(
        blocked(session.prepare_version(select(&session, &[presence]))),
        [
            (RestoreReason::Track(track), [track_row].into()),
            (RestoreReason::ClipContents(clip), notes.into()),
        ]
    );
    assert_eq!(
        blocked(session.prepare_version(select(&session, &notes[..1]))),
        [(RestoreReason::Clip(clip), [presence].into())]
    );
    assert_eq!(session.revision(), revision);
    assert!(session.clips().is_empty());

    let op = select(&session, &[track_row, presence, notes[0], notes[1]]);
    apply(&mut session, op);
    assert_eq!(phrase(session.clip(clip).unwrap()).notes().len(), 2);
    assert!(session.channel(track).unwrap().is_instrument());
    session.execute(Command::Undo).unwrap();
    assert!(session.clips().is_empty());
    assert!(session.channel(track).is_none());
}

#[test]
fn a_restored_clip_does_not_overwrite_a_clip_added_in_its_place() {
    let mut session = Session::empty();
    let old = piano(&mut session, 0, vec![note(60, 0)], vec![]);
    let track = session.channels()[0].id();
    let old_note = note_at(&session, old, 0).id;
    let base = checkpoint(&mut session);
    clip_edit(&mut session, Operation::Delete(Selection::Clips(vec![old])));
    midi(
        &mut session,
        vec![MidiOp::AddClip {
            track,
            clip: MidiClipInput::new("New", 1920, 3840, vec![note(72, 0)], vec![]),
        }],
    );
    let new = session.clips()[0].id();
    let op = restore(
        &session,
        base,
        &[
            Key::Clip(old, ClipProperty::Presence),
            Key::Note(old_note, NoteProperty::Presence),
        ],
    );
    assert_eq!(
        blocked(session.prepare_version(op)),
        [(
            RestoreReason::ClipOverlap(old, new),
            [Key::Clip(new, ClipProperty::Presence)].into(),
        )]
    );
    assert_eq!(session.clips().len(), 1);
}

#[test]
fn changes_in_a_left_trimmed_clip_keep_their_song_position() {
    let mut session = Session::empty();
    let clip = piano(
        &mut session,
        0,
        vec![note(60, 0), note(62, 1920), note(64, 2880)],
        vec![],
    );
    let [first, second] = [0, 1].map(|ix| note_at(&session, clip, ix).id);
    let base = checkpoint(&mut session);
    let left = session.tempo().time_at_pulse(960).unwrap();
    clip_edit(
        &mut session,
        Operation::Trim {
            clip,
            edge: Edge::Start,
            at: left,
        },
    );
    patch(
        &mut session,
        clip,
        vec![
            MidiChange::Delete(second),
            MidiChange::InsertNote(note(72, 480)),
        ],
    );
    let positions = |session: &Session| {
        let clip = session.clip(clip).unwrap();
        let start = clip.pulse_range().unwrap().start;
        phrase(clip)
            .notes()
            .iter()
            .map(|note| (note.pitch, start + note.start_pulse))
            .collect::<Vec<_>>()
    };
    assert_eq!(positions(&session), [(72, 1440), (64, 2880)]);

    let position = Key::Clip(clip, ClipProperty::Position);
    let returned = Key::Note(second, NoteProperty::Presence);
    for (changes, expected) in [
        (vec![returned], vec![(72, 1440), (62, 1920), (64, 2880)]),
        (vec![position], vec![(72, 1440), (64, 2880)]),
        (
            vec![position, returned],
            vec![(72, 1440), (62, 1920), (64, 2880)],
        ),
    ] {
        let op = restore(&session, base, &changes);
        apply(&mut session, op);
        assert_eq!(positions(&session), expected, "{changes:?}");
        session.execute(Command::Undo).unwrap();
    }
    // The first note now lies before the trimmed clip.
    let trimmed = Key::Note(first, NoteProperty::Presence);
    let op = restore(&session, base, &[trimmed]);
    assert_eq!(
        blocked(session.prepare_version(op)),
        [(RestoreReason::ClipEvents(clip), [position].into())]
    );
}

#[test]
fn a_relinked_source_cannot_name_two_files() {
    let mut session = Session::empty();
    let original = source("take.wav", 48_000, 48_000);
    add(&mut session, vec![original.clone()], Time::ZERO, NEW_TRACK);
    let clip = session.clips()[0].id();
    let media = wav_media(&session.clips()[0]);
    let base = checkpoint(&mut session);
    let mut moved = source("moved.wav", 48_000, 48_000);
    moved.modified += std::time::Duration::from_secs(1);
    run(&mut session, |session| {
        Command::RelinkMedia(MediaRelink::new(
            session,
            RelinkAction::Locate,
            vec![(media, moved)],
        ))
    });
    let op = restore(&session, base, &[Key::Clip(clip, ClipProperty::Source)]);
    assert_eq!(
        blocked(session.prepare_version(op)),
        [(RestoreReason::Media(media), BTreeSet::new())]
    );
}

/// Two arrangements that differ in clips, takes, fades, MIDI, routing and automation.
pub(in crate::session::versions) fn arrangements() -> [SongSnapshot; 2] {
    let mut session = Session::empty();
    for file in ["left.wav", "other.wav"] {
        add(
            &mut session,
            vec![source(file, 48_000, 48_000 * 8)],
            Time::ZERO,
            NEW_TRACK,
        );
    }
    let [a, b] = [0, 1].map(|ix| session.channels()[ix].id());
    for id in [a, b] {
        timing(&mut session, TimingChange::TrackMode(id, AudioTempo::Fixed));
    }
    let left = session.clips()[0].id();
    let other = session.clips()[1].id();
    clip_edit(
        &mut session,
        Operation::Split {
            clips: vec![left],
            at: at(4),
        },
    );
    let right = session
        .clips()
        .iter()
        .find(|clip| clip.channel() == a && clip.time_range().unwrap().start == at(4))
        .unwrap()
        .id();
    let lead = piano(
        &mut session,
        0,
        vec![note(60, 0), note(62, 960), note(64, 1920)],
        vec![CcInput::new(0, 64, 0, 127), CcInput::new(0, 64, 960, 0)],
    );
    route(
        &mut session,
        RoutingOp::AddReturn {
            source: Some(a),
            unit: unit("Delay"),
        },
    );
    route(
        &mut session,
        RoutingOp::Insert {
            channel: a,
            index: 0,
            unit: unit("Gate"),
        },
    );
    let fx = session.channels()[3].id();
    let gate = session.channel(a).unwrap().inserts()[0];
    let gain = Param::Gain(a);
    let automate = |session: &mut Session, pulse, value| {
        run(session, |session| {
            let point = AutomationPoint::new(pulse, value, Interpolation::Linear);
            Command::Automation(AutomationEdit::new(
                session,
                gain,
                AutomationOp::Insert(point),
            ))
        });
    };
    automate(&mut session, 0, -6.);
    route(
        &mut session,
        RoutingOp::Insert {
            channel: a,
            index: 1,
            unit: unit("Warm"),
        },
    );
    let warm = session.channel(a).unwrap().inserts()[1];
    let guitar = session.clip(lead).unwrap().channel();
    let play = |session: &mut Session, name: &str| {
        route(
            session,
            RoutingOp::SetInstrument {
                channel: guitar,
                unit: Some(synth(name)),
            },
        );
        session
            .channel(guitar)
            .unwrap()
            .instrument_device()
            .unwrap()
    };
    let first_synth = play(&mut session, "First");
    for (device, address) in [(gate, 1), (gate, 2), (warm, 1), (warm, 2), (first_synth, 1)] {
        draw(&mut session, parameter(device, address), 0, 0.2);
    }
    session.execute(Command::SetTempo(100)).unwrap();
    let before = session.song_snapshot();

    clip_edit(
        &mut session,
        Operation::SetCrossfade {
            left,
            right,
            duration: Time::from_ticks(crate::time::TICKS_PER_SECOND / 10),
        },
    );
    clip_edit(
        &mut session,
        Operation::SetFades {
            clip: other,
            fade_in: at(1),
            fade_out: at(2),
        },
    );
    record(&mut session, b, "take.wav");
    record(&mut session, a, "over.wav");
    let ids = [0, 1, 2].map(|ix| note_at(&session, lead, ix).id);
    let pedal = phrase(session.clip(lead).unwrap()).cc()[1].id;
    patch(
        &mut session,
        lead,
        vec![
            MidiChange::UpdateNote(ids[0], NoteInput::new(1, 48, 480, 480, 30)),
            MidiChange::Delete(ids[1]),
            MidiChange::InsertNote(note(72, 2880)),
            MidiChange::Delete(pedal),
            MidiChange::InsertCc(CcInput::new(0, 64, 960, 90)),
        ],
    );
    let later = Operation::Move {
        selection: Selection::Clips(vec![lead]),
        at: session.tempo().time_at_pulse(3840).unwrap(),
        track: session.clip(lead).unwrap().channel(),
    };
    clip_edit(&mut session, later);
    piano(
        &mut session,
        960,
        vec![note(40, 0)],
        vec![CcInput::new(0, 1, 0, 5)],
    );
    route(
        &mut session,
        RoutingOp::Remove {
            channel: a,
            device: gate,
        },
    );
    route(
        &mut session,
        RoutingOp::Insert {
            channel: a,
            index: 0,
            unit: unit("Comp"),
        },
    );
    let comp = session.channel(a).unwrap().inserts()[0];
    let second_synth = play(&mut session, "Second");
    for (device, address) in [(comp, 2), (warm, 2), (warm, 3), (second_synth, 1)] {
        draw(&mut session, parameter(device, address), 960, 0.8);
    }
    run(&mut session, |session| {
        let op = AutomationOp::Remove { pulse: 0 };
        Command::Automation(AutomationEdit::new(session, parameter(warm, 1), op))
    });
    route(&mut session, RoutingOp::RemoveReturn(fx));
    route(
        &mut session,
        RoutingOp::AddReturn {
            source: Some(b),
            unit: unit("Plate"),
        },
    );
    automate(&mut session, 960, 0.);
    session.execute(Command::Set(Param::Pan(b), 20.)).unwrap();
    session.execute(Command::Mute(b)).unwrap();
    session.execute(Command::Solo(a)).unwrap();
    session.execute(Command::SetTempo(120)).unwrap();
    [before, session.song_snapshot()]
}

/// Project loading checks every reference, range, overlap and fade again.
pub(in crate::session::versions) fn reopen(song: &SongSnapshot) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("song.recovery");
    write_recovery(song.open().to_project_file().unwrap(), &path, None).unwrap();
    let opened = read_project(&path)
        .and_then(|file| file.open(None, |_| None))
        .unwrap();
    assert_eq!(opened.end_time(), song.end_time());
    assert_eq!(opened.clips().len(), song.clips().len());
}

#[test]
fn every_row_restores_alone_or_names_what_it_needs() {
    let [a, b] = arrangements();
    for (source, working) in [(&a, &b), (&b, &a)] {
        let all = keys(source, working);
        assert!(all.len() > 30, "{all:?}");
        for &key in &all {
            let mut picked = BTreeSet::from([key]);
            let merged = loop {
                match merge(source, working, &picked) {
                    Ok(song) => break song,
                    Err(VersionError::Blocked(issues)) => {
                        let count = picked.len();
                        picked.extend(issues.iter().flat_map(|issue| &issue.changes));
                        assert!(picked.len() > count, "{key:?} is stuck: {issues:?}");
                    }
                    Err(error) => panic!("{key:?}: {error}"),
                }
            };
            let missed: Vec<_> = keys(source, &merged)
                .intersection(&picked)
                .copied()
                .collect();
            assert!(missed.is_empty(), "{key:?} did not restore {missed:?}");
            let extra: Vec<_> = keys(working, &merged)
                .difference(&picked)
                .copied()
                .collect();
            assert!(extra.is_empty(), "{key:?} also changed {extra:?}");
            reopen(&merged);
        }
        let whole = merge(source, working, &all).unwrap();
        assert!(keys(source, &whole).is_empty());
        assert_eq!(whole.end_time(), source.end_time());
    }
}

#[test]
fn built_in_settings_return_from_a_version_without_its_curves() {
    let mut session = Session::empty();
    piano(&mut session, 0, vec![note(60, 0)], vec![]);
    let track = session.channels()[0].id();
    let effect = BuiltInEffect::Equalizer;
    let insert = RoutingOp::Insert {
        channel: track,
        index: 0,
        unit: effect.unit(),
    };
    route(&mut session, insert);
    let device = session.channel(track).unwrap().inserts()[0];
    let base = checkpoint(&mut session);

    let [output, frequency, gain] = [0, 34, 35].map(|address| effect.parameter(address).unwrap());
    session
        .execute(Command::SetEffect {
            device,
            values: vec![(frequency, 2000.), (gain, 3.)],
        })
        .unwrap();
    let curve = parameter(device, output.address());
    run(&mut session, |session| {
        let point = AutomationPoint::new(960, 0.25, Interpolation::Linear);
        let described = output.description().unwrap();
        let op = AutomationOp::Insert(point);
        Command::Automation(AutomationEdit::plugin(session, curve, described.into(), op))
    });
    let changed = session.plugin_state(device).cloned();
    let drawn = session.envelope(curve).cloned();

    let row = Key::Channel(track, ChannelProperty::InsertState(device));
    let op = restore(&session, base, &[row]);
    apply(&mut session, op);
    assert_eq!(session.plugin_state(device), Some(&effect.unit()));
    assert_eq!(session.envelope(curve).cloned(), drawn);
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.plugin_state(device).cloned(), changed);
}

#[test]
fn a_curve_returns_with_its_plugin_and_not_without_it() {
    let mut session = Session::empty();
    piano(&mut session, 0, vec![note(60, 0)], vec![]);
    let track = session.channels()[0].id();
    let insert = RoutingOp::Insert {
        channel: track,
        index: 0,
        unit: unit("Gate"),
    };
    route(&mut session, insert);
    let set = |session: &mut Session, unit| {
        let channel = track;
        route(session, RoutingOp::SetInstrument { channel, unit });
    };
    set(&mut session, Some(synth("First")));
    let gate = session.channel(track).unwrap().inserts()[0];
    let first = session.channel(track).unwrap().instrument_device();
    let [on_gate, on_synth] = [gate, first.unwrap()].map(|device| parameter(device, 2));
    for param in [on_gate, on_synth] {
        draw(&mut session, param, 0, 0.5);
    }
    let base = checkpoint(&mut session);
    let original = session.song_snapshot();
    route(
        &mut session,
        RoutingOp::Remove {
            channel: track,
            device: gate,
        },
    );
    set(&mut session, None);

    let key = |property| Key::Channel(track, property);
    use ChannelProperty as P;
    let gate_row = key(P::Automation(on_gate));
    let synth_row = key(P::Automation(on_synth));
    let chain = key(P::Inserts);
    let instrument = key(P::Instrument);
    for (picked, reason, needs) in [
        (gate_row, RestoreReason::Inserts(track), chain),
        (chain, RestoreReason::Inserts(track), gate_row),
        (synth_row, RestoreReason::Instrument(track), instrument),
        (instrument, RestoreReason::Instrument(track), synth_row),
    ] {
        let op = restore(&session, base, &[picked]);
        assert_eq!(
            blocked(session.prepare_version(op)),
            [(reason, [needs].into())]
        );
    }
    let op = restore(&session, base, &[gate_row, chain, synth_row, instrument]);
    apply(&mut session, op);
    assert!(keys(&original, &session.song_snapshot()).is_empty());

    // Settings of a plug-in that both versions have return without its curves.
    draw(&mut session, on_synth, 960, 1.);
    let curve = session.envelope(on_synth).cloned();
    let state = RoutingOp::State {
        channel: track,
        device: first.unwrap(),
        state: Arc::from([8]),
        own: Arc::from([(2, 0.5)]),
        version: None,
    };
    route(&mut session, state);
    let op = restore(&session, base, &[instrument]);
    apply(&mut session, op);
    assert_eq!(session.plugin_state(first.unwrap()), Some(&synth("First")));
    assert_eq!(session.envelope(on_synth).cloned(), curve);
}

fn group(session: &mut Session, name: &str, members: Vec<ChannelId>) -> ChannelId {
    route(
        session,
        RoutingOp::AddGroup {
            name: name.into(),
            members,
        },
    );
    session
        .channels()
        .iter()
        .find(|channel| channel.name() == name)
        .unwrap()
        .id()
}

/// Adds `unit` to the end of the channel's inserts.
fn insert(session: &mut Session, channel: ChannelId, unit: PluginState) -> DeviceId {
    let index = session.channel(channel).unwrap().inserts().len();
    route(
        session,
        RoutingOp::Insert {
            channel,
            index,
            unit,
        },
    );
    session.channel(channel).unwrap().inserts()[index]
}

fn listen(session: &mut Session, channel: ChannelId, device: DeviceId, source: Option<ChannelId>) {
    route(
        session,
        RoutingOp::SetSidechain {
            channel,
            device,
            source,
        },
    );
}

fn tracks(session: &mut Session) -> [ChannelId; 2] {
    for _ in 0..2 {
        session.execute(Command::AddAudioTrack).unwrap();
    }
    [0, 1].map(|ix| session.channels()[ix].id())
}

#[test]
fn a_restored_output_or_sidechain_names_the_missing_group() {
    let mut session = Session::empty();
    let [a, b] = tracks(&mut session);
    let drums = group(&mut session, "Drums", vec![a]);
    let device = insert(&mut session, b, unit("Duck").with_sidechain(Some(drums)));
    let base = checkpoint(&mut session);
    let grouped = session.song_snapshot();
    route(&mut session, RoutingOp::RemoveGroup(drums));
    listen(&mut session, b, device, None);
    let output = Key::Channel(a, ChannelProperty::Output);
    let sidechain = Key::Channel(b, ChannelProperty::Sidechain(device));
    let presence = Key::Channel(drums, ChannelProperty::Presence);

    for (row, reason) in [
        (output, RestoreReason::Group(drums)),
        (sidechain, RestoreReason::Sidechain(drums)),
    ] {
        assert_eq!(
            blocked(session.prepare_version(restore(&session, base, &[row]))),
            [(reason, BTreeSet::from([presence]))]
        );
    }
    let all = restore(&session, base, &[output, sidechain, presence]);
    apply(&mut session, all);
    assert!(keys(&grouped, &session.song_snapshot()).is_empty());
}

#[test]
fn a_restored_sidechain_that_would_feed_back_is_refused() {
    let mut session = Session::empty();
    let inner = group(&mut session, "Inner", Vec::new());
    let outer = group(&mut session, "Outer", Vec::new());
    let device = insert(
        &mut session,
        inner,
        unit("Duck").with_sidechain(Some(outer)),
    );
    let base = checkpoint(&mut session);
    listen(&mut session, inner, device, None);
    route(
        &mut session,
        RoutingOp::SetOutput {
            channel: inner,
            output: outer,
        },
    );
    let sidechain = Key::Channel(inner, ChannelProperty::Sidechain(device));
    let output = Key::Channel(inner, ChannelProperty::Output);

    assert_eq!(
        blocked(session.prepare_version(restore(&session, base, &[sidechain]))),
        [(RestoreReason::RoutingCycle, BTreeSet::from([output]))]
    );
}

#[test]
fn insert_settings_return_without_changing_the_sidechain() {
    let mut session = Session::empty();
    let [a, b] = tracks(&mut session);
    let device = insert(&mut session, b, unit("Gate"));
    let base = checkpoint(&mut session);
    route(
        &mut session,
        RoutingOp::State {
            channel: b,
            device,
            state: Arc::from([3, 4]),
            own: Arc::default(),
            version: None,
        },
    );
    listen(&mut session, b, device, Some(a));
    let effect = |session: &Session| {
        let unit = session.plugin_state(device).unwrap();
        (unit.state().to_vec(), unit.sidechain())
    };

    let settings = Key::Channel(b, ChannelProperty::InsertState(device));
    let back = restore(&session, base, &[settings]);
    apply(&mut session, back);
    assert_eq!(effect(&session), (vec![1, 2], Some(a)));
    session.execute(Command::Undo).unwrap();

    let sidechain = Key::Channel(b, ChannelProperty::Sidechain(device));
    let back = restore(&session, base, &[sidechain]);
    apply(&mut session, back);
    assert_eq!(effect(&session), (vec![3, 4], None));
}

#[test]
fn restores_that_would_feed_back_are_refused() {
    let mut session = Session::empty();
    let inner = group(&mut session, "Inner", Vec::new());
    let outer = group(&mut session, "Outer", Vec::new());
    let play = |session: &mut Session, channel, output| {
        route(session, RoutingOp::SetOutput { channel, output });
    };
    play(&mut session, inner, outer);
    let base = checkpoint(&mut session);
    play(&mut session, inner, ChannelId::Master);
    play(&mut session, outer, inner);
    let [first, second] = [inner, outer].map(|id| Key::Channel(id, ChannelProperty::Output));

    assert_eq!(
        blocked(session.prepare_version(restore(&session, base, &[first]))),
        [(RestoreReason::RoutingCycle, BTreeSet::from([second]))]
    );
    let both = restore(&session, base, &[first, second]);
    apply(&mut session, both);
    assert_eq!(session.channel(inner).unwrap().output(), outer);
    assert_eq!(session.channel(outer).unwrap().output(), ChannelId::Master);
}

/// Turns mastering on, with an equalizer in front of its limiter and a target of -9 LUFS.
fn master(session: &mut Session) -> DeviceId {
    route(session, RoutingOp::Mastering(true));
    let eq = RoutingOp::Insert {
        channel: ChannelId::Mastering,
        index: 0,
        unit: BuiltInEffect::Equalizer.unit(),
    };
    route(session, eq);
    session
        .execute(Command::Set(Param::MasteringTarget, -9.))
        .unwrap();
    session.mastering().unwrap().inserts()[0]
}

#[test]
fn the_mastering_stage_comes_and_goes_with_its_chain_switch_and_target() {
    let mut session = Session::empty();
    let plain = checkpoint(&mut session);
    master(&mut session);
    let mastered = checkpoint(&mut session);
    let original = session.song_snapshot();
    let presence = Key::Channel(ChannelId::Mastering, ChannelProperty::Presence);

    let op = restore(&session, plain, &[presence]);
    apply(&mut session, op);
    assert_eq!(session.mastering(), None);
    assert_eq!(session.value(Param::MasteringTarget), None);

    let op = restore(&session, mastered, &[presence]);
    apply(&mut session, op);
    assert_eq!(session.mastering(), original.mastering());
    assert!(session.mastering_on());
    assert_eq!(session.value(Param::MasteringTarget), Some(-9.));
    assert!(keys(&original, &session.song_snapshot()).is_empty());
    reopen(&session.song_snapshot());
}

#[test]
fn mastering_settings_return_without_the_rest_of_the_stage() {
    let mut session = Session::empty();
    let device = master(&mut session);
    let base = checkpoint(&mut session);
    let gain = BuiltInEffect::Equalizer.parameter(35).unwrap();
    session
        .execute(Command::SetEffect {
            device,
            values: vec![(gain, 3.)],
        })
        .unwrap();
    session
        .execute(Command::Set(Param::MasteringTarget, -20.))
        .unwrap();
    route(&mut session, RoutingOp::Mastering(false));

    let settings = Key::Channel(ChannelId::Mastering, ChannelProperty::InsertState(device));
    let op = restore(&session, base, &[settings]);
    apply(&mut session, op);
    assert_eq!(
        session.plugin_state(device),
        Some(&BuiltInEffect::Equalizer.unit())
    );
    assert_eq!(session.value(Param::MasteringTarget), Some(-20.));
    assert!(!session.mastering_on());

    let active = Key::Channel(ChannelId::Mastering, ChannelProperty::Active);
    let op = restore(&session, base, &[active]);
    apply(&mut session, op);
    assert!(session.mastering_on());
    assert_eq!(session.value(Param::MasteringTarget), Some(-20.));
}
