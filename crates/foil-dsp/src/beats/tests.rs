use super::*;

const RATE: u32 = 48_000;

/// A 12 ms 1 kHz burst at each of `starts` seconds, every channel scaled by `gains`.
fn clicks(starts: &[f64], seconds: f64, gains: [f32; 2]) -> Vec<[f32; 2]> {
    let mut samples = vec![[0.0; 2]; (seconds * f64::from(RATE)) as usize];
    for &start in starts {
        let start = (start * f64::from(RATE)).round() as usize;
        for index in 0..RATE as usize * 12 / 1_000 {
            let phase = std::f64::consts::TAU * 1_000.0 * index as f64 / f64::from(RATE);
            let value = 0.7 * phase.sin() as f32;
            samples[start + index] = [value * gains[0], value * gains[1]];
        }
    }
    samples
}

/// Click times that step from `first` to `second` quarter notes per minute after `change` seconds.
fn starts(first: f64, change: f64, second: f64, end: f64) -> Vec<f64> {
    let mut starts = Vec::new();
    let mut time = 0.0;
    while time < end - 0.1 {
        starts.push(time);
        time += 60.0 / if time < change - 1e-9 { first } else { second };
    }
    starts
}

fn detect(samples: &[[f32; 2]], beats_per_bar: u8) -> Result<BeatEstimate, BeatError> {
    let mut detector = BeatDetector::new(RATE, beats_per_bar, 4)?;
    for chunk in samples.chunks(4_096) {
        detector.push(chunk)?;
    }
    detector.finish()
}

fn assert_beats(estimate: &BeatEstimate, expected: &[f64]) {
    assert_eq!(estimate.frames().len(), expected.len(), "{estimate:?}");
    for (&frame, &start) in estimate.frames().iter().zip(expected) {
        let seconds = frame as f64 / f64::from(RATE);
        assert!((seconds - start).abs() <= 0.015, "{seconds} for {start}");
    }
}

#[test]
fn tempo_map_follows_a_tempo_change() {
    let expected = starts(120.0, 8.0, 100.0, 18.0);
    let estimate = detect(&clicks(&expected, 18.0, [1.0; 2]), 4).unwrap();
    assert_beats(&estimate, &expected);
    assert!(estimate.bpm() >= 99.0 && estimate.bpm() <= 121.0);
    assert!(estimate.confidence() > 0.35 && estimate.confidence() <= 1.0);
}

#[test]
fn tempo_map_ignores_channel_polarity() {
    let expected = starts(100.0, 20.0, 100.0, 12.0);
    let estimate = detect(&clicks(&expected, 12.0, [1.0, -1.0]), 4).unwrap();
    assert_beats(&estimate, &expected);
    assert!((estimate.bpm() - 100.0).abs() < 1.0, "{}", estimate.bpm());
}

#[test]
fn tempo_map_leaves_identical_clicks_without_a_downbeat() {
    let expected = starts(120.0, 20.0, 120.0, 12.0);
    let estimate = detect(&clicks(&expected, 12.0, [1.0; 2]), 4).unwrap();
    assert!(!estimate.downbeat_certain());

    let chosen = estimate.with_first_downbeat(3).unwrap();
    assert!(chosen.downbeat_certain());
    assert_eq!(chosen.first_downbeat(), 3);
    assert_eq!(
        estimate
            .with_first_downbeat(estimate.frames().len())
            .unwrap_err(),
        BeatError::InvalidInput
    );
}

#[test]
fn tempo_map_finds_the_downbeat_from_the_low_end() {
    let expected = starts(120.0, 20.0, 120.0, 12.0);
    let mut samples = clicks(&expected, 12.0, [0.5; 2]);
    // A kick under beats 2, 6, 10 and so on.
    for &start in expected.iter().skip(1).step_by(4) {
        let start = (start * f64::from(RATE)).round() as usize;
        let len = RATE as usize / 25;
        for index in 0..len {
            let phase = std::f64::consts::TAU * 80.0 * index as f64 / f64::from(RATE);
            let fade = 1.0 - index as f32 / len as f32;
            let value = 0.25 * fade * phase.sin() as f32;
            samples[start + index][0] += value;
            samples[start + index][1] += value;
        }
    }
    let estimate = detect(&samples, 4).unwrap();
    assert_beats(&estimate, &expected);
    assert_eq!(estimate.first_downbeat(), 1);
    assert!(estimate.downbeat_certain());
}

#[test]
fn tempo_map_halves_and_doubles_around_the_downbeat() {
    let expected = starts(120.0, 20.0, 120.0, 12.0);
    let estimate = detect(&clicks(&expected, 12.0, [1.0; 2]), 4)
        .unwrap()
        .with_first_downbeat(5)
        .unwrap();
    let frames = estimate.frames();

    let half = estimate.half().unwrap();
    assert_eq!(half.frames()[half.first_downbeat()], frames[5]);
    assert_eq!(half.frames()[0], frames[1]);
    assert!((half.bpm() - estimate.bpm() / 2.0).abs() < 1e-9);

    let double = estimate.double().unwrap();
    assert_eq!(double.frames().len(), frames.len() * 2 - 1);
    assert_eq!(double.frames()[double.first_downbeat()], frames[5]);
    assert_eq!(double.frames()[1], (frames[0] + frames[1]) / 2);
    assert!((double.bpm() - estimate.bpm() * 2.0).abs() < 1e-9);

    let first = frames[0];
    assert_eq!(estimate.shifted(1_000).unwrap().frames()[0], first + 1_000);
}

#[test]
fn tempo_map_reads_half_or_double_by_the_reference_tempo() {
    let expected = starts(160.0, 20.0, 160.0, 16.0);
    let samples = clicks(&expected, 16.0, [1.0; 2]);
    let read = |bpm| {
        let mut detector = BeatDetector::new(RATE, 4, 4)
            .unwrap()
            .with_reference_bpm(bpm)
            .unwrap();
        detector.push(&samples).unwrap();
        detector.finish().unwrap().bpm()
    };
    assert!((read(160.0) - 160.0).abs() < 2.0);
    assert!((read(70.0) - 80.0).abs() < 1.0);
}

#[test]
fn tempo_map_rejects_silence_short_and_sustained_input() {
    let unmeasurable = |samples: &[[f32; 2]]| {
        assert_eq!(detect(samples, 4).unwrap_err(), BeatError::Unmeasurable);
    };
    unmeasurable(&[]);
    unmeasurable(&vec![[0.0; 2]; RATE as usize * 10]);
    unmeasurable(&clicks(&[0.0, 0.5, 1.0], 1.5, [1.0; 2]));
    unmeasurable(&clicks(&starts(120.0, 20.0, 120.0, 8.0), 8.0, [0.001; 2]));
    let sustained: Vec<_> = (0..RATE as usize * 10)
        .map(|index| {
            let phase = std::f64::consts::TAU * 440.0 * index as f64 / f64::from(RATE);
            [0.5 * phase.sin() as f32; 2]
        })
        .collect();
    unmeasurable(&sustained);
}

#[test]
fn tempo_map_rejects_irregular_attacks() {
    let mut time = 0.0;
    let irregular: Vec<f64> = (0..24)
        .map(|index| {
            // Spacings from 0.1 to 1.9 s without a repeating beat.
            time += 0.1 + 1.8 * (f64::from(index) * 0.618_034).fract().powi(2);
            time
        })
        .collect();
    let seconds = time + 1.0;
    assert_eq!(
        detect(&clicks(&irregular, seconds, [1.0; 2]), 4).unwrap_err(),
        BeatError::Unmeasurable
    );
}

#[test]
fn tempo_map_validates_input_and_limits() {
    for (rate, numerator, denominator) in [(1, 4, 4), (RATE, 0, 4), (RATE, 33, 4), (RATE, 4, 3)] {
        assert!(BeatDetector::new(rate, numerator, denominator).is_err());
    }
    let mut detector = BeatDetector::new(RATE, 4, 4).unwrap();
    assert_eq!(detector.push(&[[0.0, f32::NAN]]), Err(BeatError::NonFinite));
    assert_eq!(
        detector.push(&[[f32::MAX, 0.0]]),
        Err(BeatError::InvalidInput)
    );
    detector.onsets.fill();
    assert_eq!(detector.push(&[[0.0; 2]]), Err(BeatError::Limit));
    assert!(
        BeatDetector::new(RATE, 4, 4)
            .unwrap()
            .with_reference_bpm(f64::INFINITY)
            .is_err()
    );

    let full = BeatEstimate {
        frames: (0..MAX_BEATS as u64).map(|beat| beat * 100).collect(),
        first_downbeat: 0,
        downbeat_certain: true,
        bpm: 120.0,
        confidence: 1.0,
    };
    assert_eq!(full.double().unwrap_err(), BeatError::Limit);
    assert_eq!(full.shifted(u64::MAX).unwrap_err(), BeatError::Limit);
}
