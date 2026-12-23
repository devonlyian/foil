use super::*;
use rustfft::{FftPlanner, num_complex::Complex};
use std::f64::consts::{FRAC_1_SQRT_2, PI};

const SHAPES: [Shape; 8] = [
    Shape::Bell,
    Shape::LowShelf,
    Shape::HighShelf,
    Shape::LowCut,
    Shape::HighCut,
    Shape::Notch,
    Shape::BandPass,
    Shape::Tilt,
];
const PLACEMENTS: [Placement; 5] = [
    Placement::Stereo,
    Placement::Left,
    Placement::Right,
    Placement::Mid,
    Placement::Side,
];
const SECTIONS: [u8; 6] = [1, 2, 3, 4, 6, 8];
const RATES: [u32; 4] = [44_100, 48_000, 96_000, 192_000];

fn band(shape: Shape, frequency: f64, gain_db: f64, q: f64) -> Band {
    Band {
        shape,
        frequency,
        gain_db,
        q,
        sections: 1,
        placement: Placement::Stereo,
    }
}

fn equalizer(rate: u32, bands: &[Band]) -> Equalizer {
    let mut equalizer = Equalizer::new(rate);
    for (index, band) in bands.iter().enumerate() {
        equalizer.set_band(index, Some(*band));
    }
    equalizer
}

/// Deterministic white noise in -0.5..0.5, independent per channel.
fn noise(frames: usize) -> Vec<[f32; 2]> {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 40) as f32 / (1u32 << 24) as f32 - 0.5
    };
    (0..frames).map(|_| [next(), next()]).collect()
}

/// Magnitude in dB of the analog prototype the band is matched to (bell and shelves).
fn analog_db(band: &Band, hz: f64) -> f64 {
    let a = 10f64.powf(band.gain_db / 40.0);
    let s = Complex::new(0.0, hz / band.frequency);
    let s2 = s * s;
    let h = match band.shape {
        Shape::Bell => (s2 + s * (a / band.q) + 1.0) / (s2 + s / (a * band.q) + 1.0),
        Shape::LowShelf | Shape::HighShelf => {
            let damping = s * (a.sqrt() / (band.q * FRAC_1_SQRT_2));
            if band.shape == Shape::LowShelf {
                (s2 + damping + a) / (s2 * a + damping + 1.0) * a
            } else {
                (s2 * a + damping + 1.0) / (s2 + damping + a) * a
            }
        }
        shape => panic!("no analog reference for {shape:?}"),
    };
    20.0 * h.norm().log10()
}

/// Impulse responses of single bands, reusing the FFT plans and buffers.
struct Analyzer {
    planner: FftPlanner<f64>,
    block: Vec<[f32; 2]>,
    spectrum: Vec<Complex<f64>>,
    scratch: Vec<Complex<f64>>,
}

impl Analyzer {
    fn new() -> Self {
        Self {
            planner: FftPlanner::new(),
            block: Vec::new(),
            spectrum: Vec::new(),
            scratch: Vec::new(),
        }
    }

    fn spectrum(&mut self, band: &Band, rate: u32, frames: usize) -> &[Complex<f64>] {
        self.block.clear();
        self.block.resize(frames, [0.0; 2]);
        self.block[0] = [1.0; 2];
        equalizer(rate, std::slice::from_ref(band)).process(&mut self.block);
        self.spectrum.clear();
        self.spectrum.extend(
            self.block
                .iter()
                .map(|frame| Complex::new(f64::from(frame[0]), 0.0)),
        );
        let fft = self.planner.plan_fft_forward(frames);
        self.scratch
            .resize(fft.get_inplace_scratch_len(), Complex::default());
        fft.process_with_scratch(&mut self.spectrum, &mut self.scratch);
        &self.spectrum
    }
}

/// Long enough for the slowest pole of `band` to decay far below the tolerance.
fn impulse_frames(band: &Band, rate: u32) -> usize {
    let pole_q = band.q * 10f64.powf(band.gain_db.abs() / 40.0);
    let decay_seconds = pole_q / (PI * band.frequency);
    let frames = (16.0 * decay_seconds * f64::from(rate)).ceil() as usize;
    frames.next_power_of_two().clamp(1 << 14, 1 << 20)
}

/// Compares the impulse response with the analog curve at the FFT bins nearest to 3000
/// logarithmically spaced frequencies from 20 Hz to 20 kHz.
fn assert_matches_analog(rate: u32, shapes: &[Shape], qs: &[f64], limit_db: f64) {
    const POINTS: u32 = 3000;
    const CENTERS: [f64; 13] = [
        20.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 10_000.0, 12_000.0,
        14_000.0, 16_000.0,
    ];
    let mut analyzer = Analyzer::new();
    let mut worst: Option<(f64, Band, f64)> = None;
    for &shape in shapes {
        for &q in qs {
            for gain_db in [-12.0, -6.0, 6.0, 12.0] {
                for frequency in CENTERS {
                    let band = band(shape, frequency, gain_db, q);
                    let frames = impulse_frames(&band, rate);
                    let spectrum = analyzer.spectrum(&band, rate, frames);
                    let bin_hz = f64::from(rate) / frames as f64;
                    let first = (20.0 / bin_hz).ceil() as usize;
                    let last = (20_000.0 / bin_hz).floor() as usize;
                    let mut previous = 0;
                    for point in 0..POINTS {
                        let hz = 20.0 * 1000f64.powf(f64::from(point) / f64::from(POINTS - 1));
                        let bin = ((hz / bin_hz).round() as usize).clamp(first, last);
                        if bin == previous {
                            continue;
                        }
                        previous = bin;
                        let hz = bin as f64 * bin_hz;
                        let measured = 20.0 * spectrum[bin].norm().log10();
                        let error = (measured - analog_db(&band, hz)).abs();
                        if worst.is_none_or(|(most, ..)| error.is_nan() || error > most) {
                            worst = Some((error, band, hz));
                        }
                    }
                }
            }
        }
    }
    let (error, band, hz) = worst.expect("the sweep is not empty");
    assert!(
        error <= limit_db,
        "{error:.3} dB at {hz:.1} Hz, {rate} Hz rate, {band:?}"
    );
}

const BELL_QS: [f64; 6] = [0.3, FRAC_1_SQRT_2, 1.0, 3.0, 8.0, 18.0];
const SHELF_QS: [f64; 3] = [0.3, FRAC_1_SQRT_2, 1.0];
const SHELVES: [Shape; 2] = [Shape::LowShelf, Shape::HighShelf];

#[test]
fn bell_follows_the_analog_curve_at_48_khz() {
    assert_matches_analog(48_000, &[Shape::Bell], &BELL_QS, 0.6);
}

#[test]
fn shelves_follow_the_analog_curve_at_48_khz() {
    assert_matches_analog(48_000, &SHELVES, &SHELF_QS, 0.6);
}

#[test]
fn bell_follows_the_analog_curve_at_96_khz() {
    assert_matches_analog(96_000, &[Shape::Bell], &BELL_QS, 0.25);
}

#[test]
fn shelves_follow_the_analog_curve_at_96_khz() {
    assert_matches_analog(96_000, &SHELVES, &SHELF_QS, 0.25);
}

#[test]
fn extreme_settings_stay_finite_and_bounded() {
    let mut block = vec![[0.0f32; 2]; 4096];
    for rate in RATES {
        let mut equalizer = Equalizer::new(rate);
        for shape in SHAPES {
            let sections: &[u8] = match shape {
                Shape::LowCut | Shape::HighCut => &SECTIONS,
                _ => &[1],
            };
            for &sections in sections {
                for frequency in [10.0, 1000.0, 0.49 * f64::from(rate), 30_000.0] {
                    for q in [0.025, 1.0, 40.0] {
                        for gain_db in [-30.0, -0.1, 0.1, 30.0] {
                            let band = Band {
                                sections,
                                ..band(shape, frequency, gain_db, q)
                            };
                            equalizer.set_band(0, Some(band));
                            equalizer.reset();
                            block.fill([0.0; 2]);
                            block[0] = [1.0, -1.0];
                            equalizer.process(&mut block);
                            assert!(
                                block
                                    .iter()
                                    .flatten()
                                    .all(|sample| sample.is_finite() && sample.abs() < 1000.0),
                                "{rate} Hz rate, {band:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn every_shape_and_slope_decays_after_an_impulse() {
    let mut block = vec![[0.0f32; 2]; 1 << 15];
    for rate in RATES {
        for shape in SHAPES {
            for sections in SECTIONS {
                for gain_db in [-30.0, 30.0] {
                    let band = Band {
                        sections,
                        ..band(shape, 1000.0, gain_db, 1.0)
                    };
                    block.fill([0.0; 2]);
                    block[0] = [1.0; 2];
                    equalizer(rate, &[band]).process(&mut block);
                    let tail = &block[block.len() - 1024..];
                    assert!(
                        tail.iter().flatten().all(|sample| sample.abs() < 1e-4),
                        "{rate} Hz rate, {band:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn response_db_matches_the_measured_impulse_response() {
    const FRAMES: usize = 1 << 17;
    let mut analyzer = Analyzer::new();
    for rate in [48_000, 96_000] {
        for shape in SHAPES {
            for (sections, q) in [(1, 0.7), (4, 2.0)] {
                let band = Band {
                    sections,
                    ..band(shape, 1500.0, 9.0, q)
                };
                let spectrum = analyzer.spectrum(&band, rate, FRAMES);
                for bin in (1..FRAMES / 2).step_by(31) {
                    let hz = bin as f64 * f64::from(rate) / FRAMES as f64;
                    let expected = response_db(&band, rate, hz);
                    // Deep stopbands fall below what the f32 impulse response resolves.
                    if expected < -60.0 {
                        continue;
                    }
                    let measured = 20.0 * spectrum[bin].norm().log10();
                    assert!(
                        (measured - expected).abs() <= 0.01,
                        "{measured} != {expected} dB at {hz} Hz, {rate} Hz rate, {band:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn cuts_bandpass_and_notch_hit_their_design_points() {
    for rate in RATES {
        for sections in SECTIONS {
            for shape in [Shape::LowCut, Shape::HighCut] {
                let cut = Band {
                    sections,
                    ..band(shape, 1000.0, 0.0, 1.0)
                };
                let at_corner = response_db(&cut, rate, 1000.0);
                assert!(
                    (at_corner - 20.0 * FRAC_1_SQRT_2.log10()).abs() < 0.01,
                    "{at_corner} dB, {rate} Hz rate, {cut:?}"
                );
                let stopband = if shape == Shape::LowCut {
                    125.0
                } else {
                    8000.0
                };
                // Three octaves out, each section adds close to 36 dB.
                assert!(
                    response_db(&cut, rate, stopband) < -30.0 * f64::from(sections),
                    "{rate} Hz rate, {cut:?}"
                );
            }
        }
        let bandpass = band(Shape::BandPass, 1000.0, 0.0, 4.0);
        assert!(response_db(&bandpass, rate, 1000.0).abs() < 0.01);
        let notch = band(Shape::Notch, 1000.0, 0.0, 4.0);
        assert!(response_db(&notch, rate, 1000.0) < -60.0);
        assert!(response_db(&notch, rate, 20.0).abs() < 0.01);
    }
}

#[test]
fn flat_bell_leaves_the_signal_unchanged() {
    for frequency in [20.0, 1000.0, 20_000.0] {
        for q in [0.025, 1.0, 40.0] {
            let input = noise(4096);
            let mut output = input.clone();
            equalizer(48_000, &[band(Shape::Bell, frequency, 0.0, q)]).process(&mut output);
            for (before, after) in input.iter().flatten().zip(output.iter().flatten()) {
                assert!((before - after).abs() <= 1e-6, "{frequency} Hz, Q {q}");
            }
        }
    }
}

#[test]
fn left_and_right_placement_keep_the_other_channel() {
    let input = noise(4096);
    for (placement, filtered) in [(Placement::Left, 0), (Placement::Right, 1)] {
        let boost = Band {
            placement,
            ..band(Shape::Bell, 1000.0, 12.0, 1.0)
        };
        let mut output = input.clone();
        equalizer(48_000, &[boost]).process(&mut output);
        let kept = 1 - filtered;
        assert!(input.iter().zip(&output).all(|(a, b)| a[kept] == b[kept]));
        assert!(
            input
                .iter()
                .zip(&output)
                .any(|(a, b)| (a[filtered] - b[filtered]).abs() > 0.1)
        );
    }
}

#[test]
fn mid_and_side_placement_filter_only_their_component() {
    for (placement, filtered_sign) in [(Placement::Mid, 1.0f32), (Placement::Side, -1.0)] {
        let boost = Band {
            placement,
            ..band(Shape::Bell, 1000.0, 12.0, 1.0)
        };
        // A signal made only of the other component passes through.
        let other: Vec<[f32; 2]> = noise(4096)
            .iter()
            .map(|frame| [frame[0], -filtered_sign * frame[0]])
            .collect();
        let mut output = other.clone();
        equalizer(48_000, &[boost]).process(&mut output);
        for (before, after) in other.iter().flatten().zip(output.iter().flatten()) {
            assert!((before - after).abs() <= 1e-6, "{placement:?}");
        }
        // Its own component is filtered and stays that component.
        let own: Vec<[f32; 2]> = noise(4096)
            .iter()
            .map(|frame| [frame[0], filtered_sign * frame[0]])
            .collect();
        let mut output = own.clone();
        equalizer(48_000, &[boost]).process(&mut output);
        for frame in &output {
            assert!(
                (frame[0] - filtered_sign * frame[1]).abs() <= 1e-6,
                "{placement:?}"
            );
        }
        assert!(
            own.iter()
                .zip(&output)
                .any(|(a, b)| (a[0] - b[0]).abs() > 0.1)
        );
    }
}

fn mixed_bands() -> Vec<Band> {
    SHAPES
        .iter()
        .zip(0u8..)
        .map(|(&shape, index)| Band {
            shape,
            frequency: 60.0 * 2f64.powi(i32::from(index)),
            gain_db: if index % 2 == 0 { 6.0 } else { -6.0 },
            q: 1.5,
            sections: 1 + index % 3,
            placement: PLACEMENTS[usize::from(index) % PLACEMENTS.len()],
        })
        .collect()
}

fn process_in_blocks(equalizer: &mut Equalizer, input: &[[f32; 2]], size: usize) -> Vec<[f32; 2]> {
    let mut output = input.to_vec();
    for block in output.chunks_mut(size) {
        equalizer.process(block);
    }
    output
}

#[test]
fn output_does_not_depend_on_the_block_size() {
    let input = noise(4096);
    let bands = mixed_bands();
    let whole = process_in_blocks(&mut equalizer(48_000, &bands), &input, input.len());
    for size in [1, 7, 32, 256] {
        let split = process_in_blocks(&mut equalizer(48_000, &bands), &input, size);
        assert!(split == whole, "block size {size}");
    }
}

#[test]
fn reset_and_band_removal_restore_the_initial_behaviour() {
    let input = noise(1024);
    let bands = mixed_bands();
    let mut used = equalizer(48_000, &bands);
    let first = process_in_blocks(&mut used, &input, 256);
    used.reset();
    assert!(process_in_blocks(&mut used, &input, 256) == first);

    for index in 0..bands.len() {
        used.set_band(index, None);
    }
    assert!(process_in_blocks(&mut used, &input, 256) == input);
}

#[test]
fn transfer_matches_the_processed_impulses_across_placements() {
    const RATE: u32 = 48_000;
    const FRAMES: usize = 1 << 15;
    let bands = mixed_bands();
    let fft = FftPlanner::<f64>::new().plan_fft_forward(FRAMES);
    for (input, channel) in [(Placement::Left, 0), (Placement::Right, 1)] {
        let mut block = vec![[0.0f32; 2]; FRAMES];
        block[0][channel] = 1.0;
        equalizer(RATE, &bands).process(&mut block);
        let outputs = [0, 1].map(|out| {
            let mut spectrum: Vec<_> = block
                .iter()
                .map(|frame| Complex::new(f64::from(frame[out]), 0.0))
                .collect();
            fft.process(&mut spectrum);
            spectrum
        });
        for bin in [64, 256, 700, 2048, 6000] {
            let hz = bin as f64 * f64::from(RATE) / FRAMES as f64;
            let mut transfer = Transfer::IDENTITY;
            for band in &bands {
                transfer.then(band.placement, response(band, RATE, hz));
            }
            let power: f64 = outputs.iter().map(|output| output[bin].norm_sqr()).sum();
            let measured = 10.0 * power.log10();
            let predicted = transfer.gain_db(input);
            assert!(
                (predicted - measured).abs() < 0.01,
                "{input:?} at {hz} Hz: {predicted} dB, measured {measured}"
            );
        }
    }
}

/// Run with `cargo test --release -p foil-dsp --lib benchmark_stereo -- --ignored --nocapture`.
#[test]
#[ignore = "release timing"]
fn benchmark_stereo() {
    const RATE: u32 = 48_000;
    const SECONDS: u32 = 10;
    let bands: Vec<Band> = (0u8..)
        .take(BANDS)
        .map(|index| {
            let frequency = 30.0 * 1.3f64.powi(i32::from(index));
            let gain_db = if index % 2 == 0 { 3.0 } else { -3.0 };
            band(Shape::Bell, frequency, gain_db, 1.0)
        })
        .collect();
    let mut equalizer = equalizer(RATE, &bands);
    let mut audio = noise((RATE * SECONDS) as usize);
    let start = std::time::Instant::now();
    for block in audio.chunks_mut(256) {
        equalizer.process(std::hint::black_box(block));
    }
    let elapsed = start.elapsed();
    std::hint::black_box(&audio);
    println!("{BANDS} stereo bells, {SECONDS} s at {RATE} Hz: {elapsed:?}");
    if !cfg!(debug_assertions) {
        let limit = std::time::Duration::from_secs(u64::from(SECONDS)) / 50;
        assert!(elapsed <= limit, "{elapsed:?} exceeds {limit:?}");
    }
}
