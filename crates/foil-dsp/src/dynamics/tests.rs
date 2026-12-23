use std::f64::consts::TAU;

use super::*;

const RATE: u32 = 48_000;

fn compressor(settings: CompressorSettings) -> Compressor {
    let mut compressor = Compressor::new(RATE);
    compressor.set(settings);
    compressor
}

fn db(gain: f32) -> f32 {
    20.0 * gain.log10()
}

fn sine(hz: f64, amplitude: f32, frames: usize) -> Vec<[f32; 2]> {
    (0..frames)
        .map(|n| {
            let sample = amplitude * (TAU * hz * n as f64 / f64::from(RATE)).sin() as f32;
            [sample, sample]
        })
        .collect()
}

#[test]
fn steady_reduction_follows_the_soft_knee_curve() {
    let settings = CompressorSettings {
        threshold_db: -20.0,
        ratio: 4.0,
        knee_db: 8.0,
        ..CompressorSettings::default()
    };
    // Below the knee, inside it (both halves and the center) and above it.
    for (input_db, expected) in [
        (-30.0_f32, 0.0),
        (-22.0, 0.1875),
        (-20.0, 0.75),
        (-18.0, 1.6875),
        (-6.0, 10.5),
    ] {
        let mut compressor = compressor(settings);
        let level = 10f32.powf(input_db / 20.0);
        let mut block = vec![[level, -level]; RATE as usize];
        compressor.process(&mut block);
        let actual = -db(block[block.len() - 1][0] / level);
        assert!(
            (actual - expected).abs() <= 0.1,
            "{input_db} dB: {actual} != {expected}"
        );
        assert!((settings.reduction_db(input_db) - expected).abs() < 1e-4);
    }
}

#[test]
fn attack_and_release_reach_63_percent_on_time() {
    for attack_ms in [1.0_f32, 10.0, 100.0] {
        let settings = CompressorSettings {
            attack_ms,
            release_ms: 1000.0,
            knee_db: 0.0,
            ..CompressorSettings::default()
        };
        let mut compressor = compressor(settings);
        let mut block = vec![[1.0, 1.0]; RATE as usize];
        compressor.process(&mut block);
        let full = settings.reduction_db(0.0);
        let reached = block
            .iter()
            .position(|frame| -db(frame[0]) >= full * (1.0 - (-1.0_f32).exp()))
            .unwrap();
        let ms = (reached + 1) as f32 * 1000.0 / RATE as f32;
        assert!((ms / attack_ms - 1.0).abs() <= 0.05, "{attack_ms}: {ms}");
    }

    // With a negligible attack the fall after a burst is the release alone.
    let mut compressor = compressor(CompressorSettings {
        attack_ms: 0.05,
        release_ms: 200.0,
        knee_db: 0.0,
        ..CompressorSettings::default()
    });
    compressor.process(&mut vec![[1.0, 1.0]; 4800]);
    let quiet = 1e-3;
    let mut tail = vec![[quiet, quiet]; 9600];
    compressor.process(&mut tail);
    let left = -db(tail[9599][0] / quiet);
    let expected = 12.0 * (-1.0_f32).exp();
    assert!((left - expected).abs() <= 0.1, "{left} != {expected}");
}

#[test]
fn the_louder_channel_sets_the_gain_of_both() {
    let mut compressor = compressor(CompressorSettings {
        low_cut_hz: 100.0,
        ..CompressorSettings::default()
    });
    let input: Vec<_> = sine(1000.0, 0.8, 4800)
        .into_iter()
        .map(|[left, _]| [0.05 * left, left])
        .collect();
    let mut output = input.clone();
    compressor.process(&mut output);
    for (before, after) in input.iter().zip(&output) {
        assert!((after[0] - 0.05 * after[1]).abs() < 1e-6);
        assert!(after[1].abs() <= before[1].abs());
    }
    assert!(compressor.take_reduction_db() > 6.0);
}

#[test]
fn unit_ratio_and_zero_mix_pass_the_input_unchanged() {
    let unit_ratio = CompressorSettings {
        threshold_db: -60.0,
        ratio: 1.0,
        ..CompressorSettings::default()
    };
    let dry = CompressorSettings {
        threshold_db: -60.0,
        ratio: 20.0,
        makeup_db: 12.0,
        mix_percent: 0.0,
        ..CompressorSettings::default()
    };
    let input = sine(440.0, 0.9, 4800);
    for settings in [unit_ratio, dry] {
        let mut output = input.clone();
        compressor(settings).process(&mut output);
        assert_eq!(output, input, "{settings:?}");
    }
}

#[test]
fn the_meter_reports_the_applied_reduction_once() {
    let mut compressor = compressor(CompressorSettings {
        makeup_db: 6.0,
        ..CompressorSettings::default()
    });
    let mut block = vec![[0.5, 0.5]; 4800];
    compressor.process(&mut block);
    let applied = block
        .iter()
        .map(|frame| 6.0 - db(frame[0] / 0.5))
        .fold(0.0, f32::max);
    let metered = compressor.take_reduction_db();
    assert!(applied > 6.0);
    assert!((metered - applied).abs() < 0.01, "{metered} != {applied}");
    assert_eq!(compressor.take_reduction_db(), 0.0);
}

#[test]
fn the_low_cut_keeps_bass_out_of_the_detector() {
    let reduction = |low_cut_hz| {
        let mut compressor = compressor(CompressorSettings {
            low_cut_hz,
            ..CompressorSettings::default()
        });
        compressor.process(&mut sine(40.0, 0.5, RATE as usize));
        compressor.take_reduction_db()
    };
    assert!(reduction(20.0) > 5.0);
    assert_eq!(reduction(500.0), 0.0);
}

#[test]
fn block_size_does_not_change_the_output() {
    let settings = CompressorSettings {
        low_cut_hz: 120.0,
        ..CompressorSettings::default()
    };
    let input = sine(300.0, 0.8, 2048);
    let mut whole = input.clone();
    compressor(settings).process(&mut whole);
    for size in [1, 7, 256] {
        let mut split = input.clone();
        let mut compressor = compressor(settings);
        for block in split.chunks_mut(size) {
            compressor.process(block);
        }
        assert_eq!(split, whole, "block size {size}");
    }
}
