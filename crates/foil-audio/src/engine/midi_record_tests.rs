use std::{
    io::{self, BufRead, BufReader, Write},
    path::Path,
    process::{Command as Process, Stdio},
};

use foil_project::session::{
    Command, Material,
    midi::{MidiClipInput, MidiEdit, MidiOp, MidiRecordMode, NoteInput},
    routing::{AuKey, PluginKey, PluginState},
};

use super::*;
use crate::{
    EffectSlotState, MidiMessage, RecordSchedule, RecordingDestination, RecordingEnd,
    project::tests::set_tempo_points, recording::RecordingJournal,
};

const RATE: u32 = 48_000;
const BEAT: u64 = 24_000;

fn time(frame: u64) -> Time {
    Time::from_frames(frame, RATE).unwrap()
}

fn ns(frame: u64) -> u64 {
    frame * 1_000_000_000 / u64::from(RATE)
}

struct Driver {
    engine: AudioEngine,
    device: ManualOutput,
    session: Session,
    frame: u64,
}

impl Driver {
    fn start(root: &Path, schedule: RecordSchedule, mode: MidiRecordMode) -> Self {
        let mut session = Session::empty();
        let edit = MidiEdit::new(
            &session,
            vec![MidiOp::AddTrack {
                name: "Piano".into(),
                clips: Vec::new(),
            }],
        );
        session.execute(Command::Midi(edit)).unwrap();
        let route = MidiInputRoute {
            track: session.channels()[0].id(),
            source: MidiInputSource::ComputerKeyboard,
            channel: None,
            monitor: true,
            mode,
        };
        Self::start_session(root, schedule, session, route)
    }

    fn start_session(
        root: &Path,
        schedule: RecordSchedule,
        session: Session,
        route: MidiInputRoute,
    ) -> Self {
        let (mut engine, mut device) = AudioEngine::with_manual_output(RATE).unwrap();
        if let MidiInputSource::Port(port) = &route.source {
            device.set_midi_ports(vec![port.clone()]);
        }
        device.set_input_open_failure(true);
        engine.set_project(&session).unwrap();
        let plan = RecordingPlan::midi(
            &session,
            route,
            schedule,
            RecordingDestination::new(root.join("recovery"), None),
        )
        .unwrap();
        engine.start_recording(plan).unwrap();
        while device.pump_recording() {}
        while device.pump() {}
        Self {
            engine,
            device,
            session,
            frame: 0,
        }
    }

    fn advance(&mut self, end: u64) -> bool {
        let mut out = [0.; 4097 * 2];
        let mut heard = false;
        for size in [1, 63, 128, 257, 4097].into_iter().cycle() {
            let n = (end - self.frame).min(size);
            if n == 0 {
                break;
            }
            let block = &mut out[..n as usize * 2];
            self.device.render_at(block, 2, ns(self.frame));
            self.frame += n;
            heard |= block.iter().any(|&sample| sample.abs() > 0.0001);
            while self.device.pump_recording() {}
            while self.device.pump() {}
        }
        heard
    }

    fn input(&mut self, frame: u64, bytes: [u8; 3]) {
        if frame > self.frame {
            self.advance(frame);
        }
        self.engine
            .send_midi_at(MidiMessage::from_bytes(&bytes).unwrap(), ns(frame))
            .unwrap();
        while self.device.pump() {}
    }

    fn port_input(&mut self, frame: u64, bytes: [u8; 3]) {
        self.advance(frame);
        let timestamp = ns(frame);
        self.device
            .midi_port_at(&bytes, timestamp / 1000, timestamp);
        while self.device.pump() {}
    }

    fn stop(&mut self) -> RecordingResult {
        self.engine.stop_recording();
        while self.device.pump() {}
        while self.device.pump_recording() {}
        self.engine.take_recording_result().unwrap()
    }
}

// The unavailable component keeps these tests independent of installed instruments.
// Host integration tests cover the audible AU output; these exercise the recording tap.
fn unavailable_instrument_session() -> Session {
    let key = AuKey::new(
        u32::from_be_bytes(*b"aumu"),
        u32::from_be_bytes(*b"fTst"),
        u32::from_be_bytes(*b"Foil"),
    );
    let mut session = Session::empty();
    let edit = MidiEdit::new_plugin_track(
        &session,
        PluginState::new(
            PluginKey::AudioUnit {
                component: key,
                version: 1,
            },
            "Unavailable instrument",
            Arc::from([]),
        ),
        MidiClipInput::new(
            "Existing score",
            0,
            960,
            vec![NoteInput::new(2, 60, 0, 960, 99)],
            vec![],
        ),
    );
    session.execute(Command::Midi(edit)).unwrap();
    session
}

#[test]
fn au_instrument_record_keyboard_taps_only_live_input_across_looped_punches() {
    for mode in [
        MidiRecordMode::Merge,
        MidiRecordMode::Takes,
        MidiRecordMode::Replace,
    ] {
        let root = tempfile::tempdir().unwrap();
        let session = unavailable_instrument_session();
        let track = session.channels()[0].id();
        let instrument = session.channels()[0].instrument_device().unwrap();
        let route = MidiInputRoute {
            track,
            source: MidiInputSource::ComputerKeyboard,
            channel: None,
            monitor: true,
            mode,
        };
        let schedule = RecordSchedule::new(
            Time::ZERO,
            Some(Time::ZERO..time(BEAT)),
            Some(time(2400)..time(7200)),
            1,
            false,
        );
        let mut driver = Driver::start_session(root.path(), schedule, session, route);
        let count_in = 4 * BEAT;
        // A complete count-in note is neither seeded at punch-in nor saved.
        driver.input(1200, [0x92, 72, 91]);
        driver.input(2400, [0x82, 72, 0]);
        assert!(driver.advance(count_in));
        let status = driver.engine.poll();
        assert_eq!(status.recording.recorded_frames, 0);
        assert!(
            status
                .effect_slots
                .iter()
                .any(|slot| { slot.device == instrument && slot.state == EffectSlotState::Failed })
        );
        for pass in 0..2 {
            let start = count_in + pass * BEAT;
            // This is also the score's pitch and, in Merge, the previous pass's
            // repeated pitch. These layers must not show up in the recording tap.
            let velocity = 80 + pass as u8;
            driver.input(start + 600, [0xb2, 64, 127]);
            driver.input(start + 1200, [0x92, 60, velocity]);
            driver.input(start + 4800, [0x82, 60, 0]);
            driver.input(start + 6000, [0xb2, 64, 0]);
            assert!(
                !driver.advance(start + 7200),
                "{mode:?} with unavailable AU"
            );
        }

        let result = driver.stop();
        assert_eq!(result.end, RecordingEnd::Stopped);
        assert_eq!(result.common_frames, 9600);
        assert_eq!(driver.device.input_starts(), 0);
        assert!(result.files.is_empty());
        let [first, second] = &result.midi_passes[..] else {
            panic!("expected exactly two committed punches: {mode:?}");
        };
        for (index, recorded) in [first, second].into_iter().enumerate() {
            assert_eq!(
                (recorded.index, recorded.track, recorded.mode),
                (index as u64, track, mode)
            );
            let pass = &recorded.pass;
            assert_eq!((pass.start_pulse(), pass.length_pulses()), (96, 192));
            let [note] = pass.notes() else {
                panic!("live input was lost or doubled: {mode:?}");
            };
            assert_eq!(
                (
                    note.channel,
                    note.pitch,
                    note.velocity,
                    note.start_pulse,
                    note.duration_pulses
                ),
                (2, 60, 80 + index as u8, 0, 96)
            );
            assert_eq!(
                pass.cc()
                    .iter()
                    .map(|cc| (cc.channel, cc.controller, cc.pulse, cc.value))
                    .collect::<Vec<_>>(),
                [(2, 64, 0, 127), (2, 64, 144, 0)]
            );
        }
    }
}

#[test]
fn au_instrument_record_unmonitored_port_preserves_input_on_disconnect() {
    let root = tempfile::tempdir().unwrap();
    let session = unavailable_instrument_session();
    let track = session.channels()[0].id();
    let route = MidiInputRoute {
        track,
        source: MidiInputSource::Port(MidiPort {
            id: "manual-instrument-recording".into(),
            name: "Test keys".into(),
        }),
        channel: Some(2),
        monitor: false,
        mode: MidiRecordMode::Merge,
    };
    let schedule = RecordSchedule::new(Time::ZERO, None, None, 0, false);
    let mut driver = Driver::start_session(root.path(), schedule, session, route);
    driver.port_input(0, [0xb2, 64, 127]);
    driver.port_input(1200, [0x91, 62, 100]); // Filtered channel.
    driver.port_input(1200, [0x92, 62, 87]);
    driver.port_input(2400, [0x82, 62, 0]);
    driver.port_input(3600, [0xb2, 64, 0]);
    assert!(!driver.advance(4800));
    driver.device.set_midi_ports(vec![]);
    driver.advance(4801);
    while driver.device.pump_recording() {}

    let result = driver.engine.take_recording_result().unwrap();
    assert!(matches!(
        &result.end,
        RecordingEnd::Failed(reason) if reason.contains("MIDI input disconnected")
    ));
    assert_eq!(result.common_frames, 4800);
    assert!(driver.engine.poll().midi_input.is_none());
    assert_eq!(driver.device.input_starts(), 0);
    let [recorded] = &result.midi_passes[..] else {
        panic!("expected the committed port input");
    };
    assert_eq!(recorded.track, track);
    let [note] = recorded.pass.notes() else {
        panic!("the filtered channel or score leaked into the port input");
    };
    assert_eq!(
        (
            note.channel,
            note.pitch,
            note.velocity,
            note.start_pulse,
            note.duration_pulses
        ),
        (2, 62, 87, 48, 48)
    );
    assert_eq!(
        recorded
            .pass
            .cc()
            .iter()
            .map(|cc| (cc.pulse, cc.value))
            .collect::<Vec<_>>(),
        [(0, 127), (144, 0)]
    );
}

#[test]
fn midi_record_count_in_uses_the_actual_clock_without_starting_a_microphone() {
    let root = tempfile::tempdir().unwrap();
    let schedule = RecordSchedule::new(Time::ZERO, None, None, 1, false);
    let mut driver = Driver::start(root.path(), schedule, MidiRecordMode::Merge);
    assert!(driver.advance(4 * BEAT));
    assert_eq!(driver.engine.poll().recording.recorded_frames, 0);
    driver.input(4 * BEAT, [0x90, 69, 96]);
    driver.input(5 * BEAT, [0x80, 69, 0]);
    driver.advance(5 * BEAT + 1);
    let result = driver.stop();
    assert_eq!(driver.device.input_starts(), 0);
    assert!(result.files.is_empty() && result.passes.is_empty());
    assert_eq!(result.common_frames, BEAT + 1);
    assert_eq!(result.end, RecordingEnd::Stopped);
    let [note] = result.midi_passes[0].pass.notes() else {
        panic!("expected one note");
    };
    assert_eq!(
        (note.start_pulse, note.duration_pulses, note.pitch),
        (0, 960, 69)
    );
}

#[test]
fn midi_record_punch_held_notes_pedal_and_overlapping_pitch_fifo() {
    let root = tempfile::tempdir().unwrap();
    let schedule = RecordSchedule::new(Time::ZERO, None, Some(time(4000)..time(20_000)), 0, false);
    let mut driver = Driver::start(root.path(), schedule, MidiRecordMode::Replace);
    driver.input(2500, [0xb2, 64, 127]);
    driver.input(3000, [0x92, 59, 70]);
    driver.advance(4200);
    driver.input(3990, [0x92, 62, 75]);
    driver.input(5000, [0x92, 64, 90]);
    driver.input(6000, [0x92, 64, 100]);
    driver.input(7000, [0x82, 62, 0]);
    driver.advance(10_100);
    // A late arrival must still use the original hardware time, not the next callback.
    driver.input(10_000, [0x92, 64, 0]);
    driver.input(12_000, [0x82, 64, 10]);
    driver.input(13_000, [0xb2, 64, 0]);
    driver.advance(20_002);
    let result = driver.engine.take_recording_result().unwrap();
    assert_eq!(result.end, RecordingEnd::ScheduleEnded);
    let pass = &result.midi_passes[0].pass;
    assert_eq!((pass.start_pulse(), pass.length_pulses()), (160, 640));
    let mut notes = pass
        .notes()
        .iter()
        .map(|n| {
            (
                n.channel,
                n.pitch,
                n.velocity,
                n.start_pulse,
                n.duration_pulses,
            )
        })
        .collect::<Vec<_>>();
    notes.sort_unstable();
    assert_eq!(
        notes,
        [
            (2, 59, 70, 0, 640),
            (2, 62, 75, 0, 120),
            (2, 64, 90, 40, 200),
            (2, 64, 100, 80, 240),
        ]
    );
    assert_eq!(
        pass.cc()
            .iter()
            .map(|e| (e.channel, e.controller, e.pulse, e.value))
            .collect::<Vec<_>>(),
        [(2, 64, 0, 127), (2, 64, 360, 0)]
    );
}

#[test]
fn midi_record_two_complete_and_one_partial_loop_pass_respect_each_mode() {
    for (mode, pitches) in [
        (MidiRecordMode::Merge, &[60, 61, 62][..]),
        (MidiRecordMode::Takes, &[61][..]),
        (MidiRecordMode::Replace, &[62][..]),
    ] {
        let root = tempfile::tempdir().unwrap();
        let schedule =
            RecordSchedule::new(Time::ZERO, Some(Time::ZERO..time(BEAT)), None, 0, false);
        let mut driver = Driver::start(root.path(), schedule, mode);
        for pass in 0..3 {
            let start = BEAT * pass;
            driver.advance(start);
            let first = start + 500 + 400 * pass;
            let heard = driver.advance(first);
            assert_eq!(heard, mode == MidiRecordMode::Merge && pass != 0);
            driver.input(first, [0x90, 60 + pass as u8, 96]);
            driver.input(start + 2250, [0x80, 60 + pass as u8, 0]);
            driver.advance(start + 3000);
        }
        let result = driver.stop();
        assert_eq!(result.common_frames, 2 * BEAT + 3000);
        assert_eq!(
            result
                .midi_passes
                .iter()
                .map(|p| (p.index, p.pass.length_pulses()))
                .collect::<Vec<_>>(),
            [(0, 960), (1, 960), (2, 120)]
        );
        for (i, recorded) in result.midi_passes.into_iter().enumerate() {
            let [note] = recorded.pass.notes() else {
                panic!("overdub was recorded into its own input");
            };
            assert_eq!(note.pitch, 60 + i as u8);
            let edit = MidiEdit::new(
                &driver.session,
                vec![MidiOp::Record {
                    track: recorded.track,
                    pass: recorded.pass,
                    mode: recorded.mode,
                }],
            );
            driver.session.execute(Command::Midi(edit)).unwrap();
        }
        let mut actual: Vec<_> = driver
            .session
            .clips()
            .iter()
            .flat_map(|clip| match clip.material() {
                Material::Midi(phrase) => phrase.notes().iter().map(|note| note.pitch),
                _ => panic!("unexpected source"),
            })
            .collect();
        actual.sort_unstable();
        assert_eq!(actual, pitches, "{mode:?}");
    }
}

#[test]
fn midi_record_empty_passes_and_gate_wrap_do_not_erase_input() {
    let root = tempfile::tempdir().unwrap();
    let schedule = RecordSchedule::new(Time::ZERO, Some(Time::ZERO..time(BEAT)), None, 0, false);
    let mut driver = Driver::start(root.path(), schedule.clone(), MidiRecordMode::Takes);
    driver.advance(BEAT + 500);
    let empty = driver.stop();
    assert!(empty.midi_passes.is_empty() && empty.registration.is_none());
    assert!(!empty.directory.exists());
    let mut driver = Driver::start(root.path(), schedule, MidiRecordMode::Takes);
    driver.input(2 * BEAT - 250, [0x90, 72, 96]);
    driver.input(2 * BEAT + 250, [0x80, 72, 0]);
    driver.advance(2 * BEAT + 500);
    let result = driver.stop();
    assert_eq!(
        result
            .midi_passes
            .iter()
            .map(|m| (
                m.index,
                m.pass.notes()[0].start_pulse,
                m.pass.notes()[0].duration_pulses
            ))
            .collect::<Vec<_>>(),
        [(1, 950, 10), (2, 0, 10)]
    );
}

#[test]
fn midi_record_focus_loss_closes_held_notes_and_pedal() {
    let root = tempfile::tempdir().unwrap();
    let schedule = RecordSchedule::new(Time::ZERO, None, None, 0, false);
    let mut driver = Driver::start(root.path(), schedule, MidiRecordMode::Takes);
    driver.input(250, [0x90, 65, 100]);
    driver.input(500, [0xb0, 64, 127]);
    driver.advance(1500);
    driver.engine.clear_midi_notes();
    driver.advance(2500);
    driver.input(2500, [0x80, 65, 0]);
    driver.advance(2750);
    let result = driver.stop();
    let pass = &result.midi_passes[0].pass;
    let [note] = pass.notes() else {
        panic!("expected the one interrupted note");
    };
    assert_eq!((note.start_pulse, note.duration_pulses), (10, 50));
    assert_eq!(
        pass.cc()
            .iter()
            .map(|e| (e.pulse, e.value))
            .collect::<Vec<_>>(),
        [(20, 127), (60, 0)]
    );
}

#[test]
fn midi_record_shutdown_drains_only_committed_input() {
    let root = tempfile::tempdir().unwrap();
    let mut driver = Driver::start(
        root.path(),
        RecordSchedule::new(Time::ZERO, None, None, 0, false),
        MidiRecordMode::Merge,
    );
    driver.input(0, [0x90, 61, 90]);
    driver.advance(3000);
    driver.input(3000, [0x90, 64, 90]);
    driver.engine.shutdown();
    assert!(!driver.device.pump_recording());
    let journal = RecordingJournal::new(root.path().join("recovery"));
    let recovered = journal
        .leftovers()
        .pop()
        .unwrap()
        .unwrap()
        .recover()
        .unwrap();
    assert_eq!(recovered.summary().common_frames, 3000);
    let [note] = recovered.summary().midi_passes[0].pass.notes() else {
        panic!("uncommitted note leaked");
    };
    assert_eq!((note.pitch, note.duration_pulses), (61, 120));
}

#[test]
fn midi_record_forced_kill_recovers_synced_through() {
    const ROOT: &str = "FOIL_MIDI_RECORD_CRASH_CHILD";
    const MARKER: &str = "foil-midi-record-synced";
    if let Some(root) = std::env::var_os(ROOT) {
        let schedule =
            RecordSchedule::new(Time::ZERO, Some(Time::ZERO..time(BEAT)), None, 0, false);
        let mut driver = Driver::start(Path::new(&root), schedule, MidiRecordMode::Takes);
        driver.input(1000, [0x90, 60, 100]);
        driver.input(2000, [0x80, 60, 0]);
        driver.advance(BEAT);
        // The input is queued, but its block and the next pass have not committed.
        driver.input(BEAT, [0x90, 61, 100]);
        println!("{MARKER}");
        io::stdout().flush().unwrap();
        io::stdin().read_line(&mut String::new()).unwrap();
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let mut child = Process::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "engine::midi_record_tests::midi_record_forced_kill_recovers_synced_through",
            "--nocapture",
        ])
        .env(ROOT, root.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let synced = stdout.lines().any(|line| line.unwrap().contains(MARKER));
    let journal = RecordingJournal::new(root.path().join("recovery"));
    let hidden = journal.leftovers().is_empty();
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    assert!(synced && hidden);
    let stored = journal
        .leftovers()
        .pop()
        .unwrap()
        .unwrap()
        .recover()
        .unwrap();
    assert_eq!(stored.summary().common_frames, BEAT);
    let [midi] = &stored.summary().midi_passes[..] else {
        panic!("unexpected partial pass");
    };
    assert_eq!((midi.index, midi.pass.notes()[0].pitch), (0, 60));
}

#[test]
fn midi_record_incomplete_last_line_is_dropped_but_corrupt_middle_line_is_quarantined() {
    let root = tempfile::tempdir().unwrap();
    let mut driver = Driver::start(
        root.path(),
        RecordSchedule::new(Time::ZERO, None, None, 0, false),
        MidiRecordMode::Merge,
    );
    driver.input(0, [0x90, 60, 96]);
    driver.advance(3000);
    let result = driver.stop();
    let events = result.directory.join("events.jsonl");
    drop(result);
    let mut original = std::fs::read(&events).unwrap();
    original.extend_from_slice(b"{\"pass\":0,\"frame\":3000,\"status\":144,\"data1\":63,\"data2\":96}\n{\"pass\":0,\"through\":");
    std::fs::write(&events, &original).unwrap();
    let journal = RecordingJournal::new(root.path().join("recovery"));
    let stored = journal
        .leftovers()
        .pop()
        .unwrap()
        .unwrap()
        .recover()
        .unwrap();
    assert_eq!(stored.summary().common_frames, 3000);
    assert_eq!(stored.summary().midi_passes[0].pass.notes().len(), 1);
    drop(stored);
    let mut corrupt = b"not json\n".to_vec();
    corrupt.extend_from_slice(&original);
    std::fs::write(&events, &corrupt).unwrap();
    let error = journal.leftovers().pop().unwrap().unwrap_err();
    assert!(
        error.to_string().contains("events.jsonl")
            && error.to_string().contains("original retained")
    );
    assert_eq!(std::fs::read(events).unwrap(), corrupt);
}

#[test]
fn tempo_map_midi_record_recovers_the_live_pulses_at_the_project_tempo() {
    let root = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    session.execute(Command::SetTempo(60)).unwrap();
    let edit = MidiEdit::new(
        &session,
        vec![MidiOp::AddTrack {
            name: "Piano".into(),
            clips: Vec::new(),
        }],
    );
    session.execute(Command::Midi(edit)).unwrap();
    let route = MidiInputRoute {
        track: session.channels()[0].id(),
        source: MidiInputSource::ComputerKeyboard,
        channel: None,
        monitor: false,
        mode: MidiRecordMode::Merge,
    };
    let schedule = RecordSchedule::new(time(2 * BEAT), None, None, 1, false);
    let mut driver = Driver::start_session(root.path(), schedule, session, route);
    // One 4/4 bar at 60 BPM lasts eight 120 BPM beats.
    let count_in = 8 * BEAT;
    driver.advance(count_in);
    assert_eq!(driver.engine.poll().recording.recorded_frames, 0);
    driver.input(count_in + 2 * BEAT, [0x90, 69, 96]);
    driver.input(count_in + 4 * BEAT, [0x80, 69, 0]);
    driver.advance(count_in + 6 * BEAT);
    let result = driver.stop();
    assert_eq!(result.common_frames, 6 * BEAT);
    let live = result.midi_passes.clone();
    drop(result);
    let recovered = RecordingJournal::new(root.path().join("recovery"))
        .leftovers()
        .pop()
        .unwrap()
        .unwrap()
        .recover()
        .unwrap();
    assert_eq!(recovered.summary().midi_passes, live);
    let pass = &recovered.summary().midi_passes[0].pass;
    assert_eq!((pass.start_pulse(), pass.length_pulses()), (960, 2880));
    let note = &pass.notes()[0];
    assert_eq!((note.start_pulse, note.duration_pulses), (960, 960));
}

#[test]
fn tempo_map_midi_record_recovers_a_note_held_across_a_tempo_change() {
    let root = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let edit = MidiEdit::new(
        &session,
        vec![MidiOp::AddTrack {
            name: "Piano".into(),
            clips: Vec::new(),
        }],
    );
    session.execute(Command::Midi(edit)).unwrap();
    // 120 BPM for one second, then 60 BPM.
    set_tempo_points(&mut session, &[(0, 120.), (1_920, 60.)]);
    let route = MidiInputRoute {
        track: session.channels()[0].id(),
        source: MidiInputSource::ComputerKeyboard,
        channel: None,
        monitor: false,
        mode: MidiRecordMode::Merge,
    };
    let schedule = RecordSchedule::new(Time::ZERO, None, None, 0, false);
    let mut driver = Driver::start_session(root.path(), schedule, session, route);
    driver.input(BEAT, [0x90, 69, 96]);
    driver.input(4 * BEAT, [0x80, 69, 0]);
    driver.advance(6 * BEAT);
    let result = driver.stop();
    let live = result.midi_passes.clone();
    drop(result);
    let recovered = RecordingJournal::new(root.path().join("recovery"))
        .leftovers()
        .pop()
        .unwrap()
        .unwrap()
        .recover()
        .unwrap();
    assert_eq!(recovered.summary().midi_passes, live);
    let pass = &recovered.summary().midi_passes[0].pass;
    assert_eq!((pass.start_pulse(), pass.length_pulses()), (0, 3_840));
    let note = &pass.notes()[0];
    assert_eq!((note.start_pulse, note.duration_pulses), (960, 1_920));
}
