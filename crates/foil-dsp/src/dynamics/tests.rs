use std::f64::consts::TAU;

use rustfft::{FftPlanner, num_complex::Complex};

use super::*;
use crate::loudness::LoudnessMeter;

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
fn a_separate_detector_drives_the_gain() {
    let settings = CompressorSettings {
        threshold_db: -30.0,
        ratio: 4.0,
        attack_ms: 1.0,
        low_cut_hz: 80.0,
        ..CompressorSettings::default()
    };
    let input = sine(440.0, 0.1, 4_096);

    let mut own = input.clone();
    compressor(settings).process(&mut own);
    let mut same = input.clone();
    compressor(settings).process_with_detector(&mut same, &input);
    assert_eq!(own, same);

    let mut untouched = input.clone();
    compressor(settings).process_with_detector(&mut untouched, &vec![[0.0; 2]; input.len()]);
    assert_eq!(untouched, input);

    let key = sine(1_000.0, 0.9, input.len());
    let render = |frames: usize| {
        let mut compressor = compressor(settings);
        let mut out = input.clone();
        for (block, key) in out.chunks_mut(frames).zip(key.chunks(frames)) {
            compressor.process_with_detector(block, key);
        }
        out
    };
    let whole = render(input.len());
    assert!(whole[2_000..].iter().all(|frame| frame[0].abs() < 0.03));
    for frames in [1, 7, 32, 256] {
        for (split, whole) in render(frames).iter().zip(&whole) {
            assert!((split[0] - whole[0]).abs() < 1e-6, "{frames}-frame blocks");
        }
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

const CEILING_DB: f32 = -1.0;

fn amplitude(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

fn limiter(rate_hz: u32, gain_db: f32, ceiling_db: f32) -> Limiter {
    let mut limiter = Limiter::new(rate_hz);
    limiter.set(gain_db, ceiling_db, 100.0);
    limiter
}

/// Processes `input` followed by enough silence to drain the look-ahead.
fn limit(limiter: &mut Limiter, input: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let mut output = input.to_vec();
    output.resize(input.len() + limiter.latency() + 64, [0.0; 2]);
    limiter.process(&mut output);
    output
}

/// The export meter's reading, independent of the limiter's own interpolator.
fn true_peak_dbtp(block: &[[f32; 2]]) -> f64 {
    let mut meter = LoudnessMeter::new(RATE).unwrap();
    meter.add_frames(block.as_flattened()).unwrap();
    meter.finish().unwrap().true_peak_dbtp()
}

/// Points per frame of [`reference_magnitudes`].
const REFERENCE_FACTOR: usize = 16;

/// The magnitude, of the louder channel, of the band-limited waveform through `block` with
/// silence around it, from an FFT that zero-pads the spectrum. Point `REFERENCE_FACTOR * n`
/// is frame `n`. It shares no filter with the limiter or the meter.
fn reference_magnitudes(block: &[[f32; 2]]) -> Vec<f64> {
    const FACTOR: usize = REFERENCE_FACTOR;
    const SILENCE: usize = 4096;
    let frames = (block.len() + 2 * SILENCE).next_power_of_two();
    let half = frames / 2;
    let mut planner = FftPlanner::<f64>::new();
    let forward = planner.plan_fft_forward(frames);
    let inverse = planner.plan_fft_inverse(frames * FACTOR);
    let mut magnitudes = vec![0.0_f64; block.len() * FACTOR];
    for channel in 0..2 {
        let mut bins = vec![Complex::default(); frames];
        for (bin, frame) in bins[SILENCE..].iter_mut().zip(block) {
            bin.re = f64::from(frame[channel]);
        }
        forward.process(&mut bins);
        // The Nyquist bin is shared between the positive and negative frequencies.
        bins[half] *= 0.5;
        let mut padded = vec![Complex::default(); frames * FACTOR];
        padded[..=half].copy_from_slice(&bins[..=half]);
        padded[frames * FACTOR - half..].copy_from_slice(&bins[half..]);
        inverse.process(&mut padded);
        for (magnitude, value) in magnitudes.iter_mut().zip(&padded[SILENCE * FACTOR..]) {
            *magnitude = magnitude.max(value.re.abs() / frames as f64);
        }
    }
    magnitudes
}

fn peak_db(magnitudes: &[f64]) -> f64 {
    20.0 * magnitudes.iter().copied().fold(0.0, f64::max).log10()
}

/// The true peak of the whole of `block`.
fn reference_true_peak_dbtp(block: &[[f32; 2]]) -> f64 {
    peak_db(&reference_magnitudes(block))
}

fn sample_peak(block: &[[f32; 2]]) -> f32 {
    block
        .as_flattened()
        .iter()
        .fold(0.0, |peak, sample| peak.max(sample.abs()))
}

/// One second with 10 ms raised-cosine ends, so the onset adds no content above the signal's.
fn faded(signal: impl Fn(usize) -> f64) -> Vec<[f32; 2]> {
    let frames = RATE as usize;
    let fade = frames / 100;
    (0..frames)
        .map(|n| {
            let edge = n.min(frames - 1 - n).min(fade) as f64 / fade as f64;
            let sample = (signal(n) * (0.5 - 0.5 * (edge * TAU / 2.0).cos())) as f32;
            [sample, sample]
        })
        .collect()
}

fn tone(hz: f64, n: usize) -> f64 {
    (TAU * hz * n as f64 / f64::from(RATE)).sin()
}

/// Full-scale uniform noise, the same on every run; the channels differ.
fn white_noise(frames: usize) -> Vec<[f32; 2]> {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        ((state >> 40) as f32 / (1_u32 << 23) as f32) - 1.0
    };
    (0..frames).map(|_| [next(), next()]).collect()
}

/// White noise with every bin above 20 kHz removed, normalized to full scale.
fn band_limited_noise() -> Vec<[f32; 2]> {
    let mut noise = white_noise(RATE as usize);
    let frames = noise.len();
    let mut planner = FftPlanner::<f64>::new();
    let forward = planner.plan_fft_forward(frames);
    let inverse = planner.plan_fft_inverse(frames);
    // Bins are 1 Hz apart at this length.
    let cutoff = 20_000;
    for channel in 0..2 {
        let mut bins: Vec<_> = noise
            .iter()
            .map(|frame| Complex::new(f64::from(frame[channel]), 0.0))
            .collect();
        forward.process(&mut bins);
        bins[cutoff + 1..frames - cutoff].fill(Complex::default());
        inverse.process(&mut bins);
        for (frame, bin) in noise.iter_mut().zip(bins) {
            frame[channel] = (bin.re / frames as f64) as f32;
        }
    }
    let scale = sample_peak(&noise).recip();
    let fade = frames / 100;
    for (n, frame) in noise.iter_mut().enumerate() {
        let edge = n.min(frames - 1 - n).min(fade) as f32 / fade as f32;
        *frame = frame.map(|sample| sample * scale * edge);
    }
    noise
}

#[test]
fn the_limited_true_peak_stays_at_the_ceiling() {
    let signals = [
        ("sine 11.3 kHz", faded(|n| tone(11_300.0, n))),
        (
            "fs/4 at 45 degrees",
            faded(|n| (TAU * (n as f64 / 4.0 + 0.125)).sin()),
        ),
        (
            "15.5 + 8 kHz",
            faded(|n| 0.5 * (tone(15_500.0, n) + tone(8000.0, n))),
        ),
        ("noise below 20 kHz", band_limited_noise()),
        ("square 997 Hz", faded(|n| tone(997.0, n).signum())),
    ];
    for gain_db in [6.0, 12.0] {
        for (name, input) in &signals {
            let output = limit(&mut limiter(RATE, gain_db, CEILING_DB), input);
            let true_peak = true_peak_dbtp(&output);
            let peak = sample_peak(&output);
            eprintln!(
                "limiter {name}, gain {gain_db} dB, ceiling {CEILING_DB} dBTP: \
                 true peak {true_peak:.3} dBTP, sample peak {:.3} dBFS",
                db(peak)
            );
            assert!(
                true_peak <= f64::from(CEILING_DB),
                "{name} at {gain_db} dB: {true_peak} dBTP"
            );
            assert!(
                peak <= amplitude(CEILING_DB),
                "{name} at {gain_db} dB: sample peak {peak}"
            );
            // Holding the ceiling must not come from turning the signal far down.
            assert!(
                true_peak >= f64::from(CEILING_DB) - 1.0,
                "{name} at {gain_db} dB: {true_peak} dBTP"
            );
        }
    }
}

#[test]
fn full_band_noise_stays_at_the_ceiling_between_samples() {
    let input = white_noise(8192);
    for (gain_db, ceiling_db) in [
        (6.0, CEILING_DB),
        (24.0, CEILING_DB),
        (12.0, 0.0),
        (12.0, -24.0),
    ] {
        let output = limit(&mut limiter(RATE, gain_db, ceiling_db), &input);
        let true_peak = reference_true_peak_dbtp(&output);
        let over = true_peak - f64::from(ceiling_db);
        eprintln!(
            "full-band noise, gain {gain_db} dB, ceiling {ceiling_db} dBTP: FFT peak {true_peak:.3} dBTP"
        );
        assert!(
            over <= 0.0,
            "gain {gain_db} dB, ceiling {ceiling_db} dBTP: {over:.3} dB over"
        );
        // Holding the ceiling must not come from turning the signal far down.
        assert!(
            over >= -1.0,
            "gain {gain_db} dB, ceiling {ceiling_db} dBTP: {over:.3} dB"
        );
    }
}

#[test]
fn fast_release_preserves_the_ceiling_across_sample_rates() {
    let input = white_noise(16_384);
    for rate in [44_100, 48_000, 96_000, 192_000] {
        let mut limiter = Limiter::new(rate);
        limiter.set(12., CEILING_DB, 10.);
        let output = limit(&mut limiter, &input[8192..]);
        let peak = reference_true_peak_dbtp(&output);
        assert!(peak <= f64::from(CEILING_DB), "{rate} Hz: {peak} dBTP");
    }
}

#[test]
fn quiet_full_band_audio_is_only_delayed() {
    let mut input = white_noise(2048);
    for frame in &mut input {
        *frame = frame.map(|v| v * 0.1);
    }
    let mut limiter = limiter(RATE, 0., CEILING_DB);
    let output = limit(&mut limiter, &input);
    assert_eq!(&output[limiter.latency()..][..input.len()], &input);
    assert_eq!(limiter.take_reduction_db(), 0.);
}

#[test]
fn hostile_input_stays_finite_and_under_the_ceiling() {
    let noise = white_noise(RATE as usize);
    let mut bursts = vec![[0.0; 2]; 4800];
    for (n, frame) in bursts.iter_mut().enumerate() {
        match n % 1000 {
            0 => *frame = [100.0, -100.0],
            500..600 => *frame = [(-1.0_f32).powi(n as i32), 1e-30],
            _ => {}
        }
    }
    for ceiling_db in [0.0, CEILING_DB, -24.0] {
        for (name, input) in [("white noise", &noise), ("bursts", &bursts)] {
            let mut limiter = limiter(RATE, 24.0, ceiling_db);
            let output = limit(&mut limiter, input);
            assert!(
                output
                    .as_flattened()
                    .iter()
                    .all(|sample| sample.is_finite())
            );
            let peak = sample_peak(&output);
            let true_peak = true_peak_dbtp(&output);
            eprintln!(
                "limiter {name}, gain 24 dB, ceiling {ceiling_db} dBTP: \
                 true peak {true_peak:.3} dBTP, sample peak {:.3} dBFS",
                db(peak)
            );
            assert!(peak <= amplitude(ceiling_db), "{name}: {peak}");
            assert!(
                true_peak <= f64::from(ceiling_db),
                "{name}: {true_peak} dBTP"
            );
            assert!(limiter.take_reduction_db().is_finite());
        }
    }
}

#[test]
fn the_latency_is_the_look_ahead_plus_the_interpolator() {
    for (rate_hz, expected) in [(44_100, 99), (48_000, 107), (96_000, 203), (192_000, 395)] {
        let mut limiter = limiter(rate_hz, 0.0, CEILING_DB);
        assert_eq!(limiter.latency(), expected, "{rate_hz} Hz");
        let mut block = vec![[0.0; 2]; 1024];
        block[10] = [0.5, -0.25];
        limiter.process(&mut block);
        for (n, frame) in block.iter().enumerate() {
            let want = if n == 10 + expected {
                [0.5, -0.25]
            } else {
                [0.0; 2]
            };
            assert!(
                (frame[0] - want[0]).abs() < 1e-6 && (frame[1] - want[1]).abs() < 1e-6,
                "{rate_hz} Hz, frame {n}: {frame:?}"
            );
        }
        assert_eq!(limiter.take_reduction_db(), 0.0);
    }
}

#[test]
fn both_channels_get_the_same_gain() {
    let input: Vec<_> = sine(1000.0, 0.9, 9600)
        .into_iter()
        .map(|[left, _]| [0.05 * left, left])
        .collect();
    let mut limiter = limiter(RATE, 12.0, CEILING_DB);
    let output = limit(&mut limiter, &input);
    for frame in &output {
        assert!((frame[0] - 0.05 * frame[1]).abs() < 1e-6, "{frame:?}");
    }
    assert!(limiter.take_reduction_db() > 6.0);
}

#[test]
fn the_reduction_meter_is_positive_and_recovers() {
    let input = faded(|n| tone(997.0, n));
    let mut limiter = limiter(RATE, 6.0, CEILING_DB);
    limit(&mut limiter, &input);
    let reduction = limiter.take_reduction_db();
    // 6 dB of gain on a full-scale tone, down to 0.1 dB below the ceiling.
    let expected = 6.0 - CEILING_DB + 0.1;
    eprintln!("limiter reduction on a 997 Hz tone: {reduction:.3} dB (expected {expected:.3})");
    assert!(
        (reduction - expected).abs() <= 0.1,
        "{reduction} != {expected}"
    );

    // After two seconds of quiet input the 100 ms release has returned to unity.
    let quiet = 0.01;
    let mut tail = vec![[quiet, quiet]; 2 * RATE as usize];
    limiter.process(&mut tail);
    limiter.take_reduction_db();
    let level = tail[tail.len() - 1][0];
    assert!((db(level / quiet) - 6.0).abs() < 0.01, "{level}");
}

#[test]
fn a_new_ceiling_arrives_with_the_input_it_was_set_for() {
    const CHANGE: usize = 4813;
    let input = faded(|n| (TAU * (n as f64 / 4.0 + 0.125)).sin());
    for quality in [LimiterQuality::Standard, LimiterQuality::HighQuality] {
        for (before, after) in [(-1.0, -24.0), (-24.0, -1.0)] {
            let mut limiter = Limiter::with_quality(RATE, quality);
            limiter.set(6.0, before, 100.0);
            let mut output = input[..9600].to_vec();
            let (head, tail) = output.split_at_mut(CHANGE);
            limiter.process(head);
            limiter.set(6.0, after, 100.0);
            limiter.process(tail);

            let arrival = (CHANGE + limiter.latency()) * REFERENCE_FACTOR;
            let magnitudes = reference_magnitudes(&output);
            // The ends of the excerpt are left out: cutting the tone there rings.
            let span = 1024 * REFERENCE_FACTOR;
            let old = peak_db(&magnitudes[arrival - span..arrival]);
            let new = peak_db(&magnitudes[arrival..arrival + span]);
            let context = format!("{quality:?} {before} to {after}: {old:.3}, {new:.3} dBTP");
            assert!(old <= f64::from(before), "{context}");
            assert!(new <= f64::from(after), "{context}");
            // Before the change the old ceiling is still in force, not the new one early.
            let settled = peak_db(&magnitudes[arrival - span..arrival - span / 2]);
            assert!(settled >= f64::from(before) - 0.5, "{context}");
        }
    }
}

#[test]
fn limiter_block_size_and_reset_do_not_change_the_output() {
    let input = white_noise(4096);
    for quality in [LimiterQuality::Standard, LimiterQuality::HighQuality] {
        let mut limiter = Limiter::with_quality(RATE, quality);
        limiter.set(12., CEILING_DB, 100.);
        let mut whole = input.clone();
        limiter.process(&mut whole);
        for size in [1, 7, 31, 32, 33, 256] {
            limiter.reset();
            assert_eq!(limiter.take_reduction_db(), 0.0);
            let mut split = input.clone();
            for block in split.chunks_mut(size) {
                limiter.process(block);
            }
            assert_eq!(split, whole, "{quality:?} block size {size} after reset");
        }
    }
}

#[test]
fn the_true_peak_monitor_reads_between_samples_across_blocks() {
    // Every sample of this tone is 3 dB below its crest.
    let mut input = faded(|n| (TAU * (n as f64 / 4.0 + 0.125)).sin());
    input.resize(input.len() + 64, [0.0; 2]);
    let mut monitor = TruePeak::default();
    let whole = monitor.process(&input);
    eprintln!(
        "true peak monitor, fs/4 at 45 degrees: {:.3} dBTP (export meter {:.3}, samples {:.3})",
        db(whole),
        true_peak_dbtp(&input),
        db(sample_peak(&input))
    );
    assert!(db(whole).abs() <= 0.1, "{}", db(whole));

    monitor.reset();
    let split = input
        .chunks(7)
        .map(|block| monitor.process(block))
        .fold(0.0, f32::max);
    assert_eq!(split, whole);

    monitor.reset();
    assert_eq!(monitor.process(&[[0.0; 2]; 64]), 0.0);
}
