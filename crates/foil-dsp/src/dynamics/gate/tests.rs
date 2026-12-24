use std::f64::consts::TAU;

use super::*;

const RATE: u32 = 48_000;
const LOUD: f32 = 0.5;
/// Below the threshold of [`SETTINGS`] and the level that closes it.
const QUIET: f32 = 0.001;
/// Between the level that closes the gate and the one that opens it.
const BETWEEN: f32 = 0.0085;
const SETTINGS: GateSettings = GateSettings {
    threshold_db: -40.0,
    range_db: -40.0,
    attack_ms: 1.0,
    hold_ms: 50.0,
    release_ms: 100.0,
    low_cut_hz: 20.0,
    high_cut_hz: 20_000.0,
};

fn gate(settings: GateSettings) -> Gate {
    let mut gate = Gate::new(RATE);
    gate.set(settings);
    gate
}

/// `input` through `gate`, which hears it too.
fn gated(gate: &mut Gate, input: &[[f32; 2]]) -> Vec<[f32; 2]> {
    keyed(gate, input, input)
}

fn keyed(gate: &mut Gate, input: &[[f32; 2]], key: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let mut block = input.to_vec();
    gate.process(&mut block, &mut key.to_vec());
    block
}

fn sine(hz: f64, amplitude: f32, frames: usize) -> Vec<[f32; 2]> {
    (0..frames)
        .map(|n| [amplitude * (TAU * hz * n as f64 / f64::from(RATE)).sin() as f32; 2])
        .collect()
}

#[track_caller]
fn assert_near(actual: usize, expected: usize, frames: usize) {
    assert!(actual.abs_diff(expected) <= frames, "{actual}, {expected}");
}

#[test]
fn it_opens_holds_and_closes_on_time() {
    let mut gate = gate(SETTINGS);
    let silence = vec![[0.0; 2]; 4_800];
    assert_eq!(gated(&mut gate, &silence), silence);

    let loud: Vec<_> = (0..4_800)
        .map(|n| [if n % 2 == 0 { LOUD } else { -LOUD }; 2])
        .collect();
    let opened = gated(&mut gate, &loud);
    let open = opened.iter().zip(&loud).position(|(a, b)| a == b).unwrap();
    assert_near(open, 48, 2);
    assert_eq!(opened[open..], loud[open..]);
    assert!(opened[0][0] < 0.1 * LOUD);

    let quiet = vec![[QUIET; 2]; 9_600];
    let closed = gated(&mut gate, &quiet);
    // Frame 0 is the first after the last loud one.
    let held = closed.iter().take_while(|frame| frame[0] == QUIET).count();
    assert_near(held, 2_399, 3);
    let shut = closed
        .iter()
        .position(|frame| frame[0] <= 0.010_001 * QUIET)
        .unwrap();
    assert_near(shut + 1, 7_198, 3);
    assert!((closed[9_599][0] / QUIET - 0.01).abs() < 1e-6);
}

#[test]
fn a_level_just_below_the_threshold_keeps_it_open_but_does_not_open_it() {
    let mut gate = gate(SETTINGS);
    let between = vec![[BETWEEN; 2]; 24_000];
    gated(&mut gate, &[[LOUD; 2]; 100]);
    assert_eq!(gated(&mut gate, &between), between);

    gate.reset();
    let closed = gated(&mut gate, &between);
    assert!(closed.iter().all(|frame| frame[0] < 0.0101 * BETWEEN));
}

#[test]
fn the_detector_low_cut_ignores_rumble() {
    let rumble = sine(40.0, LOUD, 24_000);
    let peak = |settings| {
        gated(&mut gate(settings), &rumble)[4_800..]
            .iter()
            .fold(0_f32, |peak, frame| peak.max(frame[0].abs()))
    };
    assert_eq!(peak(SETTINGS), LOUD);
    let deaf = peak(GateSettings {
        low_cut_hz: 500.0,
        ..SETTINGS
    });
    assert!(deaf < 0.02 * LOUD, "{deaf}");
}

#[test]
fn a_key_opens_and_closes_it() {
    let mut gate = gate(SETTINGS);
    let input = vec![[0.1; 2]; 9_600];
    let opened = keyed(&mut gate, &input, &vec![[LOUD; 2]; 9_600]);
    assert_eq!(opened[100..], input[100..]);
    assert_eq!(gate.take_level(), LOUD);
    assert_eq!(gate.reduction_db(), 0.0);

    let closed = keyed(&mut gate, &input, &vec![[0.0; 2]; 9_600]);
    assert!((closed[9_599][0] - 0.001).abs() < 1e-6);
    assert_eq!(gate.take_level(), 0.0);
}

#[test]
fn no_range_leaves_the_signal_alone() {
    let mut gate = gate(GateSettings {
        range_db: 0.0,
        ..SETTINGS
    });
    let mut input = sine(440.0, LOUD, 4_800);
    input.extend(sine(440.0, QUIET, 9_600));
    assert_eq!(gated(&mut gate, &input), input);
}

#[test]
fn one_loud_channel_opens_both() {
    let input = vec![[QUIET, -LOUD]; 480];
    let opened = gated(&mut gate(SETTINGS), &input);
    assert_eq!(opened[100..], input[100..]);
}

#[test]
fn the_output_does_not_depend_on_the_block_size() {
    let settings = GateSettings {
        low_cut_hz: 100.0,
        high_cut_hz: 5_000.0,
        ..SETTINGS
    };
    let input: Vec<_> = sine(300.0, LOUD, 24_000)
        .into_iter()
        .enumerate()
        .map(|(n, frame)| {
            if n / 6_000 % 2 == 0 {
                frame
            } else {
                frame.map(|sample| sample * QUIET)
            }
        })
        .collect();
    let render = |frames: usize| {
        let mut gate = gate(settings);
        input
            .chunks(frames)
            .flat_map(|chunk| gated(&mut gate, chunk))
            .collect::<Vec<_>>()
    };
    let whole = render(input.len());
    for frames in [1, 7, 32, 256] {
        assert!(render(frames) == whole, "{frames}-frame blocks");
    }
}

#[test]
fn the_static_curve_is_what_a_steady_level_gets() {
    for (input_db, expected) in [(-60.0_f32, 40.0), (-41.0, 40.0), (-39.0, 0.0), (-6.0, 0.0)] {
        let mut gate = gate(SETTINGS);
        let level = 10f32.powf(input_db / 20.0);
        let output = gated(&mut gate, &vec![[level; 2]; 9_600])[9_599][0];
        let actual = 20.0 * (level / output).log10();
        assert!((actual - expected).abs() < 0.1, "{input_db} dB: {actual}");
        assert!((SETTINGS.reduction_db(input_db) - actual).abs() < 0.1);
        assert!((gate.reduction_db() - actual).abs() < 0.1);
    }
}
