use super::*;
use crate::session::{Command, midi::MidiEdit};
use crate::time::{MeterChange, TempoMap, TempoPoint, TempoRate, Transition};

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

fn import(session: &mut Session, file: MidiImport, start: u64) {
    let mut ops = file
        .summary()
        .first_bpm
        .map_or_else(Vec::new, |bpm| vec![MidiOp::SetTempo(bpm as u16)]);
    file.append_tracks(start, "Fixture", &mut ops);
    session
        .execute(Command::Midi(MidiEdit::new(session, ops)))
        .unwrap();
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
    assert_eq!(session.tempo().initial_rate().bpm(), 92.);
    assert_eq!(session.channels()[0].name(), "Lead");
    assert_eq!(session.clips()[0].pulse_range(), Some(3840..3890));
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
fn tempo_map_export_refuses_changes_it_cannot_write() {
    let session = multi_clip_session(30);
    let start = session.tempo().points()[0];
    let later = TempoPoint::new(3840, TempoRate::from_bpm(60.).unwrap(), Transition::Hold);
    let common = session.tempo().meters()[0];
    for (points, meters) in [
        (vec![start, later], vec![common]),
        (vec![start], vec![MeterChange::new(1, 3, 4).unwrap()]),
        (
            vec![start],
            vec![common, MeterChange::new(3, 6, 8).unwrap()],
        ),
    ] {
        let mut session = multi_clip_session(30);
        session.tempo = TempoMap::new(points, meters).unwrap();
        let mut output = Vec::new();
        assert!(matches!(
            write_smf(&session, &mut output),
            Err(MidiFileError::Timing)
        ));
        assert!(output.is_empty());
    }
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
