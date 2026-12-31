#![cfg(target_os = "macos")]

use std::{f32::consts::TAU, path::Path, process::Command, sync::Arc};

use foil_audio::CallbackAllocator;
use foil_audio::live::{Installation, installation, pitch_parameters};
use foil_audio::{
    AudioEngine, AuditionCache, AuditionError, AuditionJob, BufferChoice, EffectFailureKind,
    EffectSlotState, EngineStatus, ExportDepth, ExportError, ExportJob, ExportRange,
    ExportSettings, InputChoice, InputRoute, InputSetup, ManualOutput, MidiInputRoute,
    MidiInputSource, MidiMessage, MidiPort, MonitoringMode, PlaybackState, PreviewPhase,
    RecordSchedule, RecordingDestination, RecordingEnd, RecordingPlan, TrackInput,
    plugin::{
        self, Cancellation, ChainConfig, ChainWorker, Error, InstrumentEvent, ParameterEvent,
        PluginInfo, UnitSpec,
    },
};
use foil_dsp::wav::{SampleFormat, WavReader, WavSpec, WavWriter};
use foil_project::{
    session::{
        ChannelId, Command as Edit, DeviceId, ImportBatch, Param, Placement, Session,
        automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
        midi::{CcInput, MidiClipInput, MidiEdit, MidiRecordMode, NoteInput},
        routing::{AuKey, PluginKey, PluginState, RoutingEdit, RoutingOp},
    },
    time::Time,
};

#[global_allocator]
static ALLOCATOR: CallbackAllocator = CallbackAllocator;

#[track_caller]
fn callback(render: impl FnOnce()) {
    assert_eq!(
        ALLOCATOR.measure(render),
        (0, 0, 0),
        "callback allocations, reallocations, deallocations"
    );
}

const RATE: u32 = 48_000;
const BLOCK: usize = 256;
const EFFECT: u32 = u32::from_be_bytes(*b"aufx");
const INSTRUMENT: u32 = u32::from_be_bytes(*b"aumu");
const APPLE: u32 = u32::from_be_bytes(*b"appl");
const AUDIBLE_PEAK: f32 = 1e-5;
const SILENT_PEAK: f32 = 1e-8;
// Global parameter IDs in the Apple SDK's AudioUnitParameters.h.
const FILTER_CUTOFF: u64 = 0;
const DELAY_MIX: u64 = 0;
const DELAY_TIME: u64 = 1;
const DELAY_FEEDBACK: u64 = 2;
const SAMPLE_DELAY_FRAMES: u64 = 0;
const SAMPLER_GAIN: u64 = 900;

fn config(offline: bool) -> ChainConfig {
    ChainConfig::new(RATE, BLOCK as u32, offline)
}

fn find<'a>(components: &'a [PluginInfo], names: &[[u8; 4]]) -> &'a PluginInfo {
    let component = names
        .iter()
        .find_map(|name| {
            let wanted = AuKey::new(EFFECT, u32::from_be_bytes(*name), APPLE);
            components
                .iter()
                .find(|component| au(component) == wanted && component.stereo)
        })
        .unwrap_or_else(|| {
            let apple: Vec<_> = components
                .iter()
                .filter(|c| au(c).manufacturer == APPLE)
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

fn au(component: &PluginInfo) -> AuKey {
    match component.key {
        PluginKey::AudioUnit { component, .. } => component,
        PluginKey::Clap { .. } | PluginKey::Vst3 { .. } | PluginKey::BuiltIn(_) => {
            panic!("the Audio Unit catalogue lists only Audio Units")
        }
    }
}

fn other_version(component: &PluginInfo) -> PluginInfo {
    let mut other = component.clone();
    if let PluginKey::AudioUnit { version, .. } = &mut other.key {
        *version ^= 1;
    }
    other
}

fn id(component: &PluginInfo) -> String {
    let description = au(component);
    [
        description.component_type,
        description.subtype,
        description.manufacturer,
    ]
    .map(|code| String::from_utf8_lossy(&code.to_be_bytes()).into_owned())
    .join("/")
}

fn unit(component: &PluginInfo, state: Arc<[u8]>) -> UnitSpec {
    UnitSpec::new(component.key.clone(), state)
}

fn instrument_catalogue() -> Vec<PluginInfo> {
    plugin::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app")))
        .expect("configure the real app binary as Audio Unit host");
    plugin::enumerate_instruments_cancellable(&Cancellation::default())
        .expect("scan installed Audio Unit instruments")
}

fn instrument_id(component: &PluginInfo) -> String {
    let PluginKey::AudioUnit { version, .. } = &component.key else {
        panic!("the Audio Unit catalogue lists only Audio Units");
    };
    let component = au(component);
    format!(
        "au-{:08x}-{:08x}-{:08x}-{version}",
        component.component_type, component.subtype, component.manufacturer
    )
}

fn configured_instrument(components: &[PluginInfo]) -> Option<&PluginInfo> {
    let configured = std::env::var_os("FOIL_TEST_AU_ID")?;
    let configured = configured.to_str().expect("FOIL_TEST_AU_ID must be UTF-8");
    Some(
        components
            .iter()
            .find(|component| {
                au(component).component_type == INSTRUMENT && instrument_id(component) == configured
            })
            .unwrap_or_else(|| panic!("FOIL_TEST_AU_ID is not an installed aumu: {configured}")),
    )
}

fn midi(offset: u32, bytes: [u8; 3]) -> InstrumentEvent {
    InstrumentEvent::new(offset, MidiMessage::from_bytes(&bytes).unwrap())
}

fn instrument_block(
    worker: &mut ChainWorker,
    generation: u64,
    sequence: u64,
    events: &[InstrumentEvent],
) -> Result<[f32; BLOCK * 2], Error> {
    let mut output = [f32::NAN; BLOCK * 2];
    worker.process_instrument(
        generation,
        sequence,
        sequence * BLOCK as u64,
        events,
        &mut output,
    )?;
    assert!(output.iter().all(|sample| sample.is_finite()));
    Ok(output)
}

fn peak(samples: &[f32]) -> f32 {
    samples
        .iter()
        .fold(0., |peak, sample| peak.max(sample.abs()))
}

fn default_note_peak(worker: &mut ChainWorker) -> Result<f32, Error> {
    let on = [midi(127, [0x90, 60, 100])];
    let mut level = peak(&instrument_block(worker, 1, 0, &on)?);
    for sequence in 1..16 {
        level = level.max(peak(&instrument_block(worker, 1, sequence, &[])?));
    }
    Ok(level)
}

fn apple_instruments(components: &[PluginInfo]) -> impl Iterator<Item = &PluginInfo> {
    [*b"dls ", *b"samp"].into_iter().flat_map(move |subtype| {
        let wanted = AuKey::new(INSTRUMENT, u32::from_be_bytes(subtype), APPLE);
        components
            .iter()
            .filter(move |component| au(component) == wanted)
    })
}

// Shared by host, arrangement and offline integration tests. The bus metadata is only a hint:
// a fixture must pass the actual 48 kHz host probe and produce its own PCM.
fn compatible_instrument(components: &[PluginInfo]) -> &PluginInfo {
    let mut rejected = Vec::new();
    let mut usable = |component: &PluginInfo| {
        let spec = unit(component, Arc::from([]));
        let result = (|| {
            plugin::probe(&spec, config(false))?;
            let mut worker = ChainWorker::prepare(&[spec], config(false))?;
            let level = default_note_peak(&mut worker)?;
            worker.close()?;
            Ok::<_, Error>(level)
        })();
        let key = instrument_id(component);
        match result {
            Ok(level) if level > AUDIBLE_PEAK => {
                eprintln!(
                    "Verified registered and sounding AU instrument: {key} ({})",
                    component.name
                );
                true
            }
            Ok(level) => {
                rejected.push(format!("{key}: default note peak {level}"));
                false
            }
            Err(error) => {
                rejected.push(format!("{key}: {error}"));
                false
            }
        }
    };
    if let Some(component) = apple_instruments(components)
        .find(|component| usable(component))
        .or_else(|| configured_instrument(components).filter(|component| usable(component)))
    {
        return component;
    }
    let installed: Vec<_> = components.iter().map(instrument_id).collect();
    panic!(
        "Real AU instrument verification incomplete: no compatible sounding Apple dls/samp or \
         exact FOIL_TEST_AU_ID. Installed: {installed:?}; probe/render failures: {rejected:?}"
    );
}

fn set(worker: &mut ChainWorker, address: u64, value: f64) -> f64 {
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
            .process(generation, sequence, frame, &input, None, &mut output)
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
    plugin::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app")))
        .expect("configure the real app binary as Audio Unit host");
    let components =
        plugin::enumerate().expect("scan installed Audio Units in the scanner process");
    let filter = find(&components, &[*b"lpas", *b"hpas"]);
    let delay = find(&components, &[*b"dely", *b"sdly", *b"mrev"]);
    let filter_spec = unit(filter, Arc::from([]));
    let delay_spec = unit(delay, Arc::from([]));
    for spec in [&filter_spec, &delay_spec] {
        let info =
            plugin::probe(spec, config(false)).expect("probe in a dedicated process at 48 kHz");
        assert!(info.latency_seconds.is_finite() && info.tail_seconds.is_finite());
    }
    assert!(matches!(
        plugin::probe(&unit(&other_version(filter), Arc::from([])), config(false)),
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
    let (pass, stop) = if au(filter).subtype == u32::from_be_bytes(*b"lpas") {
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
    match &au(delay).subtype.to_be_bytes() {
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
            .process(5, sequence, frame, &input, None, &mut output)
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
    if au(delay).subtype != u32::from_be_bytes(*b"mrev") {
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
        delay_worker.process(5, 32, 8192, &input, None, &mut output),
        Err(Error::Invalid(_))
    ));
    delay_worker
        .process(6, 0, 0, &input, None, &mut output)
        .expect("new generation renders normally");
    delay_worker
        .close()
        .expect("close and reap the delay process");
    restored
        .close()
        .expect("close and reap the offline filter process");
}

/// Which Apple effect has a second input is in no header, so the installed ones are asked.
#[test]
fn an_apple_sidechain_input_is_enabled_and_fed() {
    const BLOCKS: usize = 8;
    plugin::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app")))
        .expect("configure the real app binary as Audio Unit host");
    let candidates: Vec<_> = plugin::enumerate()
        .expect("scan installed Audio Units")
        .into_iter()
        .filter(|component| {
            let key = au(component);
            key.component_type == EFFECT && key.manufacturer == APPLE && component.stereo
        })
        .filter(|component| {
            plugin::probe(&unit(component, Arc::from([])), config(false))
                .is_ok_and(|info| info.sidechain)
        })
        .collect();
    if candidates.is_empty() {
        eprintln!("AU sidechain unverified: no installed Apple effect has a second input bus");
        return;
    }
    let render = |component: &PluginInfo, side: Option<&[f32]>| -> Vec<u32> {
        let spec = unit(component, Arc::from([])).keyed();
        let mut worker = ChainWorker::prepare(&[spec], config(false))
            .unwrap_or_else(|error| panic!("prepare {} keyed: {error}", id(component)));
        let mut rendered = Vec::with_capacity(BLOCKS * BLOCK * 2);
        for sequence in 0..BLOCKS {
            let first = sequence * BLOCK;
            let input: Vec<_> = (first..first + BLOCK)
                .flat_map(|frame| [0.25 * (TAU * 440. * frame as f32 / RATE as f32).sin(); 2])
                .collect();
            let side = side.map(|side| &side[first * 2..(first + BLOCK) * 2]);
            let mut output = [f32::NAN; BLOCK * 2];
            worker
                .process(1, sequence as u64, first as u64, &input, side, &mut output)
                .unwrap_or_else(|error| panic!("render {}: {error}", id(component)));
            rendered.extend(output.map(f32::to_bits));
        }
        worker.close().expect("close the keyed effect");
        rendered
    };
    let silence = [0.; BLOCKS * BLOCK * 2];
    let square: Vec<f32> = (0..BLOCKS * BLOCK)
        .flat_map(|frame| [if frame / 48 % 2 == 0 { 1. } else { -1. }; 2])
        .collect();
    let mut audible = Vec::new();
    for component in &candidates {
        let unconnected = render(component, None);
        assert!(
            render(component, Some(&silence)) == unconnected,
            "{}: a silent sidechain differs from none",
            id(component)
        );
        if render(component, Some(&square)) != unconnected {
            audible.push(id(component));
        }
    }
    let ids: Vec<_> = candidates.iter().map(id).collect();
    if audible.is_empty() {
        eprintln!("audible AU sidechain unverified: {ids:?}");
    } else {
        eprintln!("AU sidechain heard by {audible:?} of {ids:?}");
    }
}

/// Renders blocks of a sine from the start, with values scheduled into some of them.
fn scheduled(worker: &mut ChainWorker, values: &[(u64, ParameterEvent)]) -> Vec<f32> {
    let mut pcm = vec![0.; BLOCK * 2 * 4];
    for (sequence, output) in (0..).zip(pcm.chunks_mut(BLOCK * 2)) {
        let input: Vec<_> = (0..BLOCK * 2)
            .map(|sample| 0.3 * ((sequence as usize * BLOCK + sample / 2) as f32 * 0.05).sin())
            .collect();
        let due = values.iter().filter(|(block, _)| *block == sequence);
        worker.schedule(due.map(|(_, event)| *event));
        worker
            .process(1, sequence, sequence * BLOCK as u64, &input, None, output)
            .expect("render a block with scheduled values");
    }
    pcm
}

#[test]
fn au_parameters_follow_a_curve_and_return_to_their_own_values() {
    plugin::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app")))
        .expect("configure the real app binary as Audio Unit host");
    let components = plugin::enumerate().expect("scan installed Audio Units");
    let distortion = find(&components, &[*b"dist"]);
    let prepare = || {
        ChainWorker::prepare(&[unit(distortion, Arc::from([]))], config(false))
            .expect("prepare the distortion")
    };
    let mut still = prepare();
    let mut moved = prepare();
    let parameters = moved.parameters(0).expect("list parameters");
    // Most Apple effects apply a scheduled value to the whole block. This one honors its frame.
    let decay = parameters
        .iter()
        .find(|parameter| parameter.name == "Decay" && parameter.automatable)
        .unwrap_or_else(|| panic!("no decay among {parameters:?}"));
    let missing = u64::MAX - 1;
    assert_eq!(
        moved.drive(0, &[decay.address, missing]).unwrap(),
        [missing]
    );
    let reference = scheduled(&mut still, &[]);
    let event = ParameterEvent::new(0, 100, decay.address, decay.minimum);
    let curved = scheduled(&mut moved, &[(2, event)]);
    let first = reference.iter().zip(&curved).position(|(a, b)| a != b);
    assert_eq!(first.map(|sample| sample / 2), Some(BLOCK * 2 + 100));

    let value = |worker: &mut ChainWorker| {
        let parameters = worker.parameters(0).expect("read parameters");
        let decay = parameters.iter().find(|p| p.address == decay.address);
        decay.and_then(|parameter| parameter.value).unwrap()
    };
    let own = decay.value.unwrap();
    // The settings hold the curve's value; only the value kept beside them brings this one back.
    let state = moved.state(0).unwrap();
    let saved = au_state(distortion, state).with_own(Arc::from([(decay.address, own)]));
    let mut restored = ChainWorker::prepare(&[UnitSpec::from(&saved)], config(false)).unwrap();
    assert!((value(&mut restored) - own).abs() < 1e-3);
    restored.close().unwrap();
    moved.drive(0, &[]).unwrap();
    assert!((value(&mut moved) - own).abs() < 1e-3);

    // The parameter's observers do hear scheduled values, which must not count as edits.
    moved.drive(0, &[decay.address]).unwrap();
    moved.open_editor(0).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !moved.editor_is_open(0).expect("read editor status") {
        assert!(std::time::Instant::now() < deadline, "the window opens");
        std::thread::park_timeout(std::time::Duration::from_millis(20));
    }
    let until = std::time::Instant::now() + std::time::Duration::from_millis(700);
    let span = decay.maximum - decay.minimum;
    let (mut sequence, mut output) = (4, [0.; BLOCK * 2]);
    while std::time::Instant::now() < until {
        let level = decay.minimum + span * (sequence % 7) as f64 / 7.;
        moved.schedule([ParameterEvent::new(0, 0, decay.address, level)]);
        moved
            .process(
                1,
                sequence,
                sequence * BLOCK as u64,
                &[0.; BLOCK * 2],
                None,
                &mut output,
            )
            .unwrap();
        sequence += 1;
        std::thread::park_timeout(std::time::Duration::from_millis(2));
    }
    moved.flush_editor_state().unwrap();
    assert!(moved.next_state_event().unwrap().is_none());
    moved.drive(0, &[]).unwrap();
    std::thread::park_timeout(std::time::Duration::from_millis(400));
    moved.flush_editor_state().unwrap();
    assert!(moved.next_state_event().unwrap().is_none());
    moved.close_editor(0).unwrap();
    for mut worker in [still, moved] {
        worker.close().unwrap();
    }
}

#[test]
fn au_parameters_offered_for_pitch_are_public_and_drivable() {
    plugin::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app")))
        .expect("configure the real app binary as Audio Unit host");
    let components = plugin::enumerate().expect("scan installed Audio Units");
    let distortion = find(&components, &[*b"dist"]);
    let listed = ChainWorker::prepare(&[unit(distortion, Arc::from([]))], config(false))
        .and_then(|mut worker| {
            let parameters = worker.parameters(0)?;
            worker.close()?;
            Ok(parameters)
        })
        .expect("list the distortion's parameters");
    let decay = listed
        .iter()
        .find(|parameter| parameter.name == "Decay" && parameter.automatable)
        .unwrap_or_else(|| panic!("no decay among {listed:?}"));
    let address = decay.address;
    // A value away from the default, so that reading the saved one is visible.
    let own = decay.minimum + (decay.maximum - decay.minimum) * 0.75;
    let saved = au_state(distortion, Arc::from([])).with_own(Arc::from([(address, own)]));

    let offered = pitch_parameters(&saved, config(false), &Cancellation::default())
        .expect("read what can be mapped");
    let mut addresses: Vec<_> = offered.iter().map(|p| p.address).collect();
    addresses.sort_unstable();
    addresses.dedup();
    assert_eq!(addresses.len(), offered.len(), "{offered:?}");
    for parameter in &offered {
        assert!(parameter.writable && parameter.automatable, "{parameter:?}");
        let value = parameter.value.expect("a current value");
        assert!(
            (parameter.minimum..=parameter.maximum).contains(&value),
            "{parameter:?}"
        );
    }
    let found = offered
        .iter()
        .find(|parameter| parameter.address == address)
        .unwrap_or_else(|| panic!("no decay among {offered:?}"));
    assert_eq!(
        (found.minimum, found.maximum),
        (decay.minimum, decay.maximum)
    );
    assert!((found.value.unwrap() - own).abs() < 1e-3);

    let spec = UnitSpec::from(&saved).driven(Arc::from([address]));
    let mut worker = ChainWorker::prepare(&[spec], config(false)).expect("prepare driven");
    assert!(worker.units()[0].missing.is_empty());
    let value = |worker: &mut ChainWorker| {
        let parameters = worker.parameters(0).expect("read parameters");
        let found = parameters.iter().find(|p| p.address == address);
        found.and_then(|parameter| parameter.value).unwrap()
    };
    let event = ParameterEvent::new(0, 0, address, found.minimum);
    scheduled(&mut worker, &[(0, event)]);
    assert!((value(&mut worker) - found.minimum).abs() < 1e-3);
    worker.drive(0, &[]).unwrap();
    assert!((value(&mut worker) - own).abs() < 1e-3);
    worker.close().unwrap();
}

#[test]
fn au_instrument_host_separates_catalogues_and_chain_types() {
    let instruments = instrument_catalogue();
    let instrument = compatible_instrument(&instruments);
    let effects = plugin::enumerate().expect("scan installed Audio Unit effects");
    assert!(
        instruments
            .iter()
            .all(|component| au(component).component_type == INSTRUMENT)
    );
    assert!(effects.iter().all(|component| {
        matches!(
            &au(component).component_type.to_be_bytes(),
            b"aufx" | b"aumf"
        )
    }));

    let fx = unit(find(&effects, &[*b"lpas", *b"hpas"]), Arc::from([]));
    let voice = unit(instrument, Arc::from([]));
    for units in [
        [voice.clone(), fx.clone()],
        [fx.clone(), voice.clone()],
        [voice.clone(), voice],
    ] {
        assert!(matches!(
            ChainWorker::prepare(&units, config(false)),
            Err(Error::Invalid(_) | Error::Unit { .. })
        ));
    }
    let wrong_version = unit(&other_version(instrument), Arc::from([]));
    assert!(matches!(
        plugin::probe(&wrong_version, config(false)),
        Err(Error::VersionMismatch(_))
    ));
    assert!(matches!(
        ChainWorker::prepare(&[wrong_version], config(false)),
        Err(Error::VersionMismatch(_))
    ));

    let mut worker = ChainWorker::prepare(&[fx], config(false)).expect("prepare effect worker");
    assert!(matches!(
        instrument_block(&mut worker, 1, 0, &[midi(0, [0x90, 60, 100])]),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(worker.factory_presets(), Err(Error::Invalid(_))));
    let mut output = [f32::NAN; BLOCK * 2];
    worker
        .process(1, 0, 0, &[0.; BLOCK * 2], None, &mut output)
        .expect("rejected MIDI did not advance the effect worker");
    assert!(output.iter().all(|sample| sample.is_finite()));
    assert!(peak(&output) <= SILENT_PEAK);
    worker.close().unwrap();
}

#[test]
fn au_instrument_host_schedules_midi_resets_and_recovers_after_crash() {
    let components = instrument_catalogue();
    let component = compatible_instrument(&components);
    let spec = unit(component, Arc::from([]));
    let mut worker = ChainWorker::prepare(std::slice::from_ref(&spec), config(false))
        .expect("prepare instrument worker");

    let mut untouched = [0.5; BLOCK * 2];
    assert!(matches!(
        worker.process(4, 0, 0, &[0.; BLOCK * 2], None, &mut untouched),
        Err(Error::Invalid(_))
    ));
    assert_eq!(untouched, [0.5; BLOCK * 2]);
    let before = instrument_block(&mut worker, 4, 0, &[]).unwrap();
    assert!(
        peak(&before) <= SILENT_PEAK,
        "instrument sounded before any MIDI"
    );
    // Send the note in a block with a nonzero host sample clock to exercise absolute scheduling.
    let onset = instrument_block(&mut worker, 4, 1, &[midi(127, [0x90, 60, 100])]).unwrap();
    assert!(
        peak(&onset[..127 * 2]) <= SILENT_PEAK,
        "instrument sounded before the scheduled offset"
    );

    let held_by_pedal = instrument_block(
        &mut worker,
        4,
        2,
        &[midi(0, [0xb0, 64, 127]), midi(127, [0x80, 60, 0])],
    )
    .expect("schedule pedal down and note off in the following block");
    let mut sounding = peak(&held_by_pedal[127 * 2..]);
    for sequence in 3..16 {
        let output = instrument_block(&mut worker, 4, sequence, &[])
            .expect("render the sustain between MIDI events");
        sounding = sounding.max(peak(&output));
    }
    assert!(
        sounding > AUDIBLE_PEAK,
        "no finite audible pedal-sustained note"
    );
    assert!(matches!(worker.factory_presets(), Err(Error::Invalid(_))));
    assert!(matches!(
        worker.select_factory_preset(0),
        Err(Error::Invalid(_))
    ));

    // Reset while the pedal is still down; the scheduled and sounding notes must not carry over.
    worker.reset(5).expect("reset the sounding instrument");
    assert!(matches!(
        instrument_block(&mut worker, 4, 16, &[]),
        Err(Error::Invalid(_))
    ));
    for sequence in 0..4 {
        let silent = instrument_block(&mut worker, 5, sequence, &[]).unwrap();
        assert!(
            peak(&silent) <= SILENT_PEAK,
            "a note from before reset survived in block {sequence}"
        );
    }

    worker
        .kill_host_for_test()
        .expect("terminate only the instrument child");
    assert!(matches!(
        instrument_block(&mut worker, 5, 4, &[]),
        Err(Error::Crash(_))
    ));
    let mut replacement =
        ChainWorker::prepare(&[spec], config(false)).expect("restart in a new isolated process");
    assert!(
        default_note_peak(&mut replacement).unwrap() > AUDIBLE_PEAK,
        "replacement worker did not sound after the previous child crashed"
    );
    replacement.close().unwrap();
}

// Compare early stereo energy and first differences, not raw PCM: many synths start their
// oscillators at a different phase each time. Coarse features still distinguish the fixture's
// selected sounds without assuming sample-identical output.
fn preset_response(worker: &mut ChainWorker) -> [f64; 8] {
    let on = [midi(127, [0x90, 60, 100])];
    let mut previous = [0.; 2];
    let mut response = [0_f64; 8];
    for sequence in 0..24 {
        let events = if sequence == 0 { &on[..] } else { &[] };
        let output = instrument_block(worker, 1, sequence, events).unwrap();
        let window = if sequence < 8 { 0 } else { 4 };
        for frame in output.as_chunks::<2>().0 {
            for (channel, sample) in frame.iter().copied().enumerate() {
                let sample = f64::from(sample);
                let delta = sample - previous[channel];
                previous[channel] = sample;
                response[window + 2 * channel] += sample * sample;
                response[window + 2 * channel + 1] += delta * delta;
            }
        }
    }
    response.map(f64::sqrt)
}

fn response_distance(a: &[f64; 8], b: &[f64; 8]) -> f64 {
    a.iter().zip(b).map(|(a, b)| (a - b).powi(2)).sum()
}

#[test]
fn au_instrument_host_factory_presets_capture_restorable_sound() {
    let components = instrument_catalogue();
    let default = compatible_instrument(&components);
    let preferred = configured_instrument(&components);
    let mut fixture = None;
    let candidates = preferred
        .into_iter()
        .chain(std::iter::once(default).filter(|component| Some(*component) != preferred))
        .chain(
            apple_instruments(&components)
                .filter(|component| *component != default && Some(*component) != preferred),
        );
    for component in candidates {
        let mut worker =
            match ChainWorker::prepare(&[unit(component, Arc::from([]))], config(false)) {
                Ok(worker) => worker,
                Err(error) if component != default && Some(component) != preferred => {
                    eprintln!(
                        "Cannot use Apple preset fixture {}: {error}",
                        instrument_id(component)
                    );
                    continue;
                }
                Err(error) => panic!(
                    "prepare preset fixture {}: {error}",
                    instrument_id(component)
                ),
            };
        let presets = worker
            .factory_presets()
            .expect("read actual factory presets");
        let missing = (0..=presets.len() as i64)
            .find(|number| presets.iter().all(|preset| preset.number != *number))
            .unwrap();
        for number in [-1, missing] {
            assert!(matches!(
                worker.select_factory_preset(number),
                Err(Error::Invalid(_) | Error::Unit { .. })
            ));
        }
        worker.close().unwrap();
        if let [first, second, ..] = presets.as_slice() {
            fixture = Some((component, [first.number, second.number]));
            break;
        }
    }
    let Some((component, numbers)) = fixture else {
        eprintln!(
            "Actual AU preset switching unverified: no compatible Apple or FOIL_TEST_AU_ID \
             fixture exposes two factory presets. Factory listing and invalid selection were checked."
        );
        return;
    };
    assert_ne!(numbers[0], numbers[1], "duplicate factory preset numbers");

    let captured = numbers.map(|number| {
        let mut source = ChainWorker::prepare(&[unit(component, Arc::from([]))], config(false))
            .expect("prepare disposable preset selection worker");
        let state = source
            .select_factory_preset(number)
            .expect("capture selected preset's document state");
        assert!(
            state.starts_with(b"bplist00"),
            "missing preset document state"
        );
        assert!(matches!(
            instrument_block(&mut source, 1, 0, &[midi(127, [0x90, 60, 100])]),
            Err(Error::Invalid(_))
        ));
        source.close().unwrap();

        let mut restored = ChainWorker::prepare(&[unit(component, state.clone())], config(false))
            .expect("reload captured state into a separate isolated worker");
        let round_trip_state = restored.state(0).expect("recapture restored document");
        let reference = preset_response(&mut restored);
        restored.close().unwrap();

        let mut round_trip =
            ChainWorker::prepare(&[unit(component, round_trip_state)], config(false))
                .expect("reload the resaved preset into another isolated worker");
        let response = preset_response(&mut round_trip);
        round_trip.close().unwrap();
        (state, reference, response)
    });

    assert!(
        captured[0].0 != captured[1].0,
        "distinct presets returned the same document state"
    );
    for (index, (_, reference, response)) in captured.iter().enumerate() {
        let own = response_distance(reference, response);
        let other = response_distance(&captured[1 - index].1, response);
        assert!(
            own < other,
            "{} preset {} did not restore its sound (own distance {own}, other {other})",
            instrument_id(component),
            numbers[index]
        );
    }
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

fn au_state(component: &PluginInfo, doc: Arc<[u8]>) -> PluginState {
    PluginState::new(component.key.clone(), component.name.as_str(), doc)
}

fn routing(session: &mut Session, operation: RoutingOp) {
    session
        .execute(Edit::Routing(RoutingEdit::new(session, operation)))
        .unwrap();
}

fn export_settings(range: Option<std::ops::Range<Time>>) -> ExportSettings {
    ExportSettings {
        mastering: true,
        range: range.map_or(ExportRange::SONG, ExportRange::Span),
        rate_hz: RATE,
        depth: ExportDepth::Float32,
    }
}

fn export(session: &Session, path: &Path, settings: ExportSettings) -> Vec<[f32; 2]> {
    export_prepared(ExportJob::prepare(session, &settings).unwrap(), path)
}

fn export_prepared(job: ExportJob, path: &Path) -> Vec<[f32; 2]> {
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
    plugin::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
    let components = plugin::enumerate().unwrap();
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
    engine.open_plugin_editor(slot, session.revision()).unwrap();
    let status = wait_for_editor(&mut engine, None, slot, true);
    assert!(status.actual.is_none());
    assert_eq!(status.state, foil_audio::PlaybackState::Stopped);
    engine.close_plugin_editor(slot).unwrap();
    wait_for_editor(&mut engine, None, slot, false);

    let mismatched = other_version(filter);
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
        .open_plugin_editor(wrong_version, session.revision())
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
fn undo_while_stopped_reaches_a_loaded_audio_unit() {
    plugin::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
    let components = plugin::enumerate().unwrap();
    let filter = find(&components, &[*b"lpas"]);
    let mut host = ChainWorker::prepare(&[unit(filter, Arc::from([]))], config(false)).unwrap();
    let states = [900., 2000.].map(|cutoff| {
        set(&mut host, FILTER_CUTOFF, cutoff);
        host.state(0).unwrap()
    });
    host.close().unwrap();
    let mut session = Session::empty();
    session.execute(Edit::AddAudioTrack).unwrap();
    let channel = session.channels()[0].id();
    let insert = RoutingOp::Insert {
        channel,
        index: 0,
        unit: au_state(filter, Arc::clone(&states[0])),
    };
    routing(&mut session, insert);
    let device = session.channel(channel).unwrap().inserts()[0];
    let (mut engine, mut output) = playback();
    engine.set_project(&session).unwrap();
    engine
        .open_plugin_editor(device, session.revision())
        .unwrap();
    wait_for_editor(&mut engine, Some(&mut output), device, true);
    let edit = RoutingOp::State {
        channel,
        device,
        state: Arc::clone(&states[1]),
        own: Arc::default(),
        version: None,
    };
    routing(&mut session, edit);
    engine.sync_mix(&session, None).unwrap();
    for (undo, cutoff) in [(false, 2000.), (true, 900.)] {
        if undo {
            session.execute(Edit::Undo).unwrap();
            engine.sync_mix(&session, None).unwrap();
        }
        wait_for_audio_status(
            || {
                let list = engine.plugin_parameters(device).unwrap();
                let list = wait_for_audio_status(
                    || {
                        output.pump();
                        assert!(engine.poll().effect_slots[0].editor_open, "it was replaced");
                        list.try_recv().ok()
                    },
                    Option::is_some,
                );
                let list = list.unwrap().unwrap();
                let found = list.iter().find(|item| item.address == FILTER_CUTOFF);
                found.unwrap().value.unwrap()
            },
            |value| (value - cutoff).abs() < 1.,
        );
    }
    engine.close_plugin_editor(device).unwrap();
    wait_for_editor(&mut engine, Some(&mut output), device, false);
}

#[test]
fn a_queued_insert_then_removal_restores_the_dry_path() {
    plugin::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
    let components = plugin::enumerate().unwrap();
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
    plugin::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
    let components = plugin::enumerate().unwrap();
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
    engine
        .open_plugin_editor(device, session.revision())
        .unwrap();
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

    let serial = engine.request_plugin_editor_flush().unwrap();
    let (_, status) = wait_for_audio_status(
        || {
            let block = advance(&mut output);
            assert!(block.iter().any(|sample| sample[0].abs() > 0.05));
            (
                engine.poll_plugin_editor_flush(serial).unwrap(),
                engine.poll(),
            )
        },
        |(flushed, _)| *flushed,
    );
    assert_eq!(status.effect_slots[0].dropouts, 0);
    engine.close_plugin_editor(device).unwrap();
    wait_for_editor(&mut engine, Some(&mut output), device, false);
}

#[test]
fn playback_insert_matches_offline_range_and_explicit_bypass_is_dry() {
    plugin::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
    let components = plugin::enumerate().unwrap();
    let filter = find(&components, &[*b"lpas", *b"hpas"]);
    let mut editor = ChainWorker::prepare(&[unit(filter, Arc::from([]))], config(false)).unwrap();
    set(&mut editor, FILTER_CUTOFF, 900.);
    let state = editor.state(0).unwrap();
    editor.close().unwrap();
    let rate = if au(filter).subtype.to_be_bytes() == *b"lpas" {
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
    engine.open_plugin_editor(slot, session.revision()).unwrap();
    let opened = wait_for_editor(&mut engine, Some(&mut output), slot, true);
    assert!(opened.actual.is_none());
    assert_eq!(output.output_starts(), 0);
    engine.close_plugin_editor(slot).unwrap();
    let closed = wait_for_editor(&mut engine, Some(&mut output), slot, false);

    engine.play().unwrap();
    while output.pump() {}
    let status = engine.poll();
    assert_eq!(
        status.plugin_editor_sequence, closed.plugin_editor_sequence,
        "Play replaced the editor's worker"
    );
    let latency = status.effects_latency_frames as usize;
    assert_eq!(
        latency,
        512 + (plugin::probe(&unit(filter, Arc::from([])), config(false))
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
    engine.open_plugin_editor(slot, session.revision()).unwrap();
    let reopened = wait_for_editor(&mut engine, Some(&mut output), slot, true);
    assert!(reopened.actual.is_none());
    engine.close_plugin_editor(slot).unwrap();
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
    plugin::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
    let components = plugin::enumerate().unwrap();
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
                    None,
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
    plugin::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
    let components = plugin::enumerate().unwrap();
    let delay = find(&components, &[*b"dely", *b"sdly", *b"mrev"]);
    let mut worker = ChainWorker::prepare(&[unit(delay, Arc::from([]))], config(false)).unwrap();
    match &au(delay).subtype.to_be_bytes() {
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
    if au(delay).subtype.to_be_bytes() != *b"mrev" {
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
            unit: PluginState::new(
                PluginKey::AudioUnit {
                    component: AuKey::new(
                        EFFECT,
                        u32::from_be_bytes(*b"NONE"),
                        u32::from_be_bytes(*b"Foil"),
                    ),
                    version: 0,
                },
                "Missing fixture unit",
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

const INSTRUMENT_FRAMES: usize = 2 * RATE as usize;
const FIRST_NOTE_FRAME: usize = 6000; // 240 pulses at 120 BPM.
const WAV_MARKER_FRAME: usize = 2035;

fn add_instrument(session: &mut Session, unit: PluginState, mut cc: Vec<CcInput>) -> ChannelId {
    session.execute(Edit::SetTempo(120)).unwrap();
    cc.extend([CcInput::new(0, 64, 480, 127), CcInput::new(0, 64, 1152, 0)]);
    let clip = MidiClipInput::new(
        "Instrument score",
        0,
        3840,
        vec![
            NoteInput::new(0, 60, 240, 720, 100),
            NoteInput::new(0, 67, 1536, 600, 80),
        ],
        cc,
    );
    session
        .execute(Edit::Midi(MidiEdit::new_plugin_track(session, unit, clip)))
        .unwrap();
    session
        .channels()
        .iter()
        .rev()
        .find(|channel| channel.is_instrument())
        .unwrap()
        .id()
}

fn add_reference_wav(session: &mut Session, path: &Path) -> (ChannelId, Vec<[f32; 2]>) {
    let mut pcm = vec![[0.; 2]; INSTRUMENT_FRAMES];
    pcm[WAV_MARKER_FRAME] = [0.25, -0.125];
    pcm[12_000] = [-0.0625, 0.125];
    pcm[42_000] = [0.125, 0.0625];
    (add_wav(session, path, &pcm), pcm)
}

fn time_range(first: usize, end: usize) -> std::ops::Range<Time> {
    Time::from_frames(first as u64, RATE).unwrap()..Time::from_frames(end as u64, RATE).unwrap()
}

fn live_chain_latency(spec: &UnitSpec) -> usize {
    let probed = plugin::probe(spec, config(false)).unwrap();
    2 * BLOCK + (probed.latency_seconds * f64::from(RATE)).round() as usize
}

fn delta_pcm(a: &[[f32; 2]], b: &[[f32; 2]]) -> f32 {
    assert_eq!(a.len(), b.len());
    a.as_flattened()
        .iter()
        .zip(b.as_flattened())
        .map(|(a, b)| (a - b).abs())
        .fold(0., f32::max)
}

fn max_stereo(pcm: &[[f32; 2]]) -> f32 {
    assert!(pcm.as_flattened().iter().all(|value| value.is_finite()));
    peak(pcm.as_flattened())
}

fn stereo_rms(pcm: &[[f32; 2]]) -> [f64; 2] {
    std::array::from_fn(|side| {
        let energy = pcm.iter().map(|p| f64::from(p[side]).powi(2)).sum::<f64>();
        (energy / pcm.len() as f64).sqrt()
    })
}

fn first_audible(pcm: &[[f32; 2]]) -> usize {
    pcm.iter()
        .position(|sample| peak(sample) > AUDIBLE_PEAK)
        .expect("instrument never sounded")
}

fn assert_instrument_pcm(a: &[[f32; 2]], b: &[[f32; 2]], deterministic: bool) {
    assert_eq!(a.len(), b.len());
    assert!(max_stereo(a) > AUDIBLE_PEAK && max_stereo(b) > AUDIBLE_PEAK);
    if deterministic {
        let error = delta_pcm(a, b);
        assert!(error <= 1e-5, "maximum sample error: {error}");
    } else {
        let (a_onset, b_onset) = (first_audible(a), first_audible(b));
        assert!(
            a_onset.abs_diff(b_onset) <= 64,
            "onsets {a_onset} / {b_onset}"
        );
        for (a, b) in a.chunks(6000).zip(b.chunks(6000)) {
            for (a, b) in stereo_rms(a).into_iter().zip(stereo_rms(b)) {
                assert!(
                    (a - b).abs() <= a.max(b) * 0.25 + 1e-5,
                    "channel RMS {a} / {b}"
                );
            }
        }
    }
}

fn subtract_wav(pcm: &[[f32; 2]], reference: &[[f32; 2]]) -> Vec<[f32; 2]> {
    assert_eq!(pcm.len(), reference.len());
    pcm.iter()
        .zip(reference)
        .map(|(a, b)| [a[0] - b[0], a[1] - b[1]])
        .collect()
}

#[test]
fn au_instrument_render_aligns_live_wav_and_prerolled_exports() {
    let components = instrument_catalogue();
    let component = compatible_instrument(&components);
    let spec = unit(component, Arc::from([]));
    // Establish phase repeatability outside the arrangement, so an arrangement regression cannot
    // itself relax the PCM comparison.
    let direct = || {
        let mut worker = ChainWorker::prepare(std::slice::from_ref(&spec), config(true)).unwrap();
        let mut pcm = instrument_block(&mut worker, 1, 0, &[midi(127, [0x90, 60, 100])])
            .unwrap()
            .to_vec();
        for sequence in 1..16 {
            pcm.extend(instrument_block(&mut worker, 1, sequence, &[]).unwrap());
        }
        worker.close().unwrap();
        assert!(peak(&pcm) > AUDIBLE_PEAK);
        pcm
    };
    let deterministic = direct()
        .iter()
        .zip(direct())
        .all(|(a, b)| (a - b).abs() <= 1e-6);
    if !deterministic {
        eprintln!(
            "{} is not sample-repeatable; checking onset and stereo RMS",
            component.name
        );
    }

    let effects = plugin::enumerate().unwrap();
    let filter = find(&effects, &[*b"lpas", *b"hpas"]);
    let mut worker = ChainWorker::prepare(&[unit(filter, Arc::from([]))], config(false)).unwrap();
    set(&mut worker, FILTER_CUTOFF, 1500.);
    let filter_state = worker.state(0).unwrap();
    worker.close().unwrap();
    let filter_latency = live_chain_latency(&unit(filter, Arc::clone(&filter_state)));
    let note_latency = live_chain_latency(&spec);

    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let track = add_instrument(&mut session, au_state(component, Arc::from([])), vec![]);
    let (_, reference) = add_reference_wav(&mut session, &dir.path().join("reference.wav"));
    let excerpt_start = RATE as usize / 4;
    let excerpt_end = 3 * excerpt_start;
    let mut insert_only_rms = None;
    let mut return_bus = None;

    for processing in 0..=2 {
        let expected_latency = note_latency + processing * filter_latency;
        if processing == 1 {
            routing(
                &mut session,
                RoutingOp::Insert {
                    channel: track,
                    index: 0,
                    unit: au_state(filter, Arc::clone(&filter_state)),
                },
            );
        } else if processing == 2 {
            routing(
                &mut session,
                RoutingOp::AddReturn {
                    source: Some(track),
                    unit: au_state(filter, Arc::clone(&filter_state)),
                },
            );
            let bus = session
                .channels()
                .iter()
                .find(|channel| matches!(channel.id(), ChannelId::Fx(_)))
                .unwrap()
                .id();
            return_bus = Some(bus);
            routing(
                &mut session,
                RoutingOp::SendMode {
                    source: track,
                    target: bus,
                    enabled: true,
                    pre_fader: false,
                    pan_locked: true,
                },
            );
            for (pulse, value) in [(128, 0.), (1100, -18.), (2700, -6.)] {
                let edit = AutomationEdit::new(
                    &session,
                    Param::Gain(track),
                    AutomationOp::Insert(AutomationPoint::new(pulse, value, Interpolation::Linear)),
                );
                session.execute(Edit::Automation(edit)).unwrap();
            }
        }
        let full = export(
            &session,
            &dir.path().join(format!("full-{processing}.wav")),
            export_settings(None),
        );
        assert_eq!(full.len(), INSTRUMENT_FRAMES);
        assert_eq!(full[WAV_MARKER_FRAME], reference[WAV_MARKER_FRAME]);
        let score = subtract_wav(&full, &reference);
        assert!(max_stereo(&score[..FIRST_NOTE_FRAME]) <= SILENT_PEAK);
        let onset = first_audible(&score);
        assert!(
            (FIRST_NOTE_FRAME..FIRST_NOTE_FRAME + 512).contains(&onset),
            "onset {onset}"
        );
        // The Note Off at 24,000 falls under sustain, while the gain approaches −18 dB.
        let sustained = stereo_rms(&score[23_000..27_000])[0];
        if let Some(unchanged) = insert_only_rms {
            assert!(
                sustained < unchanged * 0.65,
                "post-fader path ignored attenuation"
            );
            let bus = return_bus.unwrap();
            session.execute(Edit::Mute(bus)).unwrap();
            let dry = export(
                &session,
                &dir.path().join("return-muted.wav"),
                export_settings(None),
            );
            session.execute(Edit::Mute(bus)).unwrap();
            let dry = subtract_wav(&dry, &reference);
            // Signal paths can match live/offline even when both omit the send.
            let dry_rms = stereo_rms(&dry[7000..11_000])[0];
            let wet_rms = stereo_rms(&score[7000..11_000])[0];
            assert!(
                (wet_rms - dry_rms).abs() > dry_rms * 0.1,
                "return had no audible effect"
            );
        }
        if processing == 1 {
            insert_only_rms = Some(sustained);
        }
        let excerpt = export(
            &session,
            &dir.path().join(format!("excerpt-{processing}.wav")),
            export_settings(Some(time_range(excerpt_start, excerpt_end))),
        );
        let excerpt = subtract_wav(&excerpt, &reference[excerpt_start..excerpt_end]);
        assert_instrument_pcm(&excerpt, &score[excerpt_start..excerpt_end], deterministic);

        let (mut engine, mut output) = playback();
        engine.set_project(&session).unwrap();
        engine.play().unwrap();
        while output.pump() {}
        let status = engine.poll();
        assert_eq!(status.effects_error, None);
        assert_eq!(status.effects_latency_frames as usize, expected_latency);
        assert_eq!(status.effect_slots.len(), processing + 1);
        assert!(
            status
                .effect_slots
                .iter()
                .all(|slot| slot.state == EffectSlotState::Prepared)
        );

        let mut live = vec![[f32::NAN; 2]; expected_latency + INSTRUMENT_FRAMES];
        render(&mut output, &mut live, 0);
        assert_eq!(max_stereo(&live[..expected_latency]), 0.);
        assert_eq!(
            live[expected_latency + WAV_MARKER_FRAME],
            reference[WAV_MARKER_FRAME]
        );
        let live_score = subtract_wav(&live[expected_latency..], &reference);
        assert_instrument_pcm(&live_score, &score, deterministic);
        let status = engine.poll();
        assert_eq!(status.position_frames, Some(INSTRUMENT_FRAMES as u64));
        assert!(
            status
                .effect_slots
                .iter()
                .all(|slot| slot.dropouts == 0 && slot.failure.is_none())
        );

        if processing == 0 {
            // The original Note Off has passed and the second note hasn't started.
            // A regular seek must retrigger the first note from the restored sustain state.
            engine.seek(Time::from_frames(25_000, RATE).unwrap());
            engine.play().unwrap();
            while output.pump() {}
            let mut chased = vec![[f32::NAN; 2]; expected_latency + 2048];
            render(&mut output, &mut chased, live.len() as u64);
            assert_eq!(max_stereo(&chased[..expected_latency]), 0.);
            assert!(max_stereo(&chased[expected_latency..]) > AUDIBLE_PEAK);
        }
    }

    session.execute(Edit::Mute(track)).unwrap();
    let muted = export(
        &session,
        &dir.path().join("instrument-muted.wav"),
        export_settings(None),
    );
    assert_eq!(
        muted, reference,
        "muted instrument fed the dry mix or a return"
    );
}

#[test]
fn au_instrument_render_snapshots_and_excludes_missing_instruments() {
    let components = instrument_catalogue();
    let component = compatible_instrument(&components);
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let track = add_instrument(&mut session, au_state(component, Arc::from([])), vec![]);
    let (wav, reference) = add_reference_wav(&mut session, &dir.path().join("reference.wav"));
    let prepared = ExportJob::prepare(&session, &export_settings(None)).unwrap();
    let range = time_range(0, RATE as usize / 2);
    let mut cache = AuditionCache::default();
    let audition = |session: &Session, solo, cache: &mut AuditionCache| {
        AuditionJob::prepare(session, session, range.clone(), RATE, solo)
            .unwrap()
            .render(cache, || false, |_, _| {})
    };
    let original = audition(&session, None, &mut cache).unwrap().report();
    assert!(original.original[0].true_peak_dbtp().is_finite());

    let missing = "Missing arrangement instrument";
    routing(
        &mut session,
        RoutingOp::SetInstrument {
            channel: track,
            unit: Some(PluginState::new(
                PluginKey::AudioUnit {
                    component: AuKey::new(
                        INSTRUMENT,
                        u32::from_be_bytes(*b"NONE"),
                        u32::from_be_bytes(*b"Foil"),
                    ),
                    version: 0,
                },
                missing,
                Arc::from([]),
            )),
        },
    );
    let captured = export_prepared(prepared, &dir.path().join("captured.wav"));
    assert!(max_stereo(&captured[FIRST_NOTE_FRAME..11_000]) > AUDIBLE_PEAK);

    let failed = dir.path().join("failed.wav");
    let job = ExportJob::prepare(&session, &export_settings(None)).unwrap();
    assert!(
        matches!(job.start(&failed, None), Err(ExportError::Effects(e)) if e.contains(missing))
    );
    assert!(!failed.exists());
    assert!(
        matches!(audition(&session, None, &mut cache), Err(AuditionError::Effects(e)) if e.contains(missing))
    );

    let pair = audition(&session, Some(wav), &mut cache).unwrap();
    let (mut engine, mut output) = playback();
    engine.start_audition(pair, false).unwrap();
    while output.pump() {}
    let mut solo = vec![[f32::NAN; 2]; RATE as usize / 2];
    render(&mut output, &mut solo, 0);
    assert_eq!(
        solo,
        reference[..solo.len()],
        "A/B solo retained the first source slot"
    );

    let device = session.channel(track).unwrap().instrument_device().unwrap();
    let (mut engine, mut output) = playback();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    while output.pump() {}
    let status = engine.poll();
    assert!(status.effect_slots.iter().any(|slot| slot.device == device
        && slot.state == EffectSlotState::Failed
        && slot.failure == Some(EffectFailureKind::Missing)));
    let latency = status.effects_latency_frames as usize;
    let mut live = vec![[f32::NAN; 2]; latency + 14_000];
    render(&mut output, &mut live, 0);
    assert_eq!(
        &live[latency..],
        &reference[..14_000],
        "failed AU substituted PCM or stopped a different track"
    );
}

#[test]
fn au_instrument_render_audition_cache_invalidates_same_slot_and_name_on_tone_edit() {
    let components = instrument_catalogue();
    let component = compatible_instrument(&components);
    let sampler = AuKey::new(INSTRUMENT, u32::from_be_bytes(*b"samp"), APPLE);
    if au(component) != sampler {
        eprintln!("AUSampler parameter-state A/B verification requires compatible Apple AUSampler");
        return;
    }

    let mut editor =
        ChainWorker::prepare(&[unit(component, Arc::from([]))], config(false)).unwrap();
    let before = editor.state(0).unwrap();
    set(&mut editor, SAMPLER_GAIN, -24.);
    let after = editor.state(0).unwrap();
    editor.close().unwrap();
    assert_ne!(before, after, "AUSampler didn't capture its edited gain");

    let mut session = Session::empty();
    let track = add_instrument(&mut session, au_state(component, before), vec![]);
    let device = session.channel(track).unwrap().instrument_device().unwrap();
    let range = time_range(6500, 20_000);
    let audition = |session: &Session, cache: &mut AuditionCache| {
        AuditionJob::prepare(session, session, range.clone(), RATE, None)
            .unwrap()
            .render(cache, || false, |_, _| {})
            .unwrap()
            .report()
            .original
            .map(|side| side.true_peak_dbtp())
    };
    let mut cache = AuditionCache::default();
    let original = audition(&session, &mut cache);
    assert!(original[0].is_finite() && original[1].is_finite());

    routing(
        &mut session,
        RoutingOp::State {
            channel: track,
            device,
            state: after,
            own: Arc::default(),
            version: None,
        },
    );
    let changed = audition(&session, &mut cache);
    assert!(changed.iter().all(|peak| peak.is_finite()));
    assert!(
        original[0] - changed[0] > 12.,
        "stale A: {original:?} vs {changed:?}"
    );
    assert!(
        original[1] - changed[1] > 12.,
        "B did not restore the new state: {original:?} vs {changed:?}"
    );
}

#[test]
fn au_instrument_render_midi_overflow_is_silent_and_never_publishes_partial_wav() {
    let components = instrument_catalogue();
    let component = compatible_instrument(&components);
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    // Three successive pulses fit in one 256-frame block at 48 kHz. No duplicate
    // (pulse, channel, controller) pairs and no pedals or channel-mode commands.
    let cc = (1600..1603)
        .flat_map(|pulse| {
            (0..16).flat_map(move |channel| {
                (1..112)
                    .filter(|&controller| controller != 64)
                    .map(move |controller| CcInput::new(channel, controller, pulse, 0))
            })
        })
        .collect();
    let track = add_instrument(&mut session, au_state(component, Arc::from([])), cc);
    let (_, reference) = add_reference_wav(&mut session, &dir.path().join("reference.wav"));
    let device = session.channel(track).unwrap().instrument_device().unwrap();

    let destination = dir.path().join("existing.wav");
    let existing = b"existing file must survive";
    std::fs::write(&destination, existing).unwrap();
    let job = ExportJob::prepare(&session, &export_settings(None)).unwrap();
    let run = job
        .start(&destination, None)
        .unwrap()
        .advance(4096)
        .unwrap();
    assert!(!run.is_complete());
    let result = run.advance(INSTRUMENT_FRAMES as u64);
    assert!(
        matches!(result, Err(ExportError::Effects(e)) if e.contains(&component.name) && e.to_lowercase().contains("overflow"))
    );
    assert_eq!(std::fs::read(&destination).unwrap(), existing);
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        2,
        "partial WAV leaked"
    );

    let (mut engine, mut output) = playback();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    while output.pump() {}
    let latency = engine.poll().effects_latency_frames as usize;
    let mut live = vec![[f32::NAN; 2]; latency + 44_000];
    render(&mut output, &mut live, 0);
    assert!(max_stereo(&live[latency + FIRST_NOTE_FRAME..latency + 11_000]) > AUDIBLE_PEAK);
    assert_eq!(&live[latency + 41_000..], &reference[41_000..44_000]);
    let status = engine.poll();
    assert!(status.effect_slots.iter().any(|slot| {
        slot.device == device
            && slot.state == EffectSlotState::Failed
            && slot
                .reason
                .as_ref()
                .is_some_and(|reason| reason.to_lowercase().contains("overflow"))
    }));
}

// Used only in isolated test subprocesses. Do not match hosts in another test or the user's app.
fn test_host_pids() -> Vec<u32> {
    let host = Path::new(env!("CARGO_BIN_EXE_foil-app"))
        .canonicalize()
        .unwrap();
    let ps = Command::new("/bin/ps")
        .args(["-ww", "-axo", "pid=,ppid=,command="])
        .output()
        .unwrap();
    assert!(ps.status.success());
    let mut children: Vec<u32> = String::from_utf8_lossy(&ps.stdout)
        .lines()
        .filter_map(|line| {
            let (pid, rest) = line.trim_start().split_once(char::is_whitespace)?;
            let (ppid, command) = rest.trim_start().split_once(char::is_whitespace)?;
            let path = command.trim().strip_suffix(" --foil-au-host")?;
            if ppid.parse::<u32>().ok()? != std::process::id() || Path::new(path) != host {
                return None;
            }
            pid.parse().ok()
        })
        .collect();
    children.sort_unstable();
    children
}

fn kill_arrangement_host() {
    let children = test_host_pids();
    let [pid] = children.as_slice() else {
        panic!("expected exactly one test host: {children:?}");
    };
    assert!(*pid > 1);
    let status = Command::new("/bin/kill")
        .args(["-KILL", &pid.to_string()])
        .status()
        .unwrap();
    assert!(
        status.success(),
        "could not terminate the isolated test host"
    );
}

#[test]
fn au_instrument_render_crashed_host_stays_silent_and_discards_unfinished_wav() {
    const ISOLATED: &str = "FOIL_AU_RENDER_CRASH_CHILD";
    if std::env::var_os(ISOLATED).is_none() {
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "au_instrument_render_crashed_host_stays_silent_and_discards_unfinished_wav",
                "--nocapture",
            ])
            .env(ISOLATED, "1")
            .status()
            .unwrap();
        assert!(status.success(), "isolated crash check: {status}");
        return;
    }

    let components = instrument_catalogue();
    let component = compatible_instrument(&components);
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let track = add_instrument(&mut session, au_state(component, Arc::from([])), vec![]);
    let (_, reference) = add_reference_wav(&mut session, &dir.path().join("reference.wav"));
    let device = session.channel(track).unwrap().instrument_device().unwrap();
    {
        let (mut engine, mut output) = playback();
        engine.set_project(&session).unwrap();
        engine.play().unwrap();
        while output.pump() {}
        let latency = engine.poll().effects_latency_frames as usize;
        let cut = latency + 9500;
        let mut before = vec![[f32::NAN; 2]; cut];
        render(&mut output, &mut before, 0);
        assert!(max_stereo(&before[latency + FIRST_NOTE_FRAME..]) > AUDIBLE_PEAK);
        kill_arrangement_host();

        let mut after = [[f32::NAN; 2]; 4097];
        // Let the control side observe the real socket failure before requesting a large callback.
        render(&mut output, &mut after[..768], cut as u64);
        let status = engine.poll();
        assert!(status.effect_slots.iter().any(|slot| slot.device == device
            && slot.state == EffectSlotState::Failed
            && slot.failure == Some(EffectFailureKind::Crash)));
        callback(|| output.render(after.as_flattened_mut(), 2));
        let start = cut + 768 - latency;
        assert_eq!(after, reference[start..start + after.len()]);
    }

    let path = dir.path().join("crashed.wav");
    let job = ExportJob::prepare(&session, &export_settings(None)).unwrap();
    let run = job.start(&path, None).unwrap().advance(8192).unwrap();
    assert!(!run.is_complete());
    kill_arrangement_host();
    assert!(matches!(
        run.advance(INSTRUMENT_FRAMES as u64),
        Err(ExportError::Effects(e)) if e.contains(&component.name)
    ));
    assert!(!path.exists());
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        1,
        "crashed export leaked a temp file"
    );
}

fn live_sampler(components: &[PluginInfo]) -> &PluginInfo {
    let apple_sampler = AuKey::new(INSTRUMENT, u32::from_be_bytes(*b"samp"), APPLE);
    let sampler = components
        .iter()
        .find(|c| au(c) == apple_sampler)
        .expect("real live AU verification requires Apple's registered AUSampler");
    let spec = unit(sampler, Arc::from([]));
    plugin::probe(&spec, config(false)).expect("probe AUSampler at 48 kHz with stereo output");
    let mut worker = ChainWorker::prepare(&[spec], config(false)).unwrap();
    assert!(
        default_note_peak(&mut worker).unwrap() > AUDIBLE_PEAK,
        "AUSampler registered and probed, but produced no sound"
    );
    worker.close().unwrap();
    sampler
}

fn sampler_route(track: ChannelId, source: MidiInputSource) -> MidiInputRoute {
    MidiInputRoute {
        track,
        source,
        channel: Some(0),
        monitor: true,
        mode: MidiRecordMode::Merge,
    }
}

fn frame_ns(frame: u64) -> u64 {
    frame * 1_000_000_000 / u64::from(RATE)
}

fn keyboard(engine: &mut AudioEngine, frame: u64, bytes: [u8; 3]) {
    engine
        .send_midi_at(MidiMessage::from_bytes(&bytes).unwrap(), frame_ns(frame))
        .unwrap();
}

fn monitored_pcm(output: &mut ManualOutput, next: &mut u64, frames: usize) -> Vec<[f32; 2]> {
    let mut pcm = vec![[f32::NAN; 2]; frames];
    for block in pcm.chunks_mut(128) {
        while output.pump() {}
        callback(|| output.render_at(block.as_flattened_mut(), 2, frame_ns(*next)));
        *next += block.len() as u64;
    }
    while output.pump() {}
    pcm
}

fn preview_on(pitch: u8) -> MidiMessage {
    MidiMessage::from_bytes(&[0x90, pitch, 100]).unwrap()
}

#[test]
fn au_instrument_preview_uses_saved_tone_outside_mix_recording_and_export() {
    let components = instrument_catalogue();
    let sampler = live_sampler(&components);
    let mut host = ChainWorker::prepare(&[unit(sampler, Arc::from([]))], config(false)).unwrap();
    set(&mut host, SAMPLER_GAIN, -24.);
    let tone = host.state(0).unwrap();
    host.close().unwrap();
    let mut reference =
        ChainWorker::prepare(&[unit(sampler, Arc::clone(&tone))], config(false)).unwrap();
    let expected_peak = default_note_peak(&mut reference).unwrap() * 0.25;
    reference.close().unwrap();
    assert!(expected_peak > AUDIBLE_PEAK);

    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let track = add_instrument(&mut session, au_state(sampler, tone), vec![]);
    for channel in [track, ChannelId::Master] {
        session
            .execute(Edit::Set(Param::Gain(channel), -48.))
            .unwrap();
    }
    session
        .execute(Edit::Set(Param::Pan(track), -100.))
        .unwrap();
    let (mut engine, mut output) = playback();
    engine.set_project(&session).unwrap();
    let at = Time::from_frames(64, RATE).unwrap();
    engine.seek(at);
    output.pump();

    let generation = engine
        .preview_note(&session, track, preview_on(60), false)
        .unwrap();
    let mut frame = 0;
    let pcm = monitored_pcm(&mut output, &mut frame, 4096);
    let actual_peak = max_stereo(&pcm);
    assert!(
        (expected_peak * 0.8..=expected_peak * 1.2).contains(&actual_peak),
        "expected the saved AU tone at quarter gain: {actual_peak} vs {expected_peak}"
    );
    assert!(
        pcm.iter().any(|sample| sample[1].abs() > AUDIBLE_PEAK),
        "track pan must not enter note preview"
    );
    let status = engine.poll();
    assert_eq!(status.state, PlaybackState::Stopped);
    assert_eq!(status.position(), at);
    assert!(status.meters.is_none());
    assert!(status.midi_input.is_none());
    assert_eq!(output.input_starts(), 0);
    let preview = status.preview.unwrap();
    assert_eq!(preview.generation, generation);
    assert_eq!(preview.note_track, Some(track));
    assert_eq!(preview.phase, PreviewPhase::Playing);

    // Before the score's first Note On, an export must remain silent despite the audible preview.
    let excerpt = export(
        &session,
        &dir.path().join("during-preview.wav"),
        export_settings(Some(time_range(0, 4096))),
    );
    assert_eq!(max_stereo(&excerpt), 0.);
    let _ = monitored_pcm(&mut output, &mut frame, 14_400 - 4096);
    let ended = engine.poll().preview.unwrap();
    assert_eq!(ended.phase, PreviewPhase::Ended);
    assert_eq!(ended.position_frames, 14_400);
    assert_eq!(ended.total_frames, 14_400);
    assert_eq!(max_stereo(&monitored_pcm(&mut output, &mut frame, 512)), 0.);
}

#[test]
fn au_instrument_preview_reuses_host_without_leaking_replaced_notes() {
    const ISOLATED: &str = "FOIL_AU_PREVIEW_REUSE_CHILD";
    if std::env::var_os(ISOLATED).is_none() {
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "au_instrument_preview_reuses_host_without_leaking_replaced_notes",
                "--nocapture",
            ])
            .env(ISOLATED, "1")
            .status()
            .unwrap();
        assert!(status.success(), "isolated preview reuse check: {status}");
        return;
    }

    let components = instrument_catalogue();
    let sampler = live_sampler(&components);
    let mut session = Session::empty();
    let track = add_instrument(&mut session, au_state(sampler, Arc::from([])), vec![]);
    let (mut engine, mut output) = playback();
    engine.set_project(&session).unwrap();
    let mut frame = 0;
    let first = engine
        .preview_note(&session, track, preview_on(60), true)
        .unwrap();
    let original = monitored_pcm(&mut output, &mut frame, 4096);
    assert!(max_stereo(&original) > AUDIBLE_PEAK);
    let hosts = test_host_pids();
    assert!(!hosts.is_empty(), "preview never opened a real AU host");

    let second = engine
        .preview_note(&session, track, preview_on(67), true)
        .unwrap();
    let mut block = [f32::NAN; 256];
    callback(|| output.render_at(&mut block, 2, frame_ns(frame)));
    frame += 128;
    assert_eq!(block, [0.; 256], "old queued audio escaped replacement");
    engine.stop_note_preview(first);
    let replaced = monitored_pcm(&mut output, &mut frame, 4096);
    assert!(max_stereo(&replaced) > AUDIBLE_PEAK);
    assert_eq!(engine.poll().preview.unwrap().generation, second);
    assert_eq!(
        test_host_pids(),
        hosts,
        "consecutive notes spawned another host"
    );

    // Compare against the second pitch on a fresh worker; reuse must not carry over a held voice.
    let (mut fresh_engine, mut fresh_output) = playback();
    fresh_engine.set_project(&session).unwrap();
    fresh_engine
        .preview_note(&session, track, preview_on(67), true)
        .unwrap();
    let mut fresh_frame = 0;
    let fresh = monitored_pcm(&mut fresh_output, &mut fresh_frame, 4096);
    assert_instrument_pcm(&replaced, &fresh, false);

    engine.stop_note_preview(second);
    callback(|| output.render_at(&mut block, 2, frame_ns(frame)));
    assert_eq!(block, [0.; 256], "release left queued audio audible");
    output.pump();
    assert!(engine.poll().preview.is_none());
}

#[test]
fn au_instrument_preview_fault_is_current_and_does_not_fall_back_to_piano() {
    let components = instrument_catalogue();
    let sampler = live_sampler(&components);
    let unknown_version = other_version(sampler);
    let mut session = Session::empty();
    let playable = add_instrument(&mut session, au_state(sampler, Arc::from([])), vec![]);
    let incompatible = add_instrument(
        &mut session,
        au_state(&unknown_version, Arc::from([])),
        vec![],
    );
    let (mut engine, mut output) = playback();
    engine.set_project(&session).unwrap();
    let mut frame = 0;
    let first = engine
        .preview_note(&session, playable, preview_on(60), true)
        .unwrap();
    assert!(max_stereo(&monitored_pcm(&mut output, &mut frame, 4096)) > AUDIBLE_PEAK);

    let failed = engine
        .preview_note(&session, incompatible, preview_on(60), true)
        .unwrap();
    engine.stop_note_preview(first);
    let silent = monitored_pcm(&mut output, &mut frame, 1024);
    assert_eq!(max_stereo(&silent), 0., "failed AU must stay silent");
    let status = engine.poll();
    assert_eq!(status.state, PlaybackState::Stopped);
    let preview = status.preview.unwrap();
    assert_eq!(preview.phase, PreviewPhase::Fault);
    assert_eq!(preview.generation, failed);
    assert_eq!(preview.note_track, Some(incompatible));
    assert!(
        preview
            .error
            .as_deref()
            .is_some_and(|reason| reason.contains("version mismatch")),
        "wrong preview failure: {preview:?}"
    );

    let next = engine
        .preview_note(&session, playable, preview_on(67), true)
        .unwrap();
    assert!(max_stereo(&monitored_pcm(&mut output, &mut frame, 4096)) > AUDIBLE_PEAK);
    let preview = engine.poll().preview.unwrap();
    assert_eq!(preview.phase, PreviewPhase::Playing);
    assert_eq!(preview.generation, next);
    assert_eq!(preview.note_track, Some(playable));
    assert!(preview.error.is_none());
    assert_eq!(output.input_starts(), 0);
}

#[test]
fn au_instrument_live_keyboard_uses_one_monitor_path_when_stopped() {
    let components = instrument_catalogue();
    let sampler = live_sampler(&components);
    let spec = unit(sampler, Arc::from([]));
    let native_info = plugin::probe(&spec, ChainConfig::new(RATE, 128, false))
        .expect("AUSampler must also probe at the 128-frame manual device block");
    assert!(native_info.latency_seconds <= 0.003);
    let native_latency = 256 + (native_info.latency_seconds * f64::from(RATE)).round() as usize;
    let latency_saved = live_chain_latency(&spec) - native_latency;
    let mut session = Session::empty();
    let track = add_instrument(&mut session, au_state(sampler, Arc::from([])), vec![]);
    let device = session.channel(track).unwrap().instrument_device().unwrap();

    let listen = |mode, instruments| {
        let (mut engine, mut output) = playback();
        engine.set_project(&session).unwrap();
        engine
            .set_monitoring_mode(mode, BLOCK as u32, instruments)
            .unwrap();
        engine
            .set_midi_input(Some(sampler_route(
                track,
                MidiInputSource::ComputerKeyboard,
            )))
            .unwrap();
        let mut frame = 0;
        assert_eq!(
            max_stereo(&monitored_pcm(&mut output, &mut frame, 8192)),
            0.,
            "stopped monitoring must not start the score at frame {FIRST_NOTE_FRAME}"
        );
        let before = engine.poll();
        assert_eq!(before.state, PlaybackState::Stopped);
        assert_eq!(before.monitoring_mode, mode);
        assert!(before.actual.is_some());
        assert_eq!(output.output_starts(), 1);
        assert_eq!(output.input_starts(), 0);
        assert!(
            before
                .effect_slots
                .iter()
                .any(|s| s.device == device && s.state == EffectSlotState::Prepared)
        );

        // Stamp the key inside the next render range, rather than late at a callback boundary.
        keyboard(&mut engine, frame + 127, [0x90, 60, 100]);
        let pcm = monitored_pcm(&mut output, &mut frame, 4096);
        let after = engine.poll();
        assert_eq!(after.state, PlaybackState::Stopped);
        assert_eq!(before.position_frames, after.position_frames);
        assert_eq!(after.effects_error, None);
        let native = mode == MonitoringMode::NativeDirect;
        let expected_exclusions = usize::from(native && !instruments);
        let expected_running = 1 + usize::from(native && instruments);
        let mut exclusions = 0;
        let mut running = 0;
        for chain in after.effects.iter() {
            assert_eq!(
                chain.dropouts, 0,
                "{mode:?}, instruments={instruments}: {chain:?}"
            );
            if chain.standard_monitoring {
                exclusions += 1;
                assert_eq!(chain.units.as_ref(), sampler.name.as_str());
                assert_eq!(
                    chain.error.as_deref(),
                    Some("Low-latency instrument monitoring is disabled.")
                );
            } else {
                running += 1;
                assert_eq!(
                    chain.error, None,
                    "{mode:?}, instruments={instruments}: {chain:?}"
                );
            }
        }
        assert_eq!(
            (exclusions, running),
            (expected_exclusions, expected_running),
            "{mode:?}, instruments={instruments}: {:?}",
            after.effects
        );
        let onset = first_audible(&pcm);
        assert_eq!(max_stereo(&pcm[..127]), 0.);
        (onset, stereo_rms(&pcm[onset..onset + 2048]))
    };

    let (standard, standard_rms) = listen(MonitoringMode::Standard, true);
    let (fallback, fallback_rms) = listen(MonitoringMode::NativeDirect, false);
    let (direct, direct_rms) = listen(MonitoringMode::NativeDirect, true);
    assert!(
        standard.abs_diff(fallback) <= 4,
        "mirroring disabled must retain standard latency: standard={standard}, fallback={fallback}"
    );
    assert!(
        direct < standard && (standard - direct).abs_diff(latency_saved) <= 8,
        "expected {latency_saved} frames saved: standard={standard}, direct={direct}"
    );
    for (standard, (fallback, direct)) in standard_rms
        .into_iter()
        .zip(fallback_rms.into_iter().zip(direct_rms))
    {
        // Compare loudness after aligning the onsets. Sending the note also to playback
        // would add a second voice here, even though the earliest onset was still correct.
        assert!((standard - fallback).abs() < standard * 0.1 + 1e-6);
        assert!(
            (standard - direct).abs() < standard * 0.1 + 1e-6,
            "monitor path changed or duplicated a voice: standard={standard}, direct={direct}"
        );
    }
}

#[test]
fn au_instrument_live_port_releases_on_mute_clear_monitor_off_and_disconnect() {
    let components = instrument_catalogue();
    let sampler = live_sampler(&components);
    let mut session = Session::empty();
    let track = add_instrument(&mut session, au_state(sampler, Arc::from([])), vec![]);
    let (mut engine, mut output) = playback();
    engine.set_project(&session).unwrap();
    let port = MidiPort {
        id: "test-sampler".into(),
        name: "Synthetic keys".into(),
    };
    output.set_midi_ports(vec![port.clone()]);
    let route = sampler_route(track, MidiInputSource::Port(port.clone()));
    engine.set_midi_input(Some(route.clone())).unwrap();
    let mut frame = 0;
    let send = |output: &mut ManualOutput, frame, bytes: [u8; 3]| {
        output.midi_port_at(&bytes, 1_000_000 + frame_ns(frame) / 1000, frame_ns(frame));
    };
    monitored_pcm(&mut output, &mut frame, 2048);
    assert_eq!(engine.poll().midi_input.as_ref(), Some(&route));

    send(&mut output, frame, [0x91, 60, 100]);
    let filtered = monitored_pcm(&mut output, &mut frame, 2048);
    assert_eq!(
        max_stereo(&filtered),
        0.,
        "external port channel filter did not apply"
    );

    let held = |output: &mut ManualOutput, frame: &mut u64| {
        send(output, *frame, [0x90, 60, 100]);
        send(output, *frame, [0xb0, 64, 127]);
        assert!(max_stereo(&monitored_pcm(output, frame, 2048)) > AUDIBLE_PEAK);
        send(output, *frame, [0x80, 60, 0]);
        let pcm = monitored_pcm(output, frame, 4096);
        assert!(
            max_stereo(&pcm[3072..]) > AUDIBLE_PEAK,
            "pedal did not hold the released external note"
        );
    };
    let settled = |output: &mut ManualOutput, frame: &mut u64, reason| {
        let pcm = monitored_pcm(output, frame, RATE as usize / 2);
        assert!(
            max_stereo(&pcm[pcm.len() - 2048..]) <= AUDIBLE_PEAK,
            "stuck or replayed AUSampler voice after {reason}"
        );
    };

    held(&mut output, &mut frame);
    session.execute(Edit::Mute(track)).unwrap();
    engine.sync_mix(&session, None).unwrap();
    send(&mut output, frame, [0x90, 67, 110]);
    let muted = monitored_pcm(&mut output, &mut frame, 4096);
    assert_eq!(max_stereo(&muted[2048..]), 0.);
    session.execute(Edit::Mute(track)).unwrap();
    engine.sync_mix(&session, None).unwrap();
    settled(
        &mut output,
        &mut frame,
        "unmuting (including the new note sent while muted)",
    );

    held(&mut output, &mut frame);
    engine.clear_midi_notes();
    settled(&mut output, &mut frame, "clearing MIDI");
    assert_eq!(engine.poll().midi_input.as_ref(), Some(&route));

    held(&mut output, &mut frame);
    engine
        .set_midi_input(Some(MidiInputRoute {
            monitor: false,
            ..route.clone()
        }))
        .unwrap();
    while output.pump() {}
    send(&mut output, frame, [0x90, 67, 110]);
    assert_eq!(
        max_stereo(&monitored_pcm(&mut output, &mut frame, 4096)),
        0.
    );
    engine.set_midi_input(Some(route.clone())).unwrap();
    settled(&mut output, &mut frame, "re-enabling monitoring");

    held(&mut output, &mut frame);
    output.set_midi_ports(vec![]);
    assert_eq!(
        max_stereo(&monitored_pcm(&mut output, &mut frame, 4096)),
        0.
    );
    let status = engine.poll();
    assert!(status.midi_input.is_none());
    assert!(status.midi_last_error.is_some());
    output.set_midi_ports(vec![port]);
    assert_eq!(
        max_stereo(&monitored_pcm(&mut output, &mut frame, 4096)),
        0.
    );
    assert!(
        engine.poll().midi_input.is_none(),
        "hotplug silently re-armed the port"
    );
    engine.set_midi_input(Some(route)).unwrap();
    settled(&mut output, &mut frame, "reselecting the port");
    assert_eq!(engine.poll().state, PlaybackState::Stopped);
    engine.play().unwrap();
    assert_eq!(
        max_stereo(&monitored_pcm(&mut output, &mut frame, 1024)),
        0.
    );
    send(&mut output, frame, [0x90, 60, 100]);
    assert!(max_stereo(&monitored_pcm(&mut output, &mut frame, 2048)) > AUDIBLE_PEAK);
    let playing = engine.poll();
    assert_eq!(playing.state, PlaybackState::Playing);
    assert!(playing.position_frames.unwrap() < FIRST_NOTE_FRAME as u64);
    assert_eq!(output.input_starts(), 0);
}

#[test]
fn au_instrument_score_restarts_held_notes_after_disk_starvation() {
    let components = instrument_catalogue();
    let sampler = live_sampler(&components);
    for monitor in [false, true] {
        let mut session = Session::empty();
        session.execute(Edit::SetTempo(120)).unwrap();
        let clip = MidiClipInput::new(
            "Held across underrun",
            0,
            3840,
            vec![NoteInput::new(0, 60, 0, 3200, 100)],
            vec![],
        );
        session
            .execute(Edit::Midi(MidiEdit::new_plugin_track(
                &session,
                au_state(sampler, Arc::from([])),
                clip,
            )))
            .unwrap();
        let (mut engine, mut output) = playback();
        engine.set_project(&session).unwrap();
        if monitor {
            engine
                .set_midi_input(Some(sampler_route(
                    session.clips()[0].channel(),
                    MidiInputSource::ComputerKeyboard,
                )))
                .unwrap();
        }
        engine.play().unwrap();
        let mut frame = 0;
        let attack = monitored_pcm(&mut output, &mut frame, 2048);
        assert!(max_stereo(&attack) > AUDIBLE_PEAK);
        let epoch = engine.poll().epoch;
        // Stop disk production only. Continue servicing every AU quantum,
        // including enough idle callbacks to drain any buffered sound.
        let mut block = [[0.; 2]; 128];
        for _ in 0..256 {
            callback(|| output.render_at(block.as_flattened_mut(), 2, frame_ns(frame)));
            frame += block.len() as u64;
            while output.pump_effects() {}
        }
        let starved = engine.poll();
        assert_eq!(starved.state, PlaybackState::Buffering);
        assert_eq!(starved.dropouts, 1);
        assert!(max_stereo(&block) < AUDIBLE_PEAK);
        let resumed = monitored_pcm(&mut output, &mut frame, 4096);
        assert!(
            max_stereo(&resumed[1024..]) > AUDIBLE_PEAK,
            "monitor: {monitor}"
        );
        let status = engine.poll();
        assert_eq!(status.epoch, epoch);
        assert_eq!(status.state, PlaybackState::Playing);
        assert_eq!(status.dropouts, 1);
        assert_eq!(status.effect_slots[0].dropouts, 0);
    }
}

#[test]
fn au_instrument_prime_swap_renders_through_track_and_master_without_deadline_misses() {
    let instruments = instrument_catalogue();
    let sampler = live_sampler(&instruments);
    let effects = plugin::enumerate().unwrap();
    let filter = find(&effects, &[*b"lpas"]);
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    add_wav(
        &mut session,
        &dir.path().join("silent.wav"),
        &vec![[0.; 2]; INSTRUMENT_FRAMES],
    );
    let (mut engine, mut output) = playback();
    // A render block spans two device quanta. The three serial workers need
    // six quanta of lead, more than a single worker's entire packet pool.
    engine
        .set_monitoring_mode(MonitoringMode::Standard, 128, false)
        .unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    let mut frame = 0;
    assert_eq!(
        max_stereo(&monitored_pcm(&mut output, &mut frame, 2048)),
        0.
    );
    let epoch = engine.poll().epoch;
    let track = add_instrument(&mut session, au_state(sampler, Arc::from([])), vec![]);
    for channel in [track, ChannelId::Master] {
        routing(
            &mut session,
            RoutingOp::Insert {
                channel,
                index: 0,
                unit: au_state(filter, Arc::from([])),
            },
        );
    }
    engine.apply_arrangement(&session, None).unwrap();
    let audio = monitored_pcm(&mut output, &mut frame, 10 * 2048);
    let status = engine.poll();
    assert_eq!(status.epoch, epoch);
    assert_eq!(status.position_frames, Some(frame));
    assert_eq!(status.effect_slots.len(), 3);
    assert!(
        status
            .effect_slots
            .iter()
            .all(|slot| slot.state == EffectSlotState::Prepared && slot.dropouts == 0),
        "{:?}",
        status.effect_slots
    );
    assert!(max_stereo(&audio) > AUDIBLE_PEAK);
}

#[test]
fn au_instrument_live_loop_add_and_undo_keep_the_other_track_playing() {
    let components = instrument_catalogue();
    let sampler = live_sampler(&components);
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    session.execute(Edit::SetTempo(960)).unwrap();
    let loop_at = session.tempo().time_at_pulse(15_360).unwrap();
    let loop_end = session.tempo().time_at_pulse(30_720).unwrap();
    let range = loop_at..loop_end;
    let start = loop_at.frame_at(RATE).unwrap() as usize;
    let end = loop_end.frame_at(RATE).unwrap() as usize;
    // A ramp, exactly representable as f32, exposes skipped, duplicated and missing samples.
    let guide: Vec<_> = (0..end)
        .map(|frame| [(8192 + frame) as f32 / 1_048_576., 0.])
        .collect();
    add_wav(&mut session, &dir.path().join("loop-guide.wav"), &guide);
    let (mut engine, mut output) = playback();
    engine.set_project(&session).unwrap();
    engine.set_loop(Some(range.clone())).unwrap();
    let mut song_frame = end - 1024;
    engine.seek(Time::from_frames(song_frame as u64, RATE).unwrap());
    engine.play().unwrap();
    while output.pump() {}
    let playing = engine.poll();
    let mut callback_frame = 0;
    let mut advance = |engine: &mut AudioEngine, output: &mut ManualOutput, len| {
        let pcm = monitored_pcm(output, &mut callback_frame, len);
        let mut right: f32 = 0.;
        for [l, r] in pcm {
            assert_eq!(
                l, guide[song_frame][0],
                "guide interrupted at song frame {song_frame}"
            );
            right = right.max(r.abs());
            song_frame += 1;
            if song_frame == end {
                song_frame = start;
            }
        }
        let status = engine.poll();
        assert_eq!(status.state, PlaybackState::Playing);
        assert_eq!(status.epoch, playing.epoch);
        assert_eq!(status.actual, playing.actual);
        assert_eq!(status.position_frames, Some(song_frame as u64));
        assert_eq!(status.dropouts, 0);
        assert_eq!(output.output_starts(), 1);
        (status, right)
    };
    assert_eq!(advance(&mut engine, &mut output, 2048).1, 0.);

    // The loop contains a held note even if the swap lands after its original attack.
    let edit = MidiEdit::new_plugin_track(
        &session,
        au_state(sampler, Arc::from([])),
        MidiClipInput::new(
            "Held through bars five to eight",
            0,
            30_720,
            vec![NoteInput::new(0, 60, 15_360, 15_360, 100)],
            vec![],
        ),
    );
    session.execute(Edit::Midi(edit)).unwrap();
    let track = session
        .channels()
        .iter()
        .find(|channel| channel.is_instrument())
        .unwrap()
        .id();
    session.execute(Edit::Set(Param::Pan(track), 100.)).unwrap();
    let device = session.channel(track).unwrap().instrument_device().unwrap();
    engine
        .apply_arrangement(&session, Some(range.clone()))
        .unwrap();
    assert_eq!(
        engine.poll().track_ids.len(),
        1,
        "swap published ahead of the old pages"
    );
    let (with_sampler, heard) = advance(&mut engine, &mut output, 10 * 2048);
    assert_eq!(with_sampler.track_ids.len(), 2);
    assert!(
        with_sampler
            .effect_slots
            .iter()
            .any(|s| s.device == device && s.state == EffectSlotState::Prepared)
    );
    assert!(
        heard > AUDIBLE_PEAK,
        "the mid-loop AU insertion never chased its note"
    );

    session.execute(Edit::Undo).unwrap(); // Hard right.
    session.execute(Edit::Undo).unwrap(); // Instrument and clip, atomically.
    engine.apply_arrangement(&session, Some(range)).unwrap();
    assert_eq!(engine.poll().track_ids.len(), 2);
    assert!(advance(&mut engine, &mut output, 10 * 2048).1 > AUDIBLE_PEAK);
    let (undone, heard) = advance(&mut engine, &mut output, 8192);
    assert_eq!(undone.track_ids.len(), 1);
    assert_eq!(heard, 0., "old instrument voice leaked past Undo");
}

#[test]
fn au_instrument_live_editor_reopens_after_stopped_editing_and_play() {
    let components = instrument_catalogue();
    let sampler = live_sampler(&components);
    let mut worker = ChainWorker::prepare(&[unit(sampler, Arc::from([]))], config(false)).unwrap();
    let original_peak = default_note_peak(&mut worker).unwrap();
    worker.close().unwrap();
    let mut worker = ChainWorker::prepare(&[unit(sampler, Arc::from([]))], config(false)).unwrap();
    set(&mut worker, SAMPLER_GAIN, -24.);
    let tone = worker.state(0).unwrap();
    worker.close().unwrap();
    let mut worker =
        ChainWorker::prepare(&[unit(sampler, Arc::clone(&tone))], config(false)).unwrap();
    let expected_peak = default_note_peak(&mut worker).unwrap();
    worker.close().unwrap();
    assert!(expected_peak > AUDIBLE_PEAK && expected_peak < original_peak * 0.25);

    let mut session = Session::empty();
    let track = add_instrument(&mut session, au_state(sampler, tone), vec![]);
    let slot = session.channel(track).unwrap().instrument_device().unwrap();
    let (mut engine, mut output) = playback();
    engine.set_project(&session).unwrap();
    engine.open_plugin_editor(slot, session.revision()).unwrap();
    let opened = wait_for_editor(&mut engine, Some(&mut output), slot, true);
    assert_eq!(opened.state, PlaybackState::Stopped);
    assert!(opened.actual.is_none());
    assert_eq!(output.output_starts(), 0);

    let flush = engine.request_plugin_editor_flush().unwrap();
    wait_for_audio_status(
        || {
            output.pump();
            engine.poll_plugin_editor_flush(flush).unwrap()
        },
        |flushed| *flushed,
    );
    engine.close_plugin_editor(slot).unwrap();
    let closed = wait_for_editor(&mut engine, Some(&mut output), slot, false);
    assert!(closed.plugin_editor_sequence > opened.plugin_editor_sequence);
    assert_eq!(output.output_starts(), 0);

    engine.play().unwrap();
    while output.pump() {}
    let playing = engine.poll();
    let onset = FIRST_NOTE_FRAME + playing.effects_latency_frames as usize;
    let mut frame = 0;
    let pcm = monitored_pcm(&mut output, &mut frame, onset + 4096);
    let actual_peak = max_stereo(&pcm[onset..]);
    assert!(
        (expected_peak * 0.8..=expected_peak * 1.2).contains(&actual_peak),
        "playback did not retain the document tone: {actual_peak} vs {expected_peak}"
    );

    engine.open_plugin_editor(slot, session.revision()).unwrap();
    let reopened = wait_for_editor(&mut engine, Some(&mut output), slot, true);
    assert_eq!(reopened.state, PlaybackState::Playing);
    assert_eq!(reopened.epoch, playing.epoch);
    assert!(reopened.plugin_editor_sequence > closed.plugin_editor_sequence);
    assert_eq!(output.output_starts(), 1);
    assert_eq!(output.input_starts(), 0);
    // The original note is still held. An editor that reset/replaced its AU on reopen
    // would leave this range (which has no new Note On) silent after queued results drain.
    let held = monitored_pcm(&mut output, &mut frame, 4096);
    assert!(max_stereo(&held[2048..]) > AUDIBLE_PEAK);
    engine.close_plugin_editor(slot).unwrap();
    wait_for_editor(&mut engine, Some(&mut output), slot, false);
}

#[test]
fn au_instrument_live_callbacks_do_not_allocate_even_beyond_worker_capacity() {
    let components = instrument_catalogue();
    let sampler = live_sampler(&components);
    let mut session = Session::empty();
    let track = add_instrument(&mut session, au_state(sampler, Arc::from([])), vec![]);
    let (mut engine, mut output) = playback();
    engine.set_project(&session).unwrap();
    engine
        .set_midi_input(Some(sampler_route(
            track,
            MidiInputSource::ComputerKeyboard,
        )))
        .unwrap();
    let mut frame = 0;
    monitored_pcm(&mut output, &mut frame, 2048);
    keyboard(&mut engine, frame, [0x90, 60, 100]);
    assert!(max_stereo(&monitored_pcm(&mut output, &mut frame, 2048)) > AUDIBLE_PEAK);

    let mut pcm = [[f32::NAN; 2]; 4097];
    for frames in [1, 63, 128, 257, 4097] {
        keyboard(&mut engine, frame, [0xb0, 1, 32]);
        while output.pump() {}
        if frames == pcm.len() {
            assert!(
                engine
                    .poll()
                    .effects
                    .iter()
                    .all(|chain| chain.dropouts == 0 && chain.error.is_none()),
                "the smaller callbacks must meet their deadlines"
            );
        }
        let block = &mut pcm[..frames];
        block.fill([f32::NAN; 2]);
        callback(|| output.render_at(block.as_flattened_mut(), 2, frame_ns(frame)));
        frame += frames as u64;
        assert!(block.as_flattened().iter().all(|sample| sample.is_finite()));
    }
    // The long callback deliberately cannot be serviced concurrently in ManualOutput.
    // Measure it too, but do not conflate intentional packet/deadline failure with normal PCM.
    while output.pump() {}
    let late = engine.poll();
    assert!(
        late.effects
            .iter()
            .any(|chain| chain.dropouts > 0 || chain.error.is_some())
    );
    engine.panic_output();
    callback(|| output.render_at(pcm.as_flattened_mut(), 2, frame_ns(frame)));
    assert_eq!(
        max_stereo(&pcm),
        0.,
        "panic allowed pending AU output to escape"
    );
}

#[test]
fn native_direct_shortens_the_monitor_path_and_records_pre_fx() {
    plugin::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
    let components = plugin::enumerate().unwrap();
    let filter = find(&components, &[*b"lpas", *b"hpas"]);
    let mut worker = ChainWorker::prepare(&[unit(filter, Arc::from([]))], config(false)).unwrap();
    set(&mut worker, FILTER_CUTOFF, 900.);
    let state = worker.state(0).unwrap();
    worker.close().unwrap();
    let lowpass = au(filter).subtype.to_be_bytes() == *b"lpas";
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

/// The native host's blocks report the map position the transport carries, not one rebuilt from
/// the current tempo. This needs no installed Audio Unit.
#[test]
fn tempo_map_positions_reach_audio_unit_blocks() {
    // Eight quarters at 120 BPM took four seconds; 60 BPM in 3/4 starts there, on bar 3.
    let transport = plugin::Transport {
        anchor_frame: 1_000,
        timeline_frame: 192_000,
        tempo_bpm: 60.,
        beat: 8.,
        bar_start_beat: 8.,
        bar_number: 2,
        next_beat_frames: 0,
        numerator: 3,
        denominator: 4,
        moving: true,
        recording: false,
        cycle: Some((8., 11.)),
        cycle_frames: Some((192_000, 336_000)),
        changed: true,
    };
    let at = |transport, frame| {
        plugin::audio_unit_position(transport, f64::from(RATE), frame)
            .expect("the Audio Unit host accepts the musical context")
    };

    let second_later = at(transport, 49_000);
    assert_eq!(second_later.tempo_bpm, 60.);
    assert_eq!((second_later.numerator, second_later.denominator), (3., 4));
    assert_eq!(second_later.sample_position, 240_000.);
    assert_eq!(second_later.beat, 9.);
    assert_eq!(second_later.bar_start_beat, 8.);
    assert_eq!(
        (second_later.cycle_start_beat, second_later.cycle_end_beat),
        (8., 11.)
    );
    assert_eq!(at(transport, 25_000).next_beat_frames, 24_000);
    assert_eq!(at(transport, 145_000).bar_start_beat, 11.);

    // Before the next beat the map's distance holds, even where the tempo changes on the way.
    let before_change = plugin::Transport {
        timeline_frame: 180_000,
        tempo_bpm: 120.,
        beat: 7.5,
        bar_start_beat: 4.,
        bar_number: 1,
        next_beat_frames: 12_000,
        numerator: 4,
        ..transport
    };
    assert_eq!(at(before_change, 5_000).next_beat_frames, 8_000);

    let stopped = plugin::Transport {
        moving: false,
        ..transport
    };
    let held = at(stopped, 49_000);
    assert_eq!((held.sample_position, held.beat), (192_000., 8.));
}

#[test]
fn live_slots_report_an_audio_unit_of_another_version() {
    plugin::set_test_host_executable(Path::new(env!("CARGO_BIN_EXE_foil-app"))).unwrap();
    let components = plugin::enumerate().unwrap();
    let delay = find(&components, &[*b"dely"]);
    assert_eq!(
        installation(&delay.key, &components),
        Installation::Installed(delay.key.clone())
    );
    assert_eq!(
        installation(&other_version(delay).key, &components),
        Installation::VersionMismatch(delay.key.clone())
    );
}
