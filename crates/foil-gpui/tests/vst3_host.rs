//! VST3 hosting through the real app binary and the plug-ins in `vst3_fixture`.

use std::{
    f32::consts::TAU,
    path::Path,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use foil_audio::{
    EffectFailureKind, MidiMessage,
    live::{
        EditorEvent, LiveAudioError, LiveCommand, LiveEditor, LiveMix, LivePlayback,
        pitch_parameters,
    },
    plugin::{
        self, Cancellation, ChainConfig, ChainWorker, Error, InstrumentEvent, ParameterEvent,
        PluginKind, ScanMode, Transport, UnitSpec,
    },
};
use foil_project::{
    session::routing::{PluginKey, PluginState},
    time::Time,
};

#[path = "clap_fixture/bundle.rs"]
mod bundle;
use bundle::install;
#[path = "clap_fixture/live_rig.rs"]
mod live_rig;

const RATE: u32 = 48_000;
const BLOCK: usize = 256;
const GAIN: &str = "464F494C464958545552450000000001";
const TONE: &str = "464F494C464958545552450000000003";
const CRASH: &str = "464F494C464958545552450000000004";
const KEY: &str = "464F494C464958545552450000000005";
const MONO_KEY: &str = "464F494C464958545552450000000006";
const VALUE: u64 = 1;
const LATENCY: u64 = 2;
const TRIM: u64 = 3;
const MODE: u64 = 4;
const THEME: u64 = 5;
const PEAK: u64 = 6;
const SELECT: u64 = 8;
const CLOCK: &str = "464F494C464958545552450000000007";
/// The mode in which the fixture gain adds a tenth of full scale to its input.
const BIAS: f64 = 9.;

/// Every test shares the search folders, which belong to the process.
fn setup() {
    static READY: OnceLock<()> = OnceLock::new();
    READY.get_or_init(|| {
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("vst3-host");
        if folder.exists() {
            std::fs::remove_dir_all(&folder).unwrap();
        }
        std::fs::create_dir_all(&folder).unwrap();
        install(&folder, "Fixture", "clap");
        install(&folder, "Fixture", "vst3");
        plugin::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
        plugin::set_test_search_paths(vec![folder]);
    });
}

fn key(class: &str, instrument: bool) -> PluginKey {
    PluginKey::Vst3 {
        class: class.parse().unwrap(),
        version: "1.2.3".into(),
        instrument,
    }
}

fn unit(class: &str, state: Arc<[u8]>) -> UnitSpec {
    UnitSpec::new(key(class, class == TONE), state)
}

fn fresh(class: &str) -> UnitSpec {
    unit(class, Arc::from([]))
}

fn config(offline: bool) -> ChainConfig {
    ChainConfig::new(RATE, BLOCK as u32, offline)
}

fn worker(units: &[UnitSpec]) -> ChainWorker {
    ChainWorker::prepare(units, config(false)).unwrap()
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

fn scaled(signal: &[[f32; 2]], gain: f32) -> Vec<[f32; 2]> {
    signal.iter().map(|frame| frame.map(|x| x * gain)).collect()
}

fn silent(samples: &[[f32; 2]]) -> bool {
    samples.iter().all(|frame| *frame == [0.; 2])
}

/// The gain on each frame of a block with these values.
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

fn value(worker: &mut ChainWorker, unit: usize, address: u64) -> Option<f64> {
    let parameters = worker.parameters(unit).unwrap();
    parameters
        .iter()
        .find(|parameter| parameter.address == address)?
        .value
}

/// Why the next block fails.
fn refusal(worker: &mut ChainWorker) -> String {
    match process(worker, &signal(BLOCK)) {
        Err(Error::Unit {
            unit: Some(0),
            detail,
        }) => detail,
        other => panic!("{other:?}"),
    }
}

#[test]
fn both_halves_of_an_effect_get_their_settings_back() {
    setup();
    let mut changed = worker(&[fresh(GAIN)]);
    changed.set_parameter(0, VALUE, 0.25).unwrap();
    changed.set_parameter(0, THEME, 0.75).unwrap();
    let state = changed.state(0).unwrap();
    changed.close().unwrap();

    let input = signal(BLOCK * 3);
    let mut restored = worker(&[unit(GAIN, state.clone())]);
    assert_eq!(process(&mut restored, &input).unwrap(), scaled(&input, 0.5));
    assert_eq!(restored.state(0).unwrap(), state);
    let shown = [VALUE, THEME].map(|address| value(&mut restored, 0, address));
    assert_eq!(shown, [Some(0.25), Some(0.75)]);
    // An empty state means the settings a new plug-in starts with.
    restored.set_state(0, &[]).unwrap();
    restored.reset(1).unwrap();
    assert_eq!(process(&mut restored, &input).unwrap(), input);
    let shown = [VALUE, THEME].map(|address| value(&mut restored, 0, address));
    assert_eq!(shown, [Some(0.5), Some(0.)]);
    restored.close().unwrap();

    for damaged in [&state[..state.len() - 1], b"FV3\x01\0\0\0"] {
        let refused = ChainWorker::prepare(&[unit(GAIN, damaged.into())], config(false));
        let Err(Error::Unit { detail, .. }) = refused else {
            panic!("damaged settings were accepted")
        };
        assert_eq!(detail, "couldn’t restore its saved settings");
    }
}

#[test]
fn parameters_are_listed_and_refuse_values_outside_their_range() {
    setup();
    let mut worker = worker(&[fresh(GAIN)]);
    let parameters = worker.parameters(0).unwrap();
    let [gain, latency, trim, _, _, peak, linked, select] = parameters.as_slice() else {
        panic!("{parameters:?}")
    };
    assert_eq!((gain.address, gain.name.as_str()), (VALUE, "gain"));
    assert_eq!((gain.minimum, gain.maximum), (0., 1.));
    assert_eq!((gain.step, gain.value), (None, Some(0.5)));
    assert_eq!((latency.step, latency.maximum), (Some(1.), 4096.));
    assert_eq!(
        (gain.group.as_str(), trim.group.as_str()),
        ("", "Output/Level")
    );
    assert_eq!((gain.automatable, latency.automatable), (true, false));
    assert_eq!((peak.writable, peak.automatable), (false, false));
    assert_eq!(linked.value, Some(1.), "the two halves can talk");
    assert_eq!(
        (select.minimum, select.maximum, select.step, select.value),
        (0., 4., Some(1.), Some(0.))
    );

    assert_eq!(worker.set_parameter(0, VALUE, 0.75).unwrap(), 0.75);
    for (address, value) in [(VALUE, 1.5), (MODE, 0.5), (PEAK, 0.5), (99, 1.)] {
        assert!(matches!(
            worker.set_parameter(0, address, value),
            Err(Error::Unit { unit: Some(0), .. })
        ));
    }
    process(&mut worker, &[[0.5; 2]; BLOCK]).unwrap();
    assert_eq!(value(&mut worker, 0, PEAK), Some(0.5), "a display follows");
    worker.close().unwrap();
}

#[test]
fn an_instrument_that_is_one_object_plays_notes_and_controllers() {
    setup();
    let note = |offset, status, data1, data2| {
        let message = MidiMessage::from_bytes(&[status, data1, data2]).unwrap();
        InstrumentEvent::new(offset, message)
    };
    let play = |worker: &mut ChainWorker, generation, sequence, events: &[_]| {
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
    };
    let mut worker = worker(&[fresh(TONE)]);
    // The other parameter only stands in for a controller.
    let names: Vec<_> = worker
        .parameters(0)
        .unwrap()
        .into_iter()
        .map(|parameter| parameter.name)
        .collect();
    assert_eq!(names, ["volume"]);

    assert!(silent(&play(&mut worker, 1, 0, &[])));
    let onset = play(&mut worker, 1, 1, &[note(100, 0x90, 69, 100)]);
    assert!(silent(&onset[..100]));
    assert_eq!(onset[100], [0.25; 2]);
    // The second controller has no parameter, which must not disturb the first.
    let events = [note(50, 0xb0, 7, 0), note(50, 0xb0, 74, 9)];
    let faded = play(&mut worker, 1, 2, &events);
    assert!(!silent(&faded[..50]) && silent(&faded[50..]));
    assert_eq!(
        value(&mut worker, 0, VALUE),
        Some(0.),
        "its control follows"
    );
    play(&mut worker, 1, 3, &[note(0, 0xb0, 7, 127)]);
    let released = play(&mut worker, 1, 4, &[note(7, 0x80, 69, 0)]);
    assert!(!silent(&released[..7]) && silent(&released[7..]));

    // The instrument itself does not stop, so the host has to end the note.
    play(&mut worker, 1, 5, &[note(0, 0x90, 60, 100)]);
    worker.reset(2).unwrap();
    assert!(silent(&play(&mut worker, 2, 6, &[])));
    worker.close().unwrap();
}

#[test]
fn a_plugin_is_found_by_its_class_and_used_for_what_it_is() {
    setup();
    let info = plugin::probe(&fresh(GAIN), config(true)).unwrap();
    assert_eq!(info.version.as_deref(), Some("1.2.3"));
    assert_eq!((info.tail_seconds * f64::from(RATE)).round(), 480.);
    // The controls of the gain are a class too, but not a plug-in.
    for id in [
        "464F494C464958545552450000000002",
        "464F494C464958545552450000000009",
    ] {
        let missing = plugin::probe(&fresh(id), config(false));
        assert!(matches!(missing, Err(Error::Missing(name)) if name == id));
    }
    for (class, instrument, reason) in [
        (GAIN, true, "can’t receive notes"),
        (TONE, false, "needs stereo input and output"),
    ] {
        let spec = UnitSpec::new(key(class, instrument), Arc::from([]));
        let Err(Error::Unit { detail, .. }) = plugin::probe(&spec, config(false)) else {
            panic!("{class} was accepted")
        };
        assert_eq!(detail, reason);
    }
}

#[test]
fn plugins_are_listed_by_what_they_are() {
    setup();
    let list = |kind| -> Vec<_> {
        plugin::catalogue(kind, ScanMode::Changed, &Cancellation::default())
            .unwrap()
            .plugins
            .into_iter()
            .filter(|info| matches!(info.key, PluginKey::Vst3 { .. }))
            .map(|info| (info.key, info.name, info.maker, info.stereo))
            .collect()
    };
    let row = |class, name: &str, stereo| {
        let maker = "Foil Fixtures".into();
        (key(class, class == TONE), name.into(), maker, stereo)
    };
    assert_eq!(
        list(PluginKind::Effect),
        [
            row(GAIN, "Fixture Gain", true),
            row(CRASH, "Fixture Crash", false),
            row(KEY, "Fixture Key", true),
            row(MONO_KEY, "Fixture Mono Key", true),
            row(CLOCK, "Fixture Clock", true)
        ]
    );
    assert_eq!(
        list(PluginKind::Instrument),
        [row(TONE, "Fixture Tone", false)]
    );
    assert!(plugin::supported(&key(GAIN, false)));
}

#[test]
fn a_sidechain_feeds_the_second_bus() {
    setup();
    let mut keyed = worker(&[fresh(KEY).keyed()]);
    let input = signal(BLOCK * 4);
    let side = vec![[0.125, -0.25]; input.len()];
    let summed: Vec<_> = input
        .iter()
        .map(|[left, right]| [left + 0.125, right - 0.25])
        .collect();
    assert_eq!(process_keyed(&mut keyed, &input, Some(&side)), summed);
    keyed.reset(1).unwrap();
    // The last block's sidechain must not linger.
    assert_eq!(process_keyed(&mut keyed, &input, None), input);
    keyed.close().unwrap();
    // A song can be keyed later, so the input shows before anything connects to it.
    assert!(plugin::probe(&fresh(KEY), config(false)).unwrap().sidechain);
}

#[test]
fn a_mono_sidechain_bus_hears_the_average() {
    setup();
    let mut keyed = worker(&[fresh(MONO_KEY).keyed()]);
    let input = signal(BLOCK * 2);
    let side = vec![[0.5, 0.25]; input.len()];
    let summed: Vec<_> = input
        .iter()
        .map(|frame| frame.map(|sample| sample + 0.375))
        .collect();
    assert_eq!(process_keyed(&mut keyed, &input, Some(&side)), summed);
    keyed.close().unwrap();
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
}

#[test]
fn a_delay_change_restarts_the_plugin_and_stops_the_old_chain() {
    setup();
    let mut changed = worker(&[fresh(GAIN)]);
    let input = signal(BLOCK * 4);
    process(&mut changed, &input[..BLOCK]).unwrap();
    assert_eq!(changed.set_parameter(0, LATENCY, 480.).unwrap(), 480.);
    let mut output = [0.; BLOCK * 2];
    let failed = changed.process(
        1,
        1,
        BLOCK as u64,
        input[..BLOCK].as_flattened(),
        None,
        &mut output,
    );
    let Err(Error::Unit { detail, .. }) = failed else {
        panic!("a chain kept its old compensation: {failed:?}")
    };
    assert_eq!(detail, "changed its delay. Retry the device.");
    let state = changed.state(0).unwrap();

    let mut prepared = worker(&[unit(GAIN, state.clone())]);
    let latency = prepared.units()[0].latency_seconds * f64::from(RATE);
    assert_eq!(latency.round(), 480.);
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
fn a_driven_value_changes_on_its_frame_and_gives_the_parameter_back() {
    setup();
    let mut worker = worker(&[fresh(GAIN)]);
    worker.set_parameter(0, VALUE, 0.75).unwrap();
    let refused = worker.drive(0, &[VALUE, LATENCY, 99]).unwrap();
    assert_eq!(refused, [LATENCY, 99], "only what may change while playing");
    let values = [(100, VALUE, 0.25), (101, VALUE, 9.), (101, VALUE, 1.)];
    let first = driven(&mut worker, 0, &values);
    assert!(first[..100].iter().all(|&sample| sample == 1.5));
    assert_eq!((first[100], first[101]), (0.5, 2.));
    assert_eq!(
        value(&mut worker, 0, VALUE),
        Some(1.),
        "its control follows"
    );

    assert!(worker.drive(0, &[TRIM]).unwrap().is_empty());
    let released = driven(&mut worker, 1, &[(0, VALUE, 0.1), (8, TRIM, 0.25)]);
    assert_eq!((released[0], released[8]), (1.5, 0.75));
    worker.drive(0, &[]).unwrap();
    assert_eq!(driven(&mut worker, 2, &[])[0], 1.5);
    assert_eq!(value(&mut worker, 0, VALUE), Some(0.75));
    worker.close().unwrap();
}

#[test]
fn driven_values_reach_stepped_and_continuous_vst3_parameters() {
    setup();
    let own = Arc::from([(VALUE, 0.25), (SELECT, 1.)]);
    let saved = PluginState::new(key(GAIN, false), "Gain", Arc::from([])).with_own(own);
    let spec = UnitSpec::from(&saved).driven(Arc::from([VALUE, SELECT]));
    let mut worker = worker(&[spec]);
    assert!(worker.units()[0].missing.is_empty());

    // Every step has its own value, the ends included.
    for (sequence, step) in (0..).zip([3., 0., 4., 2.]) {
        let pcm = driven(
            &mut worker,
            sequence,
            &[(0, VALUE, 0.75), (0, SELECT, step)],
        );
        assert_eq!(pcm[0], 1.5);
        assert_eq!(value(&mut worker, 0, SELECT), Some(step));
        assert_eq!(value(&mut worker, 0, VALUE), Some(0.75));
    }
    worker.drive(0, &[]).unwrap();
    assert_eq!(driven(&mut worker, 4, &[])[0], 0.5);
    assert_eq!(value(&mut worker, 0, SELECT), Some(1.));
    worker.close().unwrap();
}

#[test]
fn live_pitch_parameters_are_the_automatable_ones_with_their_saved_values() {
    setup();
    let own = Arc::from([(VALUE, 0.25), (SELECT, 3.)]);
    let saved = PluginState::new(key(GAIN, false), "Gain", Arc::from([])).with_own(own);
    let cancel = Cancellation::default();
    let parameters = pitch_parameters(&saved, config(false), &cancel).unwrap();
    // Latency, mode, theme, peak and linked cannot be automated or written.
    let offered: Vec<_> = parameters
        .iter()
        .map(|parameter| {
            (
                parameter.address,
                parameter.minimum,
                parameter.maximum,
                parameter.step,
                parameter.value,
            )
        })
        .collect();
    assert_eq!(
        offered,
        [
            (VALUE, 0., 1., None, Some(0.25)),
            (TRIM, 0., 1., None, Some(0.5)),
            (SELECT, 0., 4., Some(1.), Some(3.)),
        ]
    );

    cancel.cancel();
    assert!(matches!(
        pitch_parameters(&saved, config(false), &cancel),
        Err(LiveAudioError::Cancelled)
    ));
}

#[test]
fn a_value_kept_beside_the_settings_counts_from_the_first_frame() {
    setup();
    let mut moved = worker(&[fresh(GAIN)]);
    moved.drive(0, &[VALUE]).unwrap();
    driven(&mut moved, 0, &[(0, VALUE, 1.)]);
    let state = moved.state(0).unwrap();
    moved.close().unwrap();

    let own = Arc::from([(VALUE, 0.25)]);
    let saved = PluginState::new(key(GAIN, false), "Gain", state).with_own(own);
    let mut plain = worker(&[UnitSpec::from(&saved)]);
    assert_eq!(value(&mut plain, 0, VALUE), Some(0.25));
    assert_eq!(driven(&mut plain, 0, &[])[0], 0.5);
    plain.close().unwrap();

    let spec = UnitSpec::from(&saved).driven(Arc::from([VALUE]));
    let mut prepared = worker(&[spec]);
    let first = driven(&mut prepared, 0, &[(4, VALUE, 1.)]);
    assert_eq!((first[0], first[4]), (0.5, 2.));
    prepared.drive(0, &[]).unwrap();
    assert_eq!(driven(&mut prepared, 1, &[])[0], 0.5);
    prepared.close().unwrap();
}

#[test]
fn controls_that_lag_behind_restored_settings_do_not_change_them() {
    setup();
    let mut changed = worker(&[fresh(GAIN)]);
    changed.set_parameter(0, TRIM, 0.25).unwrap();
    let state = changed.state(0).unwrap();
    changed.close().unwrap();

    let mut prepared = worker(&[unit(GAIN, state.clone()).driven(Arc::from([TRIM]))]);
    assert_eq!(driven(&mut prepared, 0, &[(0, TRIM, 1.)])[0], 2.);
    prepared.drive(0, &[]).unwrap();
    assert_eq!(driven(&mut prepared, 1, &[])[0], 0.5);

    prepared.set_state(0, &[]).unwrap();
    prepared.drive(0, &[TRIM]).unwrap();
    driven(&mut prepared, 2, &[(0, TRIM, 1.)]);
    prepared.set_state(0, &state).unwrap();
    prepared.drive(0, &[]).unwrap();
    assert_eq!(driven(&mut prepared, 3, &[])[0], 0.5);
    prepared.close().unwrap();
}

#[test]
fn a_plugin_that_fails_stops_only_its_own_chain() {
    setup();
    let crashed = ChainWorker::prepare(&[fresh(CRASH)], config(false));
    assert!(matches!(crashed, Err(Error::Crash(_))));

    let mut kept = worker(&[fresh(GAIN)]);
    for (mode, reason) in [
        (1., "returned invalid audio"),
        (2., "couldn’t process audio"),
        (4., "has to be loaded again. Retry the device."),
    ] {
        let mut failing = worker(&[fresh(GAIN)]);
        failing.set_parameter(0, MODE, mode).unwrap();
        assert_eq!(refusal(&mut failing), reason);
    }
    let mut crashing = worker(&[fresh(GAIN)]);
    crashing.set_parameter(0, MODE, 3.).unwrap();
    let crashed = process(&mut crashing, &signal(BLOCK));
    assert!(matches!(crashed, Err(Error::Crash(_))), "{crashed:?}");
    // It says that its connections changed, but they are the same as before.
    kept.set_parameter(0, MODE, 5.).unwrap();
    let input = signal(BLOCK);
    assert_eq!(process(&mut kept, &input).unwrap(), input);
    kept.close().unwrap();
}

/// Polls until `ready` returns something.
fn wait_for<T>(mut ready: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(Instant::now() < deadline, "the plug-in did not answer");
        std::thread::park_timeout(Duration::from_millis(5));
    }
}

#[test]
fn a_change_in_the_window_is_heard_and_saved_once() {
    setup();
    let mut edited = worker(&[fresh(GAIN)]);
    edited.open_editor(0).unwrap();
    let event = wait_for(|| edited.next_state_event().unwrap());
    // The host passed the gain on without any audio, and told the view the size it asked for.
    let shown = [VALUE, THEME].map(|address| value(&mut edited, 0, address));
    assert_eq!(shown, [Some(0.25), Some(0.5)]);
    let input = signal(BLOCK);
    assert_eq!(process(&mut edited, &input).unwrap(), scaled(&input, 0.5));
    let mut restored = worker(&[unit(GAIN, event.state.clone())]);
    assert_eq!(process(&mut restored, &input).unwrap(), scaled(&input, 0.5));
    restored.close().unwrap();

    edited.close_editor(0).unwrap();
    assert!(!edited.editor_is_open(0).unwrap());
    edited.open_editor(0).unwrap();
    // Longer than the host waits before it reports a change.
    let start = Instant::now();
    wait_for(|| {
        assert!(edited.next_state_event().unwrap().is_none());
        (start.elapsed() > Duration::from_millis(600)).then_some(())
    });
    assert!(edited.editor_is_open(0).unwrap());
    assert_eq!(edited.state(0).unwrap(), event.state);

    // A change that has only just been made is not lost either.
    edited.close_editor(0).unwrap();
    edited.set_state(0, &[]).unwrap();
    edited.open_editor(0).unwrap();
    wait_for(|| edited.editor_is_open(0).unwrap().then_some(()));
    edited.close_editor(0).unwrap();
    let last = edited.next_state_event().unwrap().unwrap();
    assert_eq!(last.state, event.state);
    edited.close().unwrap();
}

#[test]
fn a_delay_changed_in_the_window_arrives_with_the_settings() {
    setup();
    let mut changed = worker(&[fresh(GAIN)]);
    changed.set_parameter(0, VALUE, 0.125).unwrap();
    changed.open_editor(0).unwrap();
    let event = wait_for(|| changed.next_state_event().unwrap());
    let frames = event.timing.latency_seconds * f64::from(RATE);
    assert_eq!(frames.round(), 480.);
    changed.close().unwrap();
}

#[test]
fn a_control_that_a_curve_moves_returns_to_the_curve() {
    setup();
    let mut worker = worker(&[fresh(GAIN)]);
    worker.drive(0, &[VALUE]).unwrap();
    driven(&mut worker, 0, &[(0, VALUE, 0.75)]);
    worker.open_editor(0).unwrap();
    wait_for(|| worker.editor_is_open(0).unwrap().then_some(()));
    assert_eq!(value(&mut worker, 0, VALUE), Some(0.75));
    assert_eq!(driven(&mut worker, 1, &[])[0], 1.5);
    worker.drive(0, &[]).unwrap();
    assert_eq!(driven(&mut worker, 2, &[])[0], 1.);
    // Another control is still the user's.
    let edit = wait_for(|| worker.next_state_event().unwrap());
    assert_eq!(&*edit.own, [(VALUE, 0.5)]);
    worker.close().unwrap();
}

#[test]
fn a_plugin_without_a_window_says_so() {
    setup();
    let mut worker = worker(&[fresh(TONE)]);
    worker.open_editor(0).unwrap();
    let error = wait_for(|| worker.editor_is_open(0).err());
    assert!(matches!(
        error,
        Error::Unit { unit: Some(0), detail } if detail == "has no window"
    ));
    worker.close().unwrap();
}

#[test]
fn formats_mixed_in_one_chain_render_in_order() {
    setup();
    let clap = PluginKey::Clap {
        id: "org.foil.fixture.gain".into(),
        version: "1.2.3".into(),
        instrument: false,
    };
    let clap = UnitSpec::new(clap, Arc::from([]));
    let mut units = vec![fresh(GAIN), clap, fresh(GAIN)];
    #[cfg(target_os = "macos")]
    {
        let filter = plugin::enumerate()
            .unwrap()
            .into_iter()
            .find(|info| {
                matches!(&info.key, PluginKey::AudioUnit { component, .. }
                    if component.subtype.to_be_bytes() == *b"lpas"
                        && component.manufacturer.to_be_bytes() == *b"appl")
            })
            .expect("Apple’s low-pass filter");
        units.insert(1, UnitSpec::new(filter.key, Arc::from([])));
    }
    let input = signal(BLOCK * 8);
    let mut expected = input.clone();
    for spec in &units {
        let mut single = worker(std::slice::from_ref(spec));
        expected = process(&mut single, &expected).unwrap();
        single.close().unwrap();
    }
    let mut chain = worker(&units);
    assert_eq!(process(&mut chain, &input).unwrap(), expected);
    // Each process receives only the values for its own plug-ins.
    chain.reset(1).unwrap();
    let last = units.len() - 1;
    chain.drive(last, &[VALUE]).unwrap();
    chain.schedule([ParameterEvent::new(last, 200, VALUE, 0.)]);
    process(&mut chain, &input[..BLOCK]).unwrap();
    let gains = [0, last].map(|unit| value(&mut chain, unit, VALUE));
    assert_eq!(gains, [Some(0.5), Some(0.)]);
    chain.close().unwrap();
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
fn assert_heard(worker: &mut ChainWorker, sequence: u64, expected: [f64; 9]) {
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
fn tempo_map_transport_reaches_a_vst3_plugin_in_its_process() {
    setup();
    let mut worker = worker(&[fresh(CLOCK)]);
    let tell = |worker: &mut ChainWorker, context| worker.set_transport(Some(context)).unwrap();
    // 120 BPM in 4/4 up to bar 3 at sample 192000, then 60 BPM in 3/4.
    let before = 8. - 256. / 24_000.;
    tell(&mut worker, transport(0, 191_744, 120., before, (4., 1, 4)));
    assert_heard(
        &mut worker,
        0,
        [191_744., before, 4., 120., 4., 4., 0., 0., 1.],
    );

    // A seek to five seconds.
    tell(&mut worker, transport(1, 240_000, 60., 9., (8., 2, 3)));
    assert_heard(&mut worker, 1, [240_000., 9., 8., 60., 3., 4., 0., 0., 1.]);

    // The position and the bar advance from the anchor without being told again.
    let near = 11. - 128. / 48_000.;
    tell(&mut worker, transport(2, 335_872, 60., near, (8., 2, 3)));
    assert_heard(
        &mut worker,
        2,
        [335_872., near, 8., 60., 3., 4., 0., 0., 1.],
    );
    let past = 11. + 128. / 48_000.;
    assert_heard(
        &mut worker,
        3,
        [336_128., past, 11., 60., 3., 4., 0., 0., 1.],
    );

    // Back at the loop start. The loop ends nine quarters and 240000 samples in, which the
    // tempo at this point alone would not give.
    let mut looped = transport(4, 0, 120., 0., (0., 0, 4));
    looped.recording = true;
    looped.cycle = Some((0., 9.));
    looped.cycle_frames = Some((0, 240_000));
    tell(&mut worker, looped);
    assert_heard(&mut worker, 4, [0., 0., 0., 120., 4., 4., 0., 9., 7.]);

    // Halfway down a ramp from 120 to 60 BPM, stopped: the sample is not the beat at 90 BPM.
    let mut stopped = transport(5, 55_235, 90., 2., (0., 0, 4));
    stopped.moving = false;
    tell(&mut worker, stopped);
    for sequence in [5, 6] {
        assert_heard(
            &mut worker,
            sequence,
            [55_235., 2., 0., 90., 4., 4., 0., 0., 0.],
        );
    }
    worker.close().unwrap();
}

#[test]
fn live_search_and_preparation_agree_on_missing_versions() {
    use foil_audio::live::{Installation, PreparedSong, VocalError, installation};

    setup();
    let cancel = Cancellation::default();
    let catalogue = plugin::catalogue(PluginKind::Effect, ScanMode::Changed, &cancel).unwrap();
    for installed in [
        key(GAIN, false),
        PluginKey::Clap {
            id: "org.foil.fixture.gain".into(),
            instrument: false,
            version: "1.2.3".into(),
        },
    ] {
        let mut saved = installed.clone();
        match &mut saved {
            PluginKey::Vst3 { version, .. } | PluginKey::Clap { version, .. } => {
                *version = "".into()
            }
            _ => unreachable!(),
        }
        assert_eq!(
            installation(&saved, &catalogue.plugins),
            Installation::VersionMismatch(installed)
        );
        let song = live_rig::song(vec![PluginState::new(saved, "Gain", Arc::from([]))]);
        let result = PreparedSong::prepare(&song, 1, RATE, BLOCK, true, &[], &cancel);
        assert!(matches!(
            result,
            Err(LiveAudioError::Vocal(VocalError::Slot {
                kind: EffectFailureKind::Version,
                ..
            }))
        ));
    }
}

#[test]
fn live_editor_returns_what_the_window_changed() {
    setup();
    let saved = PluginState::new(key(GAIN, false), "Gain", Arc::from([]));
    let mut editor = LiveEditor::open(&saved, config(false)).unwrap();
    let opened = wait_for(|| editor.poll());
    assert!(matches!(opened, EditorEvent::Opened), "{opened:?}");
    // Longer than the host waits before it reports a change.
    let start = Instant::now();
    wait_for(|| (start.elapsed() > Duration::from_millis(600)).then_some(()));
    editor.finish();
    let EditorEvent::Finished { unit: edited, .. } = wait_for(|| editor.poll()) else {
        panic!("the window did not finish")
    };
    let mut restored = worker(&[UnitSpec::from(&edited)]);
    let input = signal(BLOCK);
    assert_eq!(process(&mut restored, &input).unwrap(), scaled(&input, 0.5));
    restored.close().unwrap();
}

/// A gain insert that the fixture ends or stalls on its first block, by its mode.
fn faulty(mode: f64) -> PluginState {
    PluginState::new(key(GAIN, false), "Gain", Arc::from([])).with_own(Arc::from([(MODE, mode)]))
}

#[test]
fn live_crash_mutes_the_song_voice_but_not_the_backing_or_talk() {
    setup();
    let song = live_rig::song(vec![faulty(3.)]);
    let mut rig = live_rig::Rig::new(&song);
    rig.attach(&song, 1, 0.5);
    let failed = wait_for(|| {
        rig.level(1);
        let status = rig.status();
        status.vocal_failed.then_some(status)
    });
    assert!(failed.slots[0].1.failure.is_some());
    assert_eq!(rig.level(50), 0.);

    rig.submit(LiveCommand::Play);
    let backing = rig.level(100);
    assert!((backing - 0.5).abs() < 1e-3, "{backing}");
    assert_eq!(rig.status().state, LivePlayback::Playing);
    rig.handle.set_talk(true);
    assert!(rig.level(100) > backing + 0.1);
    rig.handle.set_talk(false);
    assert!(rig.level(40) > backing + 0.1);
    let held = rig.status();
    assert!(held.talk && held.talk_held && held.mic_on && !held.mic_muted);
    rig.submit(LiveCommand::SetMic(None));
    assert!((rig.level(40) - backing).abs() < 1e-3);
    assert!(!rig.status().mic_on);
}

#[test]
fn live_hung_plugin_never_stalls_the_callback_and_talk_still_works() {
    setup();
    let song = live_rig::song(vec![faulty(6.)]);
    let mut rig = live_rig::Rig::with(&song, false);
    let started = Instant::now();
    wait_for(|| {
        rig.level(1);
        std::thread::park_timeout(Duration::from_millis(2));
        rig.status().vocal_failed.then_some(())
    });
    // Well before the host's own ten-second limit would have answered.
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(rig.level(50), 0.);
    rig.handle.set_talk(true);
    assert!(rig.level(100) > 0.1);
    rig.handle.set_talk(false);
    assert!(rig.level(40) > 0.1);
    assert!(rig.status().talk_held);
    rig.submit(LiveCommand::SetMic(None));
    assert_eq!(rig.level(40), 0.);
}

/// The gains of [`five`], in order.
const GAINS: [f32; 5] = [0.9, 0.8, 0.7, 0.6, 0.5];

/// VST3 and CLAP gains in turn, the VST3 inserts in the given modes.
fn five_in(modes: [f64; 3]) -> Vec<PluginState> {
    let vst3 = |gain: f64, mode| {
        PluginState::new(key(GAIN, false), "Gain", Arc::from([]))
            .with_own(Arc::from([(VALUE, gain / 2.), (MODE, mode)]))
    };
    let clap = |gain| {
        let key = PluginKey::Clap {
            id: "org.foil.fixture.gain".into(),
            version: "1.2.3".into(),
            instrument: false,
        };
        PluginState::new(key, "Gain", Arc::from([])).with_own(Arc::from([(1, gain)]))
    };
    vec![
        vst3(0.9, modes[0]),
        clap(0.8),
        vst3(0.7, modes[1]),
        clap(0.6),
        vst3(0.5, modes[2]),
    ]
}

/// Five gains, the third one in `mode`.
fn five(mode: f64) -> Vec<PluginState> {
    five_in([0., mode, 0.])
}

/// [`five`] with VST3 inserts that add a tenth of full scale before their gain, so that any
/// change of order shows, and what each insert does as `(gain, bias)`.
fn five_biased() -> (Vec<PluginState>, [(f32, f32); 5]) {
    let stages = std::array::from_fn(|index| (GAINS[index], if index % 2 == 0 { 0.1 } else { 0. }));
    (five_in([BIAS; 3]), stages)
}

#[test]
fn live_five_vst3_and_clap_inserts_play_in_series_within_the_budget() {
    setup();
    let (inserts, stages) = five_biased();
    live_rig::check_series(inserts, stages);
}

/// Five hosts take two blocks each, so blocks of 256 at 48 kHz put them far beyond 30 ms.
#[test]
fn live_five_inserts_are_refused_in_blocks_of_256_at_48_khz() {
    use foil_audio::live::{LiveAudioError, PreparedSong, VocalError};

    setup();
    let song = live_rig::song(five(0.));
    let cancel = Cancellation::default();
    let prepared = PreparedSong::prepare(&song, 1, live_rig::RATE, 256, true, &[], &cancel);
    let Err(LiveAudioError::Vocal(VocalError::Budget {
        frames: 2_667,
        limit: 1_440,
        pitch: 0,
        slots,
    })) = prepared
    else {
        panic!("five hosts in blocks of 256 were not refused")
    };
    let inserts: Vec<_> = song.preset().inserts().iter().map(|slot| slot.id).collect();
    let expected: Vec<_> = inserts.into_iter().map(|id| (id, 512)).collect();
    assert_eq!(slots, expected);
}

#[test]
fn live_crash_in_a_series_of_five_stays_silent_until_a_new_cue() {
    setup();
    let song = live_rig::song(five(7.));
    let third = song.preset().inserts()[2].id;
    let product = live_rig::VOICE * GAINS.iter().product::<f32>();
    let mut rig = live_rig::Rig::new(&song);
    rig.level(live_rig::SECOND);
    rig.assert_holds(50, product);

    // The third insert now hears 0.68, and its host dies on that block.
    rig.voice = 0.95;
    wait_for(|| {
        rig.level(1);
        rig.status().vocal_failed.then_some(())
    });
    let failures: Vec<_> = rig
        .status()
        .slots
        .iter()
        .filter_map(|(id, slot)| Some((*id, slot.failure?)))
        .collect();
    assert_eq!(failures, [(third, EffectFailureKind::Crash)]);
    assert_eq!(
        rig.status().slots[2].1.state,
        foil_audio::EffectSlotState::Failed
    );
    rig.level(20);
    rig.assert_holds(100, 0.);

    // Neither bypassing everything nor a quieter voice brings the voice back.
    let preset = song.preset();
    let scene = preset.scene(preset.initial_scene()).unwrap();
    let mut mix = LiveMix::scene(1, preset, scene);
    mix.bypass = 0b1_1111;
    mix.fx = false;
    rig.submit(LiveCommand::Mix(mix));
    rig.assert_holds(100, 0.);
    rig.voice = live_rig::VOICE;
    rig.assert_holds(live_rig::SECOND, 0.);

    // The user retries with a new cue of the same settings.
    rig.cue(&song, 2, true);
    rig.assert_at_most(live_rig::SECOND, product);
    rig.assert_holds(live_rig::SECOND, product);
    rig.assert_healthy(&song);
    assert_eq!(rig.status().generation, 2);

    rig.voice = 0.95;
    wait_for(|| {
        rig.level(1);
        rig.status().vocal_failed.then_some(())
    });
    rig.voice = live_rig::VOICE;
    rig.handle.set_talk(true);
    rig.level(20);
    rig.assert_holds(50, live_rig::VOICE);
    rig.handle.set_talk(false);
    rig.level(20);
    rig.assert_holds(50, live_rig::VOICE);
    assert!(rig.status().talk_held);
    rig.submit(LiveCommand::SetMic(None));
    rig.level(20);
    rig.assert_holds(50, 0.);
}

/// How long a device of the Live rig takes to play one block.
const PERIOD: Duration =
    Duration::from_nanos(live_rig::QUANTUM as u64 * 1_000_000_000 / live_rig::RATE as u64);

/// Starts callbacks at the period of the device, on the thread that runs them.
struct Pacer {
    due: Instant,
    /// Turns that began a whole period late, so the harness did not pace like a device.
    late: u64,
    /// Callbacks that ended later than a period after they were due, which a device would have
    /// played as a gap.
    missed: u64,
    worst_lateness: Duration,
    longest: Duration,
}

impl Pacer {
    fn new() -> Self {
        Self {
            due: Instant::now(),
            late: 0,
            missed: 0,
            worst_lateness: Duration::ZERO,
            longest: Duration::ZERO,
        }
    }

    /// Waits until the next callback is due and runs it.
    fn turn(&mut self, rig: &mut live_rig::Rig) -> [f32; live_rig::QUANTUM * 2] {
        while let Some(left) = self
            .due
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
        {
            std::thread::park_timeout(left);
        }
        let (output, started, took) = rig.callback_timed();
        let lateness = started.saturating_duration_since(self.due);
        self.worst_lateness = self.worst_lateness.max(lateness);
        self.longest = self.longest.max(took);
        self.missed += u64::from(lateness + took > PERIOD);
        // After a stall, go on from now: catching up would rush the hosts.
        if lateness > PERIOD {
            self.late += 1;
            self.due = started;
        }
        self.due += PERIOD;
        output
    }
}

/// Plays at the pace of the device until the third host, which hangs on the loud block it is
/// given, is given up. That takes exactly eight blocks in a row that it owed and did not return.
fn hang_until_the_deadline(rig: &mut live_rig::Rig, pacer: &mut Pacer) {
    rig.voice = 0.95;
    let started = Instant::now();
    let mut dropouts = Vec::new();
    let failure = loop {
        pacer.turn(rig);
        if let Some((_, slot)) = rig.status().slots.get(2) {
            dropouts.push(slot.dropouts);
            if let Some(failure) = slot.failure {
                break failure;
            }
        }
        // Far longer than eight blocks and far shorter than the host's own ten-second limit, so
        // that a callback waiting for the hung host would not get here in time.
        assert!(started.elapsed() < Duration::from_secs(5), "{dropouts:?}");
    };
    assert_eq!(failure, EffectFailureKind::Deadline);
    let last = &dropouts[dropouts.len().saturating_sub(9)..];
    assert!(
        last.len() == 9 && last.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "{dropouts:?}"
    );
    rig.voice = live_rig::VOICE;
}

#[test]
fn live_hang_in_a_series_of_five_mutes_the_voice_until_a_new_cue() {
    setup();
    let song = live_rig::song(five(8.));
    let product = live_rig::VOICE * GAINS.iter().product::<f32>();
    // The hosts run on their own threads, so that the hung one cannot stall the caller.
    let mut rig = live_rig::Rig::with(&song, false);
    hang_until_the_deadline(&mut rig, &mut Pacer::new());

    rig.level(20);
    rig.assert_holds(50, 0.);
    rig.handle.set_talk(true);
    rig.level(20);
    rig.assert_holds(50, live_rig::VOICE);
    rig.handle.set_talk(false);
    rig.level(20);
    assert!(rig.status().talk_held);

    // Talk stays up until the retried rack is ready.
    rig.cue(&song, 2, true);
    rig.assert_at_most(live_rig::SECOND, live_rig::VOICE);
    rig.assert_holds(live_rig::SECOND, product);
    rig.assert_healthy(&song);
    assert!(!rig.status().talk);
}

/// Serializes the runs that judge the timing of their own thread.
static PACED: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The hang above with every callback held to the period of the device. Run it alone, with
/// `cargo test --release -p foil-gpui --test vst3_host live_hang_keeps -- --ignored`.
#[test]
#[ignore = "judges real-time deadlines, which a loaded machine misses"]
fn live_hang_keeps_every_deadline_at_the_pace_of_a_device() {
    let _paced = PACED.lock().unwrap_or_else(|error| error.into_inner());
    setup();
    let song = live_rig::song(five(8.));
    let mut rig = live_rig::Rig::with(&song, false);
    let mut pacer = Pacer::new();
    hang_until_the_deadline(&mut rig, &mut pacer);
    for talk in [false, true] {
        rig.handle.set_talk(talk);
        for block in 0..live_rig::SECOND {
            let output = pacer.turn(&mut rig);
            let level = if talk { live_rig::VOICE } else { 0. };
            if block >= 20 {
                assert!(
                    output.iter().all(|&sample| live_rig::close(sample, level)),
                    "block {block}: {output:?} instead of {level}"
                );
            }
        }
    }
    assert_eq!(rig.status().health.overruns, 0);
    assert_eq!(
        (pacer.late, pacer.missed),
        (0, 0),
        "worst lateness {:?}, longest callback {:?} of {:?}",
        pacer.worst_lateness,
        pacer.longest,
        PERIOD
    );
}

/// Five hosted inserts and a looping backing at the pace of a 48 kHz device with 128-frame
/// blocks, each host on its own thread as on real hardware, which this does not stand in for.
/// After a second of warm-up, any interrupted path, late or missed callback, or wrong sample
/// fails. Run it alone, with
/// `cargo test --release -p foil-gpui --test vst3_host live_soak -- --ignored --nocapture`;
/// `FOIL_LIVE_SOAK_SECONDS` shortens the ten minutes.
#[test]
#[ignore = "plays for ten minutes of real time"]
fn live_soak_of_five_hosts_at_the_pace_of_a_device() {
    const BACKING: f32 = 0.25;
    let _paced = PACED.lock().unwrap_or_else(|error| error.into_inner());
    setup();
    let seconds: u64 = std::env::var("FOIL_LIVE_SOAK_SECONDS")
        .map_or(600, |seconds| seconds.parse().expect("whole seconds"));
    assert!((1..=600).contains(&seconds), "use 1–600 seconds");
    let blocks = seconds * u64::from(live_rig::RATE) / live_rig::QUANTUM as u64;
    let (inserts, stages) = five_biased();
    let song = live_rig::song(inserts);
    let chain = |input: f32| {
        stages
            .iter()
            .fold(input, |level, &(gain, bias)| (level + bias) * gain)
    };
    let expected =
        |frame| BACKING + chain(live_rig::voice_at(live_rig::VOICE, live_rig::SWING, frame));
    let mut rig = live_rig::Rig::with(&song, false);
    rig.swing = live_rig::SWING;
    rig.attach(&song, 1, BACKING);

    let mut pacer = Pacer::new();
    // The deck is ready once it has read its first pages.
    for block in 0.. {
        pacer.turn(&mut rig);
        if rig.status().state == LivePlayback::Ready {
            break;
        }
        assert!(block < live_rig::SECOND, "the backing did not become ready");
    }
    rig.submit(LiveCommand::Play);
    pacer.turn(&mut rig);
    let second = Time::from_frames(u64::from(live_rig::RATE), live_rig::RATE).unwrap();
    rig.submit(LiveCommand::Loop(Some(Time::ZERO..second)));
    for _ in 0..live_rig::SECOND {
        pacer.turn(&mut rig);
    }
    let first = rig.frame();
    let output = pacer.turn(&mut rig);
    let warm = rig.status();
    assert_eq!(warm.state, LivePlayback::Playing);
    assert_eq!(warm.loop_frames, Some(0..u64::from(live_rig::RATE)));
    assert!(!warm.vocal_failed, "a host failed while warming up");
    let delay = live_rig::delay_of(&output, first, warm.latency_frames, expected);

    let baseline = warm.interruptions();
    let rendered = warm.health.rendered_frames;
    let mut pacer = Pacer::new();
    // Ends a run that cannot keep pace.
    let deadline = Instant::now() + Duration::from_secs(seconds + 60);
    let (mut played, mut wrong) = (0, 0_u64);
    while played < blocks && Instant::now() < deadline {
        let first = rig.frame();
        let output = pacer.turn(&mut rig);
        played += 1;
        wrong += u64::from(output.iter().enumerate().any(|(index, &sample)| {
            !live_rig::close(sample, expected(first + index as u64 / 2 - delay))
        }));
        if played.is_multiple_of(live_rig::SECOND as u64) {
            let status = rig.status();
            // The rest of the run would only be silence.
            if status.vocal_failed {
                break;
            }
            assert!(
                live_rig::close(status.backing_peak, BACKING),
                "{}",
                status.backing_peak
            );
            assert!(status.mic_peak > 0. && status.voice_peak > 0.);
        }
    }
    let status = rig.status();
    let interruptions = status.interruptions();
    let hosts: Vec<_> = status
        .slots
        .iter()
        .map(|(_, slot)| (slot.dropouts, slot.turnaround))
        .collect();
    println!(
        "Live soak: {played} of {blocks} blocks after warm-up, {wrong} off level, {} late turns \
         of the harness (worst {:?}), {} missed deadlines, longest callback {:?} of {:?}, voice \
         delay {} frames, interruptions {interruptions:?} since {baseline:?} at warm-up, dropouts \
         and turnaround per insert {hosts:?}",
        pacer.late,
        pacer.worst_lateness,
        pacer.missed,
        pacer.longest,
        PERIOD,
        status.latency_frames,
    );
    assert_eq!(played, blocks, "the run did not finish");
    assert!(!status.vocal_failed);
    for (index, (_, slot)) in status.slots.iter().enumerate() {
        assert_eq!(
            (slot.state, slot.failure),
            (foil_audio::EffectSlotState::Prepared, None),
            "insert {index}: {:?}",
            slot.reason
        );
        assert!(
            slot.turnaround
                .is_some_and(|time| time.recent.is_some() && time.peak >= time.recent),
            "insert {index} reported no reply time for the running chain"
        );
    }
    assert_eq!(hosts.len(), 5);
    assert_eq!(
        (&status.error, &status.input_error, &status.backing_error),
        (&None, &None, &None)
    );
    // Every path: backing, input, output, monitor, plug-ins, callback overruns and bad samples.
    assert_eq!(
        interruptions, baseline,
        "a path was interrupted after warm-up"
    );
    assert_eq!(
        status.health.rendered_frames - rendered,
        blocks * live_rig::QUANTUM as u64
    );
    assert_eq!((pacer.late, pacer.missed), (0, 0), "deadlines");
    assert_eq!(wrong, 0);
}

#[test]
fn live_output_stays_under_the_limiter_ceiling() {
    setup();
    let song = live_rig::song(Vec::new());
    let mut rig = live_rig::Rig::new(&song);
    rig.attach(&song, 1, 1.5);
    rig.submit(LiveCommand::Play);
    let peak = rig.level(100);
    assert!(peak > 0.8 && peak <= 0.945, "{peak}");
}
