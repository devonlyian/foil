use super::*;
use crate::{
    AudioEngine, ManualOutput, PlaybackState,
    project::SessionMix,
    render::{Coefficients, OfflineMix},
    streaming::{PageReader, Prepared},
};
use foil_project::{
    session::{
        Command, Param, Session,
        midi::{MidiClipInput, MidiEdit, MidiOp},
    },
    time::Time,
};

const RATE: u32 = 48_000;
const ON: MidiMessage = MidiMessage {
    status: 0x90,
    data1: 69,
    data2: 96,
};

fn session(clips: Vec<MidiClipInput>) -> Session {
    let mut session = Session::empty();
    session
        .execute(Command::Midi(MidiEdit::new(
            &session,
            vec![MidiOp::AddTrack {
                name: "Piano".into(),
                clips,
            }],
        )))
        .unwrap();
    session.execute(Command::AddAudioTrack).unwrap();
    session
}

fn keyboard(session: &Session) -> MidiInputRoute {
    MidiInputRoute {
        track: session.channels()[0].id(),
        source: MidiInputSource::ComputerKeyboard,
        channel: None,
        monitor: true,
        mode: MidiRecordMode::Merge,
    }
}

fn setup(session: &Session) -> (AudioEngine, ManualOutput) {
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(session).unwrap();
    output.pump();
    (engine, output)
}

fn pump(output: &mut ManualOutput) {
    while output.pump() {}
}

fn silent(pcm: &[[f32; 2]]) -> bool {
    pcm.iter().all(|frame| *frame == [0.; 2])
}

#[test]
fn midi_live_keyboard_uses_the_instrument_fader_while_stopped() {
    let mut session = session(vec![]);
    let route = keyboard(&session);
    let (mut engine, mut output) = setup(&session);
    assert_eq!(output.output_starts(), 0);
    assert!(matches!(engine.play(), Err(AudioError::Empty)));
    engine.set_midi_input(Some(route.clone())).unwrap();
    pump(&mut output);
    let mut pcm = [[0.; 2]; 512];
    engine.send_midi(ON).unwrap();
    pump(&mut output);
    output.render(pcm.as_flattened_mut(), 2);
    assert!(
        pcm.iter()
            .any(|frame| frame[0].abs() > 0.01 && frame[0] == frame[1])
    );
    assert_eq!(engine.poll().state, PlaybackState::Stopped);
    assert_eq!(engine.poll().position(), Time::ZERO);
    let unity = pcm[128][0];
    session
        .execute(Command::Set(Param::Gain(route.track), -6.))
        .unwrap();
    engine.sync_mix(&session, None).unwrap();
    engine.clear_midi_notes();
    output.render(pcm.as_flattened_mut(), 2);
    engine.send_midi(ON).unwrap();
    pump(&mut output);
    output.render(pcm.as_flattened_mut(), 2);
    assert!((pcm[128][0] - unity * 10.0_f32.powf(-6. / 20.)).abs() < 1e-7);

    session
        .execute(Command::Set(Param::Pan(route.track), 100.))
        .unwrap();
    engine.sync_mix(&session, None).unwrap();
    output.render(pcm.as_flattened_mut(), 2);
    assert!(pcm[256..].iter().all(|frame| frame[0] == 0.));
    assert!(pcm[256..].iter().any(|frame| frame[1].abs() > 0.01));

    for command in [
        Command::Mute(route.track),
        Command::Solo(session.channels()[1].id()),
        Command::Mute(ChannelId::Master),
    ] {
        session.execute(command.clone()).unwrap();
        engine.sync_mix(&session, None).unwrap();
        output.render(pcm.as_flattened_mut(), 2);
        assert!(silent(&pcm[256..]), "{command:?}");
        session.execute(Command::Undo).unwrap();
        engine.sync_mix(&session, None).unwrap();
        output.render(pcm.as_flattened_mut(), 2);
        assert!(!silent(&pcm[256..]), "{command:?}");
    }

    engine.stop();
    output.render(pcm.as_flattened_mut(), 2);
    assert!(silent(&pcm));
    pump(&mut output);
    engine.send_midi(ON).unwrap();
    pump(&mut output);
    output.render(pcm.as_flattened_mut(), 2);
    assert!(!silent(&pcm));
    engine.panic_output();
    assert!(matches!(
        engine.send_midi(ON),
        Err(AudioError::PanicLatched)
    ));
    output.render(pcm.as_flattened_mut(), 2);
    assert!(silent(&pcm));
    engine.resume_output();
    pump(&mut output);
    output.render(pcm.as_flattened_mut(), 2);
    assert!(silent(&pcm), "Resume must not resurrect a held note");
    assert_eq!(output.input_starts(), 0);
    assert_eq!(output.output_starts(), 1);
}

fn connect_port(
    session: &Session,
    engine: &mut AudioEngine,
    output: &mut ManualOutput,
) -> MidiPort {
    let port = MidiPort {
        id: "keys-1".into(),
        name: "Test keys".into(),
    };
    output.set_midi_ports(vec![port.clone()]);
    let mut route = keyboard(session);
    route.source = MidiInputSource::Port(port.clone());
    route.channel = Some(0);
    engine.set_midi_input(Some(route)).unwrap();
    pump(output);
    port
}

#[test]
fn midi_live_port_preserves_device_sample_offsets_and_clamps_late_events() {
    let session = session(vec![]);
    let (mut engine, mut output) = setup(&session);
    connect_port(&session, &mut engine, &mut output);
    // A non-audible controller establishes the device epoch. The note reaches
    // Foil 2 ms behind its device clock, but is still scheduled at frame 48.
    output.midi_port_at(&[0xb0, 1, 127], 100_000, 0);
    output.midi_port_at(&[0x91, 69, 96], 100_000, 0);
    output.midi_port_at(&[0x90, 69], 100_000, 0);
    output.midi_port_at(&[0x90, 69, 128], 100_000, 0);
    output.midi_port_at(&[0x90, 69, 96], 101_000, 3_000_000);
    let mut pcm = [[0.; 2]; 128];
    pump(&mut output);
    output.render_at(pcm.as_flattened_mut(), 2, 0);
    assert!(silent(&pcm[..49]));
    assert!(pcm[49][0] > 0.);
    assert!(engine.poll().midi_timing_estimated);

    engine.clear_midi_notes();
    // A complete, accepted event from 2ms is already late at the start of
    // a block due to play at 5ms. It starts at sample 0, not arrival time.
    output.midi_port_at(&[0x90, 69, 96], 102_000, 5_400_000);
    pump(&mut output);
    output.render_at(pcm.as_flattened_mut(), 2, 5_000_000);
    assert_eq!(pcm[0], [0.; 2]);
    assert!(pcm[1][0] > 0.);

    output.midi_port_at(&[0x90, 69, 96], 101_999, 6_000_000);
    pump(&mut output);
    output.render_at(pcm.as_flattened_mut(), 2, 8_000_000);
    assert!(silent(&pcm));
    let status = engine.poll();
    assert!(status.midi_last_error.unwrap().contains("discontinuous"));
    assert_eq!(status.midi_dropped_events, 1);
}

#[test]
fn midi_live_block_cap_and_input_queue_overflow_silence_existing_voices() {
    let session = session(vec![]);
    let route = keyboard(&session);
    let (mut engine, mut output) = setup(&session);
    let mut pcm = [[0.; 2]; 256];
    engine.set_midi_input(Some(route.clone())).unwrap();
    for _ in 0..256 {
        engine.send_midi(ON).unwrap();
    }
    pump(&mut output);
    output.render(pcm.as_flattened_mut(), 2);
    assert!(!silent(&pcm));
    assert!(!engine.poll().midi_overflow);
    for count in [257, 4096] {
        engine.set_midi_input(Some(route.clone())).unwrap();
        pump(&mut output);
        engine.send_midi(ON).unwrap();
        pump(&mut output);
        output.render(pcm.as_flattened_mut(), 2);
        assert!(!silent(&pcm));
        let before = engine.poll().midi_dropped_events;
        for _ in 0..count {
            engine.send_midi(ON).unwrap();
        }
        if count == 4096 {
            assert!(engine.send_midi(ON).is_err());
        }
        pump(&mut output);
        output.render(pcm.as_flattened_mut(), 2);
        assert!(silent(&pcm));
        let status = engine.poll();
        assert!(status.midi_overflow);
        assert_eq!(
            status.midi_dropped_events - before,
            count as u64 + u64::from(count == 4096)
        );
    }
    engine.clear_midi_notes();
    pump(&mut output);
    output.render(pcm.as_flattened_mut(), 2);
    assert!(silent(&pcm));
}

#[test]
fn midi_live_external_queue_overflow_clears_the_performance() {
    let session = session(vec![]);
    let (mut engine, mut output) = setup(&session);
    connect_port(&session, &mut engine, &mut output);
    let mut pcm = [[0.; 2]; 128];
    output.midi_port_at(&ON.bytes(), 0, 0);
    pump(&mut output);
    output.render(pcm.as_flattened_mut(), 2);
    assert!(!silent(&pcm));

    for _ in 0..4097 {
        output.midi_port_at(&ON.bytes(), 3000, 3_000_000);
    }
    pump(&mut output);
    output.render_at(pcm.as_flattened_mut(), 2, 3_000_000);
    assert!(silent(&pcm));
    let status = engine.poll();
    assert!(status.midi_overflow);
    assert_eq!(status.midi_dropped_events, 4097);
}

#[test]
fn midi_live_port_loss_requires_explicit_reselection() {
    let session = session(vec![]);
    let (mut engine, mut output) = setup(&session);
    let port = connect_port(&session, &mut engine, &mut output);
    let route = engine.midi_input().unwrap().clone();
    output.midi_port_at(&ON.bytes(), 0, 0);
    pump(&mut output);
    let mut pcm = [[0.; 2]; 128];
    output.render(pcm.as_flattened_mut(), 2);
    assert!(!silent(&pcm));

    output.set_midi_ports(vec![]);
    output.render(pcm.as_flattened_mut(), 2);
    assert!(silent(&pcm));
    let status = engine.poll();
    assert!(status.midi_input.is_none());
    assert!(status.midi_last_error.unwrap().contains("disconnected"));

    output.set_midi_ports(vec![port]);
    engine.refresh_midi_inputs();
    pump(&mut output);
    output.midi_port_at(&ON.bytes(), 44_000, 44_000_000);
    output.render_at(pcm.as_flattened_mut(), 2, 44_000_000);
    assert!(silent(&pcm));
    assert!(engine.poll().midi_input.is_none());
    engine.set_midi_input(Some(route)).unwrap();
    pump(&mut output);
    output.midi_port_at(&ON.bytes(), 64_000, 64_000_000);
    pump(&mut output);
    output.render_at(pcm.as_flattened_mut(), 2, 64_000_000);
    assert!(!silent(&pcm));
    assert_eq!(output.input_starts(), 0);
    assert_eq!(output.output_starts(), 1);
}

#[test]
fn midi_live_reuses_the_output_and_never_enters_offline_mix() {
    let session = session(vec![MidiClipInput::new("Rest", 0, 240, vec![], vec![])]);
    let (mut engine, mut output) = setup(&session);
    engine.play().unwrap();
    pump(&mut output);
    let mut pcm = [[0.; 2]; 128];
    output.render(pcm.as_flattened_mut(), 2);
    assert!(silent(&pcm));

    engine.set_midi_input(Some(keyboard(&session))).unwrap();
    engine.send_midi(ON).unwrap();
    pump(&mut output);
    output.render(pcm.as_flattened_mut(), 2);
    assert!(!silent(&pcm));
    assert_eq!(output.output_starts(), 1);
    assert_eq!(output.input_starts(), 0);

    let (_, plan, opener) = SessionMix::prepare(&session).unwrap();
    let prepared = Arc::new(Prepared::new(
        &plan.tracks,
        RATE,
        Arc::new(Coefficients::new(&plan.mix)),
    ));
    let end = prepared.end;
    let mut reader = PageReader::range(prepared, opener, 0..end, plan.mix.tempo_bpm);
    let page = reader.next_page().unwrap().unwrap();
    let mut mix = OfflineMix::new(RATE, &plan.mix).unwrap();
    assert!(mix.mix(page, 0, &mut pcm).unwrap());
    assert!(silent(&pcm));
    output.render(pcm.as_flattened_mut(), 2);
    assert!(
        !silent(&pcm),
        "Offline mixing must not consume the performance voice"
    );
}

#[test]
fn midi_record_crossed_same_pitch_overdubs_keep_their_release_frames() {
    use foil_dsp::piano::Voice;

    let signals = MidiSignals::default();
    signals.publish_route(Some(&keyboard(&session(vec![]))));
    let (_input, rx) = RingBuffer::new(MIDI_QUEUE_CAPACITY);
    let (mut playback, mut recorded) = RingBuffer::new(MIDI_QUEUE_CAPACITY);
    let mut renderer = MidiRenderer::new(rx, RATE, 0, true);
    let off = MidiMessage::from_bytes(&[0x80, 69, 0]).unwrap();
    let quiet = MidiMessage::from_bytes(&[0x90, 69, 42]).unwrap();
    for (frame, layer, message) in [(0, 0, ON), (16, 1, quiet), (32, 1, off), (64, 0, off)] {
        playback
            .push(MidiPlaybackEvent {
                frame,
                period_frames: 256,
                layer,
                message,
            })
            .unwrap();
    }

    let mut budget = MIDI_BLOCK_EVENTS;
    let MidiOutput::Piano(pcm) = renderer
        .render(
            signals.route().unwrap(),
            &signals,
            MidiBlock {
                playback_ns: 0,
                stream_frame: 0,
                voice_frame: 0,
                rate_hz: RATE,
                len: 256,
                monitor: false,
                instrument: false,
                generation: signals.generation.load(Acquire),
            },
            &mut budget,
            Some(&mut recorded),
        )
        .unwrap()
    else {
        panic!("expected Foil Piano output");
    };
    let mut expected = [0.; 256];
    let piano = Piano::new(NonZeroU32::new(RATE).unwrap());
    for (on, off, velocity) in [(0, 64, 96), (16, 32, 42)] {
        let mut voice = Voice::new(69, velocity, on).unwrap();
        voice.release_at(off);
        piano.render_voice_add(&voice, 0, &mut expected, 1., None);
    }
    assert!(expected[100].abs() > 0.01);
    assert!(
        pcm.iter()
            .zip(expected)
            .all(|(&actual, expected)| (actual - expected).abs() < 1e-6)
    );
}

#[test]
fn midi_record_overdub_recurs_without_reentering_the_tap_or_releasing_live_keys() {
    let signals = MidiSignals::default();
    let route = keyboard(&session(vec![]));
    signals.publish_route(Some(&route));
    let render_route = signals.route().unwrap();
    let (mut input, rx) = RingBuffer::new(MIDI_QUEUE_CAPACITY);
    let (mut playback, mut recorded) = RingBuffer::new(MIDI_QUEUE_CAPACITY);
    let mut renderer = MidiRenderer::new(rx, RATE, 0, true);
    enqueue_keyboard(&mut input, &signals, &route, ON, 0).unwrap();
    for (frame, message) in [
        (0, ON),
        (
            32,
            MidiMessage {
                status: 0xb0,
                data1: 120,
                data2: 0,
            },
        ),
    ] {
        playback
            .push(MidiPlaybackEvent {
                frame,
                period_frames: 128,
                layer: 0,
                message,
            })
            .unwrap();
    }
    for (i, frame) in [0, 128, 256].into_iter().enumerate() {
        let block = MidiBlock {
            playback_ns: frame as i64 * 1_000_000_000 / i64::from(RATE),
            stream_frame: frame,
            voice_frame: frame,
            rate_hz: RATE,
            len: 128,
            monitor: true,
            instrument: false,
            generation: signals.generation.load(Acquire),
        };
        let mut budget = MIDI_BLOCK_EVENTS;
        let MidiOutput::Piano(pcm) = renderer
            .render(
                render_route,
                &signals,
                block,
                &mut budget,
                Some(&mut recorded),
            )
            .unwrap()
        else {
            panic!("expected Foil Piano output");
        };
        assert!(
            pcm[32..].iter().any(|&sample| sample.abs() > 0.002),
            "Overdub CC120 must leave the live voice intact"
        );
        if i > 0 {
            let mut live = [0.; 128];
            let piano = Piano::new(NonZeroU32::new(RATE).unwrap());
            let mut voices = VoiceBank::default();
            voices.note_on(&piano, 0, 0, 69, 96);
            voices.render_add(&piano, frame, &mut live);
            assert!(
                pcm[..32]
                    .iter()
                    .zip(&live)
                    .any(|(combined, original)| combined != original)
            );
            assert_eq!(&pcm[32..], &live[32..]);
        }
        assert_eq!(renderer.tap(0).count(), usize::from(i == 0));
    }
    signals.clear();
    let reset = MidiBlock {
        playback_ns: 8_000_000,
        stream_frame: 384,
        voice_frame: 384,
        rate_hz: RATE,
        len: 128,
        monitor: true,
        instrument: false,
        generation: signals.generation.load(Acquire),
    };
    let mut budget = MIDI_BLOCK_EVENTS;
    let MidiOutput::Piano(pcm) = renderer
        .render(
            render_route,
            &signals,
            reset,
            &mut budget,
            Some(&mut recorded),
        )
        .unwrap()
    else {
        panic!("expected Foil Piano output");
    };
    assert!(pcm[..32].iter().any(|&sample| sample != 0.0));
    assert!(pcm[32..].iter().all(|&sample| sample == 0.0));
    assert_eq!(renderer.tap(0).count(), 0);
}

fn instrument_block(signals: &MidiSignals, playback_ns: i64, stream_frame: u64) -> MidiBlock {
    MidiBlock {
        playback_ns,
        stream_frame,
        voice_frame: stream_frame,
        rate_hz: RATE,
        len: 12,
        monitor: true,
        instrument: true,
        generation: signals.generation.load(Acquire),
    }
}

fn source_event(offset: u32, source: EventLayer, message: MidiMessage) -> SourceEvent {
    SourceEvent {
        offset,
        source,
        event: EventKind::Message(message),
    }
}

fn instrument_events(output: Option<MidiOutput<'_>>) -> &[SourceEvent] {
    let Some(MidiOutput::Instrument(events)) = output else {
        panic!("expected AU instrument events");
    };
    events
}

#[test]
fn au_instrument_live_offsets_clamp_but_recording_preserves_timestamps() {
    let signals = MidiSignals::default();
    let route = keyboard(&session(vec![]));
    signals.publish_route(Some(&route));
    let render_route = signals.route().unwrap();
    let (mut input, rx) = RingBuffer::new(MIDI_QUEUE_CAPACITY);
    let mut renderer = MidiRenderer::new(rx, RATE, 125_000, false);
    let late = MidiMessage::from_bytes(&[0x92, 62, 88]).unwrap();
    let cc = MidiMessage::from_bytes(&[0xb2, 1, 65]).unwrap();
    let off = MidiMessage::from_bytes(&[0x82, 62, 1]).unwrap();
    for (ns, message) in [
        (875_000, late),
        (1_125_000, ON),
        (1_250_000, cc),
        (1_375_000, off),
    ] {
        enqueue_keyboard(&mut input, &signals, &route, message, ns).unwrap();
    }

    let mut budget = MIDI_BLOCK_EVENTS;
    assert_eq!(
        instrument_events(renderer.render(
            render_route,
            &signals,
            instrument_block(&signals, 1_000_000, 100),
            &mut budget,
            None,
        )),
        [
            source_event(0, EventLayer::Live, late),
            source_event(0, EventLayer::Live, ON),
            source_event(6, EventLayer::Live, cc),
        ]
    );
    let tap = |midi: &MidiRenderer| {
        midi.tap(10)
            .map(|event| (event.frame, event.message))
            .collect::<Vec<_>>()
    };
    assert_eq!(tap(&renderer), [(78, late), (90, ON), (96, cc)]);

    assert_eq!(
        instrument_events(renderer.render(
            render_route,
            &signals,
            instrument_block(&signals, 1_250_000, 112),
            &mut budget,
            None,
        )),
        [source_event(0, EventLayer::Live, off)]
    );
    assert_eq!(tap(&renderer), [(102, off)]);
}

#[test]
fn au_instrument_coincident_events_keep_producer_order_and_overdub_layers() {
    let signals = MidiSignals::default();
    let route = keyboard(&session(vec![]));
    signals.publish_route(Some(&route));
    let render_route = signals.route().unwrap();
    let (mut input, rx) = RingBuffer::new(MIDI_QUEUE_CAPACITY);
    let (mut playback, mut recorded) = RingBuffer::new(MIDI_QUEUE_CAPACITY);
    let mut renderer = MidiRenderer::new(rx, RATE, 0, true);

    let pedal = MidiMessage::from_bytes(&[0xb0, 64, 127]).unwrap();
    let off = MidiMessage::from_bytes(&[0x90, ON.data1, 0]).unwrap();
    for message in [ON, pedal, off] {
        enqueue_keyboard(&mut input, &signals, &route, message, 125_000).unwrap();
    }
    for (layer, message) in [(42, ON), (42, off), (7, pedal)] {
        playback
            .push(MidiPlaybackEvent {
                frame: 6,
                period_frames: 12,
                layer,
                message,
            })
            .unwrap();
    }
    let repeat = [
        source_event(6, EventLayer::Overdub(42), ON),
        source_event(6, EventLayer::Overdub(42), off),
        source_event(6, EventLayer::Overdub(7), pedal),
    ];
    let mut budget = MIDI_BLOCK_EVENTS;
    assert_eq!(
        instrument_events(renderer.render(
            render_route,
            &signals,
            instrument_block(&signals, 0, 0),
            &mut budget,
            Some(&mut recorded),
        )),
        [
            source_event(6, EventLayer::Live, ON),
            source_event(6, EventLayer::Live, pedal),
            source_event(6, EventLayer::Live, off),
            repeat[0],
            repeat[1],
            repeat[2],
        ]
    );
    assert_eq!(
        renderer
            .tap(0)
            .map(|event| event.message)
            .collect::<Vec<_>>(),
        [ON, pedal, off]
    );

    enqueue_keyboard(&mut input, &signals, &route, ON, 250_000).unwrap();
    let mut block = instrument_block(&signals, 250_000, 12);
    block.monitor = false;
    assert_eq!(
        instrument_events(renderer.render(
            render_route,
            &signals,
            block,
            &mut budget,
            Some(&mut recorded),
        )),
        repeat
    );
    assert_eq!(
        renderer
            .tap(0)
            .map(|event| (event.frame, event.message))
            .collect::<Vec<_>>(),
        [(12, ON)]
    );

    enqueue_keyboard(&mut input, &signals, &route, off, 500_000).unwrap();
    let mut block = instrument_block(&signals, 500_000, 24);
    block.monitor = false;
    assert!(
        renderer
            .render(render_route, &signals, block, &mut budget, None)
            .is_none()
    );
    assert_eq!(
        renderer
            .tap(0)
            .map(|event| (event.frame, event.message))
            .collect::<Vec<_>>(),
        [(24, off)]
    );
}

#[test]
fn au_instrument_block_snapshot_leaves_new_generation_input_queued() {
    let signals = MidiSignals::default();
    let route = keyboard(&session(vec![]));
    signals.publish_route(Some(&route));
    let render_route = signals.route().unwrap();
    let (mut input, rx) = RingBuffer::new(MIDI_QUEUE_CAPACITY);
    let mut renderer = MidiRenderer::new(rx, RATE, 0, false);

    let snapshot = instrument_block(&signals, 0, 0);
    let generation = snapshot.generation;
    signals.clear();
    enqueue_keyboard(&mut input, &signals, &route, ON, 0).unwrap();
    let mut budget = MIDI_BLOCK_EVENTS;
    assert!(
        instrument_events(renderer.render(render_route, &signals, snapshot, &mut budget, None))
            .is_empty()
    );
    assert_eq!(renderer.generation(), generation);
    assert!(!renderer.still_current(&signals));
    assert_eq!(renderer.tap(0).count(), 0);

    assert_eq!(
        instrument_events(renderer.render(
            render_route,
            &signals,
            instrument_block(&signals, 0, 0),
            &mut budget,
            None,
        )),
        [source_event(0, EventLayer::Live, ON)]
    );
    assert!(renderer.still_current(&signals));
}

#[test]
fn au_instrument_overflow_drops_the_whole_block_and_allows_fresh_generation() {
    let signals = MidiSignals::default();
    let route = keyboard(&session(vec![]));
    signals.publish_route(Some(&route));
    let render_route = signals.route().unwrap();
    let (mut input, rx) = RingBuffer::new(MIDI_QUEUE_CAPACITY);
    let mut renderer = MidiRenderer::new(rx, RATE, 0, false);
    let off = MidiMessage::from_bytes(&[0x80, ON.data1, 0]).unwrap();

    for message in [ON, off, ON] {
        enqueue_keyboard(&mut input, &signals, &route, message, 0).unwrap();
    }
    let snapshot = instrument_block(&signals, 0, 0);
    let generation = snapshot.generation;
    let mut budget = 1;
    assert!(
        renderer
            .render(render_route, &signals, snapshot, &mut budget, None)
            .is_none()
    );
    assert_eq!(renderer.tap(0).count(), 0);
    assert!(matches!(
        signals.fault_since(generation),
        Some(StopCause::MidiOverflow)
    ));
    assert_eq!(signals.dropped.load(Relaxed), 3);
    assert!(!renderer.still_current(&signals));

    let faulted = instrument_block(&signals, 0, 0);
    signals.clear();
    enqueue_keyboard(&mut input, &signals, &route, off, 0).unwrap();
    let mut budget = MIDI_BLOCK_EVENTS;
    assert!(
        renderer
            .render(render_route, &signals, faulted, &mut budget, None)
            .is_none()
    );
    assert_eq!(
        instrument_events(renderer.render(
            render_route,
            &signals,
            instrument_block(&signals, 0, 0),
            &mut budget,
            None,
        )),
        [source_event(0, EventLayer::Live, off)]
    );
    assert!(renderer.still_current(&signals));
}

#[test]
fn au_instrument_switch_does_not_revive_old_piano_voices() {
    let signals = MidiSignals::default();
    let route = keyboard(&session(vec![]));
    signals.publish_route(Some(&route));
    let render_route = signals.route().unwrap();
    let (mut input, rx) = RingBuffer::new(MIDI_QUEUE_CAPACITY);
    let mut renderer = MidiRenderer::new(rx, RATE, 0, false);

    enqueue_keyboard(&mut input, &signals, &route, ON, 0).unwrap();
    let mut block = instrument_block(&signals, 0, 0);
    block.instrument = false;
    block.len = 128;
    let mut budget = MIDI_BLOCK_EVENTS;
    let Some(MidiOutput::Piano(pcm)) =
        renderer.render(render_route, &signals, block, &mut budget, None)
    else {
        panic!("expected Foil Piano output");
    };
    assert!(pcm.iter().any(|sample| sample.abs() > 0.002));

    assert!(
        instrument_events(renderer.render(
            render_route,
            &signals,
            instrument_block(&signals, 2_666_667, 128),
            &mut budget,
            None,
        ))
        .is_empty()
    );

    let mut block = instrument_block(&signals, 2_916_667, 140);
    block.instrument = false;
    block.len = 128;
    let Some(MidiOutput::Piano(pcm)) =
        renderer.render(render_route, &signals, block, &mut budget, None)
    else {
        panic!("expected Foil Piano output");
    };
    assert!(pcm.iter().all(|&sample| sample == 0.));
}
