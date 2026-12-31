//! CLAP hosting through the real app binary and the plug-ins in `clap_fixture`.
//!
//! See `clap_fixture/bundle.rs` for how to run only these tests.

use std::{
    f32::consts::TAU,
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

#[global_allocator]
static ALLOCATOR: foil_audio::CallbackAllocator = foil_audio::CallbackAllocator;

use foil_audio::{
    AudioEngine, BufferChoice, EffectFailureKind, EffectSlotState, EngineStatus, ExportDepth,
    ExportError, ExportJob, ExportRange, ExportSettings, ManualOutput, MidiMessage, PrintJob,
    live::{
        EditorEvent, LiveAudioError, LiveCommand, LiveEditor, LiveMix, LivePlayback, PreparedSong,
        VocalError,
    },
    plugin::{
        self, ChainConfig, ChainWorker, Error, InstrumentEvent, ParameterEvent, Transport, UnitSpec,
    },
};
use foil_dsp::wav::{SampleFormat, WavReader, WavSpec, WavWriter};
use foil_project::{
    session::{
        ChannelId, Command as Edit, DeviceId, ImportBatch, Param, Placement, Session,
        automation::{
            AutomationEdit, AutomationOp, AutomationPoint, Interpolation, PluginParameter,
        },
        editing::{ClipEdit, Operation},
        effects::BuiltInEffect,
        live::{LiveChange, LiveSet},
        midi::{MidiClipInput, MidiEdit, MidiOp, NoteInput},
        print::{PrintEdit, PrintKind, PrintPlan, Tail},
        routing::{ParameterValues, PluginKey, PluginState, RoutingEdit, RoutingOp},
        storage::live::LiveFile,
    },
    time::Time,
};

#[path = "clap_fixture/bundle.rs"]
mod bundle;
use bundle::install;
#[path = "clap_fixture/live_pitch.rs"]
mod live_pitch;
#[path = "clap_fixture/live_rig.rs"]
mod live_rig;

const RATE: u32 = 48_000;
const BLOCK: usize = 256;
const GAIN: &str = "org.foil.fixture.gain";
const TONE: &str = "org.foil.fixture.tone";
const SIDECHAIN: &str = "org.foil.fixture.sidechain";
const CLOCK: &str = "org.foil.fixture.clock";
const GAIN_VALUE: u64 = 1;
const GAIN_LATENCY: u64 = 2;
const GAIN_TRIM: u64 = 3;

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
        install(&nested, "Fixture", "clap");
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
            None,
            output.as_flattened_mut(),
        )?;
    }
    Ok(output)
}

fn process_keyed(
    worker: &mut ChainWorker,
    input: &[[f32; 2]],
    side: Option<&[[f32; 2]]>,
) -> Vec<[f32; 2]> {
    let mut output = vec![[f32::NAN; 2]; input.len()];
    for (index, (input, output)) in input
        .chunks(BLOCK)
        .zip(output.chunks_mut(BLOCK))
        .enumerate()
    {
        let first = index * BLOCK;
        let side = side.map(|side| side[first..first + input.len()].as_flattened());
        worker
            .process(
                1,
                index as u64,
                first as u64,
                input.as_flattened(),
                side,
                output.as_flattened_mut(),
            )
            .unwrap();
    }
    output
}

fn summed(signal: &[[f32; 2]], side: &[[f32; 2]]) -> Vec<[f32; 2]> {
    signal
        .iter()
        .zip(side)
        .map(|([left, right], [side_left, side_right])| [left + side_left, right + side_right])
        .collect()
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
    let [gain, latency, trim] = parameters.as_slice() else {
        panic!("{parameters:?}")
    };
    assert_eq!((gain.address, gain.name.as_str()), (GAIN_VALUE, "gain"));
    assert_eq!((gain.minimum, gain.maximum), (0., 2.));
    assert_eq!((gain.step, gain.value), (None, Some(1.)));
    assert_eq!(latency.step, Some(1.));
    assert_eq!(trim.group, "Output/Level");
    assert_eq!((gain.automatable, latency.automatable), (true, false));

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
        None,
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
fn a_sidechain_feeds_the_second_input() {
    setup();
    let mut worker = worker(&[fresh(SIDECHAIN).keyed()]);
    assert!(worker.units()[0].sidechain);
    let input = signal(BLOCK * 4);
    let side = vec![[0.125, -0.25]; input.len()];
    assert_eq!(
        process_keyed(&mut worker, &input, Some(&side)),
        summed(&input, &side)
    );
    worker.reset(1).unwrap();
    // The last block's sidechain must not linger.
    assert_eq!(process_keyed(&mut worker, &input, None), input);
    worker.close().unwrap();
}

#[test]
fn only_the_first_unit_hears_a_sidechain() {
    setup();
    let mut worker = worker(&[fresh(SIDECHAIN).keyed(), fresh(SIDECHAIN)]);
    let input = signal(BLOCK * 4);
    let side = vec![[0.125, -0.25]; input.len()];
    assert_eq!(
        process_keyed(&mut worker, &input, Some(&side)),
        summed(&input, &side)
    );
    worker.close().unwrap();
}

#[test]
fn a_plugin_without_a_sidechain_input_says_so() {
    setup();
    let refused = [
        ChainWorker::prepare(&[fresh(GAIN).keyed()], config(false)).err(),
        plugin::probe(&fresh(GAIN).keyed(), config(false)).err(),
    ];
    for error in refused {
        assert!(
            matches!(
                error,
                Some(Error::Invalid("This plug-in has no sidechain input."))
            ),
            "{error:?}"
        );
    }
    let later = ChainWorker::prepare(&[fresh(GAIN), fresh(SIDECHAIN).keyed()], config(false)).err();
    assert!(
        matches!(
            later,
            Some(Error::Invalid(
                "Only the first plug-in of a chain can take a sidechain."
            ))
        ),
        "{later:?}"
    );
}

/// Renders the first block of `input` with these gain values.
fn driven(worker: &mut ChainWorker, sequence: u64, values: &[(u32, u64, f64)]) -> Vec<f32> {
    let input = [[1.; 2]; BLOCK];
    let mut output = [[f32::NAN; 2]; BLOCK];
    worker.schedule(
        values
            .iter()
            .map(|&(offset, address, value)| ParameterEvent::new(0, offset, address, value)),
    );
    worker
        .process(
            1,
            sequence,
            sequence * BLOCK as u64,
            input.as_flattened(),
            None,
            output.as_flattened_mut(),
        )
        .unwrap();
    output.iter().map(|frame| frame[0]).collect()
}

fn next_edit(worker: &mut ChainWorker) -> Option<plugin::StateEvent> {
    worker.flush_editor_state().unwrap();
    worker.next_state_event().unwrap()
}

#[test]
fn a_driven_value_changes_on_its_frame_and_gives_the_parameter_back() {
    setup();
    let mut worker = worker(&[fresh(GAIN)]);
    worker.set_parameter(0, GAIN_VALUE, 1.5).unwrap();
    assert_eq!(
        worker.drive(0, &[GAIN_VALUE, GAIN_LATENCY, 99]).unwrap(),
        [GAIN_LATENCY, 99],
        "only parameters that may change while playing"
    );
    let first = driven(
        &mut worker,
        0,
        &[(100, GAIN_VALUE, 0.5), (101, GAIN_VALUE, 9.)],
    );
    assert!(first[..100].iter().all(|&sample| sample == 1.5));
    assert_eq!(first[100], 0.5);
    assert_eq!(first[101], 2., "the plug-in’s own range bounds the value");
    let held = driven(&mut worker, 1, &[(0, GAIN_TRIM, 0.)]);
    assert!(
        held.iter().all(|&sample| sample == 2.),
        "trim is not driven"
    );

    assert!(worker.drive(0, &[GAIN_TRIM]).unwrap().is_empty());
    // A block that was already on its way cannot take the parameter again.
    let released = driven(
        &mut worker,
        2,
        &[(0, GAIN_VALUE, 0.25), (8, GAIN_TRIM, 0.5)],
    );
    assert_eq!((released[0], released[8]), (1.5, 0.75));
    worker.drive(0, &[]).unwrap();
    assert_eq!(driven(&mut worker, 3, &[])[0], 1.5);

    worker.schedule([ParameterEvent::new(0, BLOCK as u32, GAIN_VALUE, 1.)]);
    let refused = process(&mut worker, &[[0.; 2]; BLOCK]);
    assert!(matches!(refused, Err(Error::Invalid(_))));
    worker.close().unwrap();
}

#[test]
fn settings_captured_under_a_curve_restore_the_value_from_before_it() {
    setup();
    let mut moved = worker(&[fresh(GAIN)]);
    moved.set_parameter(0, GAIN_VALUE, 1.5).unwrap();
    moved.drive(0, &[GAIN_VALUE]).unwrap();
    driven(&mut moved, 0, &[(0, GAIN_VALUE, 0.75)]);
    // The view changes the trim, which the curve does not touch.
    moved.open_editor(0).unwrap();
    let edit = wait_for(|| moved.next_state_event().unwrap());
    assert_eq!(&*edit.own, [(GAIN_VALUE, 1.5)]);
    moved.close_editor(0).unwrap();
    assert!(next_edit(&mut moved).is_none(), "one change is one edit");
    moved.close().unwrap();

    let saved = PluginState::new(key(GAIN, "1.2.3"), "Gain", edit.state).with_own(edit.own);
    let mut plain = worker(&[UnitSpec::from(&saved)]);
    assert_eq!(
        driven(&mut plain, 0, &[])[0],
        0.75,
        "1.5 with a trim of 0.5"
    );
    plain.close().unwrap();

    let spec = UnitSpec::from(&saved).driven(Arc::from([GAIN_VALUE, 99]));
    let mut prepared = worker(&[spec]);
    assert_eq!(prepared.units()[0].missing, [99]);
    assert_eq!(
        driven(&mut prepared, 0, &[(4, GAIN_VALUE, 1.)])[..5],
        [0.75, 0.75, 0.75, 0.75, 0.5]
    );
    prepared.drive(0, &[]).unwrap();
    assert_eq!(driven(&mut prepared, 1, &[])[0], 0.75);
    prepared.close().unwrap();
}

#[test]
fn a_curve_moving_under_an_open_window_is_not_an_edit() {
    setup();
    let mut worker = worker(&[fresh(GAIN)]);
    worker.drive(0, &[GAIN_VALUE]).unwrap();
    driven(&mut worker, 0, &[(0, GAIN_VALUE, 0.5)]);
    worker.open_editor(0).unwrap();
    wait_for_window(&mut worker, 0, true);
    let deadline = Instant::now() + Duration::from_millis(600);
    let mut sequence = 1;
    while Instant::now() < deadline {
        // Once the view has looked at the gain it leaves it alone.
        let value = if sequence < 200 {
            0.5
        } else {
            1. + (sequence % 9) as f64 / 10.
        };
        driven(&mut worker, sequence, &[(0, GAIN_VALUE, value)]);
        sequence += 1;
        std::thread::park_timeout(Duration::from_millis(1));
    }
    assert!(next_edit(&mut worker).is_none());
    worker.drive(0, &[]).unwrap();
    assert!(
        next_edit(&mut worker).is_none(),
        "nor is the end of the curve"
    );
    worker.close_editor(0).unwrap();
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
    let failed = lost.process(1, 1, BLOCK as u64, input.as_flattened(), None, &mut output);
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
        mastering: true,
        range: ExportRange::SONG,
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

/// The parameter `address` of the insert at `index`.
/// A track playing `input` and a muted one playing `side`.
fn keyed_tracks(
    folder: &Path,
    input: &[[f32; 2]],
    side: &[[f32; 2]],
) -> (Session, ChannelId, ChannelId) {
    let mut session = Session::empty();
    let track = add_wav(&mut session, &folder.join("input.wav"), input);
    let source = add_wav(&mut session, &folder.join("side.wav"), side);
    session.execute(Edit::Mute(source)).unwrap();
    (session, track, source)
}

/// Lets the last insert of `track` hear `source`.
fn connect(session: &mut Session, track: ChannelId, source: ChannelId) {
    let device = *session.channel(track).unwrap().inserts().last().unwrap();
    let op = RoutingOp::SetSidechain {
        channel: track,
        device,
        source: Some(source),
    };
    session
        .execute(Edit::Routing(RoutingEdit::new(session, op)))
        .unwrap();
}

fn sidechain_unit() -> PluginState {
    PluginState::new(key(SIDECHAIN, "1.2.3"), "Sidechain", Arc::from([]))
}

#[test]
fn a_muted_source_still_keys_live_and_in_export() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let input = signal(24_000);
    let side = vec![[0.125, -0.25]; input.len()];
    let (mut session, track, source) = keyed_tracks(folder.path(), &input, &side);
    insert(&mut session, track, sidechain_unit());
    connect(&mut session, track, source);
    let expected = summed(&input, &side);
    assert_eq!(export(&session, &folder.path().join("mix.wav")), expected);
    let (live, status) = play_live(&session, input.len());
    assert_eq!(live, expected);
    assert!(status.effect_slots[0].sidechain);

    // One that is not connected hears silence, but says what it could do.
    insert(&mut session, track, sidechain_unit());
    let (live, status) = play_live(&session, input.len());
    assert_eq!(live, expected);
    assert_eq!(status.effect_slots.len(), 2);
    assert!(status.effect_slots.iter().all(|slot| slot.sidechain));
}

#[test]
fn a_sidechain_stays_aligned_across_latency() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let impulse = |level: f32| {
        let mut frames = vec![[0.; 2]; 4_800];
        frames[1_000] = [level; 2];
        frames
    };
    let late = PluginState::new(key(GAIN, "1.2.3"), "Gain", gain_state(1., 480.));
    for late_source in [false, true] {
        let (mut session, track, source) =
            keyed_tracks(folder.path(), &impulse(0.25), &impulse(0.5));
        let channel = if late_source { source } else { track };
        insert(&mut session, channel, late.clone());
        insert(&mut session, track, sidechain_unit());
        connect(&mut session, track, source);
        let expected = impulse(0.75);
        let path = folder.path().join(format!("late-source-{late_source}.wav"));
        assert_eq!(export(&session, &path), expected, "{late_source}: export");
        let (live, _) = play_live(&session, expected.len());
        assert_eq!(live, expected, "{late_source}: live");
    }
}

#[test]
fn connecting_a_sidechain_while_stopped_rebuilds_the_chain() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let input = signal(4_096);
    let side = vec![[0.125, -0.25]; input.len()];
    let (mut session, track, source) = keyed_tracks(folder.path(), &input, &side);
    insert(&mut session, track, sidechain_unit());
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    while output.pump() {}
    let mut heard = vec![[0.; 2]; 1_024];
    render(&mut output, &mut heard);
    engine.stop();
    render(&mut output, &mut heard);

    connect(&mut session, track, source);
    engine.set_project(&session).unwrap();
    engine.seek(Time::ZERO);
    engine.play().unwrap();
    while output.pump() {}
    let latency = engine.poll().effects_latency_frames as usize;
    let mut heard = vec![[0.; 2]; latency + input.len()];
    render(&mut output, &mut heard);
    assert_eq!(heard[latency..], summed(&input, &side));
}

#[test]
fn a_missing_sidechain_input_bypasses_only_that_insert() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let input = signal(4_096);
    let side = vec![[0.125, -0.25]; input.len()];
    let (mut session, track, source) = keyed_tracks(folder.path(), &input, &side);
    for state in [gain_state(0.5, 0.), Arc::from([])] {
        let unit = PluginState::new(key(GAIN, "1.2.3"), "Gain", state);
        insert(&mut session, track, unit);
    }
    connect(&mut session, track, source);
    const REASON: &str = "This plug-in has no sidechain input.";

    let (live, status) = play_live(&session, input.len());
    assert_eq!(live, scaled(&input, 0.5));
    let keyed = *session.channel(track).unwrap().inserts().last().unwrap();
    let slot = |device| {
        status
            .effect_slots
            .iter()
            .find(|slot| slot.device == device)
    };
    let slot = slot(keyed).unwrap();
    assert_eq!(slot.state, EffectSlotState::AutoBypassed);
    assert_eq!(slot.failure, Some(EffectFailureKind::Render));
    assert_eq!(slot.reason.as_deref(), Some(REASON));

    let settings = ExportSettings {
        mastering: true,
        range: ExportRange::SONG,
        rate_hz: RATE,
        depth: ExportDepth::Float32,
    };
    let job = ExportJob::prepare(&session, &settings).unwrap();
    let failed = job.start(&folder.path().join("failed.wav"), None).err();
    assert!(
        matches!(&failed, Some(ExportError::Effects(message)) if message.contains(REASON)),
        "{failed:?}"
    );
}

fn parameter(session: &Session, track: ChannelId, index: usize, address: u64) -> Param {
    let device = session
        .channel(track)
        .unwrap()
        .plugins()
        .nth(index)
        .unwrap();
    Param::Plugin { device, address }
}

fn draw(session: &mut Session, param: Param, points: &[(u64, f32)]) {
    let gain = Arc::new(PluginParameter::new("Gain", "", 0. ..2., false).unwrap());
    for &(pulse, value) in points {
        let point = AutomationPoint::new(pulse, value, Interpolation::Linear);
        let op = AutomationOp::Insert(point);
        let edit = AutomationEdit::plugin(session, param, Arc::clone(&gain), op);
        session.execute(Edit::Automation(edit)).unwrap();
    }
}

#[test]
fn a_curve_follows_the_song_live_and_in_an_export() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let input = vec![[0.5; 2]; 24_000];
    let track = add_wav(&mut session, &folder.path().join("input.wav"), &input);
    // The first plug-in delays the sound, so the second has to play its curve later.
    for state in [gain_state(1., 480.), Arc::from([])] {
        let unit = PluginState::new(key(GAIN, "1.2.3"), "Gain", state);
        insert(&mut session, track, unit);
    }
    let gain = parameter(&session, track, 1, GAIN_VALUE);
    // From 0 to 1 over the first quarter of a second, then silence at once.
    draw(&mut session, gain, &[(0, 0.), (480, 0.5), (481, 0.)]);

    let offline = export(&session, &folder.path().join("mix.wav"));
    for (frame, sample) in offline.iter().enumerate() {
        let gain = if frame < 12_000 {
            // The value of a 64-frame step holds until the next one.
            (frame / 64 * 64) as f32 / 12_000.
        } else {
            0.
        };
        // Between the last two points the curve falls for 25 frames.
        if !(12_000..12_064).contains(&frame) {
            let expected = 0.5 * gain;
            assert!((sample[0] - expected).abs() < 1e-4, "{frame}: {sample:?}");
        }
    }
    let (live, status) = play_live(&session, input.len());
    assert_eq!(status.effect_slots[0].dropouts, 0);
    for (frame, (live, offline)) in live.iter().zip(&offline).enumerate() {
        assert!(
            (live[0] - offline[0]).abs() < 1e-5,
            "{frame}: {live:?} {offline:?}"
        );
    }
}

fn print(session: &mut Session, plan: PrintPlan, folder: &Path) {
    let job = PrintJob::prepare(plan).unwrap();
    let mut printed = job
        .run(&folder.join("renders"), None, || false, |_| {})
        .unwrap();
    let edit = printed.take_edit().unwrap();
    session.execute(Edit::Print(Box::new(edit))).unwrap();
    printed.commit();
}

fn assert_close(sound: &[[f32; 2]], expected: &[[f32; 2]]) {
    assert_eq!(sound.len(), expected.len());
    for (frame, (sound, expected)) in sound.iter().zip(expected).enumerate() {
        let error = (sound[0] - expected[0])
            .abs()
            .max((sound[1] - expected[1]).abs());
        assert!(error < 1e-5, "frame {frame}: {sound:?} / {expected:?}");
    }
}

#[test]
fn print_clap_freezes_without_the_plugins_and_brings_them_back_after_reopening() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let input = signal(24_000);
    let side = vec![[0.125, -0.25]; input.len()];
    let (mut session, track, source) = keyed_tracks(folder.path(), &input, &side);
    let gain = PluginState::new(key(GAIN, "1.2.3"), "Gain", gain_state(0.5, 480.));
    insert(&mut session, track, gain);
    insert(&mut session, track, sidechain_unit());
    connect(&mut session, track, source);
    let param = parameter(&session, track, 0, GAIN_VALUE);
    draw(&mut session, param, &[(0, 0.), (480, 0.5)]);
    let part = |start, pitch| {
        let note = NoteInput::new(0, pitch, 60, 240, 100);
        MidiClipInput::new("Tone", start, 480, vec![note], vec![])
    };
    let tone = PluginState::new(key(TONE, "1.2.3"), "Tone", Arc::from([]));
    let tone = MidiEdit::new_plugin_track(&session, tone, part(0, 69));
    session.execute(Edit::Midi(tone)).unwrap();
    let keys = session.clips().last().unwrap().channel();
    let clip = part(480, 72);
    let more = MidiEdit::new(&session, vec![MidiOp::AddClip { track: keys, clip }]);
    session.execute(Edit::Midi(more)).unwrap();
    let mix = |session: &Session| export(session, &folder.path().join("mix.wav"));
    let original = session.song_snapshot();
    let expected = mix(&session);

    let plan = |session: &Session, tracks: &[ChannelId]| {
        PrintPlan::tracks(session, PrintKind::Freeze, tracks, RATE, Tail::Off).unwrap()
    };
    let both = plan(&session, &[track, keys]);
    print(&mut session, both, folder.path());
    assert_close(&mix(&session), &expected);
    let (live, status) = play_live(&session, expected.len());
    assert_close(&live, &expected);
    assert_eq!(status.effect_slots.len(), 0, "no plug-in runs");
    assert_eq!(status.effects_latency_frames, 0);

    let file = session.to_project_file().unwrap();
    let sources = session.media_sources().iter();
    let sources = sources.map(|media| Some(media.fingerprint().clone()));
    let mut session = Session::from_project_file(file, None, sources.collect()).unwrap();
    let thaw = PrintEdit::unfreeze(&session, &[track, keys]).unwrap();
    session.execute(Edit::Print(Box::new(thaw))).unwrap();
    assert_eq!(
        foil_project::review::music::compare(&original, &session.song_snapshot()),
        [],
        "the same devices, states and curves"
    );
    assert_eq!(mix(&session), expected);
    let (live, status) = play_live(&session, expected.len());
    assert_close(&live, &expected);
    assert_eq!(status.effect_slots.len(), 3);

    // One part of the instrument from a file, the other still played by the plug-in.
    let clips = session.clips().iter();
    let first = clips
        .map(|clip| clip.as_ref())
        .find(|clip| clip.channel() == keys);
    let first = first.unwrap().id();
    let one = PrintPlan::selection(&session, &[first], RATE).unwrap();
    print(&mut session, one, folder.path());
    assert!(session.clip(first).unwrap().muted());
    assert_close(&mix(&session), &expected);
}

/// Appends an external gain with this delay, the built-in EQ and a second external gain, and
/// returns the EQ.
fn insert_around_eq(session: &mut Session, track: ChannelId) -> DeviceId {
    let gain =
        |gain, latency| PluginState::new(key(GAIN, "1.2.3"), "Gain", gain_state(gain, latency));
    insert(session, track, gain(0.5, 480.));
    insert(session, track, BuiltInEffect::Equalizer.unit());
    insert(session, track, gain(1., 240.));
    session.channel(track).unwrap().inserts()[1]
}

/// Raises 440 Hz by 6 dB with the first band.
fn boost(session: &mut Session, device: DeviceId) {
    // State, frequency and gain of band 1.
    let values = [(32, 1.), (34, 440.), (35, 6.)]
        .map(|(address, value)| {
            let parameter = BuiltInEffect::Equalizer.parameter(address).unwrap();
            (parameter, value)
        })
        .to_vec();
    session.execute(Edit::SetEffect { device, values }).unwrap();
}

#[test]
fn an_eq_between_external_plugins_adds_no_delay_and_keeps_tracks_aligned() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let input = signal(24_000);
    // Single samples show a delay of even one frame.
    let clicks: Vec<[f32; 2]> = (0..input.len())
        .map(|frame| [if frame % 997 == 0 { 0.25 } else { 0. }; 2])
        .collect();

    let mut alone = Session::empty();
    let track = add_wav(&mut alone, &folder.path().join("input.wav"), &input);
    insert(&mut alone, track, BuiltInEffect::Equalizer.unit());
    let device = alone.channel(track).unwrap().inserts()[0];
    boost(&mut alone, device);
    let equalized = export(&alone, &folder.path().join("equalized.wav"));
    assert!(
        equalized
            .iter()
            .zip(&input)
            .any(|(equalized, input)| (equalized[0] - input[0]).abs() > 0.1)
    );

    let mut session = Session::empty();
    let track = add_wav(&mut session, &folder.path().join("input.wav"), &input);
    add_wav(&mut session, &folder.path().join("clicks.wav"), &clicks);
    let device = insert_around_eq(&mut session, track);
    boost(&mut session, device);

    let offline = export(&session, &folder.path().join("mix.wav"));
    let (live, status) = play_live(&session, input.len());
    assert_eq!(status.effects_latency_frames, 480 + 240 + 4 * BLOCK as u64);
    assert_eq!(status.effect_slots.len(), 2);
    assert!(status.effect_slots.iter().all(|slot| slot.dropouts == 0));
    for (name, mix) in [("export", &offline), ("live", &live)] {
        for (frame, sample) in mix.iter().enumerate() {
            for side in 0..2 {
                let expected = 0.5 * equalized[frame][side] + clicks[frame][side];
                assert!(
                    (sample[side] - expected).abs() < 1e-5,
                    "{name} {frame}: {sample:?}, expected {expected}"
                );
            }
        }
    }
}

#[test]
fn an_eq_curve_waits_for_the_delay_of_the_plugins_before_it() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let input = vec![[0.5; 2]; 24_000];
    let track = add_wav(&mut session, &folder.path().join("input.wav"), &input);
    let DeviceId::Plugin(device) = insert_around_eq(&mut session, track) else {
        panic!("the EQ is an insert");
    };
    let param = Param::Plugin { device, address: 0 };
    let output = BuiltInEffect::Equalizer.parameter(0).unwrap();
    let description = Arc::new(output.description().unwrap());
    // 0 dB until frame 6000, then -24 dB one pulse (25 frames) later.
    for (pulse, value) in [(0, 0.5), (240, 0.5), (241, 0.)] {
        let point = AutomationPoint::new(pulse, value, Interpolation::Linear);
        let op = AutomationOp::Insert(point);
        let edit = AutomationEdit::plugin(&session, param, Arc::clone(&description), op);
        session.execute(Edit::Automation(edit)).unwrap();
    }

    let offline = export(&session, &folder.path().join("mix.wav"));
    let (live, status) = play_live(&session, input.len());
    assert!(status.effect_slots.iter().all(|slot| slot.dropouts == 0));
    let low = 0.25 * 10_f32.powf(-24. / 20.);
    for (name, mix) in [("export", &offline), ("live", &live)] {
        for (frame, sample) in mix.iter().enumerate() {
            // The curve falls between these frames, in steps of the EQ's own.
            let expected = match frame {
                ..6000 => 0.25,
                6064.. => low,
                _ => continue,
            };
            assert!(
                (sample[0] - expected).abs() < 1e-5,
                "{name} {frame}: {sample:?}, expected {expected}"
            );
        }
    }
}

#[test]
fn curves_change_while_playing_and_hand_the_parameter_back() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let input = vec![[0.5; 2]; RATE as usize * 20];
    let track = add_wav(&mut session, &folder.path().join("input.wav"), &input);
    let own = PluginState::new(key(GAIN, "1.2.3"), "Gain", gain_state(1.5, 0.));
    insert(&mut session, track, own);
    let gain = parameter(&session, track, 0, GAIN_VALUE);
    let latency = parameter(&session, track, 0, GAIN_LATENCY);

    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    let mut heard = |engine: &mut AudioEngine, level: f32| {
        let mut block = [[0.; 2]; 128];
        wait_for(|| {
            render(&mut output, &mut block);
            let status = engine.poll();
            assert_eq!(status.effects_error, None);
            ((block[127][0] - level).abs() < 1e-5).then_some(status)
        })
    };
    heard(&mut engine, 0.75);
    draw(&mut session, gain, &[(0, 0.25)]);
    engine.sync_mix(&session, None).unwrap();
    heard(&mut engine, 0.25);
    let moved = AutomationOp::Replace {
        pulse: 0,
        point: AutomationPoint::new(0, 0.125, Interpolation::Linear),
    };
    let edit = AutomationEdit::new(&session, gain, moved);
    session.execute(Edit::Automation(edit)).unwrap();
    engine.sync_mix(&session, None).unwrap();
    heard(&mut engine, 0.125);

    // The plug-in does not let this one move. The rest plays on, and the slot says so.
    draw(&mut session, latency, &[(0, 0.5)]);
    engine.sync_mix(&session, None).unwrap();
    wait_for(|| {
        let slot = &heard(&mut engine, 0.125).effect_slots[0];
        assert_eq!(slot.state, EffectSlotState::Prepared);
        (*slot.missing_parameters == [GAIN_LATENCY]).then_some(())
    });

    let list = engine.plugin_parameters(session.channel(track).unwrap().inserts()[0]);
    let list = list.unwrap();
    let list = wait_for(|| {
        heard(&mut engine, 0.125);
        list.try_recv().ok()
    });
    assert_eq!(list.unwrap().len(), 3);

    for param in [gain, latency] {
        let edit = AutomationEdit::new(&session, param, AutomationOp::SetEnabled(false));
        session.execute(Edit::Automation(edit)).unwrap();
    }
    engine.sync_mix(&session, None).unwrap();
    let status = heard(&mut engine, 0.75);
    assert_eq!(status.effect_slots[0].dropouts, 0);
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

#[test]
fn a_missing_plugin_on_a_group_leaves_its_members_audible() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let input = signal(4096);
    let track = add_wav(&mut session, &folder.path().join("input.wav"), &input);
    let op = RoutingOp::AddGroup {
        name: "Group".into(),
        members: vec![track],
    };
    session
        .execute(Edit::Routing(RoutingEdit::new(&session, op)))
        .unwrap();
    let group = session.channel(track).unwrap().output();
    for (id, state) in [
        ("org.foil.gone", Arc::from([3])),
        (GAIN, gain_state(0.5, 0.)),
    ] {
        insert(
            &mut session,
            group,
            PluginState::new(key(id, "1"), id, state),
        );
    }
    let (live, status) = play_live(&session, input.len());
    assert_eq!(live, scaled(&input, 0.5));
    let states: Vec<_> = status.effect_slots.iter().map(|slot| slot.state).collect();
    assert_eq!(
        states,
        [EffectSlotState::AutoBypassed, EffectSlotState::Prepared]
    );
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
    assert_eq!(chain.parameters(1).unwrap().len(), 3);
    assert!(chain.parameters(2).unwrap().len() > 2);
    assert_eq!(chain.state(1).unwrap(), gain);
    chain.close().unwrap();
    let mut other = worker(&[clap.clone(), au.clone(), au.clone()]);
    assert_ne!(process(&mut other, &input).unwrap(), expected);
    other.close().unwrap();

    // Each process receives only the values for its own plug-ins.
    let mut moved = worker(&[clap.clone(), au.clone(), clap]);
    assert!(moved.drive(2, &[GAIN_VALUE]).unwrap().is_empty());
    moved.schedule([ParameterEvent::new(2, 200, GAIN_VALUE, 0.)]);
    process(&mut moved, &input[..BLOCK]).unwrap();
    let gains = [0, 2].map(|unit| moved.parameters(unit).unwrap()[0].value);
    assert_eq!(gains, [Some(2.), Some(0.)]);
    moved.close().unwrap();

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

/// Polls until `ready` returns something.
fn wait_for<T>(mut ready: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "the plug-in window did not answer"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_for_window(worker: &mut ChainWorker, unit: usize, open: bool) {
    wait_for(|| (worker.editor_is_open(unit).unwrap() == open).then_some(()));
}

#[test]
fn a_change_in_the_window_reaches_the_app_once_and_survives_reopening() {
    setup();
    let mut edited = worker(&[fresh(SIDECHAIN), fresh(GAIN)]);
    edited.open_editor(1).unwrap();
    wait_for_window(&mut edited, 1, true);
    let event = wait_for(|| edited.next_state_event().unwrap());
    assert_eq!(event.unit, 1);
    assert_eq!(event.state, gain_state(0.5, 0.));

    edited.close_editor(1).unwrap();
    assert!(!edited.editor_is_open(1).unwrap());
    edited.open_editor(1).unwrap();
    wait_for_window(&mut edited, 1, true);
    // Longer than the view and the host wait before they report a change.
    let start = Instant::now();
    wait_for(|| {
        assert!(edited.next_state_event().unwrap().is_none());
        (start.elapsed() > Duration::from_millis(600)).then_some(())
    });
    assert_eq!(edited.state(1).unwrap(), event.state);
    let input = signal(BLOCK);
    assert_eq!(process(&mut edited, &input).unwrap(), scaled(&input, 0.5));

    // Closing keeps a change that nobody has taken, and refuses to lose it.
    edited.set_state(1, &[]).unwrap();
    edited.close_editor(1).unwrap();
    edited.open_editor(1).unwrap();
    wait_for_window(&mut edited, 1, true);
    wait_for(|| (edited.parameters(1).unwrap()[0].value == Some(0.5)).then_some(()));
    assert!(edited.close().is_err());
    assert_eq!(
        edited.next_state_event().unwrap().unwrap().state,
        event.state
    );
    edited.close().unwrap();
}

#[test]
fn a_delay_changed_in_the_window_arrives_with_the_settings() {
    setup();
    let mut edited = worker(&[unit(GAIN, gain_state(0.25, 0.))]);
    edited.open_editor(0).unwrap();
    let event = wait_for(|| edited.next_state_event().unwrap());
    assert_eq!(event.state, gain_state(0.25, 480.));
    let frames = event.timing.latency_seconds * f64::from(RATE);
    assert_eq!(frames.round(), 480.);
    edited.close().unwrap();
}

#[test]
fn a_window_of_the_plugins_own_may_close_by_itself() {
    setup();
    let mut worker = worker(&[fresh(TONE)]);
    for _ in 0..2 {
        worker.open_editor(0).unwrap();
        wait_for_window(&mut worker, 0, true);
        wait_for_window(&mut worker, 0, false);
    }
    worker.close().unwrap();
}

#[test]
fn a_plugin_without_a_window_says_so_and_keeps_playing() {
    setup();
    let mut worker = worker(&[fresh(SIDECHAIN)]);
    worker.open_editor(0).unwrap();
    let error = wait_for(|| worker.editor_is_open(0).err());
    assert!(matches!(
        error,
        Error::Unit { unit: Some(0), detail } if detail == "has no window"
    ));
    let input = signal(BLOCK);
    assert_eq!(process(&mut worker, &input).unwrap(), input);
    worker.close().unwrap();
}

#[test]
fn playback_continues_while_a_window_opens_changes_and_closes() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let input = signal(RATE as usize * 4);
    let track = add_wav(&mut session, &folder.path().join("input.wav"), &input);
    let gain = PluginState::new(key(GAIN, "0.9.0"), "Gain", Arc::from([]));
    insert(&mut session, track, gain);
    let device = session.channel(track).unwrap().inserts()[0];
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    while output.pump() {}
    let mut block = [[0.; 2]; BLOCK];
    for _ in 0..4 {
        render(&mut output, &mut block);
    }

    engine
        .open_plugin_editor(device, session.revision())
        .unwrap();
    let mut events = Vec::new();
    let mut window = |engine: &mut AudioEngine, open: bool, count: usize| {
        wait_for(|| {
            render(&mut output, &mut block);
            assert!(block.iter().any(|frame| frame[0].abs() > 0.1));
            let status = engine.poll();
            assert_eq!(status.effects_error, None);
            events.extend(engine.drain_plugin_state_events());
            (status.effect_slots[0].editor_open == open && events.len() == count).then_some(status)
        })
    };
    window(&mut engine, true, 1);
    engine.close_plugin_editor(device).unwrap();
    let status = window(&mut engine, false, 1);
    assert_eq!(status.effect_slots[0].dropouts, 0);
    assert_eq!(events[0].device, device);
    assert_eq!(events[0].state, gain_state(0.5, 0.));
    assert_eq!(events[0].version.as_deref(), Some("1.2.3"));
}

/// Sets the state of `device`, as the app does for an edit made in its window.
fn set_state(session: &mut Session, device: DeviceId, state: Arc<[u8]>, own: ParameterValues) {
    let op = RoutingOp::State {
        channel: session.channels()[0].id(),
        device,
        state,
        own,
        version: None,
    };
    session
        .execute(Edit::Routing(RoutingEdit::new(session, op)))
        .unwrap();
}

/// Renders until the track has this level.
fn heard(engine: &mut AudioEngine, output: &mut ManualOutput, level: f32) {
    let mut block = [[0.; 2]; 128];
    wait_for(|| {
        render(output, &mut block);
        assert_eq!(engine.poll().effects_error, None);
        ((block[127][0] - level).abs() < 1e-5).then_some(())
    });
}

#[test]
fn undo_while_stopped_reaches_the_open_window() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let input = vec![[0.5; 2]; RATE as usize * 20];
    let track = add_wav(&mut session, &folder.path().join("input.wav"), &input);
    let gain = PluginState::new(key(GAIN, "1.2.3"), "Gain", gain_state(1.5, 0.));
    insert(&mut session, track, gain);
    let device = session.channel(track).unwrap().inserts()[0];
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(&session).unwrap();
    // First without an output, then in the graph that has played.
    for played in [false, true] {
        if played {
            engine.play().unwrap();
            heard(&mut engine, &mut output, 0.75);
            engine.stop();
        }
        // The plug-in stays loaded, so its window is open in every status from now on.
        let shown = |engine: &mut AudioEngine, output: &mut ManualOutput, gain: f64| {
            wait_for(|| {
                let list = engine.plugin_parameters(device).unwrap();
                let list = wait_for(|| {
                    while output.pump() {}
                    let slot = engine.poll().effect_slots[0].clone();
                    assert_eq!((slot.failure, slot.editor_open), (None, true));
                    list.try_recv().ok()
                });
                (list.unwrap()[0].value == Some(gain)).then_some(())
            });
        };
        engine
            .open_plugin_editor(device, session.revision())
            .unwrap();
        let event = wait_for(|| {
            while output.pump() {}
            engine.poll();
            engine.drain_plugin_state_events().pop()
        });
        set_state(&mut session, device, event.state, event.own);
        engine.sync_mix(&session, None).unwrap();
        for (edit, gain) in [(Edit::Undo, 1.5), (Edit::Redo, 0.5), (Edit::Undo, 1.5)] {
            session.execute(edit).unwrap();
            engine.sync_mix(&session, None).unwrap();
            shown(&mut engine, &mut output, gain);
        }
        engine.close_plugin_editor(device).unwrap();
        wait_for(|| {
            while output.pump() {}
            (!engine.poll().effect_slots[0].editor_open).then_some(())
        });
        let edits = engine.drain_plugin_state_events();
        assert!(edits.is_empty(), "Undo is not an edit of the plug-in");
    }
    engine.play().unwrap();
    heard(&mut engine, &mut output, 0.75);
}

#[test]
fn settings_a_loaded_plugin_cannot_take_load_it_again() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let input = vec![[0.5; 2]; RATE as usize * 20];
    let track = add_wav(&mut session, &folder.path().join("input.wav"), &input);
    let gain = PluginState::new(key(GAIN, "1.2.3"), "Gain", gain_state(1.5, 480.));
    insert(&mut session, track, gain);
    let device = session.channel(track).unwrap().inserts()[0];
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    // The block that `render` uses, so that loading again keeps the rest of the delay.
    let mut selected = engine.poll().selected.unwrap();
    selected.buffer = BufferChoice::Fixed(128);
    engine.select_output(selected).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    heard(&mut engine, &mut output, 0.75);
    let delayed = engine.poll().effects_latency_frames;
    engine.stop();

    // Another delay changes what the rest of the song has to wait for.
    set_state(&mut session, device, gain_state(0.5, 0.), Arc::default());
    engine.sync_mix(&session, None).unwrap();
    wait_for(|| {
        while output.pump() {}
        let status = engine.poll();
        (status.effects_latency_frames + 480 == delayed
            && status.effect_slots[0].state == EffectSlotState::Prepared)
            .then_some(())
    });
    engine.play().unwrap();
    heard(&mut engine, &mut output, 0.25);
    engine.stop();

    set_state(&mut session, device, Arc::from([1, 2]), Arc::default());
    engine.sync_mix(&session, None).unwrap();
    let failed = wait_for(|| {
        while output.pump() {}
        let slot = engine.poll().effect_slots[0].clone();
        slot.failure.is_some().then_some(slot)
    });
    let reason = failed.reason.unwrap();
    assert!(
        reason.contains("couldn’t restore its saved settings"),
        "{reason}"
    );
    session.execute(Edit::Undo).unwrap();
    engine.sync_mix(&session, None).unwrap();
    engine.play().unwrap();
    heard(&mut engine, &mut output, 0.25);
}

/// An edit that adds or removes a plug-in replaces all of them, and nothing else would load them.
#[test]
fn undo_of_an_insert_while_stopped_loads_the_others_again() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let input = vec![[0.5; 2]; RATE as usize * 20];
    let track = add_wav(&mut session, &folder.path().join("input.wav"), &input);
    let gain = |gain| PluginState::new(key(GAIN, "1.2.3"), "Gain", gain_state(gain, 0.));
    insert(&mut session, track, gain(1.5));
    let device = session.channel(track).unwrap().inserts()[0];
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(&session).unwrap();
    engine
        .open_plugin_editor(device, session.revision())
        .unwrap();
    let mut ready = |engine: &mut AudioEngine, slots: usize, open: bool| {
        wait_for(|| {
            while output.pump() {}
            let status = engine.poll();
            assert_eq!(status.effects_error, None);
            let slots_ready = status
                .effect_slots
                .iter()
                .all(|slot| slot.state == EffectSlotState::Prepared);
            let first = &status.effect_slots[0];
            (slots_ready && status.effect_slots.len() == slots && first.editor_open == open)
                .then_some(())
        });
    };
    ready(&mut engine, 1, true);
    insert(&mut session, track, gain(0.5));
    engine.apply_arrangement(&session, None).unwrap();
    ready(&mut engine, 2, false);
    session.execute(Edit::Undo).unwrap();
    engine.apply_arrangement(&session, None).unwrap();
    ready(&mut engine, 1, false);
    engine.play().unwrap();
    heard(&mut engine, &mut output, 0.75);
}

/// Uses the engine's own threads, but never starts the output.
#[cfg(target_os = "macos")]
#[test]
fn a_clip_edit_keeps_the_plugin_that_is_still_loading() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let input = vec![[0.5; 2]; RATE as usize * 4];
    let track = add_wav(&mut session, &folder.path().join("input.wav"), &input);
    let gain = PluginState::new(key(GAIN, "1.2.3"), "Gain", gain_state(1.5, 0.));
    insert(&mut session, track, gain);
    let device = session.channel(track).unwrap().inserts()[0];
    let mut engine = AudioEngine::new().unwrap();
    engine.set_project(&session).unwrap();
    let wait = |engine: &mut AudioEngine, state: EffectSlotState| {
        wait_for(|| {
            let status = engine.poll();
            assert_eq!(status.effects_error, None);
            let slot = status
                .effect_slots
                .iter()
                .find(|slot| slot.device == device)?;
            (slot.state == state).then_some(())
        });
    };
    wait_for(|| engine.poll().selected);
    let list = engine.plugin_parameters(device).unwrap();
    wait_for(|| {
        engine.poll();
        list.try_recv().ok()
    })
    .unwrap();
    wait(&mut engine, EffectSlotState::Prepared);

    let trim = PluginState::new(key(GAIN, "1.2.3"), "Trim", Arc::from([]));
    insert(&mut session, track, trim);
    engine.apply_arrangement(&session, None).unwrap();
    wait(&mut engine, EffectSlotState::Preparing);
    let fade = Operation::SetFades {
        clip: session.clips()[0].id(),
        fade_in: Time::ZERO,
        fade_out: session.tempo().time_at(1.).unwrap(),
    };
    session
        .execute(Edit::EditClips(ClipEdit::new(&session, fade)))
        .unwrap();
    engine.apply_clip_edit(&session, None).unwrap();
    wait(&mut engine, EffectSlotState::Prepared);
    engine.join().unwrap();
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
                    None,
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

/// A transport anchored at the block that `sequence` numbers, with the song at `timeline_frame`.
fn transport(
    sequence: u64,
    timeline_frame: u64,
    tempo_bpm: f64,
    beat: f64,
    (bar_start_beat, bar_number, numerator): (f64, u64, u32),
) -> Transport {
    Transport {
        anchor_frame: sequence * BLOCK as u64,
        timeline_frame,
        tempo_bpm,
        beat,
        bar_start_beat,
        bar_number,
        next_beat_frames: (f64::from(RATE) * 60. / tempo_bpm) as u32,
        numerator,
        denominator: 4,
        moving: true,
        recording: false,
        cycle: None,
        cycle_frames: None,
        changed: true,
    }
}

/// Processes one block and checks what the clock was told about it.
fn assert_heard(worker: &mut ChainWorker, sequence: u64, expected: [f64; 12]) {
    let input = [[0.; 2]; BLOCK];
    let mut output = [[f32::NAN; 2]; BLOCK];
    worker
        .process(
            1,
            sequence,
            sequence * BLOCK as u64,
            input.as_flattened(),
            None,
            output.as_flattened_mut(),
        )
        .unwrap();
    for (field, (heard, expected)) in output.iter().zip(expected).enumerate() {
        assert!(
            (f64::from(heard[0]) - expected).abs() < 1e-4,
            "block {sequence}, value {field}: {} instead of {expected}",
            heard[0]
        );
    }
}

#[test]
fn tempo_map_transport_reaches_a_clap_plugin_in_its_process() {
    setup();
    let mut worker = worker(&[fresh(CLOCK)]);
    let tell = |worker: &mut ChainWorker, context| worker.set_transport(Some(context)).unwrap();
    // 120 BPM in 4/4 up to bar 3 at sample 192000, then 60 BPM in 3/4.
    let before = 8. - 256. / 24_000.;
    tell(&mut worker, transport(0, 191_744, 120., before, (4., 1, 4)));
    assert_heard(
        &mut worker,
        0,
        [191_744., before, 4., 120., 4., 4., 0., 0., 1., 1., 0., 0.],
    );

    // A seek to five seconds.
    tell(&mut worker, transport(1, 240_000, 60., 9., (8., 2, 3)));
    assert_heard(
        &mut worker,
        1,
        [240_000., 9., 8., 60., 3., 4., 0., 0., 1., 2., 0., 0.],
    );

    // The position and the bar advance from the anchor without being told again.
    let near = 11. - 128. / 48_000.;
    tell(&mut worker, transport(2, 335_872, 60., near, (8., 2, 3)));
    assert_heard(
        &mut worker,
        2,
        [335_872., near, 8., 60., 3., 4., 0., 0., 1., 2., 0., 0.],
    );
    let past = 11. + 128. / 48_000.;
    assert_heard(
        &mut worker,
        3,
        [336_128., past, 11., 60., 3., 4., 0., 0., 1., 3., 0., 0.],
    );

    // Back at the loop start. The loop ends nine quarters and 240000 samples in, which the
    // tempo at this point alone would not give.
    let mut looped = transport(4, 0, 120., 0., (0., 0, 4));
    looped.recording = true;
    looped.cycle = Some((0., 9.));
    looped.cycle_frames = Some((0, 240_000));
    tell(&mut worker, looped);
    assert_heard(
        &mut worker,
        4,
        [0., 0., 0., 120., 4., 4., 0., 9., 7., 0., 0., 240_000.],
    );

    // Halfway down a ramp from 120 to 60 BPM, stopped: the sample is not the beat at 90 BPM.
    let mut stopped = transport(5, 55_235, 90., 2., (0., 0, 4));
    stopped.moving = false;
    tell(&mut worker, stopped);
    for sequence in [5, 6] {
        assert_heard(
            &mut worker,
            sequence,
            [55_235., 2., 0., 90., 4., 4., 0., 0., 0., 0., 0., 0.],
        );
    }
    worker.close().unwrap();
}

#[test]
fn live_editor_returns_what_the_window_changed_under_the_installed_version() {
    setup();
    let saved = PluginState::new(key(GAIN, "0.9.0"), "Gain", gain_state(0.25, 0.));
    let mut editor = LiveEditor::open(&saved, config(false)).unwrap();
    let opened = wait_for(|| editor.poll());
    assert!(matches!(opened, EditorEvent::Opened), "{opened:?}");
    // Longer than the view and the host wait before they report a change.
    let start = Instant::now();
    wait_for(|| (start.elapsed() > Duration::from_millis(600)).then_some(()));
    editor.finish();
    let EditorEvent::Finished {
        unit,
        latency_seconds,
    } = wait_for(|| editor.poll())
    else {
        panic!("the window did not finish")
    };
    assert_eq!(unit.key(), &key(GAIN, "1.2.3"));
    assert_eq!(*unit.state(), gain_state(0.25, 480.));
    assert_eq!((latency_seconds * f64::from(RATE)).round(), 480.);
    assert!(editor.poll().is_none());
}

#[test]
fn live_editor_fails_without_the_plugin() {
    setup();
    let saved = PluginState::new(key("org.foil.fixture.absent", "1"), "Absent", Arc::from([]));
    let mut editor = LiveEditor::open(&saved, config(false)).unwrap();
    let event = wait_for(|| editor.poll());
    assert!(matches!(event, EditorEvent::Failed(_)), "{event:?}");
}

fn half_gain(latency: f64) -> PluginState {
    PluginState::new(key(GAIN, "1.2.3"), "Gain", gain_state(0.5, latency))
}

#[test]
fn live_external_inserts_run_in_series_and_talk_bypasses_them() {
    setup();
    let song = live_rig::song(vec![half_gain(0.), half_gain(0.)]);
    let inserts: Vec<_> = song.preset().inserts().iter().map(|slot| slot.id).collect();
    let mut rig = live_rig::Rig::new(&song);
    let through = rig.level(200);
    let status = rig.status();
    assert!(!status.vocal_failed);
    let slots: Vec<_> = status.slots.iter().map(|(id, _)| *id).collect();
    assert_eq!(slots, inserts);
    assert!(status.slots.iter().all(|(_, slot)| slot.dropouts == 0));

    rig.handle.set_talk(true);
    let talk = rig.level(100);
    assert!(talk > 0.1, "{talk}");
    assert!((through - talk * 0.25).abs() < 1e-3, "{through} / {talk}");

    // A bypassed insert leaves the chain at once, without preparing it again.
    rig.handle.set_talk(false);
    let preset = song.preset();
    let scene = preset.scene(preset.initial_scene()).unwrap();
    let mut mix = LiveMix::scene(1, preset, scene);
    mix.bypass = 1;
    rig.submit(LiveCommand::Mix(mix));
    let bypassed = rig.level(200);
    assert!((bypassed - talk * 0.5).abs() < 1e-3, "{bypassed} / {talk}");
}

/// What the soundcheck calls the voice is what leaves the rack, not what enters the microphone.
#[test]
fn live_voice_peak_is_silent_behind_a_muting_insert() {
    setup();
    let muting = PluginState::new(key(GAIN, "1.2.3"), "Gain", gain_state(0., 0.));
    let song = live_rig::song(vec![muting]);
    let mut rig = live_rig::Rig::new(&song);
    rig.level(live_rig::SECOND);
    rig.assert_holds(live_rig::SECOND, 0.);
    rig.assert_healthy(&song);
    let status = rig.status();
    assert!(status.mic_peak > 0., "{}", status.mic_peak);
    assert_eq!(status.voice_peak, 0.);

    let preset = song.preset();
    let scene = preset.scene(preset.initial_scene()).unwrap();
    let mut mix = LiveMix::scene(1, preset, scene);
    mix.bypass = 1;
    rig.submit(LiveCommand::Mix(mix));
    rig.level(live_rig::SECOND);
    assert!(rig.status().voice_peak > 0.);
}

#[test]
fn live_results_for_an_earlier_cue_are_dropped() {
    setup();
    let song = live_rig::song(vec![half_gain(0.)]);
    let mut rig = live_rig::Rig::new(&song);
    rig.cue(&song, 2, true);
    rig.level(20);
    let voice = rig.level(100);
    rig.attach(&song, 1, 0.5);
    rig.submit(LiveCommand::Play);
    let after = rig.level(100);
    let status = rig.status();
    assert_eq!(status.generation, 2);
    assert_eq!(status.state, LivePlayback::Empty);
    assert!((after - voice).abs() < 1e-3, "{after} / {voice}");
}

#[test]
fn live_set_keeps_each_slot_settings_of_the_same_plugin() {
    setup();
    let folder = tempfile::tempdir().unwrap();
    let song = live_rig::song(vec![half_gain(0.), {
        PluginState::new(key(GAIN, "1.2.3"), "Gain", gain_state(1., 0.))
    }]);
    let mut set = LiveSet::new("Set").unwrap();
    let mut file = LiveFile::create(&folder.path().join("Set"), &set).unwrap();
    set.execute(LiveChange::Add(vec![song.clone()])).unwrap();
    file.save(&set).unwrap();
    let path = file.path().to_owned();
    drop(file);

    let (_file, reopened) = LiveFile::open(&path).unwrap();
    let saved = &reopened.songs()[0];
    assert_eq!(saved.preset().inserts(), song.preset().inserts());
    let mut rig = live_rig::Rig::new(saved);
    let through = rig.level(200);
    rig.handle.set_talk(true);
    let talk = rig.level(100);
    assert!((through - talk * 0.5).abs() < 1e-3, "{through} / {talk}");
}

#[test]
fn live_rack_over_the_latency_budget_names_each_slot_and_is_refused() {
    setup();
    let song = live_rig::song(vec![half_gain(480.), half_gain(480.)]);
    let prepared = PreparedSong::prepare(
        &song,
        1,
        live_rig::RATE,
        live_rig::QUANTUM,
        true,
        &[],
        &plugin::Cancellation::default(),
    );
    let Err(LiveAudioError::Vocal(VocalError::Budget { slots, .. })) = prepared else {
        panic!("a rack beyond 30 ms was prepared")
    };
    let inserts: Vec<_> = song.preset().inserts().iter().map(|slot| slot.id).collect();
    assert_eq!(slots.iter().map(|(id, _)| *id).collect::<Vec<_>>(), inserts);
    assert!(slots.iter().all(|&(_, frames)| frames >= 480));
}

#[test]
fn live_five_clap_inserts_play_in_series_within_the_budget() {
    setup();
    let gains = [0.9_f32, 0.8, 0.7, 0.6, 0.5];
    let inserts = gains.map(|gain| {
        let state = gain_state(gain.into(), 0.);
        PluginState::new(key(GAIN, "1.2.3"), "Gain", state)
    });
    live_rig::check_series(inserts.into(), gains.map(|gain| (gain, 0.)));
}

/// Five hosts take 1,280 frames in blocks of 128 and the limiter 107, which leaves 53 of the
/// 1,440 in 30 ms for what all the plug-ins report together.
#[test]
fn live_five_inserts_fit_30_ms_with_53_reported_frames_at_48_khz_and_not_at_44_1_khz() {
    setup();
    let prepare = |latency: [f64; 5], rate_hz| {
        let inserts = latency
            .map(|latency| PluginState::new(key(GAIN, "1.2.3"), "Gain", gain_state(1., latency)));
        PreparedSong::prepare(
            &live_rig::song(inserts.into()),
            1,
            rate_hz,
            live_rig::QUANTUM,
            true,
            &[],
            &plugin::Cancellation::default(),
        )
    };
    let within = prepare([11., 11., 11., 11., 9.], 48_000).unwrap();
    assert_eq!(within.latency_frames(), 1_333);
    assert!(matches!(
        prepare([11., 11., 11., 11., 10.], 48_000),
        Err(LiveAudioError::Vocal(VocalError::Budget {
            frames: 1_441,
            limit: 1_440,
            ..
        }))
    ));
    // At 44.1 kHz the limiter takes 99 frames and 30 ms is 1,323, so five hosts never fit.
    assert!(matches!(
        prepare([0.; 5], 44_100),
        Err(LiveAudioError::Vocal(VocalError::Budget {
            frames: 1_379,
            limit: 1_323,
            ..
        }))
    ));
}
