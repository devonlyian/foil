//! CLAP hosting through the real app binary and the plug-ins in `clap_fixture`.
//!
//! `cargo test -p foil-gpui` builds the plug-ins too. To run only these tests, first run
//! `cargo build -p foil-gpui --example clap_fixture`: naming one test target skips examples.

use std::{
    f32::consts::TAU,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

#[global_allocator]
static ALLOCATOR: foil_audio::CallbackAllocator = foil_audio::CallbackAllocator;

use foil_audio::{
    AudioEngine, BufferChoice, EffectFailureKind, EffectSlotState, EngineStatus, ExportDepth,
    ExportJob, ExportSettings, ManualOutput, MidiMessage,
    plugin::{self, ChainConfig, ChainWorker, Error, InstrumentEvent, UnitSpec},
};
use foil_dsp::wav::{SampleFormat, WavReader, WavSpec, WavWriter};
use foil_project::{
    session::{
        ChannelId, Command as Edit, ImportBatch, Placement, Session,
        midi::{MidiClipInput, MidiEdit, NoteInput},
        routing::{PluginKey, PluginState, RoutingEdit, RoutingOp},
    },
    time::Time,
};

const RATE: u32 = 48_000;
const BLOCK: usize = 256;
const GAIN: &str = "org.foil.fixture.gain";
const TONE: &str = "org.foil.fixture.tone";
const SIDECHAIN: &str = "org.foil.fixture.sidechain";
const GAIN_VALUE: u64 = 1;
const GAIN_LATENCY: u64 = 2;

/// Makes a plug-in file, or on macOS a bundle, as an installer would leave it.
fn install(folder: &Path, name: &str) -> PathBuf {
    let app = Path::new(env!("CARGO_BIN_EXE_foil-app"));
    let library = app.with_file_name("examples").join(format!(
        "{}clap_fixture{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    let bundle = folder.join(name).with_extension("clap");
    let target = if cfg!(target_os = "macos") {
        let contents = bundle.join("Contents");
        std::fs::create_dir_all(contents.join("MacOS")).unwrap();
        std::fs::write(
            contents.join("Info.plist"),
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>"#,
                "<key>CFBundleExecutable</key><string>fixture</string>",
                "<key>CFBundleIdentifier</key><string>org.foil.fixture</string>",
                "<key>CFBundlePackageType</key><string>BNDL</string></dict></plist>",
            ),
        )
        .unwrap();
        contents.join("MacOS").join("fixture")
    } else {
        bundle.clone()
    };
    std::fs::copy(&library, target).unwrap_or_else(|error| {
        panic!(
            "{}: {error}. Run `cargo build -p foil-gpui --example clap_fixture`",
            library.display()
        )
    });
    bundle
}

/// Every test shares the search folders, which belong to the process.
fn setup() {
    static READY: OnceLock<()> = OnceLock::new();
    READY.get_or_init(|| {
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("clap-host");
        if folder.exists() {
            std::fs::remove_dir_all(&folder).unwrap();
        }
        let nested = folder.join("Vendor");
        std::fs::create_dir_all(&nested).unwrap();
        install(&nested, "Fixture");
        plugin::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
        plugin::set_test_search_paths(vec![folder]);
    });
}

fn key(id: &str, version: &str) -> PluginKey {
    PluginKey::Clap {
        id: id.into(),
        version: version.into(),
        instrument: id == TONE,
    }
}

fn unit(id: &str, state: Arc<[u8]>) -> UnitSpec {
    UnitSpec::new(key(id, "1.2.3"), state)
}

fn fresh(id: &str) -> UnitSpec {
    unit(id, Arc::from([]))
}

fn config(offline: bool) -> ChainConfig {
    ChainConfig::new(RATE, BLOCK as u32, offline)
}

fn worker(units: &[UnitSpec]) -> ChainWorker {
    ChainWorker::prepare(units, config(false)).unwrap()
}

/// The settings of a gain plug-in with these values, as its own process saves them.
fn gain_state(gain: f64, latency: f64) -> Arc<[u8]> {
    let mut worker = worker(&[fresh(GAIN)]);
    worker.set_parameter(0, GAIN_VALUE, gain).unwrap();
    worker.set_parameter(0, GAIN_LATENCY, latency).unwrap();
    let state = worker.state(0).unwrap();
    worker.close().unwrap();
    state
}

fn signal(frames: usize) -> Vec<[f32; 2]> {
    (0..frames)
        .map(|frame| {
            let phase = TAU * 440. * frame as f32 / RATE as f32;
            [0.5 * phase.sin(), 0.25 * phase.cos()]
        })
        .collect()
}

fn process(worker: &mut ChainWorker, input: &[[f32; 2]]) -> Result<Vec<[f32; 2]>, Error> {
    let mut output = vec![[f32::NAN; 2]; input.len()];
    for (index, (input, output)) in input
        .chunks(BLOCK)
        .zip(output.chunks_mut(BLOCK))
        .enumerate()
    {
        worker.process(
            1,
            index as u64,
            (index * BLOCK) as u64,
            input.as_flattened(),
            output.as_flattened_mut(),
        )?;
    }
    Ok(output)
}

fn scaled(signal: &[[f32; 2]], gain: f32) -> Vec<[f32; 2]> {
    signal.iter().map(|frame| frame.map(|x| x * gain)).collect()
}

fn note(offset: u32, status: u8, data1: u8, data2: u8) -> InstrumentEvent {
    let message = MidiMessage::from_bytes(&[status, data1, data2]).unwrap();
    InstrumentEvent::new(offset, message)
}

fn play(
    worker: &mut ChainWorker,
    generation: u64,
    sequence: u64,
    events: &[InstrumentEvent],
) -> Vec<[f32; 2]> {
    let mut output = vec![[f32::NAN; 2]; BLOCK];
    worker
        .process_instrument(
            generation,
            sequence,
            sequence * BLOCK as u64,
            events,
            output.as_flattened_mut(),
        )
        .unwrap();
    output
}

fn silent(samples: &[[f32; 2]]) -> bool {
    samples.iter().all(|frame| *frame == [0.; 2])
}

#[test]
fn a_song_reopens_a_clap_effect_with_its_saved_settings() {
    setup();
    let state = gain_state(0.5, 0.);
    let input = signal(BLOCK * 3);
    let mut restored = worker(&[unit(GAIN, state.clone())]);
    assert_eq!(process(&mut restored, &input).unwrap(), scaled(&input, 0.5));
    assert_eq!(restored.state(0).unwrap(), state);
    // An empty state means the settings a new plug-in starts with.
    restored.set_state(0, &[]).unwrap();
    restored.reset(1).unwrap();
    assert_eq!(process(&mut restored, &input).unwrap(), input);
    restored.close().unwrap();

    let damaged = ChainWorker::prepare(&[unit(GAIN, Arc::from([1, 2]))], config(false));
    let Err(Error::Unit {
        unit: Some(0),
        detail,
    }) = damaged
    else {
        panic!("damaged settings were accepted")
    };
    assert!(
        detail.contains("couldn’t restore its saved settings"),
        "{detail}"
    );
}

#[test]
fn parameters_are_listed_and_refuse_values_outside_their_range() {
    setup();
    let mut worker = worker(&[fresh(SIDECHAIN), fresh(GAIN)]);
    assert!(worker.parameters(0).unwrap().is_empty());
    let parameters = worker.parameters(1).unwrap();
    let [gain, latency] = parameters.as_slice() else {
        panic!("{parameters:?}")
    };
    assert_eq!((gain.address, gain.name.as_str()), (GAIN_VALUE, "gain"));
    assert_eq!((gain.minimum, gain.maximum), (0., 2.));
    assert_eq!((gain.step, gain.value), (None, Some(1.)));
    assert_eq!(latency.step, Some(1.));

    assert_eq!(worker.set_parameter(1, GAIN_VALUE, 1.25).unwrap(), 1.25);
    for (address, value) in [(GAIN_VALUE, 2.5), (GAIN_LATENCY, 0.5), (99, 1.)] {
        assert!(matches!(
            worker.set_parameter(1, address, value),
            Err(Error::Unit { unit: Some(1), .. })
        ));
    }
    assert_eq!(worker.parameters(1).unwrap()[0].value, Some(1.25));
    worker.close().unwrap();
}

#[test]
fn an_instrument_starts_on_its_frame_and_reset_silences_it() {
    setup();
    let mut worker = worker(&[fresh(TONE)]);
    assert!(silent(&play(&mut worker, 1, 0, &[])));
    let onset = play(&mut worker, 1, 1, &[note(100, 0x90, 69, 100)]);
    assert!(silent(&onset[..100]));
    assert_eq!(onset[100], [0.25; 2]);
    let quiet = play(&mut worker, 1, 2, &[note(0, 0xb0, 7, 0)]);
    assert!(silent(&quiet), "controllers reach the instrument");
    play(&mut worker, 1, 3, &[note(0, 0xb0, 7, 127)]);
    let released = play(&mut worker, 1, 4, &[note(7, 0x80, 69, 0)]);
    assert!(!silent(&released[..7]) && silent(&released[7..]));

    play(&mut worker, 1, 5, &[note(0, 0x90, 60, 100)]);
    worker.reset(2).unwrap();
    assert!(silent(&play(&mut worker, 2, 6, &[])));
    worker.close().unwrap();
}

#[test]
fn each_plugin_in_a_file_is_found_by_its_id() {
    setup();
    for id in [GAIN, TONE, SIDECHAIN] {
        let info = plugin::probe(&fresh(id), config(false)).unwrap();
        assert_eq!(info.version.as_deref(), Some("1.2.3"));
    }
    for id in ["org.foil.fixture.missing", "org.foil.fixture"] {
        let missing = plugin::probe(&fresh(id), config(false));
        assert!(matches!(missing, Err(Error::Missing(name)) if name == id));
    }
    // The gain has audio input but no notes, so it cannot stand in for an instrument.
    let instrument = PluginKey::Clap {
        id: GAIN.into(),
        version: "1".into(),
        instrument: true,
    };
    let spec = UnitSpec::new(instrument, Arc::from([]));
    let Err(Error::Unit { detail, .. }) = plugin::probe(&spec, config(false)) else {
        panic!("an effect was accepted as an instrument")
    };
    assert_eq!(detail, "can’t receive notes");
}

#[test]
fn a_delay_change_restarts_the_plugin_and_stops_the_old_chain() {
    setup();
    let mut changed = worker(&[fresh(GAIN)]);
    let input = signal(BLOCK * 4);
    process(&mut changed, &input[..BLOCK]).unwrap();
    assert_eq!(changed.set_parameter(0, GAIN_LATENCY, 480.).unwrap(), 480.);
    let mut output = [0.; BLOCK * 2];
    let failed = changed.process(
        1,
        1,
        BLOCK as u64,
        input[..BLOCK].as_flattened(),
        &mut output,
    );
    let Err(Error::Unit {
        unit: Some(0),
        detail,
    }) = failed
    else {
        panic!("a chain kept its old compensation: {failed:?}")
    };
    assert_eq!(detail, "changed its delay. Retry the device.");
    let state = changed.state(0).unwrap();

    let mut prepared = worker(&[unit(GAIN, state.clone())]);
    let frames = (prepared.units()[0].latency_seconds * f64::from(RATE)).round() as usize;
    assert_eq!(frames, 480);
    let delayed = process(&mut prepared, &input).unwrap();
    assert!(silent(&delayed[..480]));
    assert_eq!(delayed[480..], input[..input.len() - 480]);
    prepared.close().unwrap();

    // Restoring settings answers with the new delay, so nothing has to fail.
    let mut told = worker(&[fresh(GAIN)]);
    let timing = told.set_state(0, &state).unwrap();
    assert_eq!((timing.latency_seconds * f64::from(RATE)).round(), 480.);
    process(&mut told, &input).unwrap();
    told.close().unwrap();
}

#[test]
fn an_unconnected_second_input_stays_silent() {
    setup();
    let mut worker = worker(&[fresh(SIDECHAIN)]);
    let input = signal(BLOCK * 8);
    assert_eq!(process(&mut worker, &input).unwrap(), input);
    worker.close().unwrap();
}

#[test]
fn a_crash_stops_only_its_own_chain() {
    setup();
    let mut lost = worker(&[fresh(GAIN)]);
    let mut kept = worker(&[fresh(GAIN)]);
    let input = signal(BLOCK);
    process(&mut lost, &input).unwrap();
    lost.kill_host_for_test().unwrap();
    let mut output = [0.; BLOCK * 2];
    let failed = lost.process(1, 1, BLOCK as u64, input.as_flattened(), &mut output);
    assert!(matches!(failed, Err(Error::Crash(_))), "{failed:?}");
    assert_eq!(process(&mut kept, &input).unwrap(), input);
    kept.close().unwrap();
}

#[test]
fn the_host_refuses_to_run_without_the_app() {
    let status = Command::new(env!("CARGO_BIN_EXE_foil-app"))
        .arg("--foil-clap-host")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
}

fn add_wav(session: &mut Session, path: &Path, frames: &[[f32; 2]]) -> ChannelId {
    let spec = WavSpec {
        sample_rate_hz: RATE,
        sample_format: SampleFormat::Float32,
        frame_count: frames.len() as u64,
    };
    let mut writer = WavWriter::new(std::fs::File::create(path).unwrap(), spec).unwrap();
    writer.write_frames(frames).unwrap();
    writer.finish().unwrap();
    session
        .execute(Edit::Import(ImportBatch::new(
            session.origin(),
            session.revision(),
            vec![foil_audio::probe_wav(path).unwrap()],
            Time::ZERO,
            Placement::SeparateTracks,
        )))
        .unwrap();
    session.clips().last().unwrap().channel()
}

fn insert(session: &mut Session, channel: ChannelId, unit: PluginState) {
    let index = session.channel(channel).unwrap().inserts().len();
    let op = RoutingOp::Insert {
        channel,
        index,
        unit,
    };
    session
        .execute(Edit::Routing(RoutingEdit::new(session, op)))
        .unwrap();
}

fn export(session: &Session, path: &Path) -> Vec<[f32; 2]> {
    let settings = ExportSettings {
        range: None,
        rate_hz: RATE,
        depth: ExportDepth::Float32,
    };
    let job = ExportJob::prepare(session, &settings).unwrap();
    let frames = job.frame_count();
    let run = job.start(path, None).unwrap().advance(frames).unwrap();
    run.finish().unwrap();
    let mut pcm = vec![[0.; 2]; frames as usize];
    let mut wav = WavReader::open(path).unwrap();
    wav.read_at(0, pcm.as_flattened_mut()).unwrap();
    pcm
}

/// Plays from the start and returns the sound without the engine's delay.
fn play_live(session: &Session, frames: usize) -> (Vec<[f32; 2]>, EngineStatus) {
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    let mut selected = engine.poll().selected.unwrap();
    selected.buffer = BufferChoice::Fixed(128);
    engine.select_output(selected).unwrap();
    engine.set_project(session).unwrap();
    engine.play().unwrap();
    while output.pump() {}
    let status = engine.poll();
    let latency = status.effects_latency_frames as usize;
    let mut live = vec![[0.; 2]; latency + frames];
    render(&mut output, &mut live);
    assert!(silent(&live[..latency]));
    (live.split_off(latency), status)
}

fn render(output: &mut ManualOutput, pcm: &mut [[f32; 2]]) {
    for block in pcm.chunks_mut(128) {
        while output.pump() {}
        let counts = ALLOCATOR.measure(|| output.render(block.as_flattened_mut(), 2));
        assert_eq!(counts, (0, 0, 0), "the audio callback allocated");
    }
    while output.pump() {}
}

#[test]
fn live_playback_and_export_agree_and_report_the_installed_version() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let input = signal(24_000);
    let track = add_wav(&mut session, &folder.path().join("input.wav"), &input);
    // Saved by an older version, which must not keep the song from opening.
    insert(
        &mut session,
        track,
        PluginState::new(key(GAIN, "0.9.0"), "Gain", gain_state(0.5, 480.)),
    );
    let clip = MidiClipInput::new(
        "Tone",
        0,
        960,
        vec![NoteInput::new(0, 69, 240, 240, 100)],
        vec![],
    );
    let tone = PluginState::new(key(TONE, "1.2.3"), "Tone", Arc::from([]));
    session
        .execute(Edit::Midi(MidiEdit::new_plugin_track(&session, tone, clip)))
        .unwrap();

    let offline = export(&session, &folder.path().join("mix.wav"));
    // 240 of 960 pulses per beat at 120 BPM.
    let onset = RATE as usize / 8;
    for (frame, input) in input[..onset].iter().enumerate() {
        assert!(
            (offline[frame][0] - input[0] * 0.5).abs() < 1e-6,
            "frame {frame}"
        );
    }
    assert!((offline[onset][0] - input[onset][0] * 0.5).abs() > 0.1);

    let (live, status) = play_live(&session, input.len());
    for (frame, (live, offline)) in live.iter().zip(&offline).enumerate() {
        let error = (live[0] - offline[0])
            .abs()
            .max((live[1] - offline[1]).abs());
        assert!(error < 1e-5, "frame {frame}: {live:?} / {offline:?}");
    }
    assert_eq!(status.effect_slots.len(), 2);
    for slot in status.effect_slots.iter() {
        assert_eq!(slot.state, EffectSlotState::Prepared);
        assert_eq!(slot.installed_version.as_deref(), Some("1.2.3"));
    }
}

#[test]
fn a_missing_plugin_leaves_the_track_audible_and_says_so() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let input = signal(4096);
    let track = add_wav(&mut session, &folder.path().join("input.wav"), &input);
    let missing = PluginState::new(key("org.foil.gone", "1"), "Gone", Arc::from([3]));
    insert(&mut session, track, missing);
    let (live, status) = play_live(&session, input.len());
    assert_eq!(live, input);
    assert_eq!(
        status.effect_slots[0].failure,
        Some(EffectFailureKind::Missing)
    );
    assert_eq!(status.effect_slots[0].installed_version, None);
}

#[cfg(target_os = "macos")]
#[test]
fn formats_mixed_in_one_chain_render_in_order_with_one_delay() {
    setup();
    let limiter = plugin::enumerate()
        .unwrap()
        .into_iter()
        .find(|info| {
            matches!(&info.key, PluginKey::AudioUnit { component, .. }
                if component.subtype.to_be_bytes() == *b"dcmp"
                    && component.manufacturer.to_be_bytes() == *b"appl")
        })
        .expect("Apple’s dynamics processor");
    let au = UnitSpec::new(limiter.key.clone(), Arc::from([]));
    let gain = gain_state(2., 0.);
    let clap = unit(GAIN, gain.clone());
    let input = scaled(&signal(BLOCK * 16), 1.8);

    let mut expected = input.clone();
    for spec in [&au, &clap, &au] {
        let mut single = worker(std::slice::from_ref(spec));
        expected = process(&mut single, &expected).unwrap();
        single.close().unwrap();
    }
    let mut chain = worker(&[au.clone(), clap.clone(), au.clone()]);
    assert_eq!(chain.units().len(), 3);
    assert_eq!(process(&mut chain, &input).unwrap(), expected);
    // Numbers belong to the whole chain, though each process counts its own.
    assert_eq!(chain.parameters(1).unwrap().len(), 2);
    assert!(chain.parameters(2).unwrap().len() > 2);
    assert_eq!(chain.state(1).unwrap(), gain);
    chain.close().unwrap();
    let mut other = worker(&[clap, au.clone(), au.clone()]);
    assert_ne!(process(&mut other, &input).unwrap(), expected);
    other.close().unwrap();

    let broken = [au.clone(), unit(GAIN, Arc::from([9]))];
    assert!(matches!(
        ChainWorker::prepare(&broken, config(false)),
        Err(Error::Unit { unit: Some(1), .. })
    ));

    let folder = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let track = add_wav(&mut session, &folder.path().join("input.wav"), &input);
    let au_state = || PluginState::new(limiter.key.clone(), "Dynamics", Arc::from([]));
    insert(&mut session, track, au_state());
    insert(
        &mut session,
        track,
        PluginState::new(key(GAIN, "1.2.3"), "Gain", gain),
    );
    insert(&mut session, track, au_state());
    let (_, status) = play_live(&session, BLOCK);
    let reported = plugin::probe(&au, config(false)).unwrap().latency_seconds;
    let frames = (reported * f64::from(RATE)).round() as u64;
    assert_eq!(status.effects_latency_frames, 2 * BLOCK as u64 + 2 * frames);
}

/// Build both with `--release`, then run with `--ignored --nocapture`.
#[test]
#[ignore = "measures the time one block takes to reach the host and return"]
fn round_trip_time() {
    const FRAMES: usize = 64;
    setup();
    let config = ChainConfig::new(RATE, FRAMES as u32, false);
    let mut worker = ChainWorker::prepare(&[fresh(GAIN)], config).unwrap();
    let input = signal(FRAMES);
    let mut output = vec![0.; FRAMES * 2];
    let mut times: Vec<Duration> = (0..10_000)
        .map(|block| {
            let start = Instant::now();
            worker
                .process(
                    1,
                    block,
                    block * FRAMES as u64,
                    input.as_flattened(),
                    &mut output,
                )
                .unwrap();
            start.elapsed()
        })
        .collect();
    worker.close().unwrap();
    times.sort_unstable();
    println!(
        "median {:?}, p99 {:?}, max {:?}",
        times[times.len() / 2],
        times[times.len() * 99 / 100],
        times[times.len() - 1]
    );
}
