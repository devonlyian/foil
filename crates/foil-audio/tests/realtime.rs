use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::SystemTime,
};

use foil_audio::CallbackAllocator;
use foil_audio::{
    AudioEngine, AudioError, AuditionCache, AuditionJob, AuditionSide, BufferChoice, InputChoice,
    InputRoute, InputSetup, ManualOutput, MediaKey, PlaybackState, RecordSchedule,
    RecordingDestination, RecordingEnd, RecordingPlan, SourceError, SourceOpener, SourceReader,
    TICKS_PER_SECOND, TrackInput,
};
use foil_project::{
    session::{
        Command, ImportBatch, Param, PcmFormat, Placement, Session, SourceInfo,
        automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
        editing::{ClipEdit, Edge, Operation, Selection},
        midi::{MidiClipInput, MidiEdit, MidiOp, NoteInput},
        routing::{AuKey, PluginKey, PluginState, RoutingEdit, RoutingOp},
    },
    time::Time,
};

#[path = "realtime/effects.rs"]
mod effects;

#[path = "realtime/groups.rs"]
mod groups;

#[path = "realtime/live.rs"]
mod live;

#[path = "realtime/sidechain.rs"]
mod sidechain;

#[path = "realtime/round_trip.rs"]
mod round_trip;

#[path = "realtime/stems.rs"]
mod stems;

#[global_allocator]
static ALLOCATOR: CallbackAllocator = CallbackAllocator;

const FRAME_COUNTS: [usize; 5] = [1, 63, 128, 257, 4097];
const RATE: u32 = 48_000;

fn time(frame: u64) -> Time {
    Time::from_frames(frame, RATE).unwrap()
}

fn ns(frame: u64) -> u64 {
    frame * 1_000_000_000 / u64::from(RATE)
}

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

#[track_caller]
fn measure(label: &str, frames: usize, callback: impl FnOnce()) {
    assert_eq!(
        ALLOCATOR.measure(callback),
        (0, 0, 0),
        "{label}, {frames} frames (allocations, reallocations, deallocations)"
    );
}

#[track_caller]
fn callback(device: &mut ManualOutput, out: &mut [f32], channels: usize) {
    measure("output", out.len() / channels, || {
        device.render(out, channels)
    });
}

#[track_caller]
fn timed_callback(device: &mut ManualOutput, out: &mut [f32], frame: u64) {
    let playback_ns = ns(frame);
    measure("timestamped output", out.len() / 4, || {
        device.render_at(out, 4, playback_ns);
    });
}

#[track_caller]
fn capture_callback(device: &mut ManualOutput, input: &[f32], frame: u64) {
    let capture_ns = ns(frame);
    measure("input", input.len(), || {
        device.capture_at(input, 1, capture_ns)
    });
}

#[test]
fn callback_measurement_excludes_concurrent_worker_heap_operations() {
    let start = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            while !start.load(std::sync::atomic::Ordering::Acquire) {
                std::thread::yield_now();
            }
            ALLOCATOR.measure(|| {
                let mut bytes = std::hint::black_box(Vec::<u8>::with_capacity(1));
                bytes.reserve_exact(1024);
                drop(std::hint::black_box(bytes));
            })
        });
        let callback_ops = ALLOCATOR.measure(|| {
            start.store(true, std::sync::atomic::Ordering::Release);
            while !worker.is_finished() {
                std::thread::yield_now();
            }
        });
        assert_eq!(worker.join().unwrap(), (1, 1, 1));
        assert_eq!(callback_ops, (0, 0, 0));
    });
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
    let preview_path = directory.path().join("preview.wav");
    let mut writer = foil_dsp::wav::WavWriter::new(
        std::fs::File::create(&preview_path).unwrap(),
        foil_dsp::wav::WavSpec {
            sample_rate_hz: RATE,
            sample_format: foil_dsp::wav::SampleFormat::Float32,
            frame_count: 17,
        },
    )
    .unwrap();
    writer.write_frames(&[[0.25; 2]; 17]).unwrap();
    writer.finish().unwrap();
    let preview = foil_audio::probe_wav(&preview_path).unwrap();
    engine.start_preview(preview.clone(), true, 0.).unwrap();
    device.pump();
    let first = &mut out[..16];
    callback(&mut device, first, 4);
    assert_eq!(first, &[0.5, 0.5, 0., 0.].repeat(4));
    engine.start_preview(preview, false, 0.).unwrap();
    // A full, partly consumed preview ring cannot play under the new generation.
    callback(&mut device, first, 4);
    assert_eq!(first, &[0.25, 0.25, 0., 0.].repeat(4));
    device.pump();
    let ending = &mut out[..24 * 4];
    callback(&mut device, ending, 4);
    assert_eq!(&ending[..17 * 4], &[0.5, 0.5, 0., 0.].repeat(17));
    assert_eq!(&ending[17 * 4..], &[0.25, 0.25, 0., 0.].repeat(7));
    engine.stop_preview();
    engine.seek(Time::ZERO);
    callback(&mut device, &mut out[..4], 4);
    assert_eq!(out[..4], [0.; 4]);
    while device.pump() {}
    for frames in FRAME_COUNTS {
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
    arrangement_callbacks(&directory, &mut engine, &mut device, &mut out);
    automation_callbacks(&directory, &mut engine, &mut device, &mut out);
    fade_callbacks(&directory, &mut engine, &mut device, &mut out);
    live_midi_callbacks(&mut engine, &mut device, &mut out);
    au_instrument_swap_callbacks(&directory, &mut out);
    midi_recording_callbacks(&directory, &mut engine, &mut device, &mut out);
    recording_callbacks(&directory, &mut engine, &mut device, &mut out);
    effect_return_callbacks(&directory, &mut out);
}

fn effect_return_callbacks(directory: &tempfile::TempDir, out: &mut [f32]) {
    let (mut engine, mut device) =
        AudioEngine::with_manual_source(RATE, Arc::new(Source::default())).unwrap();
    let mut session = Session::empty();
    import(
        &mut session,
        directory.path().join("return-source.wav"),
        32_768,
    );
    let source = session.clips()[0].channel();
    session
        .execute(Command::Routing(RoutingEdit::new(
            &session,
            RoutingOp::AddReturn {
                source: Some(source),
                unit: PluginState::new(
                    PluginKey::AudioUnit {
                        component: AuKey::new(u32::from_be_bytes(*b"aufx"), 1, 1),
                        version: 1,
                    },
                    "Bypassed return",
                    Arc::from([]),
                ),
            },
        )))
        .unwrap();
    let bus = session
        .channels()
        .iter()
        .find(|channel| matches!(channel.id(), foil_project::session::ChannelId::Fx(_)))
        .unwrap();
    session
        .execute(Command::Bypass(bus.id(), bus.inserts()[0]))
        .unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    while device.pump() {}
    for frames in FRAME_COUNTS {
        callback(&mut device, &mut out[..frames * 4], 4);
        assert!(
            out[..frames * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .all(|frame| *frame == [0.5, 0.5, 0., 0.])
        );
    }
    let meters = engine.poll().meters.unwrap();
    assert_eq!(meters.tracks()[0].peak, [0.25; 2]);
    assert_eq!(meters.buses()[0].peak, [0.25; 2]);
    assert_eq!(meters.master().peak, [0.5; 2]);
    let preview = foil_audio::probe_wav(&directory.path().join("preview.wav")).unwrap();
    engine.start_preview(preview, true, 0.).unwrap();
    while device.pump() {}
    callback(&mut device, &mut out[..128 * 4], 4);
    assert!(
        out[..128 * 4]
            .as_chunks::<4>()
            .0
            .iter()
            .all(|frame| *frame == [0.75, 0.75, 0., 0.])
    );
    engine.stop();
    engine.stop_preview();
    callback(&mut device, out, 4);
    assert!(out.iter().all(|&sample| sample == 0.));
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
    // Start the one-frame callback on the last frame, so even it crosses the wrap.
    callback(device, &mut out[..8], 4);
    let mut position = 2;
    let mut blend = 0.;
    let dropouts = engine.poll().dropouts;
    for (i, frames) in FRAME_COUNTS.into_iter().enumerate() {
        let (side, target) = if i % 2 == 0 {
            (AuditionSide::B, 1.)
        } else {
            (AuditionSide::A, 0.)
        };
        engine.select_audition(side);
        let block = &mut out[..frames * 4];
        callback(device, block, 4);
        for (i, &[l, r, extra_l, extra_r]) in block.as_chunks::<4>().0.iter().enumerate() {
            let amplitude = (1 + (position + i) % 3) as f32 / 8.;
            let b = blend + (target - blend) * (i + 1).min(240) as f32 / 240.;
            let expected = amplitude * (1. - 2. * b);
            assert!((l - expected).abs() < 1e-6, "{frames} frames, offset {i}");
            assert_eq!([r, extra_l, extra_r], [l, 0., 0.]);
        }
        blend += (target - blend) * frames.min(240) as f32 / 240.;
        position += frames;
        let status = engine.poll();
        assert_eq!(status.dropouts, dropouts);
        let audition = status.audition.unwrap();
        assert_eq!(audition.side, side);
        assert_eq!(audition.offset_frames, (position % 3) as u64);
        assert!(audition.heard_b);
        while device.pump() {}
    }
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
    engine.seek(frame(649));
    let dropouts = engine.poll().dropouts;
    engine.play().unwrap();
    let mut position = 649;
    for count in FRAME_COUNTS {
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
    // Advance past the synth's zero-valued onset before checking even the one-frame block.
    callback(device, &mut out[..128 * 4], 4);
    for frames in FRAME_COUNTS {
        let block = &mut out[..frames * 4];
        callback(device, block, 4);
        assert!(block.iter().any(|&sample| sample != 0.), "{frames} frames");
    }

    for _ in 0..257 {
        engine.send_midi(on).unwrap();
    }
    while device.pump() {}
    callback(device, &mut out[..4 * 257], 4);
    assert!(out[..4 * 257].iter().all(|&sample| sample == 0.));
    assert!(engine.poll().midi_overflow);

    let play_key = |engine: &mut AudioEngine, device: &mut ManualOutput, out: &mut [f32]| {
        engine.clear_midi_notes();
        engine.send_midi(on).unwrap();
        while device.pump() {}
        let attack = &mut out[..128 * 4];
        callback(device, attack, 4);
        assert!(attack.iter().any(|&sample| sample != 0.));
    };
    let fill_keys = |engine: &mut AudioEngine| {
        for _ in 0..4096 {
            engine.send_midi(on).unwrap();
        }
    };
    for frames in FRAME_COUNTS {
        play_key(engine, device, out);
        fill_keys(engine);
        assert!(engine.send_midi(on).is_err());
        let block = &mut out[..frames * 4];
        callback(device, block, 4);
        assert!(block.iter().all(|&sample| sample == 0.));
        assert!(engine.poll().midi_overflow);
        while device.pump() {}

        play_key(engine, device, out);
        // Panic must silence an already playing voice with a full keyboard queue.
        // Don't overflow the queue (which would independently silence the voice).
        fill_keys(engine);
        engine.panic_output();
        let block = &mut out[..frames * 4];
        callback(device, block, 4);
        assert!(block.iter().all(|&sample| sample == 0.));
        assert!(engine.poll().panic_latched);
        assert!(matches!(
            engine.send_midi(on),
            Err(AudioError::PanicLatched)
        ));
        engine.resume_output();
        while device.pump() {}
        callback(device, block, 4);
        assert!(block.iter().all(|&sample| sample == 0.));
        assert!(!engine.poll().panic_latched);
    }
    play_key(engine, device, out);
    engine
        .send_midi(MidiMessage::from_bytes(&[0x80, 69, 0]).unwrap())
        .unwrap();
    while device.pump() {}
    callback(device, out, 4);
    assert!(out[..128 * 4].iter().any(|&sample| sample != 0.));
    assert_eq!(out[out.len() - 4..], [0.; 4]);
}

fn au_instrument_swap_callbacks(directory: &tempfile::TempDir, out: &mut [f32]) {
    use foil_audio::{EffectSlotState, MidiInputRoute, MidiInputSource, MidiMessage};
    use foil_project::session::midi::MidiRecordMode;

    // With a missing component, the expected PCM and latency are independent
    // of installed AUs: the failed slot adds nothing to the guide.
    let mut session = Session::empty();
    import(
        &mut session,
        directory.path().join("au-swap-guide.wav"),
        48_000,
    );
    session
        .execute(Command::Midi(MidiEdit::new(
            &session,
            vec![MidiOp::AddTrack {
                name: "Instrument".into(),
                clips: vec![MidiClipInput::new(
                    "Held score note",
                    0,
                    1920,
                    vec![NoteInput::new(0, 69, 0, 1900, 100)],
                    vec![],
                )],
            }],
        )))
        .unwrap();
    let track = session.channels()[1].id();
    session
        .execute(Command::Set(Param::Pan(track), 100.))
        .unwrap();
    let key = AuKey::new(
        u32::from_be_bytes(*b"aumu"),
        u32::from_be_bytes(*b"fTst"),
        u32::from_be_bytes(*b"Foil"),
    );
    let swap = RoutingEdit::new(
        &session,
        RoutingOp::SetInstrument {
            channel: track,
            unit: Some(PluginState::new(
                PluginKey::AudioUnit {
                    component: key,
                    version: 1,
                },
                "Unavailable instrument",
                Arc::from([]),
            )),
        },
    );
    session.execute(Command::Routing(swap)).unwrap();
    let au = session.channel(track).unwrap().instrument_device().unwrap();
    session.execute(Command::Undo).unwrap();

    let range = Time::ZERO..time(24_000);
    let route = MidiInputRoute {
        track,
        source: MidiInputSource::ComputerKeyboard,
        channel: None,
        mode: MidiRecordMode::Merge,
        monitor: true,
    };
    let check_guide = |pcm: &[f32]| {
        let mut has_instrument = false;
        for &[left, right, third, fourth] in pcm.as_chunks::<4>().0 {
            assert_eq!([left, third, fourth], [0.25, 0., 0.], "guide interrupted");
            assert!(right.is_finite());
            has_instrument |= right != 0.25;
        }
        has_instrument
    };

    for frames in FRAME_COUNTS {
        for undo in [false, true] {
            let (mut engine, mut device) =
                AudioEngine::with_manual_source(RATE, Arc::new(Source::default())).unwrap();
            engine.set_project(&session).unwrap();
            engine.set_midi_input(Some(route.clone())).unwrap();
            engine.set_loop(Some(range.clone())).unwrap();
            // Align the first wrap so every queued page contains a full 2048 frames.
            let start = 24_000 - 6 * 2048;
            engine.seek(time(start));
            engine.play().unwrap();
            let queued = std::iter::from_fn(|| device.pump().then_some(2048)).sum::<usize>();
            assert!(queued >= 2048);
            let before = engine.poll();
            let starts = device.output_starts();

            session
                .execute(if undo { Command::Undo } else { Command::Redo })
                .unwrap();
            engine
                .apply_arrangement(&session, Some(range.clone()))
                .unwrap();

            let old_tail = usize::from(frames > 1);
            let boundary = queued - old_tail;
            let mut rendered = 0;
            let mut heard_old = false;
            while rendered < boundary {
                let count = (boundary - rendered).min(out.len() / 4);
                let block = &mut out[..count * 4];
                timed_callback(&mut device, block, rendered as u64);
                heard_old |= check_guide(block);
                rendered += count;
                while device.pump() {}
            }
            assert_eq!(heard_old, !undo);

            // Note and sustain arrive on the first sample of the candidate page.
            for bytes in [[0xb0, 64, 127], [0x90, 69, 98]] {
                engine
                    .send_midi_at(MidiMessage::from_bytes(&bytes).unwrap(), ns(queued as u64))
                    .unwrap();
            }
            while device.pump() {}
            let block = &mut out[..frames * 4];
            timed_callback(&mut device, block, boundary as u64);
            let old_pcm = &block[..old_tail * 4];
            let new_pcm = &block[old_tail * 4..];
            if undo {
                assert!(!check_guide(old_pcm), "old AU page fell back to Piano");
                check_guide(new_pcm);
            } else {
                check_guide(old_pcm);
                assert!(!check_guide(new_pcm), "new AU page fell back to Piano");
            }

            let off = (boundary + frames) as u64;
            for bytes in [[0x80, 69, 0], [0xb0, 64, 0]] {
                engine
                    .send_midi_at(MidiMessage::from_bytes(&bytes).unwrap(), ns(off))
                    .unwrap();
            }
            while device.pump() {}
            timed_callback(&mut device, &mut out[..128 * 4], off);
            assert_eq!(check_guide(&out[..128 * 4]), undo);
            while device.pump() {}

            let status = engine.poll();
            assert_eq!(status.epoch, before.epoch);
            assert_eq!(status.dropouts, before.dropouts);
            assert_eq!(status.track_ids, before.track_ids);
            assert_eq!(status.position_frames, Some((start + off + 128) % 24_000));
            assert_eq!(status.midi_input, Some(route.clone()));
            assert!(!status.midi_overflow);
            assert_eq!(device.output_starts(), starts);
            assert_eq!(
                status
                    .effect_slots
                    .iter()
                    .any(|slot| { slot.device == au && slot.state == EffectSlotState::Failed }),
                !undo
            );
        }
    }
}

fn arrangement_callbacks(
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
    let range = Time::ZERO..session.end_time();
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
    session.execute(Command::Undo).unwrap();

    let guide = [0.25, 0.25, 0., 0.];
    let check_audio = |pcm: &[f32], piano: bool| {
        let mut heard_piano = false;
        for &[left, right, third, fourth] in pcm.as_chunks::<4>().0 {
            assert_eq!([right, third, fourth], [left, 0., 0.]);
            assert!(left > 0.15, "guide interrupted");
            heard_piano |= [left, right, third, fourth] != guide;
        }
        assert_eq!(heard_piano, piano);
    };
    for frames in FRAME_COUNTS {
        for undo in [false, true] {
            engine.stop();
            callback(device, &mut out[..4], 4);
            engine.set_project(&session).unwrap();
            engine.set_loop(Some(range.clone())).unwrap();
            engine.seek(Time::ZERO);
            engine.play().unwrap();
            // Each successful pump publishes one full page of the old arrangement.
            let queued = std::iter::from_fn(|| device.pump().then_some(2048)).sum::<usize>();
            assert!(queued >= 2048);
            let before = engine.poll();

            session
                .execute(if undo { Command::Undo } else { Command::Redo })
                .unwrap();
            engine
                .apply_arrangement(&session, Some(range.clone()))
                .unwrap();
            let old_tail = usize::from(frames > 1);
            let boundary = queued - old_tail;
            let mut at = 0;
            while at < boundary {
                let count = (boundary - at).min(out.len() / 4);
                let block = &mut out[..count * 4];
                callback(device, block, 4);
                check_audio(block, undo);
                at += count;
                while device.pump() {}
            }
            let block = &mut out[..frames * 4];
            callback(device, block, 4);
            if old_tail != 0 {
                check_audio(&block[..old_tail * 4], undo);
            }
            check_audio(&block[old_tail * 4..], !undo);
            let status = engine.poll();
            assert_eq!(status.epoch, before.epoch);
            assert_eq!(status.dropouts, before.dropouts);
            assert_eq!(status.position_frames, Some((boundary + frames) as u64));
            assert_eq!(status.track_ids.len(), if undo { 1 } else { 2 });
        }
    }
}

fn automation_callbacks(
    directory: &tempfile::TempDir,
    engine: &mut AudioEngine,
    device: &mut ManualOutput,
    out: &mut [f32],
) {
    let mut session = Session::empty();
    import(
        &mut session,
        directory.path().join("automation.wav"),
        48_000,
    );
    session.execute(Command::SetTempo(120)).unwrap();
    let track = session.clips()[0].channel();
    let gain = Param::Gain(track);
    let pan = Param::Pan(track);
    session.execute(Command::Set(gain, -18.)).unwrap();
    for (param, first, last) in [(gain, -12., 0.), (pan, -100., 100.)] {
        for (pulse, value) in [(0, first), (1920, last)] {
            let op =
                AutomationOp::Insert(AutomationPoint::new(pulse, value, Interpolation::Linear));
            let edit = AutomationEdit::new(&session, param, op);
            session.execute(Command::Automation(edit)).unwrap();
        }
    }

    let check_audio = |pcm: &[f32], at: usize, auto_gain: bool| {
        for (frame, &[left, right, third, fourth]) in (at..).zip(pcm.as_chunks::<4>().0) {
            let t = frame as f32 / 48_000.;
            let db = if auto_gain { -12. + 12. * t } else { -18. };
            let pan = -1. + 2. * t;
            let amplitude = 0.25 * 10_f32.powf(db / 20.);
            assert!(
                (left - amplitude * (1. - pan.max(0.))).abs() < 1e-5,
                "left at {frame}"
            );
            assert!(
                (right - amplitude * (1. + pan.min(0.))).abs() < 1e-5,
                "right at {frame}"
            );
            assert_eq!([third, fourth], [0.; 2]);
        }
    };

    for frames in FRAME_COUNTS {
        engine.stop();
        callback(device, &mut out[..4], 4);
        engine.set_project(&session).unwrap();
        engine.set_loop(None).unwrap();
        engine.seek(Time::ZERO);
        engine.play().unwrap();

        let queued = std::iter::from_fn(|| device.pump().then_some(2048)).sum::<usize>();
        assert!(queued >= 2048);
        let before = engine.poll();
        let edit = AutomationEdit::new(&session, gain, AutomationOp::SetEnabled(false));
        session.execute(Command::Automation(edit)).unwrap();
        engine.apply_arrangement(&session, None).unwrap();

        // Leave one old sample at the boundary whenever this callback can span it.
        let old_tail = usize::from(frames > 1);
        let boundary = queued - old_tail;
        let mut at = 0;
        while at < boundary {
            let count = (boundary - at).min(out.len() / 4);
            let block = &mut out[..count * 4];
            callback(device, block, 4);
            check_audio(block, at, true);
            at += count;
            while device.pump() {}
        }
        let block = &mut out[..frames * 4];
        measure("automation arrangement boundary", frames, || {
            device.render(block, 4)
        });
        check_audio(&block[..old_tail * 4], boundary, true);
        check_audio(&block[old_tail * 4..], queued, false);
        let status = engine.poll();
        assert_eq!(status.epoch, before.epoch);
        assert_eq!(status.dropouts, before.dropouts);
        assert_eq!(status.position_frames, Some((boundary + frames) as u64));

        session.execute(Command::Undo).unwrap();
    }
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
    let plan = RecordingPlan::midi(
        &session,
        route,
        RecordSchedule::new(
            Time::ZERO,
            Some(time(0)..time(24_000)),
            Some(time(1)..time(8_000)),
            0,
            false,
        ),
        RecordingDestination::new(directory.path().join("midi-recovery"), None),
    )
    .unwrap();
    engine.start_recording(plan).unwrap();
    while device.pump_recording() {}
    while device.pump() {}
    let send = |engine: &mut AudioEngine, bytes: [u8; 3], frame| {
        engine
            .send_midi_at(MidiMessage::from_bytes(&bytes).unwrap(), ns(frame))
            .unwrap();
    };
    send(engine, [0x90, 60, 96], 0);
    while device.pump() {}
    timed_callback(device, &mut out[..4], 0); // Key held before the punch gate opens.
    while device.pump_recording() {}

    let mut at = 1;
    for (controller, size) in (20..).zip(FRAME_COUNTS) {
        send(engine, [0xb0, controller, 64], at);
        while device.pump() {}
        timed_callback(device, &mut out[..size * 4], at);
        at += size as u64;
        while device.pump_recording() {}
        assert_eq!(engine.poll().recording.recorded_frames, at - 1);
    }
    send(engine, [0x80, 60, 0], at);
    for size in FRAME_COUNTS.into_iter().cycle() {
        let n = (size as u64).min(32_000 - at);
        if n == 0 {
            break;
        }
        while device.pump() {}
        timed_callback(device, &mut out[..n as usize * 4], at);
        while device.pump_recording() {}
        at += n;
    }
    assert_eq!(engine.poll().recording.recorded_frames, 15_998);
    for _ in 0..257 {
        engine
            .send_midi_at(MidiMessage::from_bytes(&[0x90, 64, 96]).unwrap(), ns(at))
            .unwrap();
    }
    while device.pump() {}
    timed_callback(device, &mut out[..257 * 4], at);
    assert!(out[..257 * 4].iter().all(|&sample| sample == 0.));
    while device.pump() {}
    while device.pump_recording() {}
    let result = engine.take_recording_result().unwrap();
    assert!(matches!(&result.end, RecordingEnd::Failed(message) if message.contains("MIDI queue")));
    assert_eq!(result.midi_passes.len(), 1);
    let pass = &result.midi_passes[0].pass;
    assert_eq!(pass.notes().len(), 1);
    assert_eq!(pass.notes()[0].pitch, 60);
    assert!(pass.cc().iter().map(|event| event.controller).eq(20..25));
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
    for (param, value) in [(Param::Gain(track), -6.), (Param::Pan(track), -100.)] {
        let op = AutomationOp::Insert(AutomationPoint::new(0, value, Interpolation::Linear));
        let edit = AutomationEdit::new(&session, param, op);
        session.execute(Command::Automation(edit)).unwrap();
    }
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
    let io_callbacks =
        |device: &mut ManualOutput, input: &[f32], captured, out: &mut [f32], played| {
            capture_callback(device, input, captured);
            timed_callback(device, out, played);
        };

    let mut frame = 256;
    capture_callback(device, &input[..128], 0);
    capture_callback(device, &input[..128], 128);
    let mut heard_monitor = false;
    let mono = 0.25 * 10_f32.powf(-6. / 20.);
    for frames in FRAME_COUNTS {
        io_callbacks(
            device,
            &input[..frames],
            frame,
            &mut out[..frames * 4],
            frame,
        );
        heard_monitor |= out[..frames * 4]
            .as_chunks::<4>()
            .0
            .iter()
            .any(|&[l, r, a, b]| (l - mono).abs() < 1e-6 && [r, a, b] == [0.; 3]);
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
    for frames in FRAME_COUNTS.into_iter().cycle() {
        if frame == end {
            break;
        }
        let frames = frames.min((end - frame) as usize);
        io_callbacks(
            device,
            &input[..frames],
            frame + 128,
            &mut out[..frames * 4],
            frame,
        );
        frame += frames as u64;
        while device.pump_recording() {}
        while device.pump() {}
    }
    assert_eq!(engine.poll().recording.recorded_frames, 388);
    assert_eq!(engine.poll().position_frames, Some(4097));

    // Fill the record descriptor queue with short callbacks, without letting the
    // worker free any slots. The callback that sees the fault must not publish sound.
    for n in 0..=3_200 {
        capture_callback(device, &input[..1], frame + 128 + n);
    }
    timed_callback(device, &mut out[..256], frame);
    assert!(out[..256].iter().all(|&sample| sample == 0.));
    engine.panic_output();
    io_callbacks(
        device,
        &input[..1],
        frame + 3_329,
        &mut out[..256],
        frame + 64,
    );
    assert!(out[..256].iter().all(|&sample| sample == 0.));
    while device.pump_recording() {}
    let result = engine.take_recording_result().unwrap();
    assert!(matches!(&result.end, RecordingEnd::Failed(message) if message.contains("queue")));
    assert_eq!(result.common_frames, 388);
    assert_eq!(engine.poll().recording_losses, prior_losses + 1);
    assert!(engine.poll().panic_latched);
}
