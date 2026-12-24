use std::f64::consts::TAU;

use ebur128::{EbuR128, Mode};

use super::*;

pub(crate) const RATE_HZ: u32 = 48_000;

pub(crate) fn frames(seconds: f64) -> usize {
    (seconds * f64::from(RATE_HZ)).round() as usize
}

pub(crate) fn seconds(frame: u64) -> f64 {
    frame as f64 / f64::from(RATE_HZ)
}

pub(crate) fn amplitude(db: f64) -> f64 {
    10_f64.powf(db / 20.)
}

pub(crate) fn sine(hz: f64, frame: usize) -> f64 {
    (TAU * hz * frame as f64 / f64::from(RATE_HZ)).sin()
}

/// `signal` of the frame index for `length` seconds.
pub(crate) fn stereo(length: f64, signal: impl Fn(usize) -> [f64; 2]) -> Vec<[f32; 2]> {
    (0..frames(length))
        .map(|frame| signal(frame).map(|sample| sample as f32))
        .collect()
}

fn tone(length: f64, db: f64) -> Vec<[f32; 2]> {
    stereo(length, |frame| [amplitude(db) * sine(1_000., frame); 2])
}

fn measure_in(samples: &[[f32; 2]], block: usize) -> MixMeasurement {
    let mut meter = MixMeter::new(RATE_HZ).unwrap();
    for block in samples.chunks(block) {
        meter.add_frames(block).unwrap();
    }
    meter.finish().unwrap()
}

fn measure(samples: &[[f32; 2]]) -> MixMeasurement {
    measure_in(samples, 2_048)
}

/// Deterministic white noise in -1..1.
pub(crate) fn noise(state: &mut u64) -> f64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (*state >> 11) as f64 / (1_u64 << 52) as f64 - 1.
}

#[track_caller]
fn assert_near(actual: Option<f64>, expected: f64, tolerance: f64) {
    let actual = actual.expect("a measurable value");
    assert!(
        (actual - expected).abs() <= tolerance,
        "{actual}, expected {expected} ± {tolerance}"
    );
}

#[test]
fn a_steady_mono_tone_reads_its_level_everywhere() {
    let result = measure(&tone(10., -23.));
    assert_near(result.integrated_lufs, -23., 0.1);
    assert_near(result.loudest.map(|spot| spot.value), -23., 0.1);
    assert_near(result.true_peak.map(|spot| spot.value), -23., 0.1);
    assert_near(result.rms_db, -26.01, 0.01);
    assert_near(result.crest_db, 3.01, 0.01);
    assert_near(result.correlation, 1., 1e-6);
    assert_near(result.lowest_correlation.map(|spot| spot.value), 1., 1e-6);
    assert_near(result.width_percent, 0., 1e-6);
    // Rounding must not move the position of a steady value away from the start.
    assert_eq!(result.lowest_correlation.unwrap().frame, 0);
    assert!(seconds(result.true_peak.unwrap().frame) <= 0.1);
    assert_eq!(result.short_term_lufs.len(), 71);
    assert_eq!(result.overs, []);
    for (hz, level) in OCTAVES_HZ.into_iter().zip(result.octaves_db.unwrap()) {
        if hz == 1_000. {
            assert!(level > -0.1, "{level}");
        } else {
            assert!(level < -40., "{hz} Hz: {level}");
        }
    }
}

#[test]
fn the_loudest_window_is_found_where_it_starts() {
    let mut samples = tone(5., -43.);
    samples.extend(tone(5., -23.));
    samples.extend(tone(5., -43.));
    let result = measure(&samples);
    let loudest = result.loudest.unwrap();
    assert_near(Some(loudest.value), -23., 0.1);
    let start = seconds(loudest.frame);
    assert!((5.0..=5.2).contains(&start), "{start}");
    let peak = seconds(result.true_peak.unwrap().frame);
    assert!((5.0..=5.1).contains(&peak), "{peak}");
}

#[test]
fn correlation_and_width_tell_the_stereo_image() {
    let opposite = measure(&stereo(4., |frame| {
        let sample = 0.1 * sine(440., frame);
        [sample, -sample]
    }));
    assert_near(opposite.correlation, -1., 1e-6);
    assert_near(opposite.width_percent, 100., 1e-6);

    let unrelated = measure(&stereo(4., |frame| {
        [0.1 * sine(440., frame), 0.1 * sine(660., frame)]
    }));
    assert_near(unrelated.correlation, 0., 0.01);
    assert_near(unrelated.width_percent, 50., 0.5);

    let left = measure(&stereo(4., |frame| [0.1 * sine(440., frame), 0.]));
    assert_eq!(left.correlation, None);
    assert_eq!(left.lowest_correlation, None);
    assert_near(left.width_percent, 50., 1e-6);
}

#[test]
fn the_lowest_correlation_ignores_quiet_windows() {
    let signal = |frame: usize| {
        let sample = sine(440., frame);
        match frame / frames(4.) {
            0 => [0.1 * sample; 2],
            1 => [0.1 * sample, 0.1 * sine(660., frame)],
            2 => [0.1 * sample; 2],
            _ => [amplitude(-70.) * sample, -amplitude(-70.) * sample],
        }
    };
    let lowest = measure(&stereo(16., signal)).lowest_correlation.unwrap();
    assert_near(Some(lowest.value), 0., 0.01);
    assert_near(Some(seconds(lowest.frame)), 4., 0.11);
}

#[test]
fn white_noise_gains_three_db_per_octave() {
    let mut state = 0x9E37_79B9_7F4A_7C15;
    let samples: Vec<_> = (0..frames(20.))
        .map(|_| {
            [
                0.1 * noise(&mut state) as f32,
                0.1 * noise(&mut state) as f32,
            ]
        })
        .collect();
    let octaves = measure(&samples).octaves_db.unwrap();
    for pair in octaves.windows(2) {
        assert_near(Some(f64::from(pair[1] - pair[0])), 3.01, 0.5);
    }
}

#[test]
fn overs_close_together_are_one_place() {
    let mut samples = tone(9., -23.);
    for at in [5.25, 5.9, 8.0] {
        samples[frames(at)][1] = -1.5;
    }
    let result = measure(&samples);
    assert_eq!(result.overs, [5.2, 8.0].map(|at| frames(at) as u64));
    samples[frames(5.25)] = [1., -1.];
    samples[frames(5.9)] = [0.; 2];
    assert_eq!(measure(&samples).overs, [frames(8.0) as u64]);
}

#[test]
fn what_is_too_short_or_silent_is_not_measured() {
    let short = measure(&tone(2., -23.));
    assert_eq!(short.short_term_lufs, []);
    assert_eq!((short.loudest, short.lowest_correlation), (None, None));
    assert_near(short.integrated_lufs, -23., 0.1);

    let nothing = MixMeasurement {
        integrated_lufs: None,
        short_term_lufs: Vec::new(),
        loudest: None,
        true_peak: None,
        rms_db: None,
        crest_db: None,
        correlation: None,
        lowest_correlation: None,
        width_percent: None,
        octaves_db: None,
        overs: Vec::new(),
    };
    assert_eq!(measure(&[]), nothing);
    let silence = measure(&vec![[0.; 2]; frames(4.)]);
    assert_eq!(silence.short_term_lufs, [f32::NEG_INFINITY; 11]);
    assert_eq!(
        MixMeasurement {
            short_term_lufs: Vec::new(),
            ..silence
        },
        nothing
    );
    // Shorter than one spectrum window.
    let blip = measure(&tone(0.05, -23.));
    assert!(blip.octaves_db.unwrap()[5] > -1.);
}

#[test]
fn the_size_of_the_blocks_changes_nothing() {
    let mut state = 1;
    let samples = stereo(4.03, |frame| {
        let gain = if frame > frames(2.) { 1.2 } else { 0.2 };
        [gain * sine(300., frame), gain * sine(310., frame)]
    });
    let samples: Vec<_> = samples
        .into_iter()
        .map(|[left, right]| [left, right + 0.1 * noise(&mut state) as f32])
        .collect();
    let expected = measure(&samples);
    assert!(!expected.overs.is_empty());
    for block in [1, 7] {
        assert_eq!(measure_in(&samples, block), expected, "{block}");
    }
}

#[test]
fn short_term_loudness_matches_the_ebur128_window() {
    let mut state = 7;
    let samples: Vec<_> = (0..frames(8.))
        .map(|frame| {
            let gain = 0.05 + 0.4 * sine(0.3, frame).abs();
            [
                (gain * noise(&mut state)) as f32,
                (gain * sine(180., frame)) as f32,
            ]
        })
        .collect();
    let mut reference = EbuR128::new(2, RATE_HZ, Mode::S).unwrap();
    let mut expected = Vec::new();
    for (step, block) in samples.chunks(RATE_HZ as usize / 10).enumerate() {
        reference.add_frames_f32(block.as_flattened()).unwrap();
        if step + 1 >= WINDOW_STEPS {
            expected.push(reference.loudness_shortterm().unwrap());
        }
    }
    let actual = measure(&samples).short_term_lufs;
    assert_eq!(actual.len(), expected.len());
    for (actual, expected) in actual.into_iter().zip(expected) {
        assert_near(Some(f64::from(actual)), expected, 0.001);
    }
}
