#![cfg(target_os = "macos")]

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    f32::consts::TAU,
    path::Path,
    process::Command,
    sync::Arc,
};

use foil_audio::{
    AudioEngine, AuditionCache, AuditionJob, BufferChoice, EngineStatus, ExportDepth, ExportError,
    ExportJob, ExportSettings, InputChoice, InputRoute, InputSetup, ManualOutput, MonitoringMode,
    RecordSchedule, RecordingDestination, RecordingEnd, RecordingPlan, TrackInput,
    au::{self, ChainConfig, ChainWorker, ComponentDescription, ComponentInfo, Error, UnitSpec},
};
use foil_dsp::wav::{SampleFormat, WavReader, WavSpec, WavWriter};
use foil_project::{
    session::{
        ChannelId, Command as Edit, DeviceId, ImportBatch, Param, Placement, Session,
        automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
        routing::{AuKey, AuState, RoutingEdit, RoutingOp},
    },
    time::Time,
};

thread_local! {
    static MEASURED_HEAP_OPS: Cell<Option<usize>> = const { Cell::new(None) };
}

struct CallbackAllocator;

#[global_allocator]
static ALLOCATOR: CallbackAllocator = CallbackAllocator;

fn record_heap_operation() {
    MEASURED_HEAP_OPS
        .try_with(|counter| {
            if let Some(count) = counter.get() {
                counter.set(Some(count + 1));
            }
        })
        .ok();
}

// Forward the allocator contract unchanged. Only the test's callback thread is measured.
unsafe impl GlobalAlloc for CallbackAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record_heap_operation();
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record_heap_operation();
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        record_heap_operation();
        unsafe { System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        record_heap_operation();
        unsafe { System.dealloc(ptr, layout) }
    }
}

fn callback(render: impl FnOnce()) {
    MEASURED_HEAP_OPS.set(Some(0));
    render();
    let ops = MEASURED_HEAP_OPS.replace(None);
    assert_eq!(ops, Some(0), "callback allocated, grew, or freed memory");
}

const RATE: u32 = 48_000;
const BLOCK: usize = 256;
const EFFECT: u32 = u32::from_be_bytes(*b"aufx");
const APPLE: u32 = u32::from_be_bytes(*b"appl");
// Global parameter IDs in the Apple SDK's AudioUnitParameters.h.
const FILTER_CUTOFF: u64 = 0;
const DELAY_MIX: u64 = 0;
const DELAY_TIME: u64 = 1;
const DELAY_FEEDBACK: u64 = 2;
const SAMPLE_DELAY_FRAMES: u64 = 0;

fn config(offline: bool) -> ChainConfig {
    ChainConfig::new(RATE, BLOCK as u32, offline)
}

fn find<'a>(components: &'a [ComponentInfo], names: &[[u8; 4]]) -> &'a ComponentInfo {
    let component = names
        .iter()
        .find_map(|name| {
            let wanted = ComponentDescription::new(EFFECT, u32::from_be_bytes(*name), APPLE);
            components
                .iter()
                .find(|component| component.description == wanted && component.stereo)
        })
        .unwrap_or_else(|| {
            let apple: Vec<_> = components
                .iter()
                .filter(|c| c.description.manufacturer == APPLE)
                .map(id)
                .collect();
            panic!("No eligible stereo Apple Audio Unit for {names:?}; found {apple:?}");
        });
    eprintln!(
        "Verified registered AU: {} ({})",
        id(component),
        component.name
    );
    component
}

fn id(component: &ComponentInfo) -> String {
    let description = component.description;
    [
        description.component_type,
        description.subtype,
        description.manufacturer,
    ]
    .map(|code| String::from_utf8_lossy(&code.to_be_bytes()).into_owned())
    .join("/")
}

fn unit(component: &ComponentInfo, state: Arc<[u8]>) -> UnitSpec {
    UnitSpec::new(component.description, component.version, state)
}

fn set(worker: &mut ChainWorker, address: u64, value: f32) -> f32 {
    let parameters = worker
        .parameters(0)
        .expect("read actual AU parameter metadata");
    let parameter = parameters
        .iter()
        .find(|parameter| parameter.writable && parameter.address == address)
        .unwrap_or_else(|| panic!("No writable AU parameter at {address}: {parameters:?}"));
    worker
        .set_parameter(0, parameter.address, value)
        .expect("apply AU parameter and read it back")
}

fn rms(worker: &mut ChainWorker, generation: u64, hz: f32) -> f32 {
    worker
        .reset(generation)
        .expect("reset the filter between signals");
    let mut sum = 0.;
    let mut input = [0.; BLOCK * 2];
    let mut output = [0.; BLOCK * 2];
    for sequence in 0..24 {
        let frame = sequence * BLOCK as u64;
        for (offset, stereo) in input.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let sample = 0.25 * (TAU * hz * (frame as f32 + offset as f32) / RATE as f32).sin();
            *stereo = [sample; 2];
        }
        worker
            .process(generation, sequence, frame, &input, &mut output)
            .expect("render filter block");
        if sequence >= 16 {
            sum += output.iter().map(|sample| sample * sample).sum::<f32>();
        }
    }
    (sum / (8 * BLOCK * 2) as f32).sqrt()
}

#[test]
fn host_mode_requires_a_private_socket() {
    let result = Command::new(env!("CARGO_BIN_EXE_foil-app"))
        .arg("--foil-au-host")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("invoke the Audio Unit host mode without a socket");
    assert_eq!(result.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&result.stderr).contains("private control socket"));
}

#[test]
fn apple_units_render_restore_and_isolate_crashes() {
    au::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app")))
        .expect("configure the real app binary as Audio Unit host");
    let components = au::enumerate().expect("scan installed Audio Units in the scanner process");
    let filter = find(&components, &[*b"lpas", *b"hpas"]);
    let delay = find(&components, &[*b"dely", *b"sdly", *b"mrev"]);
    let filter_spec = unit(filter, Arc::from([]));
    let delay_spec = unit(delay, Arc::from([]));
    for spec in [&filter_spec, &delay_spec] {
        let info = au::probe(spec, config(false)).expect("probe in a dedicated process at 48 kHz");
        assert!(info.latency_seconds.is_finite() && info.tail_seconds.is_finite());
    }
    assert!(matches!(
        au::probe(
            &UnitSpec::new(filter.description, filter.version ^ 1, Arc::from([])),
            config(false)
        ),
        Err(Error::VersionMismatch(_))
    ));
    let mut filter_worker =
        ChainWorker::prepare(&[filter_spec], config(false)).expect("prepare stereo filter");
    assert!(!filter_worker.editor_is_open(0).expect("read editor status"));
    assert!((set(&mut filter_worker, FILTER_CUTOFF, 900.) - 900.).abs() < 1.);
    let state = filter_worker
        .state(0)
        .expect("serialize filter document state");
    assert!(state.starts_with(b"bplist00"));
    set(&mut filter_worker, FILTER_CUTOFF, 4500.);
    filter_worker
        .set_state(0, &state)
        .expect("restore filter document state");
    assert!(matches!(
        filter_worker.set_state(0, b"invalid property list"),
        Err(Error::Unit { .. })
    ));
    assert!(
        (filter_worker
            .parameters(0)
            .expect("read restored parameters")
            .into_iter()
            .find(|p| p.address == FILTER_CUTOFF)
            .and_then(|p| p.value)
            .expect("restored cutoff")
            - 900.)
            .abs()
            < 1.
    );
    let mut restored = ChainWorker::prepare(&[unit(filter, state)], config(true))
        .expect("load saved state into a separate offline instance");
    let (pass, stop) = if filter.description.subtype == u32::from_be_bytes(*b"lpas") {
        (125., 12_000.)
    } else {
        (12_000., 125.)
    };
    let level = rms(&mut filter_worker, 1, pass);
    assert!(level > 0.12);
    assert!(rms(&mut filter_worker, 2, stop) < level * 0.12);
    assert!((rms(&mut restored, 1, pass) - level).abs() < 0.0001);
    assert!(rms(&mut restored, 2, stop) < level * 0.12);

    let mut delay_worker =
        ChainWorker::prepare(&[delay_spec], config(false)).expect("prepare stereo delay or reverb");
    match &delay.description.subtype.to_be_bytes() {
        b"dely" => {
            set(&mut delay_worker, DELAY_TIME, 0.05);
            set(&mut delay_worker, DELAY_FEEDBACK, 0.);
            set(&mut delay_worker, DELAY_MIX, 100.);
        }
        b"sdly" => {
            set(&mut delay_worker, SAMPLE_DELAY_FRAMES, 2400.);
        }
        _ => {}
    }
    let mut input = [0.; BLOCK * 2];
    let mut output = [0.; BLOCK * 2];
    input[0] = 0.5;
    input[1] = -0.25;
    let mut delayed_peak = (0, [0_f32; 2]);
    for sequence in 0..32 {
        let frame = sequence * BLOCK as u64;
        delay_worker
            .process(5, sequence, frame, &input, &mut output)
            .expect("render a stereo impulse response");
        for (index, pair) in output.as_chunks::<2>().0.iter().enumerate() {
            let position = frame as usize + index;
            if position >= 64 && pair[0].abs() > delayed_peak.1[0].abs() {
                delayed_peak = (position, *pair);
            }
        }
        input.fill(0.);
    }
    assert!(
        delayed_peak.1[0].abs() >= 0.005,
        "no audible impulse tail: {delayed_peak:?}"
    );
    if delay.description.subtype != u32::from_be_bytes(*b"mrev") {
        assert!(
            (2350..=2450).contains(&delayed_peak.0),
            "unexpected impulse position: {delayed_peak:?}"
        );
        assert!((delayed_peak.1[0] + 2. * delayed_peak.1[1]).abs() < 0.0001);
    }

    filter_worker
        .kill_host_for_test()
        .expect("terminate only the filter child");
    assert!(matches!(filter_worker.reset(3), Err(Error::Crash(_))));
    delay_worker
        .reset(6)
        .expect("another chain remains available after the crash");
    assert!(matches!(
        delay_worker.process(5, 32, 8192, &input, &mut output),
        Err(Error::Invalid(_))
    ));
    delay_worker
        .process(6, 0, 0, &input, &mut output)
        .expect("new generation renders normally");
    delay_worker
        .close()
        .expect("close and reap the delay process");
    restored
        .close()
        .expect("close and reap the offline filter process");
}

fn add_wav(session: &mut Session, path: &Path, frames: &[[f32; 2]]) -> ChannelId {
    let mut writer = WavWriter::new(
        std::fs::File::create(path).unwrap(),
        WavSpec {
            sample_rate_hz: RATE,
            sample_format: SampleFormat::Float32,
            frame_count: frames.len() as u64,
        },
    )
    .unwrap();
    writer.write_frames(frames).unwrap();
    writer.finish().unwrap();
    let info = foil_audio::probe_wav(path).unwrap();
    session
        .execute(Edit::Import(ImportBatch::new(
            session.origin(),
            session.revision(),
            vec![info],
            Time::ZERO,
            Placement::SeparateTracks,
        )))
        .unwrap();
    session
        .channels()
        .iter()
        .rev()
        .find(|channel| channel.id().is_source())
        .unwrap()
        .id()
}

fn au_state(component: &ComponentInfo, doc: Arc<[u8]>) -> AuState {
    let key = component.description;
    AuState::new(
        AuKey::new(key.component_type, key.subtype, key.manufacturer),
        component.name.as_str(),
        component.version,
        doc,
    )
}

fn routing(session: &mut Session, operation: RoutingOp) {
    session
        .execute(Edit::Routing(RoutingEdit::new(session, operation)))
        .unwrap();
}

fn export_settings(range: Option<std::ops::Range<Time>>) -> ExportSettings {
    ExportSettings {
        range,
        rate_hz: RATE,
        depth: ExportDepth::Float32,
    }
}

fn export(session: &Session, path: &Path, settings: ExportSettings) -> Vec<[f32; 2]> {
    let job = ExportJob::prepare(session, &settings).unwrap();
    let frames = job.frame_count();
    let run = job.start(path, None).unwrap().advance(frames).unwrap();
    assert!(run.is_complete());
    run.finish().unwrap();
    let mut wav = WavReader::open(path).unwrap();
    assert_eq!(wav.info().frame_count, frames);
    let mut pcm = vec![[0.; 2]; frames as usize];
    assert_eq!(
        wav.read_at(0, pcm.as_flattened_mut()).unwrap(),
        frames as usize
    );
    pcm
}

fn playback() -> (AudioEngine, ManualOutput) {
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    let mut selected = engine.poll().selected.unwrap();
    selected.buffer = BufferChoice::Fixed(128);
    engine.select_output(selected).unwrap();
    while output.pump() {}
    assert!(
        engine
            .set_monitoring_mode(MonitoringMode::NativeDirect, 128, false)
            .is_err()
    );
    assert!(
        engine
            .set_monitoring_mode(MonitoringMode::HardwareDirect, 256, false)
            .is_err()
    );
    engine
        .set_monitoring_mode(MonitoringMode::Standard, 256, false)
        .unwrap();
    (engine, output)
}

fn render(output: &mut ManualOutput, pcm: &mut [[f32; 2]], first: u64) {
    let counts = [17, 111, 128, 63, 193];
    let mut at = 0;
    for count in counts.into_iter().cycle() {
        let n = count.min(pcm.len() - at);
        if n == 0 {
            break;
        }
        while output.pump() {}
        let ns = (first + at as u64) * 1_000_000_000 / u64::from(RATE);
        callback(|| output.render_at(pcm[at..at + n].as_flattened_mut(), 2, ns));
        at += n;
    }
    while output.pump() {}
}

fn wait_for_audio_status<T: std::fmt::Debug>(
    mut poll: impl FnMut() -> T,
    ready: impl Fn(&T) -> bool,
) -> T {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let status = poll();
        if ready(&status) {
            return status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no Audio Unit response: {status:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn wait_for_editor(
    engine: &mut AudioEngine,
    mut output: Option<&mut ManualOutput>,
    device: DeviceId,
    open: bool,
) -> EngineStatus {
    let status = wait_for_audio_status(
        || {
            if let Some(output) = output.as_deref_mut() {
                output.pump();
            }
            engine.poll()
        },
        |status| {
            status.effects_error.is_some()
                || status.effect_slots.iter().any(|slot| {
                    slot.device == device
                        && slot.state == foil_audio::EffectSlotState::Prepared
                        && slot.editor_open == open
                })
        },
    );
    assert_eq!(status.effects_error, None);
    status
}

#[test]
fn stopped_editor_opens_without_starting_audio_output() {
    au::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
    let components = au::enumerate().unwrap();
    let filter = find(&components, &[*b"lpas"]);
    let mut session = Session::empty();
    let mut engine = AudioEngine::new().unwrap();
    engine.set_project(&session).unwrap();
    let initial = wait_for_audio_status(|| engine.poll(), |status| status.selected.is_some());
    assert!(initial.actual.is_none());
    session.execute(Edit::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    engine.apply_arrangement(&session, None).unwrap();
    routing(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: au_state(filter, Arc::from([])),
        },
    );
    let slot = session.channel(track).unwrap().inserts()[0];
    engine.apply_arrangement(&session, None).unwrap();
    engine.open_au_editor(slot, session.revision()).unwrap();
    let status = wait_for_editor(&mut engine, None, slot, true);
    assert!(status.actual.is_none());
    assert_eq!(status.state, foil_audio::PlaybackState::Stopped);
    engine.close_au_editor(slot).unwrap();
    wait_for_editor(&mut engine, None, slot, false);

    let mut mismatched = filter.clone();
    mismatched.version ^= 1;
    routing(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 1,
            unit: au_state(&mismatched, Arc::from([])),
        },
    );
    let wrong_version = session.channel(track).unwrap().inserts()[1];
    engine.apply_arrangement(&session, None).unwrap();
    engine
        .open_au_editor(wrong_version, session.revision())
        .unwrap();
    let failed = wait_for_audio_status(|| engine.poll(), |status| status.effects_error.is_some());
    assert!(failed.actual.is_none());
    assert!(failed.effects_error.unwrap().contains("version mismatch"));
    assert_eq!(
        failed.effect_slots[1].failure,
        Some(foil_audio::EffectFailureKind::Version)
    );
    assert!(!failed.effect_slots[1].editor_open);
    engine.join().unwrap();
}

#[test]
fn a_queued_insert_then_removal_restores_the_dry_path() {
    au::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
    let components = au::enumerate().unwrap();
    let filter = find(&components, &[*b"lpas"]);
    let mut unit_host =
        ChainWorker::prepare(&[unit(filter, Arc::from([]))], config(false)).unwrap();
    set(&mut unit_host, FILTER_CUTOFF, 900.);
    let state = unit_host.state(0).unwrap();
    unit_host.close().unwrap();

    let signal: Vec<_> = [0., 0.5, 0., -0.5]
        .into_iter()
        .cycle()
        .map(|v| [v; 2])
        .take(24_576)
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let track = add_wav(&mut session, &dir.path().join("swap.wav"), &signal);
    let (mut engine, mut output) = playback();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    for _ in 0..4 {
        assert!(output.pump());
    }

    routing(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: au_state(filter, state),
        },
    );
    let device = session.channel(track).unwrap().inserts()[0];
    engine.apply_arrangement(&session, None).unwrap();
    assert!(output.pump());
    routing(
        &mut session,
        RoutingOp::Remove {
            channel: track,
            device,
        },
    );
    engine.apply_arrangement(&session, None).unwrap();
    assert!(output.pump());

    // Both changes have reached the ready queue before the first callback.
    let mut played = vec![[0.; 2]; 20_480];
    render(&mut output, &mut played, 0);
    assert_eq!(&played[..4096], &signal[..4096]);
    assert!(
        played[9_216..10_240]
            .iter()
            .all(|sample| sample[0].abs() < 0.075),
        "the queued insertion was not rendered"
    );
    assert_eq!(
        &played[16_384..],
        &signal[16_384..20_480],
        "the removed insert still affects playback"
    );
}

#[test]
fn editor_open_and_flush_keep_the_render_worker_running() {
    au::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
    let components = au::enumerate().unwrap();
    let filter = find(&components, &[*b"lpas"]);
    let mut unit_host =
        ChainWorker::prepare(&[unit(filter, Arc::from([]))], config(false)).unwrap();
    set(&mut unit_host, FILTER_CUTOFF, 900.);
    let state = unit_host.state(0).unwrap();
    unit_host.close().unwrap();

    let signal: Vec<_> = (0..2 * RATE)
        .map(|i| {
            let phase = TAU * i as f32 / RATE as f32;
            [0.25 * (440. * phase).sin() + 0.25 * (12_000. * phase).sin(); 2]
        })
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let track = add_wav(&mut session, &dir.path().join("editor.wav"), &signal);
    routing(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: au_state(filter, state),
        },
    );
    let device = session.channel(track).unwrap().inserts()[0];
    let (mut engine, mut output) = playback();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    while output.pump() {}

    let mut at = 0;
    let mut advance = |output: &mut ManualOutput| {
        let mut block = [[0.; 2]; BLOCK];
        render(output, &mut block, at);
        at += BLOCK as u64;
        block
    };
    for _ in 0..4 {
        advance(&mut output);
    }
    engine.open_au_editor(device, session.revision()).unwrap();
    let opened = wait_for_audio_status(
        || {
            advance(&mut output);
            engine.poll()
        },
        |status| {
            status
                .effect_slots
                .iter()
                .any(|slot| slot.device == device && slot.editor_open)
                || status.effects_error.is_some()
        },
    );
    assert_eq!(opened.effects_error, None);

    let serial = engine.request_au_editor_flush().unwrap();
    let (_, status) = wait_for_audio_status(
        || {
            let block = advance(&mut output);
            assert!(block.iter().any(|sample| sample[0].abs() > 0.05));
            (engine.poll_au_editor_flush(serial).unwrap(), engine.poll())
        },
        |(flushed, _)| *flushed,
    );
    assert_eq!(status.effect_slots[0].dropouts, 0);
    engine.close_au_editor(device).unwrap();
    wait_for_editor(&mut engine, Some(&mut output), device, false);
}

#[test]
fn playback_insert_matches_offline_range_and_explicit_bypass_is_dry() {
    au::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
    let components = au::enumerate().unwrap();
    let filter = find(&components, &[*b"lpas", *b"hpas"]);
    let mut editor = ChainWorker::prepare(&[unit(filter, Arc::from([]))], config(false)).unwrap();
    set(&mut editor, FILTER_CUTOFF, 900.);
    let state = editor.state(0).unwrap();
    editor.close().unwrap();
    let rate = if filter.description.subtype.to_be_bytes() == *b"lpas" {
        12_000.
    } else {
        125.
    };
    let signal: Vec<_> = (0..4096)
        .map(|frame| [0.5 * (TAU * rate * frame as f32 / RATE as f32).sin(); 2])
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let track = add_wav(&mut session, &dir.path().join("signal.wav"), &signal);
    routing(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: au_state(filter, state),
        },
    );
    let slot = session.channel(track).unwrap().inserts()[0];
    let offline = export(
        &session,
        &dir.path().join("filtered.wav"),
        export_settings(None),
    );
    let first = Time::from_frames(203, RATE).unwrap();
    let last = Time::from_frames(1197, RATE).unwrap();
    let excerpt = export(
        &session,
        &dir.path().join("excerpt.wav"),
        export_settings(Some(first..last)),
    );
    assert_eq!(excerpt, offline[203..1197]);
    let max = |samples: &[[f32; 2]]| {
        samples
            .iter()
            .map(|pair| pair[0].abs())
            .fold(0_f32, f32::max)
    };
    assert!(max(&offline[1024..]) < max(&signal[1024..]) * 0.15);
    let (mut engine, mut output) = playback();
    engine.set_project(&session).unwrap();
    engine.open_au_editor(slot, session.revision()).unwrap();
    let opened = wait_for_editor(&mut engine, Some(&mut output), slot, true);
    assert!(opened.actual.is_none());
    assert_eq!(output.output_starts(), 0);
    engine.close_au_editor(slot).unwrap();
    let closed = wait_for_editor(&mut engine, Some(&mut output), slot, false);

    engine.play().unwrap();
    while output.pump() {}
    let status = engine.poll();
    assert_eq!(
        status.au_editor_sequence, closed.au_editor_sequence,
        "Play replaced the editor's worker"
    );
    let latency = status.effects_latency_frames as usize;
    assert_eq!(
        latency,
        512 + (au::probe(&unit(filter, Arc::from([])), config(false))
            .unwrap()
            .latency_seconds
            * f64::from(RATE))
        .round() as usize
    );
    assert_eq!(
        status.effect_slots[0].state,
        foil_audio::EffectSlotState::Prepared
    );
    let mut live = vec![[0.; 2]; latency + signal.len()];
    render(&mut output, &mut live, 0);
    assert!(live[..latency].iter().all(|sample| *sample == [0.; 2]));
    for (live, offline) in live[latency..].iter().zip(offline) {
        assert!(
            (live[0] - offline[0]).abs() < 0.000_01,
            "{live:?} != {offline:?}"
        );
    }
    assert_eq!(engine.poll().position_frames, Some(signal.len() as u64));

    engine.seek(Time::ZERO);
    engine.play().unwrap();
    while output.pump() {}
    let mut congested = [[0.; 2]; BLOCK * 6];
    // Hold all four blocks in flight. A late effect must not be played for a later quantum.
    callback(|| output.render(congested.as_flattened_mut(), 2));
    assert!(engine.poll().effects[0].dropouts >= 4);
    assert_eq!(&congested[latency..latency + BLOCK], &signal[..BLOCK]);
    while output.pump() {}
    engine.seek(Time::ZERO);
    let mut recovered = vec![[0.; 2]; latency + BLOCK];
    render(&mut output, &mut recovered, 0);
    assert_eq!(&recovered[..latency], &vec![[0.; 2]; latency]);
    assert!(max(&recovered[latency..]) < max(&signal[..BLOCK]) * 0.15);

    let mut cache = AuditionCache::default();
    let range = Time::ZERO..Time::from_frames(signal.len() as u64, RATE).unwrap();
    let filtered = AuditionJob::prepare(&session, &session, range.clone(), RATE, None)
        .unwrap()
        .render(&mut cache, || false, |_, _| {})
        .unwrap()
        .report();
    // Closing the output does not replace the arrangement. Its old telemetry
    // must not prevent preparation of a new idle instance at the new block size.
    let mut choice = engine.poll().selected.unwrap();
    choice.buffer = BufferChoice::Fixed(256);
    engine.select_output(choice).unwrap();
    while output.pump() {}
    assert!(engine.poll().actual.is_none());
    engine.open_au_editor(slot, session.revision()).unwrap();
    let reopened = wait_for_editor(&mut engine, Some(&mut output), slot, true);
    assert!(reopened.actual.is_none());
    engine.close_au_editor(slot).unwrap();
    wait_for_editor(&mut engine, Some(&mut output), slot, false);

    session.execute(Edit::Bypass(track, slot)).unwrap();
    let bypassed = AuditionJob::prepare(&session, &session, range, RATE, None)
        .unwrap()
        .render(&mut cache, || false, |_, _| {})
        .unwrap()
        .report();
    assert!(bypassed.original[0].true_peak_dbtp() > filtered.original[0].true_peak_dbtp() + 12.);
    engine.stop();
    engine.sync_mix(&session, None).unwrap();
    engine.seek(Time::ZERO);
    engine.play().unwrap();
    let mut dry = [[0.; 2]; 256];
    render(&mut output, &mut dry, live.len() as u64);
    assert_eq!(dry, signal[..dry.len()]);
    assert_eq!(
        engine.poll().effect_slots[0].state,
        foil_audio::EffectSlotState::Bypassed
    );
}

#[test]
fn automation_insert_and_send_timing() {
    au::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
    let components = au::enumerate().unwrap();
    let filter = find(&components, &[*b"lpas", *b"hpas"]);
    let mut editor = ChainWorker::prepare(&[unit(filter, Arc::from([]))], config(false)).unwrap();
    set(&mut editor, FILTER_CUTOFF, 2600.);
    let state = editor.state(0).unwrap();
    editor.close().unwrap();

    let signal: Vec<_> = (0..4096)
        .map(|frame| {
            let t = frame as f32 * TAU / RATE as f32;
            [0.2 * (1500. * t).sin(), 0.15 * (4200. * t).cos()]
        })
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    session.execute(Edit::SetTempo(120)).unwrap();
    let track = add_wav(&mut session, &dir.path().join("source.wav"), &signal);
    session.execute(Edit::Set(Param::Gain(track), -9.)).unwrap();
    session.execute(Edit::Set(Param::Pan(track), 50.)).unwrap();
    routing(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: au_state(filter, Arc::clone(&state)),
        },
    );
    routing(
        &mut session,
        RoutingOp::AddReturn {
            source: Some(track),
            unit: au_state(filter, Arc::clone(&state)),
        },
    );
    let bus = session
        .channels()
        .iter()
        .find(|channel| matches!(channel.id(), ChannelId::Fx(_)))
        .unwrap()
        .id();
    session
        .execute(Edit::Set(Param::SendPan(track, bus), -40.))
        .unwrap();
    for (param, points) in [
        (Param::Gain(track), [(32, -24.), (112, 0.)]),
        (Param::Pan(track), [(32, -100.), (112, 100.)]),
    ] {
        for (pulse, value) in points {
            let edit = AutomationEdit::new(
                &session,
                param,
                AutomationOp::Insert(AutomationPoint::new(pulse, value, Interpolation::Linear)),
            );
            session.execute(Edit::Automation(edit)).unwrap();
        }
    }

    // Run the actual AU independently of the mix graph. Align each chain before
    // constructing the analytically weighted send and summing its return with dry.
    let filter_pcm = |input: &[[f32; 2]]| {
        let mut worker =
            ChainWorker::prepare(&[unit(filter, Arc::clone(&state))], config(true)).unwrap();
        let latency = (worker.units()[0].latency_seconds * f64::from(RATE)).round() as usize;
        let frames = (input.len() + latency).next_multiple_of(BLOCK);
        let mut result = vec![[0.; 2]; frames];
        for (i, out) in result.as_chunks_mut::<BLOCK>().0.iter_mut().enumerate() {
            let first = i * BLOCK;
            let mut block = [[0.; 2]; BLOCK];
            if first < input.len() {
                let n = BLOCK.min(input.len() - first);
                block[..n].copy_from_slice(&input[first..first + n]);
            }
            worker
                .process(
                    0,
                    first as u64,
                    first as u64,
                    block.as_flattened(),
                    out.as_flattened_mut(),
                )
                .unwrap();
        }
        worker.close().unwrap();
        result.copy_within(latency..latency + input.len(), 0);
        result.truncate(input.len());
        result
    };
    let filtered = filter_pcm(&signal);
    let fader = |frame: usize| {
        // At 120 BPM and 48 kHz, 32..112 pulses correspond to frames 800..2800.
        let t = ((frame as f32 - 800.) / 2000.).clamp(0., 1.);
        let pan = t * 2. - 1.;
        (
            [1. - pan.max(0.), 1. + pan.min(0.)],
            10_f32.powf((-24. + 24. * t) / 20.),
        )
    };
    let first = 777;
    let end = 3501;
    let range = Time::from_frames(first as u64, RATE).unwrap()
        ..Time::from_frames(end as u64, RATE).unwrap();
    for (pre_fader, pan_locked) in [(true, true), (false, true), (true, false), (false, false)] {
        routing(
            &mut session,
            RoutingOp::SendMode {
                source: track,
                target: bus,
                enabled: true,
                pre_fader,
                pan_locked,
            },
        );

        let send: Vec<_> = filtered
            .iter()
            .enumerate()
            .map(|(frame, &[l, r])| {
                let (pan, gain) = fader(frame);
                let [a, b] = if pan_locked { pan } else { [1., 0.6] };
                let level = if pre_fader { 1. } else { gain };
                [l * a * level, r * b * level]
            })
            .collect();
        let wet = filter_pcm(&send);
        let expected = (first..end).map(|frame| {
            let (pan, gain) = fader(frame);
            [
                filtered[frame][0] * pan[0] * gain + wet[frame][0],
                filtered[frame][1] * pan[1] * gain + wet[frame][1],
            ]
        });

        let excerpt = export(
            &session,
            &dir.path()
                .join(format!("excerpt-{pre_fader}-{pan_locked}.wav")),
            export_settings(Some(range.clone())),
        );
        let (mut engine, mut output) = playback();
        engine.set_project(&session).unwrap();
        engine.play().unwrap();
        while output.pump() {}
        let status = engine.poll();
        assert_eq!(status.effects_error, None);
        let latency = status.effects_latency_frames as usize;
        // The source and return each incur a two-quantum live-worker latency.
        assert!(latency >= 4 * BLOCK);
        let mut live = vec![[0.; 2]; latency + end];
        render(&mut output, &mut live, 0);
        assert_eq!(excerpt.len(), end - first);
        for (i, ((expected, offline), realtime)) in expected
            .zip(excerpt)
            .zip(&live[latency + first..])
            .enumerate()
        {
            for channel in 0..2 {
                assert!(
                    (expected[channel] - offline[channel]).abs() < 0.000_02
                        && (offline[channel] - realtime[channel]).abs() < 0.000_02,
                    "pre={pre_fader} locked={pan_locked} frame={}: expected {expected:?}, offline {offline:?}, live {realtime:?}",
                    first + i
                );
            }
        }
    }
}

#[test]
fn return_uses_insert_and_pre_post_tap_while_missing_units_fail_export() {
    au::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
    let components = au::enumerate().unwrap();
    let delay = find(&components, &[*b"dely", *b"sdly", *b"mrev"]);
    let mut worker = ChainWorker::prepare(&[unit(delay, Arc::from([]))], config(false)).unwrap();
    match &delay.description.subtype.to_be_bytes() {
        b"dely" => {
            set(&mut worker, DELAY_TIME, 0.05);
            set(&mut worker, DELAY_FEEDBACK, 0.);
            set(&mut worker, DELAY_MIX, 100.);
        }
        b"sdly" => {
            set(&mut worker, SAMPLE_DELAY_FRAMES, 2400.);
        }
        _ => {}
    }
    let doc = worker.state(0).unwrap();
    worker.close().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let mut impulse = [[0.; 2]; 4096];
    impulse[0] = [0.25, 0.125];
    let track = add_wav(&mut session, &dir.path().join("impulse.wav"), &impulse);
    let silent = add_wav(
        &mut session,
        &dir.path().join("silent.wav"),
        &[[0.; 2]; 4096],
    );
    routing(
        &mut session,
        RoutingOp::AddReturn {
            source: Some(track),
            unit: au_state(delay, doc),
        },
    );
    let bus = session
        .channels()
        .iter()
        .find(|channel| matches!(channel.id(), ChannelId::Fx(_)))
        .unwrap()
        .id();
    let set_mode = |session: &mut Session, pre_fader, pan_locked| {
        routing(
            session,
            RoutingOp::SendMode {
                source: track,
                target: bus,
                enabled: true,
                pre_fader,
                pan_locked,
            },
        );
    };
    let fx = export(&session, &dir.path().join("fx.wav"), export_settings(None));
    let wet_peak = |signal: &[[f32; 2]]| {
        signal[64..]
            .iter()
            .map(|sample| sample[0].abs())
            .fold(0_f32, f32::max)
    };
    assert!(
        wet_peak(&fx) > 0.005,
        "the FX return did not contribute a tail"
    );

    set_mode(&mut session, true, true);
    session
        .execute(Edit::Set(Param::Gain(track), -20.))
        .unwrap();
    let pre = export(&session, &dir.path().join("pre.wav"), export_settings(None));
    assert!((wet_peak(&pre) - wet_peak(&fx)).abs() < 0.000_01);
    set_mode(&mut session, false, true);
    let post = export(
        &session,
        &dir.path().join("post.wav"),
        export_settings(None),
    );
    assert!((wet_peak(&post) - wet_peak(&fx) * 0.1).abs() < 0.000_01);
    set_mode(&mut session, true, false);
    session
        .execute(Edit::Set(Param::SendPan(track, bus), -100.))
        .unwrap();
    let left = export(
        &session,
        &dir.path().join("left.wav"),
        export_settings(None),
    );
    if delay.description.subtype.to_be_bytes() != *b"mrev" {
        assert!(left[64..].iter().all(|sample| sample[1].abs() < 0.000_01));
    }
    assert!(wet_peak(&left) > 0.005);
    session.execute(Edit::Solo(silent)).unwrap();
    let solo = export(
        &session,
        &dir.path().join("solo.wav"),
        export_settings(None),
    );
    assert!(solo.iter().all(|sample| *sample == [0.; 2]));
    session.execute(Edit::Solo(silent)).unwrap();
    session.execute(Edit::Mute(bus)).unwrap();
    let muted = export(
        &session,
        &dir.path().join("muted.wav"),
        export_settings(None),
    );
    assert!(muted[1..].iter().all(|sample| *sample == [0.; 2]));

    routing(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: AuState::new(
                AuKey::new(
                    EFFECT,
                    u32::from_be_bytes(*b"NONE"),
                    u32::from_be_bytes(*b"Foil"),
                ),
                "Missing fixture unit",
                0,
                Arc::from([]),
            ),
        },
    );
    let destination = dir.path().join("failed.wav");
    let job = ExportJob::prepare(&session, &export_settings(None)).unwrap();
    assert!(
        matches!(job.start(&destination, None), Err(ExportError::Effects(message)) if message.contains("Missing fixture unit"))
    );
    assert!(!destination.exists());
    let (mut engine, mut output) = playback();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    while output.pump() {}
    let status = engine.poll();
    assert!(status.effect_slots.iter().any(|slot| slot.state
        == foil_audio::EffectSlotState::AutoBypassed
        && slot.failure == Some(foil_audio::EffectFailureKind::Missing)));
    let mut dry = vec![[0.; 2]; status.effects_latency_frames as usize + 16];
    render(&mut output, &mut dry, 0);
    assert!((dry[status.effects_latency_frames as usize][0] - 0.025).abs() < 0.000_01);
    engine.panic_output();
    dry.fill([1.; 2]);
    callback(|| output.render(dry.as_flattened_mut(), 2));
    assert!(dry.iter().all(|sample| *sample == [0.; 2]));
}

#[test]
fn native_direct_shortens_the_monitor_path_and_records_pre_fx() {
    au::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
    let components = au::enumerate().unwrap();
    let filter = find(&components, &[*b"lpas", *b"hpas"]);
    let mut worker = ChainWorker::prepare(&[unit(filter, Arc::from([]))], config(false)).unwrap();
    set(&mut worker, FILTER_CUTOFF, 900.);
    let state = worker.state(0).unwrap();
    worker.close().unwrap();
    let lowpass = filter.description.subtype.to_be_bytes() == *b"lpas";
    let input = |frame: u64| {
        let tone = |hz: f32| (TAU * hz * frame as f32 / RATE as f32).sin();
        0.16 * tone(125.) + 0.24 * tone(12_000.)
    };
    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    session.execute(Edit::AddAudioTrack).unwrap();
    let track = session
        .channels()
        .iter()
        .find(|channel| channel.id().is_source())
        .unwrap()
        .id();
    routing(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: au_state(filter, Arc::clone(&state)),
        },
    );
    routing(
        &mut session,
        RoutingOp::AddReturn {
            source: Some(track),
            unit: au_state(filter, state),
        },
    );
    let bus = session
        .channels()
        .iter()
        .find(|channel| matches!(channel.id(), ChannelId::Fx(_)))
        .unwrap();
    session
        .execute(Edit::Bypass(bus.id(), bus.inserts()[0]))
        .unwrap();

    for mode in [MonitoringMode::Standard, MonitoringMode::NativeDirect] {
        let (mut engine, mut device) = playback();
        engine.set_project(&session).unwrap();
        engine.set_monitoring_mode(mode, 256, true).unwrap();
        while device.pump() {}
        assert!(
            !engine.poll().monitoring,
            "processing settings must not enable monitoring"
        );
        let catalog = engine.poll().input_catalog;
        let input_id = catalog
            .devices
            .iter()
            .find(|device| device.configs.iter().any(|config| config.channels == 1))
            .unwrap()
            .id
            .clone();
        let setup = InputSetup::new(
            InputChoice::new(input_id, 1, BufferChoice::Default),
            vec![TrackInput::new(track, InputRoute::Mono(0), true, true)],
            0,
        );
        engine.set_input(Some(setup.clone())).unwrap();
        while device.pump() {}
        assert!(engine.poll().monitoring);
        let last = Time::from_frames(2048, RATE).unwrap();
        let schedule = RecordSchedule::new(Time::ZERO, None, Some(Time::ZERO..last), 0, false);
        let plan = RecordingPlan::new(
            &session,
            setup,
            schedule,
            RecordingDestination::new(directory.path().join(format!("{mode:?}")), None),
        )
        .unwrap();
        engine.start_recording(plan).unwrap();
        assert!(device.pump_recording());
        let ns = |frame| frame * 1_000_000_000 / u64::from(RATE);
        let capture = |device: &mut ManualOutput, first| {
            let samples: [f32; 128] = std::array::from_fn(|i| input(first + i as u64));
            device.capture_at(&samples, 1, ns(first));
        };
        capture(&mut device, 0);
        while device.pump_recording() {}
        let mut heard = vec![[0.; 2]; 3072];
        for (block, samples) in heard.as_chunks_mut::<128>().0.iter_mut().enumerate() {
            let first = block as u64 * 128;
            capture(&mut device, first + 128);
            while device.pump() {}
            callback(|| device.render_at(samples.as_flattened_mut(), 2, ns(first)));
            while device.pump_recording() {}
        }
        while device.pump_recording() {}
        let result = engine.take_recording_result().unwrap();
        assert_eq!(result.end, RecordingEnd::ScheduleEnded);
        assert_eq!(result.common_frames, 2048);
        let mut wav = WavReader::open(&result.files[0].path).unwrap();
        let mut raw = [0.; 2048];
        assert_eq!(wav.read_at(0, &mut raw).unwrap(), raw.len());
        let playback_delay = 512;
        for (i, actual) in raw.iter().enumerate() {
            assert!((actual - input(playback_delay + i as u64)).abs() < 0.000_01);
        }
        let first_audio = heard
            .iter()
            .position(|sample| sample[0].abs() > 0.003)
            .unwrap();
        if mode == MonitoringMode::NativeDirect {
            assert!((256..448).contains(&first_audio), "{first_audio}");
        } else {
            assert!((512..704).contains(&first_audio), "{first_audio}");
        }
        // The return has no inserts after manual bypass: it doubles the filtered dry monitor.
        let (pass, stop) = if lowpass {
            (125., 12_000.)
        } else {
            (12_000., 125.)
        };
        let energy = |hz: f32| {
            heard[768..2304]
                .iter()
                .enumerate()
                .map(|(index, sample)| {
                    let angle = TAU * hz * index as f32 / RATE as f32;
                    let (s, c) = angle.sin_cos();
                    [sample[0] * s, sample[0] * c]
                })
                .fold([0_f32; 2], |[s, c], [a, b]| [s + a, c + b])
                .iter()
                .map(|x| x * x)
                .sum::<f32>()
                .sqrt()
                * (2. / 1536.)
        };
        assert!(energy(pass) > if lowpass { 0.18 } else { 0.27 });
        assert!(energy(stop) < energy(pass) * 0.15);
    }
}
