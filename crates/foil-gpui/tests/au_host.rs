#![cfg(target_os = "macos")]

use std::{f32::consts::TAU, path::Path, process::Command, sync::Arc};

use foil_audio::au::{
    self, ChainConfig, ChainWorker, ComponentDescription, ComponentInfo, Error, UnitSpec,
};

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
