use super::*;
use crate::session::{
    Command, EditError, Material, Session,
    midi::{MidiEdit, effective_velocity},
    timing::{Marker, MarkerBase, MarkerTrack, TimingChange, TimingEdit},
};
use crate::time::{MeterChange, TICKS_PER_SECOND, TempoMap, TempoPoint, TempoRate, Transition};
use midly::{
    Header,
    num::{u15, u24, u28},
};
use uuid::Uuid;

fn raw(format: u16, ppq: u16, tracks: &[&[u8]]) -> Vec<u8> {
    let mut bytes = b"MThd\0\0\0\x06".to_vec();
    bytes.extend(format.to_be_bytes());
    bytes.extend((tracks.len() as u16).to_be_bytes());
    bytes.extend(ppq.to_be_bytes());
    for track in tracks {
        bytes.extend(b"MTrk");
        bytes.extend((track.len() as u32).to_be_bytes());
        bytes.extend(*track);
    }
    bytes
}

/// Imports the music and adopts the file's conductor, when it has one.
fn import(session: &mut Session, file: MidiImport, start: u64) {
    let conductor = file.conductor().unwrap().cloned();
    let mut ops = Vec::new();
    file.append_tracks(start, "Fixture", &mut ops);
    let command = match conductor {
        Some(conductor) => Command::Timing(Box::new(
            TimingEdit::import_midi(session, &conductor, ops).unwrap(),
        )),
        None => Command::Midi(MidiEdit::new(session, ops)),
    };
    session.execute(command).unwrap();
}

fn tempos(map: &TempoMap) -> Vec<(u64, f64)> {
    map.points()
        .iter()
        .map(|point| (point.pulse(), point.rate().bpm()))
        .collect()
}

fn meters(map: &TempoMap) -> Vec<(u64, u8, u8)> {
    map.meters()
        .iter()
        .map(|meter| (meter.bar(), meter.numerator(), meter.denominator()))
        .collect()
}

fn markers(track: &MarkerTrack) -> Vec<(&str, u64)> {
    track
        .items()
        .iter()
        .map(|marker| (marker.name(), marker.at()))
        .collect()
}

fn export(session: &Session) -> Vec<u8> {
    let mut bytes = Vec::new();
    write_smf(session, &mut bytes).unwrap();
    bytes
}

const EOT: &[u8] = &[0, 0xff, 0x2f, 0];

#[test]
fn smf_format_zero_splits_channels_and_uses_fifo_for_same_pitch() {
    let bytes = raw(
        0,
        480,
        &[&[
            0, 0x90, 60, 80, // Channel 1, pitch 60 at zero.
            12, 60, 90, // Running status; overlaps the first note.
            12, 0x91, 64, 70, // Channel 2, pitch 64.
            0, 0xb0, 64, 100, // Pedal, superseded at this pulse.
            0, 64, 127, 72, 0x90, 60, 0, // Velocity-zero off closes the first pitch 60.
            24, 0x80, 60, 0, 0, 0x81, 64, 0, 0, 0xb0, 64, 0, 0, 0xff, 0x2f, 0,
        ]],
    );
    let song = read_smf(&bytes).unwrap();
    assert_eq!(song.summary().track_count, 2);
    assert_eq!(song.summary().first_bpm, None);
    assert_eq!(
        song.tracks[0].notes,
        [
            NoteInput::new(0, 60, 0, 192, 80),
            NoteInput::new(0, 60, 24, 216, 90)
        ]
    );
    assert_eq!(song.tracks[1].notes, [NoteInput::new(1, 64, 48, 192, 70)]);
    assert_eq!(
        song.tracks[0].cc,
        [CcInput::new(0, 64, 48, 127), CcInput::new(0, 64, 240, 0)]
    );
    assert_eq!(song.tracks[0].length_pulses, 241);
}

#[test]
fn smf_format_one_summarizes_conductor_and_repairs_unpaired_notes() {
    let bytes = raw(
        1,
        96,
        &[
            &[
                0, 0xff, 0x51, 3, 0x09, 0xeb, 0x10, 0, 0xff, 0x58, 4, 3, 2, 24, 8, 96, 0xff, 0x51,
                3, 0x07, 0xa1, 0x20, 0, 0xff, 0x2f, 0,
            ],
            &[
                0, 0xff, 3, 4, b'L', b'e', b'a', b'd', 0, 0xc3, 4, 0, 0x83, 41, 0, 1, 0x93, 69, 90,
                1, 0xe3, 0, 64, 3, 0xff, 0x2f, 0,
            ],
            &[0, 0xf0, 2, 0x7d, 0xf7, 1, 0xb5, 11, 100, 4, 0xff, 0x2f, 0],
        ],
    );
    let data = read_smf(&bytes).unwrap();
    let summary = data.summary();
    assert_eq!(
        (summary.track_count, summary.note_count, summary.cc_count),
        (2, 1, 1)
    );
    assert_eq!(summary.first_bpm, Some(92));
    // 650000 µs is not exactly 92 BPM and must not be rounded to it.
    let precise = TempoRate::from_bpm(60_000_000. / 650_000.).unwrap().bpm();
    assert!(summary.varying_tempo);
    assert_eq!(summary.first_meter, Some((3, 2)));
    assert_eq!(
        (
            summary.ignored_program,
            summary.ignored_pitch_bend,
            summary.ignored_sysex
        ),
        (1, 1, 1)
    );
    assert_eq!((summary.unmatched_off, summary.unclosed_on), (1, 1));
    assert_eq!(data.tracks[0].notes, [NoteInput::new(3, 69, 10, 40, 90)]);
    assert_eq!(data.tracks[1].cc, [CcInput::new(5, 11, 10, 100)]);
    let mut session = Session::empty();
    import(&mut session, data, 3840);
    assert_eq!(tempos(session.tempo()), [(0, precise), (960, 120.)]);
    assert_eq!(meters(session.tempo()), [(1, 3, 4)]);
    assert_eq!(session.channels()[0].name(), "Lead");
    assert_eq!(session.clips()[0].pulse_range(), Some(3840..3890));
    let exported = export(&session);
    assert!(
        Smf::parse(&exported).unwrap().tracks[0]
            .iter()
            .any(|event| event.kind == TrackEventKind::Meta(MetaMessage::Tempo(u24::new(650_000))))
    );
    let again = read_smf(&exported).unwrap();
    assert_eq!(
        tempos(again.conductor().unwrap().unwrap().tempo()),
        tempos(session.tempo())
    );
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.tempo().initial_rate().bpm(), 120.);
    assert!(session.clips().is_empty());
}

#[test]
fn smf_rejects_unsupported_and_incomplete_files() {
    assert!(matches!(
        read_smf(&raw(2, 480, &[EOT])),
        Err(MidiFileError::Format)
    ));
    for division in [0, 0xe728] {
        assert!(matches!(
            read_smf(&raw(0, division, &[EOT])),
            Err(MidiFileError::Division)
        ));
    }
    assert!(matches!(
        read_smf(&raw(0, 480, &[EOT])),
        Err(MidiFileError::Empty)
    ));
    assert!(matches!(
        read_smf(&raw(1, 480, &[EOT; MAX_SOURCE_TRACKS + 2])),
        Err(MidiFileError::Tracks)
    ));
    let musical = [0, 0x90, 60, 90, 1, 0xff, 0x2f, 0];
    let mut malformed_count = raw(0, 480, &[&musical]);
    malformed_count[11] = 2;
    let mut truncated = raw(0, 480, &[&musical]);
    truncated.pop();
    for bytes in [
        b"not MIDI".to_vec(),
        malformed_count,
        truncated,
        raw(0, 480, &[&[0, 0x90, 60, 90]]),
        raw(
            0,
            480,
            &[&[0, 0x90, 60, 90, 1, 0xff, 0x2f, 3, 0xff, 0x2f, 0]],
        ),
        raw(0, 480, &[&[0x81, 0x80, 0x80, 0x80, 0, 0xff, 0x2f, 0]]),
        raw(
            0,
            480,
            &[&[0, 0xff, 0x2f, 0, 0, 0x90, 60, 90, 1, 0xff, 0x2f, 0]],
        ),
    ] {
        assert!(matches!(
            read_smf(&bytes),
            Err(MidiFileError::Malformed | MidiFileError::Parse(_))
        ));
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum MusicalEvent {
    Note(u64, u64, u8, u8, u8),
    Cc(u64, u8, u8, u8),
}

fn absolute_events(session: &Session) -> Vec<MusicalEvent> {
    let mut result = Vec::new();
    for clip in session.clips() {
        let Material::Midi(phrase) = clip.material() else {
            continue;
        };
        let offset = clip.pulse_range().unwrap().start;
        let percent = session.value(clip.param()).unwrap() as u16;
        result.extend(phrase.notes().iter().map(|note| {
            MusicalEvent::Note(
                offset + note.start_pulse,
                note.duration_pulses,
                note.channel,
                note.pitch,
                effective_velocity(note.velocity, percent),
            )
        }));
        result.extend(
            phrase
                .cc()
                .iter()
                .map(|cc| MusicalEvent::Cc(offset + cc.pulse, cc.channel, cc.controller, cc.value)),
        );
    }
    result.sort_unstable();
    result
}

fn multi_clip_session(second_length: u64) -> Session {
    let mut session = Session::empty();
    let ops = vec![
        MidiOp::SetTempo(92),
        MidiOp::AddTrack {
            name: Arc::from("Keys"),
            clips: vec![
                MidiClipInput::new(
                    "Keys A",
                    3840,
                    100,
                    vec![
                        // Allocate the later onset first; equal endings are still FIFO-representable.
                        NoteInput::new(8, 60, 15, second_length, 96),
                        NoteInput::new(8, 60, 0, 45, 60),
                        NoteInput::new(8, 60, 45, 5, 70),
                    ],
                    vec![CcInput::new(8, 64, 45, 127)],
                ),
                MidiClipInput::new(
                    "Keys B",
                    4000,
                    101,
                    vec![NoteInput::new(5, 72, 0, 100, 60)],
                    vec![CcInput::new(5, 11, 100, 80)],
                ),
            ],
        },
    ];
    session
        .execute(Command::Midi(MidiEdit::new(&session, ops)))
        .unwrap();
    let first = session.clips()[0].param();
    session.execute(Command::Set(first, 150.)).unwrap();
    session
}

#[test]
fn smf_export_round_trip_preserves_events_across_clips_and_effective_velocity() {
    let session = multi_clip_session(30);
    let mut bytes = Vec::new();
    write_smf(&session, &mut bytes).unwrap();
    let smf = Smf::parse(&bytes).unwrap();
    assert_eq!(
        smf.header,
        Header::new(Format::Parallel, Timing::Metrical(u15::new(960)))
    );
    assert_eq!(smf.tracks.len(), 2);
    let at_3885: Vec<_> = smf.tracks[1]
        .iter()
        .scan(0, |pulse, event| {
            *pulse += event.delta.as_int();
            Some((*pulse, event.kind))
        })
        .filter(|(pulse, _)| *pulse == 3885)
        .map(|(_, kind)| match kind {
            TrackEventKind::Midi {
                message: MidiMessage::NoteOff { .. },
                ..
            } => "off",
            TrackEventKind::Midi {
                message: MidiMessage::Controller { .. },
                ..
            } => "cc",
            TrackEventKind::Midi {
                message: MidiMessage::NoteOn { .. },
                ..
            } => "on",
            _ => "unexpected",
        })
        .collect();
    assert_eq!(at_3885, ["off", "off", "cc", "on"]);
    let mut roundtrip = Session::empty();
    import(&mut roundtrip, read_smf(&bytes).unwrap(), 0);
    assert_eq!(roundtrip.tempo().initial_rate().bpm(), 92.);
    assert_eq!(absolute_events(&roundtrip), absolute_events(&session));
    assert!(absolute_events(&roundtrip).contains(&MusicalEvent::Note(3855, 30, 8, 60, 127)));
}

#[test]
fn tempo_map_cross_track_conductor_round_trips_with_one_undo() {
    // 480 PPQ: the conductor events are split over a tempo track, a music track
    // boundary, and a third track that has only global meta events.
    let bytes = raw(
        1,
        480,
        &[
            &[
                0, 0xff, 0x51, 3, 0x07, 0xa1, 0x20, 0, 0xff, 0x58, 4, 4, 2, 24, 8, 0x8f, 0, 0xff,
                0x51, 3, 0x0a, 0x2c, 0x2b, 0, 0xff, 0x2f, 0,
            ],
            &[
                0, 0x90, 60, 80, 0x8f, 0, 0x80, 60, 0, 0, 0xb0, 64, 127, 0, 0x90, 62, 90, 0x8f, 0,
                0x80, 62, 0, 0, 0xff, 0x2f, 0,
            ],
            &[
                0x8f, 0, 0xff, 0x58, 4, 6, 3, 24, 8, 0, 0xff, 6, 6, 0xed, 0x9b, 0x84, 0xeb, 0xa0,
                0xb4, 0, 0xff, 0x2f, 0,
            ],
        ],
    );
    let file = read_smf(&bytes).unwrap();
    assert_eq!(file.summary().track_count, 1);
    let mut session = Session::empty();
    assert!(session.has_empty_timing());
    import(&mut session, file, 960);
    assert_eq!(tempos(session.tempo()), [(0, 120.), (3840, 90.)]);
    assert_eq!(meters(session.tempo()), [(1, 4, 4), (2, 6, 8)]);
    assert_eq!(session.markers().base(), MarkerBase::Musical);
    assert_eq!(markers(session.markers()), [("후렴", 3840)]);
    // Placement moves the clip only, not the conductor.
    assert_eq!(session.clips()[0].pulse_range().unwrap().start, 960);
    assert!(!session.has_empty_timing());
    assert_eq!(session.history().past().len(), 1);

    let again = read_smf(&export(&session)).unwrap();
    let conductor = again.conductor().unwrap().unwrap();
    assert_eq!(conductor.tempo(), session.tempo());
    assert_eq!(markers(conductor.markers()), markers(session.markers()));
    let mut roundtrip = Session::empty();
    import(&mut roundtrip, again, 0);
    assert_eq!(absolute_events(&roundtrip), absolute_events(&session));

    session.execute(Command::Undo).unwrap();
    assert!(session.has_empty_timing());
    assert!(session.clips().is_empty());
    session.execute(Command::Redo).unwrap();
    assert_eq!(markers(session.markers()), [("후렴", 3840)]);
    assert_eq!(session.clips().len(), 1);
}

#[test]
fn tempo_map_exported_ramps_stay_within_a_millisecond_between_points() {
    let rate = |bpm| TempoRate::from_bpm(bpm).unwrap();
    let ramp = |bend, end| Transition::Ramp { bend, end };
    let map = TempoMap::new(
        vec![
            TempoPoint::new(0, rate(120.), ramp(0, None)),
            TempoPoint::new(3840, rate(60.), ramp(60, None)),
            TempoPoint::new(7680, rate(180.), ramp(-100, Some(rate(90.)))),
            TempoPoint::new(11520, rate(100.), Transition::Hold),
        ],
        vec![MeterChange::new(1, 4, 4).unwrap()],
    )
    .unwrap();
    let mut session = multi_clip_session(30);
    session
        .execute(Command::Timing(Box::new(
            TimingEdit::new(&session, TimingChange::Map(map.clone())).unwrap(),
        )))
        .unwrap();
    let file = read_smf(&export(&session)).unwrap();
    let steps = file.conductor().unwrap().unwrap().tempo();
    assert!(
        steps
            .points()
            .iter()
            .all(|point| point.transition() == Transition::Hold)
    );
    let millisecond = TICKS_PER_SECOND / 1000;
    // Segment ends, midpoints and positions between the exported steps.
    for pulse in (0..=15360).step_by(30) {
        let expected = map.time_at_pulse(pulse).unwrap().ticks();
        let actual = steps.time_at_pulse(pulse).unwrap().ticks();
        assert!(
            expected.abs_diff(actual) <= millisecond,
            "pulse {pulse}: {expected} != {actual}"
        );
    }
}

#[test]
fn tempo_map_duplicate_events_collapse_and_invalid_maps_keep_music() {
    const NOTE: &[u8] = &[0, 0x90, 60, 90, 1, 0x80, 60, 0, 0, 0xff, 0x2f, 0];
    let global: &[u8] = &[
        0, 0xff, 0x51, 3, 0x07, 0xa1, 0x20, 0, 0xff, 0x58, 4, 3, 2, 24, 8, 0, 0xff, 6, 1, b'A', 0,
        0xff, 0x2f, 0,
    ];
    let file = read_smf(&raw(1, 960, &[global, global, NOTE])).unwrap();
    let conductor = file.conductor().unwrap().unwrap();
    assert_eq!(tempos(conductor.tempo()), [(0, 120.)]);
    assert_eq!(meters(conductor.tempo()), [(1, 3, 4)]);
    assert_eq!(markers(conductor.markers()), [("A", 0)]);

    let other: &[u8] = &[0, 0xff, 0x51, 3, 0x09, 0xeb, 0x10, 0, 0xff, 0x2f, 0];
    let mid_bar: &[u8] = &[1, 0xff, 0x58, 4, 3, 2, 24, 8, 0, 0xff, 0x2f, 0];
    for invalid in [other, mid_bar] {
        let file = read_smf(&raw(1, 960, &[global, invalid, NOTE])).unwrap();
        match file.conductor() {
            Err(MidiFileError::ConflictingTempo) => assert_eq!(invalid, other),
            Err(MidiFileError::TimeSignaturePosition) => assert_eq!(invalid, mid_bar),
            result => panic!("unexpected conductor: {result:?}"),
        }
        let mut ops = Vec::new();
        file.append_tracks(0, "Fixture", &mut ops);
        let mut session = Session::empty();
        session
            .execute(Command::Midi(MidiEdit::new(&session, ops)))
            .unwrap();
        assert_eq!(session.clips().len(), 1);
        assert_eq!(session.tempo(), Session::empty().tempo());
    }
}

#[test]
fn tempo_map_conductor_only_import_replaces_timing_atomically() {
    let file = read_smf(&raw(
        0,
        480,
        &[&[0, 0xff, 0x51, 3, 0x09, 0xeb, 0x10, 0, 0xff, 0x2f, 0]],
    ))
    .unwrap();
    assert_eq!(file.summary().track_count, 0);
    let conductor = file.conductor().unwrap().unwrap();

    let mut session = Session::empty();
    let old = MarkerTrack::new(
        MarkerBase::Musical,
        vec![Marker::new(Uuid::new_v4(), Arc::from("Old"), 3840).unwrap()],
    )
    .unwrap();
    session
        .execute(Command::Timing(Box::new(
            TimingEdit::new(&session, TimingChange::Markers(old.clone())).unwrap(),
        )))
        .unwrap();

    // One bad operation rejects the whole import, map and markers included.
    let bad = vec![MidiOp::AddTrack {
        name: Arc::from("Bad"),
        clips: vec![MidiClipInput::new(
            "Bad",
            0,
            1,
            vec![NoteInput::new(0, 60, 0, 2, 90)],
            vec![],
        )],
    }];
    assert!(TimingEdit::import_midi(&session, conductor, bad).is_err());
    assert!(matches!(
        TimingEdit::import_midi(&session, conductor, vec![MidiOp::SetTempo(90)]),
        Err(EditError::InvalidMidi)
    ));

    let edit = TimingEdit::import_midi(&session, conductor, Vec::new()).unwrap();
    session
        .execute(Command::Timing(Box::new(edit.clone())))
        .unwrap();
    assert_eq!(session.tempo(), conductor.tempo());
    assert!(session.markers().items().is_empty());
    assert_eq!(session.history().past().len(), 2);
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.tempo(), Session::empty().tempo());
    assert_eq!(session.markers(), &old);
    assert_eq!(
        session.execute(Command::Timing(Box::new(edit))),
        Err(EditError::StaleTiming)
    );
    assert_eq!(session.markers(), &old);
}

#[test]
fn smf_rejects_crossing_note_ends_and_unrepresentable_delta_or_tempo() {
    let mut output = Vec::new();
    assert!(matches!(
        write_smf(&multi_clip_session(29), &mut output),
        Err(MidiFileError::NoteOrder {
            channel: 9,
            pitch: 60,
            pulse: 3884,
            ..
        })
    ));
    assert!(output.is_empty());
    let mut session = Session::empty();
    let ops = vec![MidiOp::AddTrack {
        name: Arc::from("Far"),
        clips: vec![MidiClipInput::new(
            "Far",
            u64::from(u28::max_value().as_int()) + 1,
            1,
            vec![NoteInput::new(0, 60, 0, 1, 60)],
            vec![],
        )],
    }];
    session
        .execute(Command::Midi(MidiEdit::new(&session, ops)))
        .unwrap();
    assert!(matches!(
        write_smf(&session, &mut output),
        Err(MidiFileError::Delta)
    ));
    session.execute(Command::SetTempo(3)).unwrap();
    assert!(matches!(
        write_smf(&session, &mut output),
        Err(MidiFileError::Tempo)
    ));
}
