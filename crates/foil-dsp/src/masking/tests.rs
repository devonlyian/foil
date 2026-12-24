use std::ops::RangeInclusive;

use super::*;
use crate::analysis::{
    MixMeter,
    tests::{RATE_HZ, amplitude, frames, noise, seconds, sine, stereo},
};

const LENGTH: f64 = 12.;

/// Noise at the RMS level `db`, unrelated for each `seed`, during `spans` and silent elsewhere.
fn noise_during(seed: u64, db: f64, spans: &[Range<f64>]) -> Vec<[f32; 2]> {
    let mut state = seed;
    let spans: Vec<_> = spans
        .iter()
        .map(|span| frames(span.start)..frames(span.end))
        .collect();
    let gain = amplitude(db) * 3_f64.sqrt();
    (0..frames(LENGTH))
        .map(|frame| {
            let sample = gain * noise(&mut state);
            let heard = spans.iter().any(|span| span.contains(&frame));
            [if heard { sample as f32 } else { 0. }; 2]
        })
        .collect()
}

fn steady_noise(seed: u64, db: f64) -> Vec<[f32; 2]> {
    noise_during(seed, db, std::slice::from_ref(&(0. ..LENGTH)))
}

/// The channel that the others cover in most tests.
fn target() -> Vec<[f32; 2]> {
    steady_noise(1, -40.)
}

fn only(ear: usize, mut samples: Vec<[f32; 2]>) -> Vec<[f32; 2]> {
    samples.iter_mut().for_each(|frame| frame[1 - ear] = 0.);
    samples
}

fn silence() -> Vec<[f32; 2]> {
    vec![[0.; 2]; frames(LENGTH)]
}

fn bands(samples: &[[f32; 2]]) -> Vec<BandPower> {
    let mut meter = MixMeter::new(RATE_HZ).unwrap();
    meter.add_frames(samples).unwrap();
    meter.take_bands()
}

/// Channels are named by their index.
fn compare(channels: &[Vec<[f32; 2]>]) -> Vec<Masking<usize>> {
    let bands: Vec<_> = channels.iter().map(|samples| bands(samples)).collect();
    let mut meter = MaskingMeter::new((0..channels.len()).collect(), RATE_HZ);
    meter.add(&bands.iter().map(Vec::as_slice).collect::<Vec<_>>());
    meter.finish()
}

/// How the target is covered by `others`, which are channels 1 and up.
fn covered_by(others: impl IntoIterator<Item = Vec<[f32; 2]>>) -> Masking<usize> {
    let channels: Vec<_> = std::iter::once(target()).chain(others).collect();
    compare(&channels).swap_remove(0)
}

#[track_caller]
fn assert_within(actual: Option<f64>, expected: RangeInclusive<f64>) {
    let actual = actual.expect("a measurable value");
    assert!(expected.contains(&actual), "{actual}, not in {expected:?}");
}

#[track_caller]
fn assert_near(actual: Option<f64>, expected: f64) {
    assert_within(actual, expected - 1. ..=expected + 1.);
}

#[track_caller]
fn assert_passages(masking: &Masking<usize>, expected: &[(Range<f64>, usize)]) {
    let passages: Vec<_> = masking
        .passages
        .iter()
        .map(|passage| {
            let frames = &passage.frames;
            (seconds(frames.start)..seconds(frames.end), passage.masker)
        })
        .collect();
    assert_eq!(passages.len(), expected.len(), "{passages:?}");
    for ((found, masker), (span, expected)) in passages.iter().zip(expected) {
        assert!(
            (found.start - span.start).abs() <= 0.15 && (found.end - span.end).abs() <= 0.15,
            "{found:?}, expected {span:?}"
        );
        assert_eq!(masker, expected);
    }
}

#[test]
fn the_masked_share_follows_the_levels() {
    let equal = covered_by([steady_noise(2, -40.)]);
    assert_near(equal.percent, 0.);
    assert_passages(&equal, &[]);
    // These two hold the threshold in place.
    assert_within(covered_by([steady_noise(2, -37.)]).percent, 0. ..=5.);
    assert_within(covered_by([steady_noise(2, -30.)]).percent, 95. ..=100.);
}

#[test]
fn passages_tell_where_and_by_which_channel() {
    let loud = |seed, spans: &[Range<f64>]| noise_during(seed, -20., spans);

    let one = covered_by([loud(2, &[3. ..6.])]);
    assert_near(one.percent, 25.8);
    assert_passages(&one, &[(3. ..6., 1)]);

    let two = covered_by([loud(2, &[1. ..4.]), loud(3, &[7. ..10.])]);
    assert_near(two.percent, 51.8);
    assert_passages(&two, &[(1. ..4., 1), (7. ..10., 2)]);
    assert_eq!(two.maskers.len(), 2);
    for (_, share) in &two.maskers {
        assert_near(Some(*share), 25.9);
    }

    let short = covered_by([loud(2, &[5. ..5.5])]);
    assert_near(short.percent, 4.3);
    assert_passages(&short, &[]);

    let gap = covered_by([loud(2, &[2. ..4., 4.6..7.])]);
    assert_passages(&gap, &[(2. ..7., 1)]);

    let whole = covered_by([steady_noise(2, -20.)]);
    assert_eq!(whole.passages[0].frames.start, 0);
}

#[test]
fn a_low_sound_covers_the_low_octaves() {
    let partials = || (0..33).map(|index| 25. + 10. * f64::from(index));
    let gain = amplitude(-20.) * (2. / partials().count() as f64).sqrt();
    let low = stereo(LENGTH, |frame| {
        [gain * partials().map(|hz| sine(hz, frame)).sum::<f64>(); 2]
    });
    let octaves = covered_by([low]).octaves_percent.map(Option::unwrap);
    for (index, percent) in octaves.into_iter().enumerate() {
        let expected = match index {
            0..5 => 99. ..=100.,
            5 => 0. ..=10.,
            _ => 0. ..=1.,
        };
        assert_within(Some(f64::from(percent)), expected);
    }
}

#[test]
fn several_channels_share_what_they_cover() {
    let masking = covered_by([steady_noise(2, -30.), steady_noise(3, -20.)]);
    assert_near(masking.percent, 100.);
    let [(first, most), (second, least)] = masking.maskers[..] else {
        panic!("{:?}", masking.maskers);
    };
    assert_eq!((first, second), (2, 1));
    assert_near(Some(most), 90.8);
    assert_near(Some(least), 9.2);
    let sum = most + least;
    assert!((sum - masking.percent.unwrap()).abs() < 1e-9, "{sum}");
}

#[test]
fn a_sound_is_only_covered_in_the_ear_it_reaches() {
    let compare_ears = |ear| {
        let loud = only(ear, steady_noise(2, -20.));
        compare(&[only(0, target()), loud]).swap_remove(0).percent
    };
    assert_eq!(compare_ears(1), Some(0.));
    assert_within(compare_ears(0), 99. ..=100.);
}

#[test]
fn tones_three_octaves_apart_do_not_cover_each_other() {
    let tone = |hz| {
        stereo(LENGTH, |frame| {
            [amplitude(-20.) * 2_f64.sqrt() * sine(hz, frame); 2]
        })
    };
    for masking in compare(&[tone(440.), tone(3_520.)]) {
        assert_eq!(masking.percent, Some(0.));
    }
}

#[test]
fn silence_neither_covers_nor_is_covered() {
    let [silent, heard] = &compare(&[silence(), target()])[..] else {
        panic!("one for each channel");
    };
    assert_eq!(silent.percent, None);
    assert_eq!(silent.octaves_percent, [None; OCTAVES_HZ.len()]);
    assert_eq!(heard.percent, Some(0.));
    for masking in [silent, heard] {
        assert_eq!(masking.maskers, []);
        assert_eq!(masking.passages, []);
    }
}

#[test]
fn windows_can_be_added_in_any_portions() {
    let channels = [target(), noise_during(2, -25., &[2. ..5.])];
    let bands = channels.each_ref().map(|samples| bands(samples));
    let mut meter = MaskingMeter::new(vec![0, 1], RATE_HZ);
    for (first, second) in bands[0].iter().zip(&bands[1]) {
        meter.add(&[std::slice::from_ref(first), std::slice::from_ref(second)]);
    }
    assert_eq!(meter.finish(), compare(&channels));
}
