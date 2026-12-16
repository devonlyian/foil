use std::{
    alloc::System,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::SystemTime,
};

use foil_audio::{
    AudioEngine, AudioError, AuditionCache, AuditionJob, AuditionSide, BufferChoice, InputChoice,
    InputRoute, InputSetup, ManualOutput, MediaKey, PlaybackState, RecordSchedule,
    RecordingDestination, RecordingEnd, RecordingPlan, SourceError, SourceOpener, SourceReader,
    TICKS_PER_SECOND, TrackInput,
};
use foil_project::{
    session::{
        Command, ImportBatch, PcmFormat, Placement, Session, SourceInfo,
        editing::{ClipEdit, Edge, Operation, Selection},
        midi::{MidiClipInput, MidiEdit, MidiOp, NoteInput},
    },
    time::Time,
};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static ALLOCATOR: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[derive(Default)]
struct Source {
    bad: AtomicBool,
}

impl SourceOpener for Source {
    fn validate(&self, _: MediaKey) -> Result<(), SourceError> {
        if self.bad.load(Relaxed) {
            return Err(io::Error::other("Unusable original").into());
        }
        Ok(())
    }

    fn open(&self, media: MediaKey, _: u32) -> Result<Box<dyn SourceReader>, SourceError> {
        Ok(Box::new(Reader(if media.id == 0 { 0.25 } else { -0.5 })))
    }
}

struct Reader(f32);

impl SourceReader for Reader {
    fn read_at(&mut self, _: u64, out: &mut [[f32; 2]]) -> Result<usize, SourceError> {
        out.fill([self.0; 2]);
        Ok(out.len())
    }
}

fn import(session: &mut Session, path: std::path::PathBuf, frames: u64) {
    session
        .execute(Command::Import(ImportBatch::new(
            session.origin(),
            session.revision(),
            vec![SourceInfo::new(
                path,
                44 + frames * 4,
                SystemTime::UNIX_EPOCH,
                48_000,
                2,
                frames,
                PcmFormat::I16,
            )],
            Time::ZERO,
            Placement::SeparateTracks,
        )))
        .unwrap();
}

fn callback(device: &mut ManualOutput, out: &mut [f32], channels: usize) {
    let stats = {
        let region = Region::new(ALLOCATOR);
        device.render(out, channels);
        region.change()
    };
    assert_eq!(
        (stats.allocations, stats.reallocations, stats.deallocations),
        (0, 0, 0)
    );
}

#[test]
fn production_callback_does_not_allocate_reallocate_or_free() {
    let source = Arc::new(Source::default());
    let (mut engine, mut device) =
        AudioEngine::with_manual_source(48_000, Arc::clone(&source) as Arc<dyn SourceOpener>)
            .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    import(&mut session, directory.path().join("original.wav"), 48_000);
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    while device.pump() {}
    let mut out = [0.0; 4097 * 4];
    for frames in [1, 63, 128, 257, 4097] {
        callback(&mut device, &mut out[..frames * 4], 4);
        assert!(
            out[..frames * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .all(|frame| *frame == [0.25, 0.25, 0.0, 0.0])
        );
    }
    while device.pump() {}
    let clip = session.clips()[0].id();
    let track = session.clips()[0].channel();
    let at = engine.poll().position_frames.unwrap();
    let frame = |at| Time::from_frames(at, 48_000).unwrap();
    let edit = ClipEdit::new(
        &session,
        Operation::Move {
            selection: Selection::Clips(vec![clip]),
            at: frame(at + 1),
            track,
        },
    );
    session.execute(Command::EditClips(edit)).unwrap();
    for undo in [false, true] {
        if undo {
            session.execute(Command::Undo).unwrap();
        }
        engine.apply_clip_edit(&session, None).unwrap();
        out.fill(f32::NAN);
        // The callback returns the partially consumed old page and the full ready
        // queue without dropping their allocations on the audio thread.
        callback(&mut device, &mut out, 4);
        assert!(out.iter().all(|&sample| sample == 0.0));
        while device.pump() {}
        let resume = &mut out[..16];
        callback(&mut device, resume, 4);
        let sound = [0.25, 0.25, 0.0, 0.0];
        assert_eq!(&resume[..4], &if undo { sound } else { [0.; 4] });
        assert!(resume[4..].as_chunks::<4>().0.iter().all(|&f| f == sound));
    }
    assert_eq!(engine.poll().position_frames, Some(at + 8));
    assert_eq!(engine.poll().dropouts, 0);

    engine.seek(Time::from_ticks(TICKS_PER_SECOND / 2));
    callback(&mut device, &mut out, 4);
    assert!(out.iter().all(|&sample| sample == 0.0));
    while device.pump() {}
    for _ in 0..5 {
        callback(&mut device, &mut out, 4);
    }
    assert_eq!(engine.poll().dropouts, 1);
    assert!(out.iter().all(|&sample| sample == 0.0));
    engine.seek(Time::from_frames(47_999, 48_000).unwrap());
    callback(&mut device, &mut out, 4);
    while device.pump() {}
    callback(&mut device, &mut out, 4);
    assert_eq!(out[..4], [0.25, 0.25, 0.0, 0.0]);
    assert!(out[4..].iter().all(|&sample| sample == 0.0));
    assert_eq!(engine.poll().state, PlaybackState::Ended);
    engine.play().unwrap();
    while device.pump() {}
    let at = engine.poll().position();
    engine.panic_output();
    callback(&mut device, &mut out, 4);
    assert!(out.iter().all(|&sample| sample == 0.0));
    assert_eq!(engine.poll().position(), at);
    session.execute(Command::Undo).unwrap();
    engine.set_project(&session).unwrap();
    callback(&mut device, &mut out, 4);
    assert!(out.iter().all(|&sample| sample == 0.0));
    assert!(engine.poll().track_ids.is_empty());
    import(
        &mut session,
        directory.path().join("replacement.wav"),
        48_000,
    );
    engine.set_project(&session).unwrap();
    assert!(matches!(engine.play(), Err(AudioError::PanicLatched)));
    engine.resume_output();
    assert!(!device.pump());
    callback(&mut device, &mut out, 4);
    assert!(out.iter().all(|&sample| sample == 0.0));
    engine.play().unwrap();
    while device.pump() {}
    callback(&mut device, &mut out, 4);
    assert!(
        out.as_chunks::<4>()
            .0
            .iter()
            .all(|frame| *frame == [-0.5, -0.5, 0.0, 0.0])
    );

    engine.set_loop(Some(Time::ZERO..frame(24_000))).unwrap();
    engine.seek(frame(23_999));
    callback(&mut device, &mut out[..4], 4);
    while device.pump() {}
    callback(&mut device, &mut out[..16], 4);
    assert!(
        out[..16]
            .as_chunks::<4>()
            .0
            .iter()
            .all(|&f| f == [-0.5, -0.5, 0.0, 0.0])
    );
    assert_eq!(engine.poll().position_frames, Some(3));

    source.bad.store(true, Relaxed);
    engine.seek(frame(10));
    callback(&mut device, &mut out[..4], 4);
    assert!(!device.pump());
    assert_eq!(engine.poll().state, PlaybackState::Fault);
    callback(&mut device, &mut out, 4);
    assert!(out.iter().all(|&sample| sample == 0.0));
    assert_eq!(engine.poll().position_frames, Some(10));
    source.bad.store(false, Relaxed);

    let mut short = Session::empty();
    import(&mut short, directory.path().join("short.wav"), 3);
    engine.set_project(&short).unwrap();
    engine.set_loop(Some(Time::ZERO..frame(3))).unwrap();
    engine.seek(Time::ZERO);
    engine.play().unwrap();
    while device.pump() {}
    // Eight prepared 2,048-frame pages hold ten full meter windows. Do not poll or
    // pump between callbacks, so the final windows exercise the full meter queue.
    for _ in 0..4 {
        callback(&mut device, &mut out[..4096 * 4], 4);
        assert!(
            out[..4096 * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .all(|&f| f == [0.25, 0.25, 0.0, 0.0])
        );
    }
    let status = engine.poll();
    assert_eq!(status.position_frames, Some(16_384 % 3));
    assert_eq!(status.meters.unwrap().master().peak, [0.25; 2]);

    audition_callbacks(&directory, &mut engine, &mut device, &mut out);
    midi_callbacks(&directory, &mut engine, &mut device, &mut out);
    fade_callbacks(&directory, &mut engine, &mut device, &mut out);
    live_midi_callbacks(&mut engine, &mut device, &mut out);
    midi_recording_callbacks(&directory, &mut engine, &mut device, &mut out);
    recording_callbacks(&directory, &mut engine, &mut device, &mut out);
}

fn audition_callbacks(
    directory: &tempfile::TempDir,
    engine: &mut AudioEngine,
    device: &mut ManualOutput,
    out: &mut [f32],
) {
    use foil_dsp::wav::{SampleFormat, WavSpec, WavWriter};
    let tone = |name, polarity: f32| {
        let path = directory.path().join(name);
        let mut writer = WavWriter::new(
            std::fs::File::create(&path).unwrap(),
            WavSpec {
                sample_rate_hz: 48_000,
                sample_format: SampleFormat::Float32,
                frame_count: 3,
            },
        )
        .unwrap();
        writer
            .write_frames(&[
                [0.125 * polarity; 2],
                [0.25 * polarity; 2],
                [0.375 * polarity; 2],
            ])
            .unwrap();
        drop(writer.finish().unwrap());
        let metadata = path.metadata().unwrap();
        let mut session = Session::empty();
        session
            .execute(Command::Import(ImportBatch::new(
                session.origin(),
                session.revision(),
                vec![SourceInfo::new(
                    path.canonicalize().unwrap(),
                    metadata.len(),
                    metadata.modified().unwrap(),
                    48_000,
                    2,
                    3,
                    PcmFormat::F32,
                )],
                Time::ZERO,
                Placement::SeparateTracks,
            )))
            .unwrap();
        session
    };
    let a = tone("audition-a.wav", 1.);
    let b = tone("audition-b.wav", -1.);
    let pair = AuditionJob::prepare(
        &a,
        &b,
        Time::ZERO..Time::from_frames(3, 48_000).unwrap(),
        48_000,
        None,
    )
    .unwrap()
    .render(&mut AuditionCache::default(), || false, |_, _| {})
    .unwrap();
    engine.start_audition(pair, true).unwrap();
    callback(device, &mut out[..4], 4); // Recycle the former arrangement before preroll.
    while device.pump() {}
    let mut position = 0;
    for (i, frames) in [1, 63, 128, 257, 4097].into_iter().enumerate() {
        engine.select_audition(if i % 2 == 0 {
            AuditionSide::B
        } else {
            AuditionSide::A
        });
        callback(device, &mut out[..frames * 4], 4);
        position += frames as u64;
        assert_eq!(engine.poll().audition.unwrap().offset_frames, position % 3);
        while device.pump() {}
    }
    assert!(engine.poll().audition.unwrap().heard_b);
    assert!(out[4096 * 4] < 0.);
    engine.panic_output();
    callback(device, out, 4);
    assert!(out.iter().all(|&sample| sample == 0.));
    engine.resume_output();
    callback(device, out, 4);
    assert!(out.iter().all(|&sample| sample == 0.));
    while device.pump() {}
}

fn fade_callbacks(
    directory: &tempfile::TempDir,
    engine: &mut AudioEngine,
    device: &mut ManualOutput,
    out: &mut [f32],
) {
    let mut session = Session::empty();
    import(&mut session, directory.path().join("fade-a.wav"), 4096);
    import(&mut session, directory.path().join("fade-b.wav"), 4096);
    let frame = |at| Time::from_frames(at, 48_000).unwrap();
    let left = session.clips()[0].id();
    let right = session.clips()[1].id();
    let track = session.clips()[0].channel();
    for op in [
        Operation::Trim {
            clip: left,
            edge: Edge::End,
            at: frame(768),
        },
        Operation::Trim {
            clip: right,
            edge: Edge::Start,
            at: frame(1024),
        },
        Operation::Move {
            selection: Selection::Clips(vec![right]),
            at: frame(768),
            track,
        },
        Operation::Trim {
            clip: right,
            edge: Edge::End,
            at: frame(1000),
        },
        Operation::SetCrossfade {
            left,
            right,
            duration: frame(240),
        },
    ] {
        session
            .execute(Command::EditClips(ClipEdit::new(&session, op)))
            .unwrap();
    }
    engine.set_project(&session).unwrap();
    engine.set_loop(Some(Time::ZERO..frame(1000))).unwrap();
    engine.seek(frame(647));
    let dropouts = engine.poll().dropouts;
    engine.play().unwrap();
    let mut position = 647;
    for count in [1, 63, 128, 257, 4097] {
        while device.pump() {}
        let block = &mut out[..count * 2];
        callback(device, block, 2);
        for (i, &[l, r]) in block.as_chunks::<2>().0.iter().enumerate() {
            let at = (position + i) % 1000;
            let expected = if at < 648 {
                0.25
            } else if at >= 888 {
                -0.5
            } else {
                let angle = std::f32::consts::FRAC_PI_2 * (at - 648) as f32 / 239.;
                0.25 * angle.cos() - 0.5 * angle.sin()
            };
            assert!((l - expected).abs() < 1e-6 && (r - expected).abs() < 1e-6);
        }
        position += count;
    }
    assert_eq!(engine.poll().dropouts, dropouts);
}

fn live_midi_callbacks(engine: &mut AudioEngine, device: &mut ManualOutput, out: &mut [f32]) {
    use foil_audio::{MidiInputRoute, MidiInputSource, MidiMessage};
    use foil_project::session::midi::MidiRecordMode;

    engine.stop();
    let mut session = Session::empty();
    session
        .execute(Command::Midi(MidiEdit::new(
            &session,
            vec![MidiOp::AddTrack {
                name: "Live Piano".into(),
                clips: vec![],
            }],
        )))
        .unwrap();
    engine.set_project(&session).unwrap();
    let route = MidiInputRoute {
        track: session.channels()[0].id(),
        source: MidiInputSource::ComputerKeyboard,
        channel: None,
        mode: MidiRecordMode::Merge,
        monitor: true,
    };
    engine.set_midi_input(Some(route)).unwrap();
    while device.pump() {}
    let on = MidiMessage::from_bytes(&[0x90, 69, 96]).unwrap();
    engine.send_midi(on).unwrap();
    while device.pump() {}
    let mut audible = false;
    for frames in [1, 63, 128, 257, 4097] {
        let block = &mut out[..frames * 4];
        callback(device, block, 4);
        audible |= block.iter().any(|&sample| sample != 0.0);
    }
    assert!(audible);

    for _ in 0..257 {
        engine.send_midi(on).unwrap();
    }
    while device.pump() {}
    callback(device, &mut out[..4 * 257], 4);
    assert!(out[..4 * 257].iter().all(|&sample| sample == 0.));
    assert!(engine.poll().midi_overflow);

    engine.clear_midi_notes();
    let mut accepted = 0;
    while engine.send_midi(on).is_ok() {
        accepted += 1;
        assert!(accepted <= 4096);
    }
    assert_eq!(accepted, 4096);
    engine.panic_output();
    callback(device, out, 4);
    assert!(out.iter().all(|&sample| sample == 0.));
    engine.resume_output();
    while device.pump() {}
    callback(device, out, 4);
    assert!(out.iter().all(|&sample| sample == 0.));
}

fn midi_callbacks(
    directory: &tempfile::TempDir,
    engine: &mut AudioEngine,
    device: &mut ManualOutput,
    out: &mut [f32],
) {
    let mut session = Session::empty();
    import(
        &mut session,
        directory.path().join("midi-guide.wav"),
        48_000,
    );
    engine.set_project(&session).unwrap();
    let range = Time::ZERO..session.end_time();
    engine.set_loop(Some(range.clone())).unwrap();
    engine.seek(Time::ZERO);
    engine.play().unwrap();
    while device.pump() {}
    callback(device, &mut out[..4], 4);
    assert_eq!(&out[..4], &[0.25, 0.25, 0., 0.]);
    let before = engine.poll();

    let command = MidiEdit::new(
        &session,
        vec![MidiOp::AddTrack {
            name: "Piano".into(),
            clips: vec![MidiClipInput::new(
                "A4",
                0,
                1920,
                vec![NoteInput::new(0, 69, 0, 1800, 100)],
                vec![],
            )],
        }],
    );
    session.execute(Command::Midi(command)).unwrap();
    engine
        .apply_arrangement(&session, Some(range.clone()))
        .unwrap();
    let mut heard_piano = false;
    for frames in [1, 63, 128, 257, 4097].into_iter().cycle().take(35) {
        while device.pump() {}
        let block = &mut out[..frames * 4];
        callback(device, block, 4);
        for [left, right, third, fourth] in block.as_chunks::<4>().0 {
            assert_eq!([*third, *fourth], [0.; 2]);
            assert_eq!(left, right);
            assert!(*left > 0.15);
            heard_piano |= *left != 0.25;
        }
    }
    assert!(heard_piano);
    let status = engine.poll();
    assert_eq!(status.epoch, before.epoch);
    assert_eq!(status.dropouts, before.dropouts);
    assert_eq!(status.track_ids.len(), 2);

    session.execute(Command::Undo).unwrap();
    engine.apply_arrangement(&session, Some(range)).unwrap();
    for frames in [1, 63, 128, 257, 4097].into_iter().cycle().take(35) {
        while device.pump() {}
        callback(device, &mut out[..frames * 4], 4);
    }
    let status = engine.poll();
    assert_eq!(status.epoch, before.epoch);
    assert_eq!(status.dropouts, before.dropouts);
    assert_eq!(status.track_ids.len(), 1);
    callback(device, &mut out[..4], 4);
    assert_eq!(&out[..4], &[0.25, 0.25, 0., 0.]);
}

fn midi_recording_callbacks(
    directory: &tempfile::TempDir,
    engine: &mut AudioEngine,
    device: &mut ManualOutput,
    out: &mut [f32],
) {
    use foil_audio::{MidiInputRoute, MidiInputSource, MidiMessage};
    use foil_project::session::midi::MidiRecordMode;

    engine.stop();
    let mut session = Session::empty();
    let edit = MidiEdit::new(
        &session,
        vec![MidiOp::AddTrack {
            name: "Piano".into(),
            clips: Vec::new(),
        }],
    );
    session.execute(Command::Midi(edit)).unwrap();
    engine.set_project(&session).unwrap();
    let route = MidiInputRoute {
        track: session.channels()[0].id(),
        source: MidiInputSource::ComputerKeyboard,
        channel: None,
        monitor: true,
        mode: MidiRecordMode::Merge,
    };
    let at = |frame| Time::from_frames(frame, 48_000).unwrap();
    let plan = RecordingPlan::midi(
        &session,
        route,
        RecordSchedule::new(
            Time::ZERO,
            Some(at(0)..at(24_000)),
            Some(at(1)..at(512)),
            0,
            false,
        ),
        RecordingDestination::new(directory.path().join("midi-recovery"), None),
    )
    .unwrap();
    engine.start_recording(plan).unwrap();
    while device.pump_recording() {}
    while device.pump() {}
    let ns = |frame: u64| frame * 1_000_000_000 / 48_000;
    let measured = |device: &mut ManualOutput, out: &mut [f32], frame| {
        let stats = {
            let region = Region::new(ALLOCATOR);
            device.render_at(out, 4, ns(frame));
            region.change()
        };
        assert_eq!(
            (stats.allocations, stats.reallocations, stats.deallocations),
            (0, 0, 0)
        );
    };
    for (frame, bytes) in [
        (0, [0x90, 60, 96]),
        (63, [0xb0, 64, 127]),
        (256, [0x80, 60, 0]),
        (510, [0xb0, 64, 0]),
    ] {
        engine
            .send_midi_at(MidiMessage::from_bytes(&bytes).unwrap(), ns(frame))
            .unwrap();
    }
    while device.pump() {}
    let mut at = 0;
    for size in [1, 63, 128, 257, 4097].into_iter().cycle() {
        let n = size.min(24_512 - at);
        if n == 0 {
            break;
        }
        measured(device, &mut out[..n as usize * 4], at);
        while device.pump_recording() {}
        while device.pump() {}
        at += n;
    }
    assert_eq!(engine.poll().recording.recorded_frames, 1022);
    for _ in 0..257 {
        engine
            .send_midi_at(MidiMessage::from_bytes(&[0x90, 64, 96]).unwrap(), ns(at))
            .unwrap();
    }
    while device.pump() {}
    measured(device, &mut out[..257 * 4], at);
    assert!(out[..257 * 4].iter().all(|&sample| sample == 0.));
    while device.pump() {}
    while device.pump_recording() {}
    let result = engine.take_recording_result().unwrap();
    assert!(matches!(&result.end, RecordingEnd::Failed(message) if message.contains("MIDI queue")));
    assert_eq!(result.midi_passes.len(), 1);
    assert_eq!(result.midi_passes[0].pass.notes()[0].pitch, 60);
    assert!(result.passes.is_empty());
}

fn recording_callbacks(
    directory: &tempfile::TempDir,
    engine: &mut AudioEngine,
    device: &mut ManualOutput,
    out: &mut [f32],
) {
    let prior_losses = engine.poll().recording_losses;
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    engine.set_project(&session).unwrap();
    let catalog = engine.poll().input_catalog;
    let choice = InputChoice::new(catalog.devices[0].id.clone(), 1, BufferChoice::Default);
    let setup = InputSetup::new(
        choice,
        vec![TrackInput::new(track, InputRoute::Mono(0), true, true)],
        0,
    );
    engine.set_input(Some(setup.clone())).unwrap();
    while device.pump() {}
    let input = [0.25_f32; 4097];
    let ns = |frame| frame * 1_000_000_000 / 48_000;
    let io_callbacks =
        |device: &mut ManualOutput, input: &[f32], capture_ns, out: &mut [f32], playback_ns| {
            let stats = {
                let region = Region::new(ALLOCATOR);
                device.capture_at(input, 1, capture_ns);
                device.render_at(out, 4, playback_ns);
                region.change()
            };
            assert_eq!(
                (stats.allocations, stats.reallocations, stats.deallocations),
                (0, 0, 0)
            );
        };

    let mut frame = 256;
    device.capture_at(&input[..128], 1, 0);
    device.capture_at(&input[..128], 1, ns(128));
    let mut heard_monitor = false;
    let mono = 0.25 * std::f32::consts::FRAC_1_SQRT_2;
    for frames in [1, 63, 128, 257, 4097] {
        io_callbacks(
            device,
            &input[..frames],
            ns(frame),
            &mut out[..frames * 4],
            ns(frame),
        );
        heard_monitor |= out[..frames * 4]
            .as_chunks::<4>()
            .0
            .contains(&[mono, mono, 0., 0.]);
        frame += frames as u64;
    }
    assert!(heard_monitor);
    assert_eq!(engine.poll().position(), Time::ZERO);

    let at = |frame| Time::from_frames(frame, 48_000).unwrap();
    let plan = RecordingPlan::new(
        &session,
        setup,
        RecordSchedule::new(
            Time::ZERO,
            Some(at(0)..at(24_001)),
            Some(at(63)..at(257)),
            1,
            false,
        ),
        RecordingDestination::new(directory.path().join("recovery"), None),
    )
    .unwrap();
    engine.start_recording(plan).unwrap();
    assert!(device.pump_recording());
    io_callbacks(device, &input[..128], 0, &mut out[..512], 0);
    assert!(out[..512].iter().all(|&sample| sample == 0.));
    while device.pump_recording() {}
    while device.pump() {}
    let mut frame = 0;
    let end = 96_000 + 24_001 + 4097;
    for frames in [1, 63, 128, 257, 4097].into_iter().cycle() {
        if frame == end {
            break;
        }
        let frames = frames.min((end - frame) as usize);
        io_callbacks(
            device,
            &input[..frames],
            ns(frame + 128),
            &mut out[..frames * 4],
            ns(frame),
        );
        frame += frames as u64;
        while device.pump_recording() {}
        while device.pump() {}
    }
    assert_eq!(engine.poll().recording.recorded_frames, 388);
    assert_eq!(engine.poll().position_frames, Some(4097));

    // Fill the record descriptor queue with short callbacks, without letting the
    // worker free any slots. The callback that sees the fault must not publish sound.
    let stats = {
        let region = Region::new(ALLOCATOR);
        for n in 0..=3_200 {
            device.capture_at(&input[..1], 1, ns(frame + 128 + n));
        }
        device.render_at(&mut out[..256], 4, ns(frame));
        region.change()
    };
    assert_eq!(
        (stats.allocations, stats.reallocations, stats.deallocations),
        (0, 0, 0)
    );
    assert!(out[..256].iter().all(|&sample| sample == 0.));
    engine.panic_output();
    io_callbacks(
        device,
        &input[..1],
        ns(frame + 3_329),
        &mut out[..256],
        ns(frame + 64),
    );
    assert!(out[..256].iter().all(|&sample| sample == 0.));
    while device.pump_recording() {}
    let result = engine.take_recording_result().unwrap();
    assert!(matches!(&result.end, RecordingEnd::Failed(message) if message.contains("queue")));
    assert_eq!(result.common_frames, 388);
    assert_eq!(engine.poll().recording_losses, prior_losses + 1);
    assert!(engine.poll().panic_latched);
}
