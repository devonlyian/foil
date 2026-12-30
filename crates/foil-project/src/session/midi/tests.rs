use std::fs;

use serde_json::{Value, json};
use tempfile::tempdir;

use super::*;
use crate::session::{
    editing::{ClipEdit, Edge, Operation, Selection},
    fixtures::{NEW_TRACK, add, at, source},
    proposal::{EditScope, ProposalOperation, RequestScope},
    routing::{AuKey, MAX_PLUGIN_STATE_BYTES, PluginKey},
    storage::{SaveTarget, read_project, save_project, write_recovery},
};
use crate::time::Transition;

fn phrase(clip: &Clip) -> &MidiPhrase {
    let Material::Midi(phrase) = clip.material() else {
        panic!("expected MIDI");
    };
    phrase
}

fn piano(clips: Vec<MidiClipInput>) -> MidiOp {
    MidiOp::AddTrack {
        name: Arc::from(PIANO_NAME),
        clips,
    }
}

fn input(start: u64, length: u64, notes: Vec<NoteInput>, cc: Vec<CcInput>) -> MidiClipInput {
    MidiClipInput::new("Keys", start, length, notes, cc)
}

fn run(session: &mut Session, operations: Vec<MidiOp>) -> Result<(), EditError> {
    session.execute(Command::Midi(MidiEdit::new(session, operations)))
}

fn edit(session: &mut Session, operation: Operation) -> Result<(), EditError> {
    session.execute(Command::EditClips(ClipEdit::new(session, operation)))
}

fn au_unit(component_type: [u8; 4], state: Arc<[u8]>) -> PluginState {
    PluginState::new(
        PluginKey::AudioUnit {
            component: AuKey::new(
                u32::from_be_bytes(component_type),
                u32::from_be_bytes(*b"keys"),
                u32::from_be_bytes(*b"test"),
            ),
            version: 1,
        },
        "Test Keys",
        state,
    )
}

fn keys_clip() -> MidiClipInput {
    input(
        0,
        MIDI_PPQ,
        vec![NoteInput::new(0, 60, 0, 480, 90)],
        vec![CcInput::new(0, 64, 240, 127)],
    )
}

#[test]
fn au_instrument_track_clip_and_device_share_one_undo_and_redo() {
    let mut session = Session::empty();
    run(&mut session, vec![piano(vec![keys_clip()])]).unwrap();
    let piano_clip = Arc::clone(&session.clips()[0]);
    let piano_track = session.channel(piano_clip.channel()).unwrap();
    assert_eq!(piano_track.instrument(), Some(PIANO_NAME));
    assert_eq!(piano_track.instrument_device(), None);

    let unit = au_unit(*b"aumu", Arc::from([0, 23, 255]));
    let create = |session: &Session| {
        Command::Midi(MidiEdit::new_plugin_track(
            session,
            unit.clone(),
            keys_clip(),
        ))
    };
    session.execute(create(&session)).unwrap();
    let first = Arc::clone(&session.clips()[1]);
    let track = session.channel(first.channel()).unwrap();
    assert_eq!(track.name(), unit.name());
    assert_eq!(track.instrument(), Some(unit.name()));
    assert!(track.inserts().is_empty());
    let device = track.instrument_device().unwrap();
    assert_eq!(session.plugin_state(device), Some(&unit));
    assert_eq!(first.time_range(), Some(Time::ZERO..session.end_time()));
    assert_eq!(session.end_time().ticks(), TICKS_PER_SECOND / 2);
    let note = phrase(&first).notes()[0];
    assert_eq!(note, NoteInput::new(0, 60, 0, 480, 90).with_id(note.id));
    let cc = phrase(&first).cc()[0];
    assert_eq!(cc, CcInput::new(0, 64, 240, 127).with_id(cc.id));

    session.execute(create(&session)).unwrap();
    let second = Arc::clone(&session.clips()[2]);
    let second_device = session
        .channel(second.channel())
        .unwrap()
        .instrument_device()
        .unwrap();
    assert_ne!(device, second_device);
    assert_eq!(session.plugin_state(second_device), Some(&unit));

    session.execute(Command::Undo).unwrap();
    assert!(session.clip(second.id()).is_none());
    assert!(session.channel(second.channel()).is_none());
    assert!(session.plugin_state(second_device).is_none());
    assert_eq!(session.plugin_state(device), Some(&unit));
    session.execute(Command::Undo).unwrap();
    assert!(session.clip(first.id()).is_none());
    assert!(session.channel(first.channel()).is_none());
    assert!(session.plugin_state(device).is_none());
    assert_eq!(session.clip(piano_clip.id()), Some(&piano_clip));

    for (clip, device) in [(&first, device), (&second, second_device)] {
        session.execute(Command::Redo).unwrap();
        assert_eq!(session.clip(clip.id()), Some(clip));
        let track = session.channel(clip.channel()).unwrap();
        assert_eq!(track.instrument_device(), Some(device));
        assert_eq!(session.plugin_state(device), Some(&unit));
    }
}

#[test]
fn au_instrument_track_rejects_invalid_unit_or_clip_and_stale_edit_atomically() {
    let mut session = Session::empty();
    for (unit, clip, error) in [
        (
            au_unit(*b"aumf", Arc::from([])),
            keys_clip(),
            EditError::InvalidPlugin,
        ),
        (
            au_unit(*b"aumu", vec![0; MAX_PLUGIN_STATE_BYTES + 1].into()),
            keys_clip(),
            EditError::PluginStateSize,
        ),
        (
            au_unit(*b"aumu", Arc::from([])),
            input(0, 1, vec![NoteInput::new(0, 60, 0, 2, 90)], vec![]),
            EditError::InvalidMidi,
        ),
    ] {
        let edit = MidiEdit::new_plugin_track(&session, unit, clip);
        assert_eq!(session.execute(Command::Midi(edit)), Err(error));
        assert_eq!(session.revision(), 0);
        assert_eq!(session.source_count(), 0);
        assert!(session.clips().is_empty());
        assert!(session.mix.units.is_empty());
    }

    let stale = MidiEdit::new_plugin_track(&session, au_unit(*b"aumu", Arc::from([])), keys_clip());
    run(&mut session, vec![piano(vec![keys_clip()])]).unwrap();
    assert_eq!(
        session.execute(Command::Midi(stale)),
        Err(EditError::StaleMidiEdit)
    );
    assert_eq!(session.revision(), 1);
    assert_eq!(session.source_count(), 1);
    assert!(session.mix.units.is_empty());
}

#[test]
fn au_instrument_track_is_refused_by_proposal_even_with_creation_permission() {
    let session = Session::empty();
    let scope = EditScope::new(
        RequestScope::new(&session, Uuid::new_v4(), Time::ZERO, 0..MIDI_PPQ),
        [ProposalOperation::CreateInstrument],
    );
    let piano = MidiEdit::new(&session, vec![piano(vec![keys_clip()])]);
    session.propose_midi(&scope, piano).unwrap();

    let edit = MidiEdit::new_plugin_track(&session, au_unit(*b"aumu", Arc::from([])), keys_clip());
    assert_eq!(
        session.propose_midi(&scope, edit).unwrap_err(),
        EditError::Unavailable
    );
}

#[test]
fn eight_bars_at_92_bpm_round_trip_last_note_cc_and_velocity() {
    let mut session = Session::empty();
    let length = 8 * 4 * MIDI_PPQ;
    assert_eq!(length, 30_720);
    let edit = MidiEdit::new(
        &session,
        vec![
            MidiOp::SetTempo(92),
            piano(vec![input(
                0,
                length,
                vec![NoteInput::new(2, 69, length - 1, 1, 94)],
                vec![CcInput::new(2, 64, length - 1, 127)],
            )]),
        ],
    );
    let delta = session.preview_midi(&edit).unwrap();
    assert_eq!(delta.after()[0].pulse_range(), Some(0..30_720));
    assert!(session.clips().is_empty());
    assert_eq!(session.tempo().initial_rate().bpm(), 120.);
    session.execute(Command::Midi(edit)).unwrap();
    assert_eq!((session.revision(), session.structure_revision()), (1, 1));
    assert_eq!(session.end_time().ticks(), 589_022_609);
    assert_eq!(
        session.tempo().pulse_at(session.end_time()).unwrap(),
        30_720
    );
    let track = &session.channels()[0];
    assert_eq!(track.instrument(), Some(PIANO_NAME));
    assert!(!track.is_audio_track());
    let id = session.clips()[0].id();
    let param = Param::Velocity(id);
    session.execute(Command::Set(param, 150.)).unwrap();
    assert_eq!(session.structure_revision(), 2);
    assert_eq!(
        effective_velocity(phrase(&session.clips()[0]).notes()[0].velocity, 150),
        127
    );
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.value(param), Some(100.));
    session.execute(Command::Redo).unwrap();

    let folder = tempdir().unwrap();
    let snapshot = session.to_project_file().unwrap();
    let path = save_project(
        snapshot.clone(),
        SaveTarget::New(folder.path().join("Song")),
    )
    .unwrap();
    let recovery = folder.path().join("song.foil-recovery");
    write_recovery(snapshot, &recovery, None).unwrap();
    let json: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(json["tracks"][0]["instrument"], PIANO_ID);
    assert_eq!(json["clips"], json!([]));
    assert_eq!(json["media"], json!([]));
    for path in [path, recovery] {
        let file = read_project(&path).unwrap();
        let restored = Session::from_project_file(file, None, Vec::new()).unwrap();
        let clip = restored.clip(id).unwrap();
        assert_eq!(restored.tempo().initial_rate().bpm(), 92.);
        assert_eq!(clip.pulse_range(), Some(0..length));
        assert_eq!(
            phrase(clip).notes(),
            &[NoteInput::new(2, 69, length - 1, 1, 94).with_id(EventId(1))]
        );
        assert_eq!(
            phrase(clip).cc(),
            &[CcInput::new(2, 64, length - 1, 127).with_id(EventId(2))]
        );
        assert_eq!(restored.reset_value(param), Some(100.));
        assert_eq!(restored.value(param), Some(150.));
    }
}

#[test]
fn tempo_changes_only_musical_positions_cache_and_end() {
    let mut session = Session::empty();
    add(
        &mut session,
        vec![source("voice.wav", 48_000, 4800)],
        at(1),
        NEW_TRACK,
    );
    let track = session.clips()[0].channel();
    let fixed = timing::TimingEdit::new(
        &session,
        timing::TimingChange::TrackMode(track, AudioTempo::Fixed),
    )
    .unwrap();
    session.execute(Command::Timing(Box::new(fixed))).unwrap();
    let wav = Arc::clone(&session.clips()[0]);
    run(
        &mut session,
        vec![piano(vec![input(15_360, 15_360, Vec::new(), Vec::new())])],
    )
    .unwrap();
    let midi = session.clips()[1].id();
    let old_end = session.end_time();
    assert_eq!(old_end, at(16));
    let structure = session.structure_revision();
    session.execute(Command::SetTempo(60)).unwrap();
    assert_eq!(session.end_time(), at(32));
    assert_eq!(
        session.clip(midi).unwrap().time_range(),
        Some(at(16)..at(32))
    );
    assert_eq!(
        session.clip(midi).unwrap().beat_range(session.tempo()),
        16.0..32.0
    );
    assert!(Arc::ptr_eq(&session.clips()[0], &wav));
    assert_eq!(session.clips()[0].time_range().unwrap().start, at(1));
    assert_eq!(session.structure_revision(), structure + 1);
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.end_time(), old_end);
    assert_eq!(
        session.clip(midi).unwrap().time_range(),
        Some(at(8)..at(16))
    );
    session.execute(Command::SetTempo(u16::MAX)).unwrap();
    assert_eq!(session.end_time(), wav.time_range().unwrap().end);
    assert_eq!(
        session.clip(midi).unwrap().pulse_range(),
        Some(15_360..30_720)
    );
}

#[test]
fn invalid_batch_is_atomic_and_undo_does_not_reuse_event_or_track_ids() {
    let mut session = Session::empty();
    let make = || {
        piano(vec![input(
            0,
            100,
            vec![NoteInput::new(0, 60, 0, 1, 80)],
            Vec::new(),
        )])
    };
    let error = run(
        &mut session,
        vec![
            make(),
            piano(vec![input(
                0,
                100,
                vec![NoteInput::new(0, 60, 99, 2, 80)],
                Vec::new(),
            )]),
        ],
    );
    assert_eq!(error, Err(EditError::InvalidMidi));
    assert_eq!(session.revision(), 0);
    assert_eq!(session.channels().len(), 1);
    assert!(session.clips().is_empty());

    run(&mut session, vec![make()]).unwrap();
    let first = Arc::clone(&session.clips()[0]);
    let note = phrase(&first).notes()[0];
    assert_eq!(note.id, EventId(1));
    let patch = |changes| MidiOp::Patch {
        clip: first.id(),
        changes,
    };
    let stale = MidiEdit::new(&session, vec![make()]);
    run(
        &mut session,
        vec![patch(vec![MidiChange::UpdateNote(
            note.id,
            NoteInput::new(0, 60, 0, 1, 80),
        )])],
    )
    .unwrap();
    assert_eq!(session.revision(), 1);
    let collision = CcInput::new(0, 64, 1, 127);
    assert_eq!(
        run(
            &mut session,
            vec![patch(vec![
                MidiChange::InsertCc(collision),
                MidiChange::InsertCc(collision)
            ])]
        ),
        Err(EditError::InvalidMidi)
    );
    assert_eq!(
        run(
            &mut session,
            vec![patch(vec![MidiChange::Delete(EventId(999))])]
        ),
        Err(EditError::InvalidMidi)
    );
    let overlapping = input(99, 1, Vec::new(), Vec::new());
    assert_eq!(
        run(
            &mut session,
            vec![MidiOp::AddClip {
                track: first.channel(),
                clip: overlapping
            }]
        ),
        Err(EditError::MidiOverlap)
    );
    session.execute(Command::Undo).unwrap();
    assert_eq!(
        session.execute(Command::Midi(stale)),
        Err(EditError::StaleMidiEdit)
    );
    run(&mut session, vec![make()]).unwrap();
    let replacement = &session.clips()[0];
    assert!(replacement.id() > first.id());
    assert!(replacement.channel() > first.channel());
    assert!(phrase(replacement).notes()[0].id > note.id);
}

#[test]
fn split_crops_notes_and_restores_cc_then_paste_uses_new_ids_at_current_tempo() {
    let mut session = Session::empty();
    run(
        &mut session,
        vec![
            MidiOp::SetTempo(92),
            piano(vec![input(
                31,
                200,
                vec![
                    NoteInput::new(0, 60, 10, 150, 80),
                    NoteInput::new(0, 60, 100, 80, 62),
                ],
                vec![
                    CcInput::new(0, 64, 20, 127),
                    CcInput::new(0, 11, 40, 30),
                    CcInput::new(0, 11, 100, 120),
                    CcInput::new(0, 64, 150, 0),
                ],
            )]),
        ],
    )
    .unwrap();
    let original = Arc::clone(&session.clips()[0]);
    let id = original.id();
    let track = original.channel();
    let at = |session: &Session, pulse| session.tempo().time_at_pulse(pulse).unwrap();
    let split = at(&session, 131).checked_add(Time::from_ticks(1)).unwrap();
    session
        .execute(Command::Set(Param::Velocity(id), 135.))
        .unwrap();
    edit(
        &mut session,
        Operation::Split {
            clips: vec![id],
            at: split,
        },
    )
    .unwrap();
    let [left, right] = session.clips() else {
        panic!("expected two clips");
    };
    let right_id = right.id();
    assert_eq!(left.pulse_range(), Some(31..131));
    assert_eq!(right.pulse_range(), Some(131..231));
    assert_eq!(left.id(), id);
    let l = phrase(left);
    let r = phrase(right);
    assert_eq!(l.notes()[0].id, phrase(&original).notes()[0].id);
    assert_eq!(l.notes()[0].duration_pulses, 90);
    assert_eq!(
        r.notes()
            .iter()
            .map(|note| (note.start_pulse, note.duration_pulses))
            .collect::<Vec<_>>(),
        [(0, 60), (0, 80)]
    );
    assert!(r.notes()[0].id > l.notes()[0].id);
    let expected = |point: &MidiCc| (point.pulse, point.controller, point.value);
    assert_eq!(
        r.cc().iter().map(expected).collect::<Vec<_>>(),
        [(0, 11, 120), (0, 64, 127), (50, 64, 0)]
    );
    assert_eq!(session.value(right.param()), Some(135.));
    assert_eq!(session.reset_value(right.param()), Some(100.));
    let selection = Selection::Clips(vec![right_id]);
    let clipboard = Arc::new(session.copy_clips(&selection).unwrap());
    session.execute(Command::SetTempo(60)).unwrap();
    let paste = at(&session, 1000);
    edit(
        &mut session,
        Operation::Paste {
            content: clipboard,
            at: paste,
            track,
        },
    )
    .unwrap();
    let pasted = session.clips().last().unwrap();
    assert_eq!(pasted.pulse_range(), Some(1000..1100));
    assert!(phrase(pasted).notes()[0].id > phrase(session.clip(right_id).unwrap()).notes()[1].id);
    session.execute(Command::Undo).unwrap();
    session.execute(Command::Undo).unwrap();
    session.execute(Command::Undo).unwrap();
    assert_eq!(phrase(&session.clips()[0]), phrase(&original));
    assert_eq!(session.value(Param::Velocity(id)), Some(135.));
}

#[test]
fn moved_midi_keeps_pulse_length_and_ids_and_incompatible_paste_is_atomic() {
    let mut session = Session::empty();
    run(
        &mut session,
        vec![
            MidiOp::SetTempo(92),
            piano(vec![input(
                6,
                41,
                vec![NoteInput::new(0, 42, 1, 40, 90)],
                Vec::new(),
            )]),
        ],
    )
    .unwrap();
    add(
        &mut session,
        vec![source("voice.wav", 48_000, 4800)],
        at(0),
        NEW_TRACK,
    );
    run(&mut session, vec![piano(Vec::new())]).unwrap();
    let [piano, wav, third, _] = session.channels() else {
        panic!("expected source rows and Master");
    };
    let (piano, wav, third) = (piano.id(), wav.id(), third.id());
    let initial = Arc::clone(&session.clips()[0]);
    let at_pulse = |pulse| TempoMap::demo().time_at_pulse(pulse).unwrap();
    edit(
        &mut session,
        Operation::Move {
            selection: Selection::Clips(vec![initial.id()]),
            at: at_pulse(71).checked_add(Time::from_ticks(1)).unwrap(),
            track: piano,
        },
    )
    .unwrap();
    let moved = &session.clips()[0];
    assert_eq!(moved.pulse_range(), Some(71..112));
    assert_eq!(phrase(moved), phrase(&initial));
    let content = Arc::new(
        session
            .copy_clips(&Selection::Range {
                tracks: vec![piano, wav],
                time: Time::ZERO..at(1),
            })
            .unwrap(),
    );
    assert!(!content.can_paste(&session, wav));
    let revision = session.revision();
    assert_eq!(
        edit(
            &mut session,
            Operation::Paste {
                content,
                at: at(2),
                track: wav
            }
        ),
        Err(EditError::TrackBounds)
    );
    assert_eq!(session.revision(), revision);
    assert_eq!(session.channels()[2].id(), third);
    let end = at_pulse(116);
    edit(
        &mut session,
        Operation::Trim {
            clip: initial.id(),
            edge: Edge::End,
            at: end,
        },
    )
    .unwrap();
    assert_eq!(session.clips()[0].pulse_range(), Some(71..116));
    assert_eq!(phrase(&session.clips()[0]), phrase(&initial));
}

#[test]
fn v3_rejects_malformed_midi_and_legacy_files_reject_midi_fields() {
    let mut session = Session::empty();
    run(
        &mut session,
        vec![piano(vec![input(
            0,
            50,
            vec![
                NoteInput::new(1, 64, 0, 2, 10),
                NoteInput::new(0, 70, 2, 2, 10),
            ],
            vec![CcInput::new(0, 64, 4, 100)],
        )])],
    )
    .unwrap();
    let original = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    let loaded = |value| {
        let parsed = serde_json::from_value(value).map_err(storage::StorageError::from)?;
        Session::from_project_file(parsed, None, vec![])
    };
    let cases: [fn(&mut Value); 10] = [
        |v| {
            v["midi_clips"][0]["notes"][0]["duration_pulses"] = 0.into();
        },
        |v| {
            v["midi_clips"][0]["notes"][0]["id"] = 3.into();
        },
        |v| {
            v["midi_clips"][0]["notes"][0]["start_pulse"] = 3.into();
        },
        |v| {
            v["midi_clips"][0]["notes"][0]["velocity"] = 128.into();
        },
        |v| {
            v["midi_clips"][0]["cc"][0]["pulse"] = 50.into();
        },
        |v| {
            v["next_event_id"] = 3.into();
        },
        |v| {
            v["midi_clips"][0]["start_pulse"] = u64::MAX.into();
        },
        |v| {
            v["tracks"][0]["instrument"] = Value::Null;
        },
        |v| {
            v["tracks"][0].as_object_mut().unwrap().remove("instrument");
        },
        |v| {
            v["format_version"] = 2.into();
        },
    ];
    for change in cases {
        let mut malformed = original.clone();
        change(&mut malformed);
        assert!(loaded(malformed).is_err());
    }
}

fn slowing_map() -> TempoMap {
    let rate = |bpm| TempoRate::from_bpm(bpm).unwrap();
    TempoMap::new(
        vec![
            TempoPoint::new(0, rate(120.), Transition::Hold),
            TempoPoint::new(2 * MIDI_PPQ, rate(60.), Transition::Hold),
        ],
        TempoMap::audio().meters().to_vec(),
    )
    .unwrap()
}

#[test]
fn tempo_map_retimes_parts_across_changes_and_keeps_audio() {
    let mut session = Session::empty();
    add(
        &mut session,
        vec![source("voice.wav", 48_000, 4800)],
        at(1),
        NEW_TRACK,
    );
    run(
        &mut session,
        vec![piano(vec![input(
            MIDI_PPQ,
            3 * MIDI_PPQ,
            Vec::new(),
            Vec::new(),
        )])],
    )
    .unwrap();
    let wav = Arc::clone(&session.clips()[0]);
    let midi = session.clips()[1].id();

    let delta = session.prepare_tempo(&slowing_map()).unwrap();
    session.write_midi(&delta, true);
    // Quarters 0..2 last half a second each, later ones a whole second.
    let start = Time::from_ticks(TICKS_PER_SECOND / 2);
    assert_eq!(session.clip(midi).unwrap().time_range(), Some(start..at(3)));
    assert_eq!(session.end_time(), at(3));
    assert_eq!(
        session.clip(midi).unwrap().pulse_range(),
        Some(MIDI_PPQ..4 * MIDI_PPQ)
    );
    assert!(Arc::ptr_eq(&session.clips()[0], &wav));

    session.write_midi(&delta, false);
    assert_eq!(session.tempo(), &TempoMap::audio());
    assert_eq!(
        session.clip(midi).unwrap().time_range().unwrap().start,
        start
    );
    assert_eq!(session.end_time(), at(2));
}

#[test]
fn tempo_map_integer_tempo_replaces_only_the_first_value() {
    let map = slowing_map();
    let changed = initial_tempo(&map, 90).unwrap();
    assert_eq!(changed.initial_rate().bpm(), 90.);
    assert_eq!(changed.points()[1..], map.points()[1..]);
    assert_eq!(changed.meters(), map.meters());
    assert_eq!(initial_tempo(&map, 0), Err(EditError::InvalidMidi));
}
