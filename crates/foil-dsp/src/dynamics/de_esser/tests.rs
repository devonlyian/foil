use std::f64::consts::TAU;

use super::*;

const RATE: u32 = 48_000;
/// The last tenth of a second, when every tone has settled.
const SETTLED: std::ops::Range<usize> = 43_200..48_000;

fn sine(hz: f64, level_db: f32) -> Vec<[f32; 2]> {
    let amplitude = 10_f64.powf(f64::from(level_db) / 20.0);
    (0..RATE)
        .map(|n| [(amplitude * (TAU * hz * f64::from(n) / f64::from(RATE)).sin()) as f32; 2])
        .collect()
}

fn rms_db(block: &[[f32; 2]]) -> f64 {
    let power: f64 = block.iter().map(|frame| f64::from(frame[0]).powi(2)).sum();
    10.0 * (power / block.len() as f64).log10()
}

/// The settled change in level of a tone, and that of what the detector heard.
fn changes(settings: DeEsserSettings, hz: f64, level_db: f32) -> [f64; 2] {
    let mut de_esser = DeEsser::new(RATE);
    de_esser.set(settings);
    let input = sine(hz, level_db);
    let (mut block, mut key) = (input.clone(), input.clone());
    de_esser.process(&mut block, &mut key);
    [block, key].map(|output| rms_db(&output[SETTLED]) - rms_db(&input[SETTLED]))
}

#[test]
fn it_turns_down_loud_sibilance_and_leaves_the_rest() {
    for (hz, level_db, narrow, wide) in [
        (6_800.0, -24.0, -6.0, -1.5),
        // At the end of the range.
        (6_800.0, -6.0, -12.0, -6.0),
        (12_000.0, -12.0, -4.6, -10.7),
        (6_800.0, -40.0, 0.0, 0.0),
        (1_000.0, -12.0, 0.0, 0.0),
    ] {
        for (narrow, expected) in [(true, narrow), (false, wide)] {
            let settings = DeEsserSettings {
                narrow,
                ..DeEsserSettings::default()
            };
            let [actual, _] = changes(settings, hz, level_db);
            assert!(
                (actual - expected).abs() <= 0.3,
                "{hz} Hz at {level_db} dB, narrow {narrow}: {actual}, expected {expected}"
            );
        }
    }
}

#[test]
fn no_range_leaves_the_signal_alone() {
    let mut de_esser = DeEsser::new(RATE);
    for narrow in [true, false] {
        de_esser.set(DeEsserSettings {
            range_db: 0.0,
            narrow,
            ..DeEsserSettings::default()
        });
        let input = sine(6_800.0, -6.0);
        let mut block = input.clone();
        de_esser.process(&mut block, &mut input.clone());
        assert!(block == input, "narrow {narrow}");
    }
}

#[test]
fn the_key_returns_what_the_detector_hears() {
    let settings = DeEsserSettings::default();
    let [_, sibilance] = changes(settings, 6_800.0, -24.0);
    assert!(sibilance.abs() <= 0.1, "{sibilance}");
    let [_, vowel] = changes(settings, 1_000.0, -24.0);
    assert!(vowel < -15.0, "{vowel}");
}

#[test]
fn the_reduction_follows_the_static_curve_and_a_reset_clears_it() {
    let settings = DeEsserSettings::default();
    let mut de_esser = DeEsser::new(RATE);
    de_esser.set(settings);
    for (level_db, expected) in [(-40.0, 0.0), (-24.0, 6.0), (-6.0, 12.0)] {
        let input = sine(6_800.0, level_db);
        de_esser.process(&mut input.clone(), &mut input.clone());
        assert_eq!(settings.reduction_db(level_db), expected);
        let actual = de_esser.reduction_db();
        assert!((actual - expected).abs() <= 0.3, "{level_db} dB: {actual}");
        let level = 20.0 * de_esser.take_level().log10();
        assert!((level - level_db).abs() <= 0.5, "{level_db} dB: {level}");
    }
    de_esser.reset();
    assert_eq!(de_esser.reduction_db(), 0.0);
    assert_eq!(de_esser.take_level(), 0.0);
}

#[test]
fn the_output_does_not_depend_on_the_block_size() {
    let input = sine(6_800.0, -12.0);
    let render = |frames: usize| {
        let mut de_esser = DeEsser::new(RATE);
        let mut block = input.clone();
        for chunk in block.chunks_mut(frames) {
            let mut key = chunk.to_vec();
            de_esser.process(chunk, &mut key);
        }
        block
    };
    let whole = render(input.len());
    for frames in [1, 7, 32, 256] {
        assert!(render(frames) == whole, "{frames}-frame blocks");
    }
}
