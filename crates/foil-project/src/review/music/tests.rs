use std::path::Path;

use super::*;
use crate::{
    session::{
        Command, ImportBatch, Placement, RecordedPass, RecordedTrack, Session,
        automation::{AutomationEdit, AutomationOp, Interpolation},
        editing::{ClipEdit, Operation, Selection},
        media::{MediaRelink, RelinkAction},
        midi::{
            CcInput, MidiChange, MidiClipInput, MidiEdit, MidiOp, MidiRecordMode, MidiRecordedPass,
            NoteInput, PIANO_NAME,
        },
        routing::{AuKey, PluginKey, PluginState, RoutingEdit, RoutingOp},
        timing::{
            AudioTempo, FileTiming, Marker, MarkerBase, MarkerTrack, TimingChange, TimingEdit,
        },
        versions::SongSnapshot,
    },
    time::{MeterChange, TICKS_PER_SECOND, TempoRate},
};

fn seconds(value: u64) -> Time {
    Time::from_ticks(value * TICKS_PER_SECOND)
}

fn midi(session: &mut Session, operations: Vec<MidiOp>) {
    session
        .execute(Command::Midi(MidiEdit::new(session, operations)))
        .unwrap();
}

fn clip_edit(session: &mut Session, operation: Operation) {
    session
        .execute(Command::EditClips(ClipEdit::new(session, operation)))
        .unwrap();
}

fn piano_clip(start_pulse: u64, notes: Vec<NoteInput>, cc: Vec<CcInput>) -> MidiOp {
    MidiOp::AddTrack {
        name: "Piano".into(),
        clips: vec![MidiClipInput::new("Phrase", start_pulse, 960, notes, cc)],
    }
}

fn note(pulse: u64, velocity: u8) -> NoteInput {
    NoteInput::new(0, 60, pulse, 120, velocity)
}

fn first_note(session: &Session) -> (ChannelId, ClipId, EventId) {
    let clip = &session.clips()[0];
    let Material::Midi(phrase) = clip.material() else {
        panic!("expected a MIDI clip")
    };
    (clip.channel(), clip.id(), phrase.notes()[0].id)
}

fn range(side: Option<&ChangeSide>) -> &MusicRange {
    side.and_then(|side| side.range.as_ref()).unwrap()
}

fn pulses(tempo: &TempoMap, start: u64, end: u64) -> MusicRange {
    MusicRange::new(
        tempo.time_at_pulse(start).unwrap()..tempo.time_at_pulse(end).unwrap(),
        Some(start..end),
    )
}

fn wav(path: &str, modified: SystemTime) -> SourceInfo {
    let base = Path::new(if cfg!(windows) { "C:\\" } else { "/" });
    SourceInfo::new(
        base.join(path),
        58 + 4 * 48_000 * 2 * 4,
        modified,
        48_000,
        2,
        48_000 * 4,
        PcmFormat::F32,
    )
}

fn import(session: &mut Session) -> ClipId {
    session
        .execute(Command::Import(ImportBatch::new(
            session.origin(),
            session.revision(),
            vec![wav("take.wav", SystemTime::UNIX_EPOCH)],
            Time::ZERO,
            Placement::SeparateTracks,
        )))
        .unwrap();
    session.clips()[0].id()
}

#[test]
fn music_note_velocity_and_movement_keep_the_event_id() {
    let mut session = Session::empty();
    midi(
        &mut session,
        vec![piano_clip(960, vec![note(100, 64)], vec![])],
    );
    let (track, clip, event) = first_note(&session);
    let initial = session.song_snapshot();
    midi(
        &mut session,
        vec![MidiOp::Patch {
            clip,
            changes: vec![MidiChange::UpdateNote(event, note(100, 100))],
        }],
    );
    let louder = session.song_snapshot();
    let changes = compare(&initial, &louder);
    let [row] = changes.as_slice() else {
        panic!("one velocity row: {changes:?}")
    };
    assert_eq!(
        row.key(),
        MusicChangeKey::Note(event, NoteProperty::Velocity)
    );
    assert_eq!(row.kind(), MusicChangeKind::Changed);
    for (side, velocity) in [(row.before(), 64), (row.after(), 100)] {
        let side = side.unwrap();
        assert_eq!(side.track, Some(track));
        assert!(
            matches!(side.value, MusicValue::Note { clip: owner, note } if owner == clip && note.velocity == velocity)
        );
        assert_eq!(
            side.range.as_ref(),
            Some(&pulses(session.tempo(), 1060, 1180))
        );
    }
    midi(
        &mut session,
        vec![MidiOp::Patch {
            clip,
            changes: vec![MidiChange::UpdateNote(event, note(320, 100))],
        }],
    );
    let moved = session.song_snapshot();
    let changes = compare(&louder, &moved);
    let [row] = changes.as_slice() else {
        panic!("one move row: {changes:?}")
    };
    assert_eq!(
        row.key(),
        MusicChangeKey::Note(event, NoteProperty::Position)
    );
    assert_eq!(row.kind(), MusicChangeKind::Changed);
    assert_eq!(compare(&moved, &louder)[0].key(), row.key());
    assert_eq!(range(row.before()), &pulses(session.tempo(), 1060, 1180));
    assert_eq!(range(row.after()), &pulses(session.tempo(), 1280, 1400));
    assert_eq!(
        affected(&changes).time,
        Some(pulses(session.tempo(), 1060, 1400).time)
    );
    assert_eq!(affected(&changes).tracks, BTreeSet::from([track]));
}

#[test]
fn music_added_instrument_includes_clip_and_notes_and_pure_tempo_edit_is_global() {
    let mut session = Session::empty();
    let empty = session.song_snapshot();
    midi(
        &mut session,
        vec![piano_clip(960, vec![note(0, 84), note(400, 70)], vec![])],
    );
    let old = session.song_snapshot();
    let (track, clip, first) = first_note(&session);
    let changes = compare(&empty, &old);
    assert_eq!(
        changes.iter().map(MusicChange::key).collect::<Vec<_>>(),
        [
            MusicChangeKey::Channel(track, ChannelProperty::Presence),
            MusicChangeKey::Clip(clip, ClipProperty::Presence),
            MusicChangeKey::Note(first, NoteProperty::Presence),
            MusicChangeKey::Note(EventId(first.0 + 1), NoteProperty::Presence),
        ]
    );
    assert!(
        changes
            .iter()
            .all(|row| row.kind() == MusicChangeKind::Added && row.before().is_none())
    );
    assert_eq!(
        changes[0].after().unwrap().value,
        MusicValue::Channel {
            name: Arc::from("Piano"),
            instrument: Some(Arc::from(PIANO_NAME)),
        }
    );
    assert_eq!(
        range(changes[1].after()),
        &pulses(session.tempo(), 960, 1920)
    );
    assert!(
        compare(&old, &empty)
            .iter()
            .all(|row| row.kind() == MusicChangeKind::Removed && row.after().is_none())
    );

    session.execute(Command::SetTempo(60)).unwrap();
    let changes = compare(&old, &session.song_snapshot());
    let [row] = changes.as_slice() else {
        panic!("only tempo was edited: {changes:?}")
    };
    assert_eq!(row.key(), MusicChangeKey::Tempo);
    assert_eq!(
        row.before().unwrap().value,
        MusicValue::Tempo(TempoMap::audio().points().into())
    );
    assert_eq!(
        row.after().unwrap().value,
        MusicValue::Tempo(session.tempo().points().into())
    );
    assert_eq!(range(row.before()).time, Time::ZERO..seconds(1));
    assert_eq!(range(row.after()).time, Time::ZERO..seconds(2));
    assert_eq!(affected(&changes).tracks, BTreeSet::from([track]));
}

#[test]
fn au_instrument_diff_distinguishes_replacement_from_settings() {
    let mut session = Session::empty();
    midi(
        &mut session,
        vec![piano_clip(
            960,
            vec![note(0, 84)],
            vec![CcInput::new(0, 64, 0, 127)],
        )],
    );
    let track = session.clips()[0].channel();
    let piano = session.song_snapshot();
    let key = AuKey::new(
        u32::from_be_bytes(*b"aumu"),
        u32::from_be_bytes(*b"test"),
        u32::from_be_bytes(*b"foil"),
    );
    let unit = |version| {
        PluginState::new(
            PluginKey::AudioUnit {
                component: key,
                version,
            },
            "Synth",
            Arc::from([0, 255, 1]),
        )
    };
    let route = |session: &mut Session, op| {
        session
            .execute(Command::Routing(RoutingEdit::new(session, op)))
            .unwrap();
    };
    let replace = |session: &mut Session, unit| {
        route(
            session,
            RoutingOp::SetInstrument {
                channel: track,
                unit,
            },
        );
    };
    let assert_diff = |before: &SongSnapshot, after: &SongSnapshot, old, new, state_changed| {
        let changes = compare(before, after);
        let [row] = changes.as_slice() else {
            panic!("one instrument row: {changes:?}");
        };
        assert_eq!(
            row.key(),
            MusicChangeKey::Channel(track, ChannelProperty::Instrument)
        );
        assert_eq!(row.kind(), MusicChangeKind::Changed);
        for (side, name) in [(row.before(), old), (row.after(), new)] {
            assert_eq!(range(side), &pulses(&TempoMap::audio(), 960, 1920));
            let side = side.unwrap();
            assert_eq!(side.track, Some(track));
            assert_eq!(
                side.value,
                MusicValue::Instrument {
                    name: Some(Arc::from(name)),
                    state_changed,
                },
            );
        }
    };

    replace(&mut session, Some(unit(1)));
    let original = session.song_snapshot();
    let device = session.channel(track).unwrap().instrument_device().unwrap();
    assert_diff(&piano, &original, PIANO_NAME, "Synth (v1)", false);

    route(
        &mut session,
        RoutingOp::State {
            channel: track,
            device,
            state: Arc::from([0, 255, 2]),
            own: Arc::default(),
            version: None,
        },
    );
    let edited = session.song_snapshot();
    assert_diff(&original, &edited, "Synth (v1)", "Synth (v1)", true);

    replace(&mut session, None);
    replace(&mut session, Some(unit(1)));
    assert_diff(
        &original,
        &session.song_snapshot(),
        "Synth (v1)",
        "Synth (v1)",
        false,
    );

    replace(&mut session, Some(unit(2)));
    assert_diff(
        &original,
        &session.song_snapshot(),
        "Synth (v1)",
        "Synth (v2)",
        false,
    );
}

#[test]
fn music_fade_and_crossfade_report_only_the_affected_edges() {
    let mut session = Session::empty();
    let left = import(&mut session);
    let before = session.song_snapshot();
    let fade = Time::from_ticks(TICKS_PER_SECOND / 4);
    clip_edit(
        &mut session,
        Operation::SetFades {
            clip: left,
            fade_in: fade,
            fade_out: Time::ZERO,
        },
    );
    let changes = compare(&before, &session.song_snapshot());
    let [row] = changes.as_slice() else {
        panic!("only fade-in was edited: {changes:?}")
    };
    assert_eq!(row.key(), MusicChangeKey::Clip(left, ClipProperty::FadeIn));
    assert_eq!(row.before().unwrap().value, MusicValue::Fade(Time::ZERO));
    assert_eq!(row.after().unwrap().value, MusicValue::Fade(fade));
    assert_eq!(affected(&changes).time, Some(Time::ZERO..fade));

    clip_edit(
        &mut session,
        Operation::Split {
            clips: vec![left],
            at: seconds(2),
        },
    );
    let right = session.clips()[1].id();
    let before = session.song_snapshot();
    let half = TICKS_PER_SECOND / 100;
    clip_edit(
        &mut session,
        Operation::SetCrossfade {
            left,
            right,
            duration: Time::from_ticks(2 * half),
        },
    );
    let changes = compare(&before, &session.song_snapshot());
    let [row] = changes.as_slice() else {
        panic!("only the crossfade was added: {changes:?}")
    };
    assert_eq!(row.kind(), MusicChangeKind::Added);
    assert_eq!(row.key(), MusicChangeKey::Crossfade(left, right));
    assert_eq!(
        row.after().unwrap().value,
        MusicValue::Crossfade(session.crossfades()[0])
    );
    assert_eq!(
        range(row.after()).time,
        Time::from_ticks(seconds(2).ticks() - half)..Time::from_ticks(seconds(2).ticks() + half)
    );
}

#[test]
fn music_mixer_gain_and_cross_track_move_report_their_track_scopes() {
    let mut session = Session::empty();
    let clip = import(&mut session);
    let old_track = session.clips()[0].channel();
    session.execute(Command::AddAudioTrack).unwrap();
    let new_track = session.channels()[1].id();
    let initial = session.song_snapshot();
    let gain = Param::Gain(old_track);
    session.execute(Command::Set(gain, -6.)).unwrap();
    let changed = session.song_snapshot();
    let changes = compare(&initial, &changed);
    let [row] = changes.as_slice() else {
        panic!("one gain edit: {changes:?}")
    };
    assert_eq!(
        row.key(),
        MusicChangeKey::Channel(old_track, ChannelProperty::Value(gain))
    );
    assert_eq!(row.before().unwrap().value, MusicValue::Level(0.));
    assert_eq!(row.after().unwrap().value, MusicValue::Level(-6.));
    assert_eq!(range(row.after()).time, Time::ZERO..seconds(4));

    clip_edit(
        &mut session,
        Operation::Move {
            selection: Selection::Clips(vec![clip]),
            at: seconds(1),
            track: new_track,
        },
    );
    let changes = compare(&changed, &session.song_snapshot());
    let [row] = changes.as_slice() else {
        panic!("one move edit: {changes:?}")
    };
    assert_eq!(
        row.key(),
        MusicChangeKey::Clip(clip, ClipProperty::Position)
    );
    assert_eq!(
        affected(&changes).tracks,
        BTreeSet::from([old_track, new_track])
    );
    assert_eq!(affected(&changes).time, Some(Time::ZERO..seconds(5)));
}

fn automate(session: &mut Session, param: Param, op: AutomationOp) {
    session
        .execute(Command::Automation(AutomationEdit::new(session, param, op)))
        .unwrap();
}

#[test]
fn automation_point_value_changes_only_the_matching_track_axis() {
    let mut session = Session::empty();
    import(&mut session);
    let track = session.clips()[0].channel();
    let gain = Param::Gain(track);
    let other_axis = Param::Pan(track);
    let first = AutomationPoint::new(0, -12., Interpolation::Linear);
    let tail = AutomationPoint::new(960, -3., Interpolation::Smooth);
    automate(&mut session, gain, AutomationOp::Insert(first));
    automate(&mut session, gain, AutomationOp::Insert(tail));
    automate(
        &mut session,
        other_axis,
        AutomationOp::Insert(AutomationPoint::new(0, 50., Interpolation::Linear)),
    );
    let before = session.song_snapshot();

    let changed = AutomationPoint::new(tail.pulse(), -6., tail.interpolation());
    automate(
        &mut session,
        gain,
        AutomationOp::Replace {
            pulse: tail.pulse(),
            point: changed,
        },
    );
    let changes = compare(&before, &session.song_snapshot());
    let [row] = changes.as_slice() else {
        panic!("one volume automation row, no base value row: {changes:?}");
    };
    assert_eq!(
        row.key(),
        MusicChangeKey::Channel(track, ChannelProperty::Automation(gain))
    );
    assert_eq!(row.kind(), MusicChangeKind::Changed);
    for (side, changed) in [(row.before(), tail), (row.after(), changed)] {
        assert_eq!(
            side.unwrap().value,
            MusicValue::Automation {
                enabled: true,
                points: 2,
                changed: Some(changed),
                plugin: None,
            }
        );
        assert_eq!(range(side).time, Time::ZERO..seconds(4));
    }
    assert_eq!(affected(&changes).tracks, BTreeSet::from([track]));
}

#[test]
fn automation_diffs_keep_empty_tracks_and_distinguish_mode_from_point_changes() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    let pan = Param::Pan(track);
    let key = MusicChangeKey::Channel(track, ChannelProperty::Automation(pan));
    let no_curve = session.song_snapshot();
    let first = AutomationPoint::new(0, -20., Interpolation::Linear);
    automate(&mut session, pan, AutomationOp::Insert(first));
    let single = session.song_snapshot();

    let added = compare(&no_curve, &single);
    let [row] = added.as_slice() else {
        panic!("one new pan curve: {added:?}");
    };
    assert_eq!(row.key(), key);
    assert!(row.before().is_none());
    let side = row.after().unwrap();
    assert_eq!(side.track, Some(track));
    assert!(side.range.is_none());
    assert_eq!(
        side.value,
        MusicValue::Automation {
            enabled: true,
            points: 1,
            changed: Some(first),
            plugin: None,
        }
    );

    let tail = AutomationPoint::new(1920, 20., Interpolation::Smooth);
    automate(&mut session, pan, AutomationOp::Insert(tail));
    let enabled = session.song_snapshot();
    let appended = compare(&single, &enabled);
    let [row] = appended.as_slice() else {
        panic!("one pan curve with another point: {appended:?}");
    };
    assert_eq!(row.key(), key);
    assert_eq!(
        row.before().unwrap().value,
        MusicValue::Automation {
            enabled: true,
            points: 1,
            changed: None,
            plugin: None,
        }
    );
    assert_eq!(
        row.after().unwrap().value,
        MusicValue::Automation {
            enabled: true,
            points: 2,
            changed: Some(tail),
            plugin: None,
        }
    );

    automate(&mut session, pan, AutomationOp::SetEnabled(false));
    let disabled = compare(&enabled, &session.song_snapshot());
    let [row] = disabled.as_slice() else {
        panic!("one pan read state change: {disabled:?}");
    };
    assert_eq!(row.key(), key);
    for (side, enabled) in [(row.before(), true), (row.after(), false)] {
        assert_eq!(
            side.unwrap().value,
            MusicValue::Automation {
                enabled,
                points: 2,
                changed: None,
                plugin: None,
            }
        );
    }
}

#[test]
fn music_solo_covers_other_routes_while_mute_targets_its_track() {
    let mut session = Session::empty();
    midi(
        &mut session,
        vec![
            piano_clip(960, vec![note(0, 96)], vec![]),
            piano_clip(4800, vec![note(0, 96)], vec![]),
        ],
    );
    let tracks = [session.channels()[0].id(), session.channels()[1].id()];
    let before = session.song_snapshot();
    session.execute(Command::Solo(tracks[0])).unwrap();
    let solo = session.song_snapshot();
    let changes = compare(&before, &solo);
    let [row] = changes.as_slice() else {
        panic!("one solo edit: {changes:?}");
    };
    assert_eq!(
        row.key(),
        MusicChangeKey::Channel(tracks[0], ChannelProperty::Solo)
    );
    assert_eq!(row.before().unwrap().value, MusicValue::Toggle(false));
    assert_eq!(row.after().unwrap().value, MusicValue::Toggle(true));
    assert_eq!(affected(&changes).tracks, BTreeSet::from(tracks));
    assert_eq!(
        affected(&changes).time,
        Some(pulses(session.tempo(), 960, 5760).time)
    );

    session.execute(Command::Undo).unwrap();
    session.execute(Command::Mute(tracks[0])).unwrap();
    let changes = compare(&before, &session.song_snapshot());
    let [row] = changes.as_slice() else {
        panic!("one mute edit: {changes:?}");
    };
    assert_eq!(
        row.key(),
        MusicChangeKey::Channel(tracks[0], ChannelProperty::Mute)
    );
    assert_eq!(row.before().unwrap().value, MusicValue::Toggle(false));
    assert_eq!(row.after().unwrap().value, MusicValue::Toggle(true));
    assert_eq!(affected(&changes).tracks, BTreeSet::from([tracks[0]]));
    assert_eq!(range(row.after()), &pulses(session.tempo(), 960, 1920));
}

#[test]
fn opening_a_member_of_a_muted_group_is_one_mute_change() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    let operation = RoutingOp::AddGroup {
        name: "Bus".into(),
        members: vec![track],
    };
    let edit = RoutingEdit::new(&session, operation);
    session.execute(Command::Routing(edit)).unwrap();
    let group = session.channel(track).unwrap().output();
    session.execute(Command::Mute(group)).unwrap();
    let muted = session.song_snapshot();
    session.execute(Command::Mute(track)).unwrap();
    let changes = compare(&muted, &session.song_snapshot());
    let [row] = changes.as_slice() else {
        panic!("one mute edit: {changes:?}");
    };
    assert_eq!(
        row.key(),
        MusicChangeKey::Channel(track, ChannelProperty::Mute)
    );
    assert_eq!(row.before().unwrap().value, MusicValue::Toggle(true));
    assert_eq!(row.after().unwrap().value, MusicValue::Toggle(false));

    let opened = session.song_snapshot();
    session.execute(Command::SoloSafe(track)).unwrap();
    let changes = compare(&opened, &session.song_snapshot());
    let [row] = changes.as_slice() else {
        panic!("one solo safe edit: {changes:?}");
    };
    assert_eq!(
        row.key(),
        MusicChangeKey::Channel(track, ChannelProperty::SoloSafe)
    );
    assert_eq!(row.after().unwrap().value, MusicValue::Toggle(true));
}

#[test]
fn music_relink_ignores_path_only_but_not_a_changed_fingerprint() {
    let mut session = Session::empty();
    let clip = import(&mut session);
    let Material::Wav(media) = *session.clips()[0].material() else {
        panic!("expected WAV")
    };
    let original = session.song_snapshot();
    let epoch = SystemTime::UNIX_EPOCH;
    let relocate = |session: &mut Session, name, modified| {
        session
            .execute(Command::RelinkMedia(MediaRelink::new(
                session,
                RelinkAction::Locate,
                vec![(media, wav(name, modified))],
            )))
            .unwrap();
    };
    relocate(&mut session, "moved.wav", epoch);
    let relocated = session.song_snapshot();
    assert!(compare(&original, &relocated).is_empty());
    relocate(
        &mut session,
        "replacement.wav",
        epoch + std::time::Duration::from_secs(60),
    );
    let changes = compare(&relocated, &session.song_snapshot());
    let [row] = changes.as_slice() else {
        panic!("changed source: {changes:?}")
    };
    assert_eq!(row.key(), MusicChangeKey::Clip(clip, ClipProperty::Source));
    assert_eq!(row.kind(), MusicChangeKind::Changed);
}

#[test]
fn music_cc_ranges_follow_the_same_channel_controller_to_its_next_point() {
    let mut session = Session::empty();
    let cc = vec![
        CcInput::new(0, 64, 100, 127),
        CcInput::new(1, 64, 150, 0),
        CcInput::new(0, 7, 200, 100),
        CcInput::new(0, 64, 450, 0),
    ];
    midi(&mut session, vec![piano_clip(960, vec![], cc)]);
    let clip = &session.clips()[0];
    let id = clip.id();
    let Material::Midi(phrase) = clip.material() else {
        panic!("expected MIDI")
    };
    let (first, last) = (phrase.cc()[0].id, phrase.cc()[3].id);
    let initial = session.song_snapshot();
    midi(
        &mut session,
        vec![MidiOp::Patch {
            clip: id,
            changes: vec![
                MidiChange::UpdateCc(first, CcInput::new(0, 64, 100, 0)),
                MidiChange::Delete(last),
            ],
        }],
    );
    let changes = compare(&initial, &session.song_snapshot());
    let [value, removed] = changes.as_slice() else {
        panic!("CC edits: {changes:?}")
    };
    assert_eq!(value.key(), MusicChangeKey::Cc(first, CcProperty::Value));
    assert_eq!(range(value.before()), &pulses(session.tempo(), 1060, 1410));
    assert_eq!(range(value.after()), &pulses(session.tempo(), 1060, 1920));
    assert_eq!(
        removed.key(),
        MusicChangeKey::Cc(last, CcProperty::Presence)
    );
    assert_eq!(removed.kind(), MusicChangeKind::Removed);
    assert_eq!(
        range(removed.before()),
        &pulses(session.tempo(), 1410, 1920)
    );
}

#[test]
fn music_rows_order_by_track_then_time_then_id() {
    let mut session = Session::empty();
    let empty = session.song_snapshot();
    midi(
        &mut session,
        vec![
            piano_clip(960, vec![note(400, 60), note(0, 61), note(0, 62)], vec![]),
            piano_clip(0, vec![note(0, 63)], vec![]),
        ],
    );
    let song = session.song_snapshot();
    let (a, b) = (session.channels()[0].id(), session.channels()[1].id());
    let note_order = |rows: &[MusicChange]| {
        rows.iter()
            .filter_map(|row| match row.key() {
                MusicChangeKey::Note(id, NoteProperty::Presence) => {
                    Some((row.affected_tracks().next().unwrap(), id))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let expected = [
        (a, EventId(2)),
        (a, EventId(3)),
        (a, EventId(1)),
        (b, EventId(4)),
    ];
    assert_eq!(note_order(&compare(&empty, &song)), expected);
    assert_eq!(note_order(&compare(&song, &empty)), expected);
}

#[test]
fn music_compares_inactive_wav_and_midi_takes_without_timeline_clip_rows() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let wav_track = session.channels()[0].id();
    midi(
        &mut session,
        vec![MidiOp::AddTrack {
            name: "Piano".into(),
            clips: vec![],
        }],
    );
    let midi_track = session.channels()[1].id();
    let before = session.song_snapshot();
    let source = SourceInfo::new(
        wav("lane.wav", SystemTime::UNIX_EPOCH).path().to_owned(),
        58 + 48_000 * 4,
        SystemTime::UNIX_EPOCH,
        48_000,
        1,
        48_000,
        PcmFormat::F32,
    );
    session
        .execute(Command::RecordPass(
            RecordedPass::new(
                session.origin(),
                session.revision(),
                seconds(1)..seconds(2),
                vec![RecordedTrack::new(wav_track, source, Time::ZERO)],
            )
            .with_activation(false),
        ))
        .unwrap();
    midi(
        &mut session,
        vec![MidiOp::Record {
            track: midi_track,
            mode: MidiRecordMode::Takes,
            pass: MidiRecordedPass::new(0, 960, vec![note(0, 90)], vec![]).with_activation(false),
        }],
    );
    let changes = compare(&before, &session.song_snapshot());
    let [wav, midi] = changes.as_slice() else {
        panic!("only hidden takes were added: {changes:?}")
    };
    assert_eq!(
        wav.key(),
        MusicChangeKey::Take(session.takes()[0].id(), TakeProperty::Presence)
    );
    assert!(matches!(
        wav.after().unwrap().value,
        MusicValue::WavTake {
            kind: TakeKind::Recorded,
            ..
        }
    ));
    assert_eq!(range(wav.after()).time, seconds(1)..seconds(2));
    assert_eq!(
        midi.key(),
        MusicChangeKey::Take(session.midi_takes()[0].id(), TakeProperty::Presence)
    );
    assert!(
        matches!(&midi.after().unwrap().value, MusicValue::MidiTake(take) if take.kind() == TakeKind::Recorded && take.clips()[0].phrase().notes()[0].velocity == 90)
    );
    assert_eq!(range(midi.after()), &pulses(session.tempo(), 0, 960));
    assert_eq!(
        affected(&changes).tracks,
        BTreeSet::from([wav_track, midi_track])
    );
}

#[test]
fn music_output_and_sidechain_changes_are_rows_apart_from_insert_state() {
    let mut session = Session::empty();
    for _ in 0..2 {
        session.execute(Command::AddAudioTrack).unwrap();
    }
    // `track` listens to the group, so only another track can play into it.
    let [track, member] = [0, 1].map(|ix| session.channels()[ix].id());
    let route = |session: &mut Session, op| {
        session
            .execute(Command::Routing(RoutingEdit::new(session, op)))
            .unwrap();
    };
    route(
        &mut session,
        RoutingOp::AddGroup {
            name: "Drums".into(),
            members: Vec::new(),
        },
    );
    let group = session.channels()[2].id();
    let key = AuKey::new(
        u32::from_be_bytes(*b"aufx"),
        u32::from_be_bytes(*b"dely"),
        u32::from_be_bytes(*b"appl"),
    );
    let unit = PluginState::new(
        PluginKey::AudioUnit {
            component: key,
            version: 1,
        },
        "Duck",
        Arc::from([1]),
    );
    route(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit,
        },
    );
    let device = session.channel(track).unwrap().inserts()[0];
    let before = session.song_snapshot();
    route(
        &mut session,
        RoutingOp::SetSidechain {
            channel: track,
            device,
            source: Some(group),
        },
    );
    let sidechain = |source, source_name: Option<&str>| MusicValue::Sidechain {
        name: "Duck".into(),
        source,
        source_name: source_name.map(Arc::from),
    };
    let key = MusicChangeKey::Channel(track, ChannelProperty::Sidechain(device));
    let changes = compare(&before, &session.song_snapshot());
    let [row] = changes.as_slice() else {
        panic!("only the sidechain changed: {changes:?}")
    };
    assert_eq!(row.key(), key);
    assert_eq!(row.before().unwrap().value, sidechain(None, None));
    assert_eq!(
        row.after().unwrap().value,
        sidechain(Some(group), Some("Drums"))
    );

    let listening = session.song_snapshot();
    route(
        &mut session,
        RoutingOp::SetOutput {
            channel: member,
            output: group,
        },
    );
    session
        .execute(Command::Set(Param::Gain(group), -6.))
        .unwrap();
    let changes = compare(&listening, &session.song_snapshot());
    let row = |key| changes.iter().find(|change| change.key() == key).unwrap();
    let output = row(MusicChangeKey::Channel(member, ChannelProperty::Output));
    for (side, target, name) in [
        (output.before(), ChannelId::Master, "Master"),
        (output.after(), group, "Drums"),
    ] {
        let value = MusicValue::Output {
            target,
            name: name.into(),
        };
        assert_eq!(side.unwrap().value, value);
    }
    let level = ChannelProperty::Value(Param::Gain(group));
    let level = row(MusicChangeKey::Channel(group, level));
    assert!(level.affected_tracks().any(|id| id == member));

    route(&mut session, RoutingOp::RemoveGroup(group));
    let changes = compare(&before, &session.song_snapshot());
    let row = changes.iter().find(|change| change.key() == key).unwrap();
    assert_eq!(row.after().unwrap().value, sidechain(Some(group), None));
}

#[test]
fn tempo_map_audio_compares_anchors_and_placement_not_derived_seconds() {
    let mut session = Session::empty();
    session
        .execute(Command::Import(ImportBatch::new(
            session.origin(),
            session.revision(),
            vec![wav("take.wav", SystemTime::UNIX_EPOCH)],
            seconds(2),
            Placement::SeparateTracks,
        )))
        .unwrap();
    let clip = session.clips()[0].id();
    let track = session.clips()[0].channel();
    let media = session.media_sources()[0].id();
    let timing = |session: &mut Session, change| {
        let edit = TimingEdit::new(session, change).unwrap();
        session.execute(Command::Timing(Box::new(edit))).unwrap();
    };
    let keys = |session: &Session, before: &SongSnapshot| -> Vec<MusicChangeKey> {
        compare(before, &session.song_snapshot())
            .iter()
            .map(MusicChange::key)
            .collect()
    };

    // The audio follows: its seconds change with the tempo, its anchor does not.
    let before = session.song_snapshot();
    session.execute(Command::SetTempo(96)).unwrap();
    assert_eq!(keys(&session, &before), [MusicChangeKey::Tempo]);

    // Another mode anchors the same start in other terms, which is not a move.
    let before = session.song_snapshot();
    timing(
        &mut session,
        TimingChange::TrackMode(track, AudioTempo::Fixed),
    );
    assert_eq!(
        keys(&session, &before),
        [MusicChangeKey::Channel(track, ChannelProperty::TempoMode)]
    );

    let before = session.song_snapshot();
    timing(&mut session, TimingChange::Speed(clip, 2_000_000));
    assert_eq!(
        keys(&session, &before),
        [MusicChangeKey::Clip(clip, ClipProperty::Placement)]
    );

    let before = session.song_snapshot();
    let constant = FileTiming::Constant(TempoRate::from_bpm(120.).unwrap());
    timing(
        &mut session,
        TimingChange::File(media, Some(constant.clone())),
    );
    let changes = compare(&before, &session.song_snapshot());
    let [row] = changes.as_slice() else {
        panic!("one file tempo: {changes:?}")
    };
    assert_eq!(row.key(), MusicChangeKey::FileTiming(media));
    assert_eq!(
        row.after().unwrap().value,
        MusicValue::FileTiming(Some(constant))
    );
    assert!(row.affected_tracks().eq([track]));
}

#[test]
fn tempo_map_meter_and_marker_columns_compare_apart_from_tempo() {
    let mut session = Session::empty();
    let old = session.song_snapshot();
    let timing = |session: &mut Session, change| {
        let edit = TimingEdit::new(session, change).unwrap();
        session.execute(Command::Timing(Box::new(edit))).unwrap();
    };
    let meters = session
        .tempo()
        .with_meter(None, MeterChange::new(3, 3, 4).unwrap())
        .unwrap();
    timing(&mut session, TimingChange::Map(meters));
    let marker = Marker::new(Uuid::new_v4(), "Chorus".into(), 3_840).unwrap();
    let markers = MarkerTrack::new(MarkerBase::Musical, vec![marker]).unwrap();
    timing(&mut session, TimingChange::Markers(markers.clone()));

    // A time signature change is not a tempo change, and neither column is heard as a range.
    let changes = compare(&old, &session.song_snapshot());
    assert_eq!(changes.len(), 2);
    let column = |key| changes.iter().find(|change| change.key() == key).unwrap();
    let meter = column(MusicChangeKey::Meter);
    let marked = column(MusicChangeKey::Markers);
    assert_eq!(
        meter.after().unwrap().value,
        MusicValue::Meter(session.tempo().meters().into())
    );
    assert_eq!(marked.after().unwrap().value, MusicValue::Markers(markers));
    // Bar 3 in 4/4, and the marker's own pulse.
    assert_eq!(range(meter.after()), &pulses(session.tempo(), 7_680, 7_680));
    assert_eq!(
        range(marked.before()),
        &pulses(session.tempo(), 3_840, 3_840)
    );
    assert_eq!(affected(&changes), AffectedMusic::default());
}

#[test]
fn tempo_map_review_marker_base_change_keeps_a_location() {
    let mut session = Session::empty();
    let timing = |session: &mut Session, markers| {
        let edit = TimingEdit::new(session, TimingChange::Markers(markers)).unwrap();
        session.execute(Command::Timing(Box::new(edit))).unwrap();
    };
    // Pulse 0 and tick 0 are the same number, so only the base of the column differs.
    let intro = Marker::new(Uuid::new_v4(), "Intro".into(), 0).unwrap();
    let musical = MarkerTrack::new(MarkerBase::Musical, vec![intro]).unwrap();
    timing(&mut session, musical.clone());
    let before = session.song_snapshot();
    let seconds = musical
        .with_base(MarkerBase::Seconds, session.tempo())
        .unwrap();
    timing(&mut session, seconds);

    let changes = compare(&before, &session.song_snapshot());
    let [row] = changes.as_slice() else {
        panic!("one marker column: {changes:?}")
    };
    assert_eq!(row.key(), MusicChangeKey::Markers);
    for side in [row.before(), row.after()] {
        assert_eq!(range(side).time, Time::ZERO..Time::ZERO);
    }
}
