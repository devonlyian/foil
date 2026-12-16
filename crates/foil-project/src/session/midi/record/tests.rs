use super::*;
use crate::session::{
    fixtures::recording_source,
    storage::{read_project, write_recovery},
};

fn piano(session: &mut Session, clips: Vec<MidiClipInput>) -> ChannelId {
    let edit = MidiEdit::new(
        session,
        vec![MidiOp::AddTrack {
            name: Arc::from("Piano"),
            clips,
        }],
    );
    session.execute(Command::Midi(edit)).unwrap();
    session
        .channels()
        .iter()
        .find(|track| track.is_instrument())
        .unwrap()
        .id()
}

fn clip(start: u64, length: u64, pitch: u8) -> MidiClipInput {
    MidiClipInput::new(
        "Guide",
        start,
        length,
        vec![NoteInput::new(0, pitch, 0, length, 64)],
        vec![CcInput::new(0, 64, 0, 100)],
    )
}

fn take(start: u64, length: u64, pitch: u8) -> MidiRecordedPass {
    MidiRecordedPass::new(
        start,
        length,
        vec![NoteInput::new(0, pitch, 0, length, 96)],
        vec![],
    )
}

fn record(session: &mut Session, track: ChannelId, mode: MidiRecordMode, pass: MidiRecordedPass) {
    let edit = MidiEdit::new(session, vec![MidiOp::Record { track, pass, mode }]);
    session.execute(Command::Midi(edit)).unwrap();
}

fn notes(session: &Session) -> Vec<(ClipId, EventId, u64, u64, u8, u8)> {
    let mut items = session
        .clips()
        .iter()
        .filter_map(|clip| {
            let Material::Midi(phrase) = clip.material() else {
                return None;
            };
            let start = clip.pulse_range().unwrap().start;
            let percent = session.value(clip.param()).unwrap() as u16;
            Some(phrase.notes().iter().map(move |note| {
                (
                    clip.id(),
                    note.id,
                    start + note.start_pulse,
                    note.duration_pulses,
                    note.pitch,
                    effective_velocity(note.velocity, percent),
                )
            }))
        })
        .flatten()
        .collect::<Vec<_>>();
    items.sort_unstable_by_key(|&(_, _, start, _, pitch, _)| (start, pitch));
    items
}

#[test]
fn midi_record_merge_keeps_absolute_events_and_bakes_old_velocity() {
    let mut session = Session::empty();
    // Allocate the right clip first so the keeper must be chosen by time, not ID.
    let track = piano(&mut session, vec![clip(200, 100, 67), clip(0, 100, 60)]);
    let before = notes(&session);
    session
        .execute(Command::Set(Param::Velocity(before[0].0), 50.))
        .unwrap();
    let revision = session.revision();
    record(
        &mut session,
        track,
        MidiRecordMode::Merge,
        MidiRecordedPass::new(
            50,
            250,
            vec![NoteInput::new(0, 64, 0, 200, 99)],
            vec![CcInput::new(0, 64, 150, 20), CcInput::new(0, 64, 150, 127)],
        ),
    );
    assert_eq!(session.revision(), revision + 1);
    let events = notes(&session);
    assert_eq!(session.clips().len(), 1);
    assert_eq!(events[0], (before[0].0, before[0].1, 0, 100, 60, 32));
    assert_eq!(events[1], (before[0].0, events[1].1, 50, 200, 64, 99));
    assert_eq!(events[2], (before[0].0, before[1].1, 200, 100, 67, 64));
    let Material::Midi(merged) = session.clips()[0].material() else {
        panic!("MIDI clip")
    };
    assert_eq!(
        merged
            .cc()
            .iter()
            .map(|cc| (cc.pulse, cc.value))
            .collect::<Vec<_>>(),
        [(0, 100), (200, 127)]
    );
    assert_eq!(session.value(Param::Velocity(before[0].0)), Some(100.));
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.clips().len(), 2);
    assert_eq!(session.value(Param::Velocity(before[0].0)), Some(50.));
    assert_eq!(notes(&session)[1], before[1]);
    session.execute(Command::Redo).unwrap();
    assert_eq!(notes(&session), events);
}

#[test]
fn midi_record_merge_fills_played_gaps_without_overwriting_touching_clips() {
    let mut session = Session::empty();
    let track = piano(&mut session, vec![clip(150, 50, 70), clip(400, 50, 71)]);
    let [inside, outside] = session.clips() else {
        panic!("guide clips")
    };
    let (inside, outside) = (Arc::clone(inside), Arc::clone(outside));
    record(
        &mut session,
        track,
        MidiRecordMode::Merge,
        MidiRecordedPass::new(
            100,
            200,
            vec![
                NoteInput::new(0, 60, 0, 50, 100),
                NoteInput::new(0, 64, 140, 10, 90),
            ],
            vec![],
        ),
    );
    assert!(Arc::ptr_eq(session.clip(inside.id()).unwrap(), &inside));
    assert!(Arc::ptr_eq(session.clip(outside.id()).unwrap(), &outside));
    let mut spans = session
        .clips()
        .iter()
        .filter_map(|clip| clip.pulse_range())
        .collect::<Vec<_>>();
    spans.sort_unstable_by_key(|span| span.start);
    assert_eq!(spans, [100..150, 150..200, 200..300, 400..450]);
    assert_eq!(
        notes(&session)
            .iter()
            .map(|entry| (entry.2, entry.4))
            .collect::<Vec<_>>(),
        [(100, 60), (150, 70), (240, 64), (400, 71)]
    );
}

#[test]
fn midi_record_modes_keep_last_full_take_or_replace_only_the_partial_range() {
    for mode in [
        MidiRecordMode::Merge,
        MidiRecordMode::Takes,
        MidiRecordMode::Replace,
    ] {
        let mut session = Session::empty();
        let track = piano(&mut session, vec![clip(0, 400, 55)]);
        let before = notes(&session);
        let revision = session.revision();
        record(
            &mut session,
            track,
            mode,
            MidiRecordedPass::new(100, 200, vec![], vec![]),
        );
        assert_eq!(session.revision(), revision);
        assert_eq!(notes(&session), before);
        record(
            &mut session,
            track,
            mode,
            take(100, 200, 60).with_activation(false),
        );
        record(&mut session, track, mode, take(100, 200, 64));
        record(
            &mut session,
            track,
            mode,
            take(100, 50, 67).with_activation(false),
        );
        let notes = notes(&session);
        let played = notes
            .iter()
            .map(|&(_, _, start, length, pitch, _)| (start, length, pitch))
            .collect::<Vec<_>>();
        match mode {
            MidiRecordMode::Merge => {
                assert_eq!(
                    played,
                    [(0, 400, 55), (100, 200, 60), (100, 200, 64), (100, 50, 67)]
                );
                assert!(session.midi_takes().is_empty());
            }
            MidiRecordMode::Takes => {
                assert_eq!(played, [(0, 100, 55), (100, 200, 64), (300, 100, 55)]);
                assert_eq!(
                    session
                        .midi_takes()
                        .iter()
                        .filter(|take| take.kind() == TakeKind::Original)
                        .count(),
                    1
                );
                assert_eq!(
                    session
                        .midi_takes()
                        .iter()
                        .filter(|take| take.kind() == TakeKind::Recorded)
                        .count(),
                    3
                );
            }
            MidiRecordMode::Replace => {
                assert_eq!(
                    played,
                    [(0, 100, 55), (100, 50, 67), (150, 150, 64), (300, 100, 55)]
                );
                assert_eq!(session.midi_takes().len(), 6);
            }
        }
        assert_eq!(session.revision(), revision + 3);
    }
}

#[test]
fn midi_record_use_take_applies_silence_and_round_trips_source_ids() {
    let mut session = Session::empty();
    let track = piano(&mut session, vec![clip(100, 100, 64), clip(300, 100, 70)]);
    let before = notes(&session);
    record(
        &mut session,
        track,
        MidiRecordMode::Takes,
        take(100, 400, 50),
    );
    let original = &session.midi_takes()[0];
    let source = original.clips()[1].phrase().notes()[0].id;
    assert_eq!(source, before[1].1);
    assert_eq!(original.pulse_range(), 100..500);
    let id = original.id();

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("midi.foil-recovery");
    write_recovery(session.to_project_file().unwrap(), &path, None).unwrap();
    let file = read_project(&path).unwrap();
    let mut loaded = Session::from_project_file(file, None, vec![]).unwrap();
    assert_eq!(loaded.midi_takes(), session.midi_takes());
    let after_record = notes(&loaded);
    let edit = MidiEdit::new(
        &loaded,
        vec![MidiOp::UseTake {
            take: id,
            pulses: 200..500,
        }],
    );
    loaded.execute(Command::Midi(edit)).unwrap();
    let active = notes(&loaded);
    assert_eq!(active.len(), 2);
    assert_eq!((active[0].2, active[0].3, active[0].4), (100, 100, 50));
    assert_eq!((active[1].2, active[1].3, active[1].4), (300, 100, 70));
    assert_ne!(active[1].1, source);
    assert_eq!(
        loaded.end_time(),
        loaded.tempo().time_at_pulse(400).unwrap()
    );
    loaded.execute(Command::Undo).unwrap();
    assert_eq!(notes(&loaded), after_record);
}

#[test]
fn midi_record_storage_rejects_a_forged_take_source() {
    use crate::session::storage::{ProjectFile, StorageError};
    use serde_json::{Value, json};

    let mut session = Session::empty();
    let track = piano(&mut session, vec![clip(100, 100, 64)]);
    record(
        &mut session,
        track,
        MidiRecordMode::Takes,
        take(100, 200, 67),
    );
    let file = session.to_project_file().unwrap();
    let wire = serde_json::to_value(&file).unwrap();
    let rejected = |mut wire: Value, path: &str, value: Value| {
        *wire.pointer_mut(path).unwrap() = value;
        let file: ProjectFile = serde_json::from_value(wire).unwrap();
        assert!(
            matches!(
                Session::from_project_file(file, None, vec![]),
                Err(StorageError::Invalid(_))
            ),
            "{path}"
        );
    };
    assert_eq!(
        wire["midi_takes"][1]["midi_clips"][0]["start_pulse"],
        json!(0)
    );
    assert_eq!(wire["midi_takes"][1]["start_pulse"], json!(100));
    rejected(
        wire.clone(),
        "/midi_takes/1/midi_clips/0/start_pulse",
        json!(1),
    );
    rejected(wire.clone(), "/midi_takes/1/midi_clips/0/track", json!(9));
    rejected(
        wire.clone(),
        "/midi_takes/1/midi_clips/0/notes/0/id",
        wire["next_event_id"].clone(),
    );
    rejected(
        wire.clone(),
        "/midi_takes/1/id",
        wire["midi_takes"][0]["id"].clone(),
    );
    rejected(wire, "/midi_takes/1/midi_clips/0/notes", json!([]));
}

#[test]
fn midi_record_combined_validates_both_media_and_allocates_one_undo() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let wav_track = session.channels()[0].id();
    let midi_track = piano(&mut session, vec![]);
    let wav = RecordedPass::new(
        session.origin(),
        session.revision(),
        Time::ZERO..Time::from_frames(24_000, 48_000).unwrap(),
        vec![RecordedTrack::new(
            wav_track,
            recording_source("take.wav", 24_000),
            Time::ZERO,
        )],
    );
    let midi = |session: &Session, track| {
        MidiEdit::new(
            session,
            vec![MidiOp::Record {
                track,
                pass: take(0, 960, 60),
                mode: MidiRecordMode::Takes,
            }],
        )
    };
    let revision = session.revision();
    assert_eq!(
        session.execute(Command::RecordCombined(
            wav.clone(),
            midi(&session, wav_track)
        )),
        Err(EditError::InvalidRecordingTrack(wav_track))
    );
    assert_eq!(session.revision(), revision);
    assert!(session.clips().is_empty() && session.takes().is_empty());
    session
        .execute(Command::RecordCombined(wav, midi(&session, midi_track)))
        .unwrap();
    let ids: BTreeSet<_> = session.clips().iter().map(|clip| clip.id()).collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(session.revision(), revision + 1);
    assert!(session.takes()[0].id() < session.midi_takes()[0].id());
    session.execute(Command::Undo).unwrap();
    assert!(
        session.clips().is_empty() && session.takes().is_empty() && session.midi_takes().is_empty()
    );
    session.execute(Command::Redo).unwrap();
    assert_eq!(
        session
            .clips()
            .iter()
            .map(|clip| clip.id())
            .collect::<BTreeSet<_>>(),
        ids
    );
}
