use super::LinearPhase;
use crate::equalizer::{BANDS, Band, DynamicEqualizer, Dynamics, Placement, Shape};
use rustfft::{FftPlanner, num_complex::Complex};
use std::f64::consts::{FRAC_1_SQRT_2, PI};

const RATE: u32 = 48_000;
/// FIR length at 44.1 and 48 kHz.
const TAPS: usize = 16_384;
/// Far longer than a kernel redesign, its transforms and the crossfade, twice over.
const SETTLE: usize = 1 << 17;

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

fn placed(band: Band, placement: Placement) -> Band {
    Band { placement, ..band }
}

fn slots(bands: &[Band]) -> [Option<Band>; BANDS] {
    std::array::from_fn(|index| bands.get(index).copied())
}

/// The FIR with its dynamic equalizer, detectors hearing the input.
struct Filter {
    fir: LinearPhase,
    realtime: DynamicEqualizer,
}

impl Filter {
    fn new(rate: u32, bands: [Option<Band>; BANDS], dynamics: [Dynamics; BANDS]) -> Self {
        let mut realtime = DynamicEqualizer::new(rate);
        Self {
            fir: LinearPhase::new(rate, bands, dynamics, &mut realtime),
            realtime,
        }
    }

    fn latency(&self) -> usize {
        self.fir.latency()
    }

    fn set_band(&mut self, index: usize, band: Option<Band>) {
        self.set_dynamic(index, band, Dynamics::default());
    }

    fn set_dynamic(&mut self, index: usize, band: Option<Band>, dynamics: Dynamics) {
        self.fir.set_band(index, band, dynamics, &mut self.realtime);
    }

    fn process(&mut self, block: &mut [[f32; 2]]) {
        let mut detector = [[0.0; 2]; 512];
        for chunk in block.chunks_mut(detector.len()) {
            let detector = &mut detector[..chunk.len()];
            detector.copy_from_slice(chunk);
            self.fir.process(chunk, detector, &mut self.realtime);
        }
    }

    fn reset(&mut self) {
        self.fir.reset(&mut self.realtime);
    }
}

fn linear(bands: &[Band]) -> Filter {
    Filter::new(RATE, slots(bands), [Dynamics::default(); BANDS])
}

/// Linear gain of the analog prototype, written independently of the filter design.
fn analytic_gain(band: &Band, hz: f64) -> f64 {
    let a = 10f64.powf(band.gain_db / 40.0);
    let w = hz / band.frequency;
    let s = Complex::new(0.0, w);
    let s2 = s * s;
    let shelf = s * (a.sqrt() / (band.q * FRAC_1_SQRT_2));
    match band.shape {
        Shape::Bell => ((s2 + s * (a / band.q) + 1.0) / (s2 + s / (a * band.q) + 1.0)).norm(),
        Shape::LowShelf => ((s2 + shelf + a) / (s2 * a + shelf + 1.0) * a).norm(),
        Shape::HighShelf => ((s2 * a + shelf + 1.0) / (s2 + shelf + a) * a).norm(),
        // Butterworth, which is what a single cut section is at Q 1.
        Shape::LowCut => (w.powi(4) / (1.0 + w.powi(4))).sqrt(),
        Shape::HighCut => (1.0 + w.powi(4)).sqrt().recip(),
        shape => panic!("no analytic reference for {shape:?}"),
    }
}

/// Deterministic white noise in -0.25..0.25, independent per channel.
fn noise(frames: usize) -> Vec<[f32; 2]> {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        ((state >> 40) as f32 / (1u32 << 24) as f32 - 0.5) * 0.5
    };
    (0..frames).map(|_| [next(), next()]).collect()
}

fn process_in_blocks(filter: &mut Filter, signal: &mut [[f32; 2]], size: usize) {
    for block in signal.chunks_mut(size) {
        filter.process(block);
    }
}

/// The whole response to `input` on the first frame, fed in 128-frame callbacks.
fn impulse(filter: &mut Filter, input: [f32; 2]) -> Vec<[f32; 2]> {
    let mut signal = vec![[0.0; 2]; filter.latency() + TAPS / 2 + 1024];
    signal[0] = input;
    process_in_blocks(filter, &mut signal, 128);
    signal
}

fn settle(filter: &mut Filter) {
    let mut silence = vec![[0.0; 2]; SETTLE];
    process_in_blocks(filter, &mut silence, 128);
}

#[track_caller]
fn assert_same(actual: &[[f32; 2]], expected: &[[f32; 2]], tolerance: f32) {
    assert_eq!(actual.len(), expected.len());
    for (frame, (a, b)) in actual.iter().zip(expected).enumerate() {
        assert!(
            (a[0] - b[0]).abs() <= tolerance && (a[1] - b[1]).abs() <= tolerance,
            "frame {frame}: {a:?} != {b:?}"
        );
    }
}

/// Spectrum of one output channel with the latency removed, so a linear-phase response is real.
fn zero_phase_spectrum(response: &[[f32; 2]], channel: usize, latency: usize) -> Vec<Complex<f64>> {
    const FRAMES: usize = 1 << 16;
    let mut spectrum = vec![Complex::default(); FRAMES];
    for (frame, sample) in response.iter().enumerate() {
        let offset = (frame as isize - latency as isize).rem_euclid(FRAMES as isize) as usize;
        spectrum[offset] += Complex::new(f64::from(sample[channel]), 0.0);
    }
    FftPlanner::new()
        .plan_fft_forward(FRAMES)
        .process(&mut spectrum);
    spectrum
}

/// Checks the audible bins where the analytic gain is at least `floor_db`.
#[track_caller]
fn assert_matches_analytic(band: Band, floor_db: f64) {
    let mut filter = linear(&[band]);
    let latency = filter.latency();
    let response = impulse(&mut filter, [1.0; 2]);
    let spectrum = zero_phase_spectrum(&response, 0, latency);
    let bin_hz = f64::from(RATE) / spectrum.len() as f64;
    let bins = (20.0 / bin_hz).ceil() as usize..=(20_000.0 / bin_hz) as usize;
    for (bin, value) in spectrum
        .iter()
        .enumerate()
        .take(*bins.end() + 1)
        .skip(*bins.start())
    {
        let hz = bin as f64 * bin_hz;
        let expected = 20.0 * analytic_gain(&band, hz).log10();
        if expected < floor_db {
            continue;
        }
        let error = 20.0 * value.norm().log10() - expected;
        assert!(error.abs() <= 0.2, "{band:?}: {error} dB at {hz} Hz");
    }
}

#[test]
fn bells_and_shelves_follow_the_analytic_curve() {
    for shape in [Shape::Bell, Shape::LowShelf, Shape::HighShelf] {
        for frequency in [40.0, 250.0, 1000.0, 8000.0, 16_000.0] {
            for gain_db in [-12.0, 6.0, 12.0] {
                for q in [0.3, 1.0] {
                    assert_matches_analytic(band(shape, frequency, gain_db, q), f64::MIN);
                }
            }
        }
    }
}

#[test]
fn cuts_follow_the_analytic_curve_down_to_the_knee() {
    assert_matches_analytic(band(Shape::LowCut, 200.0, 0.0, 1.0), -12.0);
    assert_matches_analytic(band(Shape::HighCut, 5000.0, 0.0, 1.0), -12.0);
}

#[test]
fn flat_filter_is_a_pure_delay_of_the_reported_latency() {
    for (rate, latency) in [
        (44_100, 8_704),
        (48_000, 8_704),
        (88_200, 16_896),
        (96_000, 16_896),
        (176_400, 33_280),
        (192_000, 33_280),
    ] {
        let mut filter = Filter::new(rate, [None; BANDS], [Dynamics::default(); BANDS]);
        assert_eq!(filter.latency(), latency, "{rate} Hz");
        assert_eq!(crate::equalizer::linear_latency(rate), latency);
        let input = noise(2048);
        let mut output = input.clone();
        output.resize(latency + input.len(), [0.0; 2]);
        process_in_blocks(&mut filter, &mut output, 128);
        assert_same(&output[..latency], &vec![[0.0; 2]; latency], 1e-6);
        assert_same(&output[latency..], &input, 1e-6);
    }
}

#[test]
fn impulse_response_is_symmetric_around_the_latency() {
    let mut filter = linear(&[
        band(Shape::LowCut, 80.0, 0.0, 1.0),
        placed(band(Shape::Bell, 1000.0, 9.0, 4.0), Placement::Mid),
        placed(band(Shape::HighShelf, 6000.0, -6.0, 1.0), Placement::Left),
    ]);
    let latency = filter.latency();
    for input in [[1.0, 0.0], [0.0, 1.0]] {
        filter.reset();
        let response = impulse(&mut filter, input);
        for offset in 1..TAPS / 2 {
            let (before, after) = (response[latency - offset], response[latency + offset]);
            assert!(
                (before[0] - after[0]).abs() <= 1e-5 && (before[1] - after[1]).abs() <= 1e-5,
                "offset {offset}: {before:?} != {after:?}"
            );
        }
    }
}

#[test]
fn stereo_bands_filter_both_channels_alike_without_crossfeed() {
    let bands = [band(Shape::Bell, 1000.0, 12.0, 1.0)];
    let left = impulse(&mut linear(&bands), [1.0, 0.0]);
    let right = impulse(&mut linear(&bands), [0.0, 1.0]);
    for (l, r) in left.iter().zip(&right) {
        assert!(l[1].abs() <= 1e-7 && r[0].abs() <= 1e-7);
        assert!((l[0] - r[1]).abs() <= 1e-7);
    }
}

#[test]
fn placements_combine_as_a_matrix_in_band_order() {
    let left = placed(band(Shape::Bell, 1000.0, 12.0, 1.0), Placement::Left);
    let mid = placed(band(Shape::Bell, 2000.0, -9.0, 0.7), Placement::Mid);
    let side = placed(band(Shape::HighShelf, 500.0, 6.0, 1.0), Placement::Side);
    let right = placed(band(Shape::LowShelf, 300.0, -6.0, 1.0), Placement::Right);
    let bands = [left, mid, side, right];
    let mut filter = linear(&bands);
    let latency = filter.latency();

    for (input_channel, input) in [[1.0, 0.0], [0.0, 1.0]].into_iter().enumerate() {
        filter.reset();
        let response = impulse(&mut filter, input);
        let outputs = [0, 1].map(|channel| zero_phase_spectrum(&response, channel, latency));
        for hz in [50.0, 300.0, 1000.0, 2000.0, 5000.0, 15_000.0] {
            let bin = (hz * outputs[0].len() as f64 / f64::from(RATE)).round() as usize;
            let hz = bin as f64 * f64::from(RATE) / outputs[0].len() as f64;
            let [a, b, c, d] = bands.map(|band| analytic_gain(&band, hz));
            let mut expected = [0.0; 2];
            expected[input_channel] = 1.0;
            let [mut l, mut r] = expected;
            l *= a;
            let (m, s) = ((l + r) * 0.5 * b, (l - r) * 0.5);
            (l, r) = (m + s, m - s);
            let (m, s) = ((l + r) * 0.5, (l - r) * 0.5 * c);
            (l, r) = (m + s, m - s);
            r *= d;
            for (channel, want) in [l, r].into_iter().enumerate() {
                let got = outputs[channel][bin];
                assert!(
                    (got - Complex::new(want, 0.0)).norm() <= 0.03,
                    "input {input_channel}, output {channel}, {hz} Hz: {got} != {want}"
                );
            }
        }
    }
}

#[test]
fn output_does_not_depend_on_the_callback_size() {
    // The band change lands on the same sample for every callback size.
    const CHANGE: usize = 3_000;
    let input = noise(48_000);
    let start = band(Shape::Bell, 500.0, 6.0, 1.0);
    let side = placed(band(Shape::HighShelf, 4000.0, -6.0, 1.0), Placement::Side);
    let run = |size: usize| {
        let mut filter = linear(&[start, side]);
        let mut output = input.clone();
        let (before, after) = output.split_at_mut(CHANGE);
        process_in_blocks(&mut filter, before, size);
        filter.set_band(0, Some(band(Shape::Bell, 2000.0, -9.0, 1.0)));
        process_in_blocks(&mut filter, after, size);
        output
    };
    let whole = run(input.len());
    for size in [1, 7, 31, 32, 128, 511, 512, 513] {
        assert_same(&run(size), &whole, 1e-6);
    }
}

/// The settled filter must be the one `new` would have built from `bands`.
#[track_caller]
fn assert_settled_to(filter: &mut Filter, bands: &[Band]) {
    settle(filter);
    for input in [[1.0, 0.0], [0.0, 1.0]] {
        filter.reset();
        let actual = impulse(filter, input);
        assert_same(&actual, &impulse(&mut linear(bands), input), 1e-5);
    }
}

#[test]
fn band_changes_reach_the_same_response_as_a_new_filter() {
    let bell = band(Shape::Bell, 1000.0, 12.0, 1.0);
    let shelf = placed(band(Shape::LowShelf, 200.0, -6.0, 1.0), Placement::Mid);
    let mut filter = linear(&[]);
    filter.set_band(0, Some(bell));
    assert_settled_to(&mut filter, &[bell]);
    // Adding a placed band turns one kernel into a matrix, and removing it turns it back.
    filter.set_band(1, Some(shelf));
    assert_settled_to(&mut filter, &[bell, shelf]);
    filter.set_band(1, None);
    assert_settled_to(&mut filter, &[bell]);
    filter.set_band(0, None);
    assert_settled_to(&mut filter, &[]);
}

#[test]
fn changes_made_while_an_update_is_running_are_not_lost() {
    let first = band(Shape::Bell, 300.0, 9.0, 1.0);
    let second = band(Shape::Bell, 3000.0, -9.0, 1.0);
    let third = placed(band(Shape::HighShelf, 6000.0, 6.0, 1.0), Placement::Right);
    for elapsed in [32, 1_000, 5_000, 20_000, 40_000] {
        let mut filter = linear(&[]);
        filter.set_band(0, Some(first));
        process_in_blocks(&mut filter, &mut noise(elapsed), 128);
        filter.set_band(0, Some(second));
        filter.set_band(1, Some(third));
        assert_settled_to(&mut filter, &[second, third]);
    }
}

#[test]
fn a_band_change_crossfades_without_a_jump() {
    let mut filter = linear(&[]);
    let mut signal: Vec<[f32; 2]> = (0..SETTLE)
        .map(|frame| {
            let value = (0.25 * (2.0 * PI * 1000.0 * frame as f64 / f64::from(RATE)).sin()) as f32;
            [value; 2]
        })
        .collect();
    let (before, after) = signal.split_at_mut(2 * TAPS);
    process_in_blocks(&mut filter, before, 128);
    filter.set_band(0, Some(band(Shape::Bell, 1000.0, 12.0, 1.0)));
    process_in_blocks(&mut filter, after, 128);
    // The boosted 1 kHz sine peaks just under 1.0 and moves at most 0.131 per sample.
    let steady = &signal[TAPS + filter.latency()..];
    for pair in steady.windows(2) {
        assert!((pair[1][0] - pair[0][0]).abs() <= 0.14);
    }
    let peak = steady[steady.len() - 480..]
        .iter()
        .fold(0.0f32, |peak, frame| peak.max(frame[0].abs()));
    assert!((peak - 0.995).abs() < 0.02, "{peak}");
}

#[test]
fn reset_drops_the_signal_history_and_keeps_the_bands() {
    let bands = [
        band(Shape::Bell, 100.0, 12.0, 1.0),
        placed(band(Shape::HighShelf, 4000.0, -6.0, 1.0), Placement::Side),
    ];
    let mut input = noise(1_000);
    input.resize(TAPS + 2_000, [0.0; 2]);
    let mut expected = input.clone();
    process_in_blocks(&mut linear(&bands), &mut expected, 128);

    let mut filter = linear(&bands);
    process_in_blocks(&mut filter, &mut noise(20_011), 128);
    filter.reset();
    let mut output = input.clone();
    process_in_blocks(&mut filter, &mut output, 128);
    assert_same(&output, &expected, 1e-6);
}

#[test]
fn reset_during_an_update_still_applies_it() {
    let next = band(Shape::Bell, 2000.0, 9.0, 1.0);
    let mut filter = linear(&[band(Shape::Bell, 200.0, -6.0, 1.0)]);
    filter.set_band(0, Some(next));
    process_in_blocks(&mut filter, &mut noise(2_000), 128);
    filter.reset();
    assert_settled_to(&mut filter, &[next]);
}

/// Peak of the tone in the transition tests; a +12 dB bell raises it to [`BOOSTED`].
const TONE: f32 = 0.05;
const BOOSTED: f32 = 0.199_053_6;

fn boost() -> Band {
    band(Shape::Bell, 1000.0, 12.0, 1.0)
}

/// Dynamics that never reach their threshold.
fn idle() -> Dynamics {
    Dynamics {
        range_db: -12.0,
        threshold_db: 0.0,
        ..Dynamics::default()
    }
}

fn tone(frames: usize) -> Vec<[f32; 2]> {
    (0..frames)
        .map(|frame| {
            let phase = 2.0 * PI * 1000.0 * frame as f64 / f64::from(RATE);
            [TONE * phase.sin() as f32; 2]
        })
        .collect()
}

/// Every whole cycle of `signal` peaks at the boosted level, within 0.3 dB.
#[track_caller]
fn assert_stays_boosted(signal: &[[f32; 2]]) {
    for (cycle, frames) in signal.as_chunks::<48>().0.iter().enumerate() {
        let peak = frames.iter().fold(0.0f32, |peak, f| peak.max(f[0].abs()));
        let error = 20.0 * (peak / BOOSTED).log10();
        assert!(error.abs() <= 0.3, "cycle {cycle}: {error} dB");
    }
}

/// Feeds a continuous tone, applying each change that many frames after the output has
/// settled. The boost must be heard once, at full level, throughout.
#[track_caller]
fn assert_keeps_the_boost(start: Dynamics, changes: &[(usize, Dynamics)]) {
    let mut filter = Filter::new(RATE, slots(&[boost()]), [start; BANDS]);
    let settled = filter.latency() + TAPS / 2;
    let mut signal = tone(settled + 2 * TAPS);
    let mut done = 0;
    for &(elapsed, dynamics) in changes {
        let at = settled + elapsed;
        process_in_blocks(&mut filter, &mut signal[done..at], 128);
        filter.set_dynamic(0, Some(boost()), dynamics);
        done = at;
    }
    process_in_blocks(&mut filter, &mut signal[done..], 128);
    assert_stays_boosted(&signal[settled..]);
}

#[test]
fn a_band_starting_to_move_keeps_its_gain_below_the_threshold() {
    assert_keeps_the_boost(Dynamics::default(), &[(0, idle())]);
}

#[test]
fn a_band_that_stops_moving_keeps_its_gain() {
    assert_keeps_the_boost(idle(), &[(0, Dynamics::default())]);
}

#[test]
fn changing_sides_again_during_an_update_keeps_the_gain() {
    let still = Dynamics::default();
    // During the design, around its fade, and after it.
    for elapsed in [32, 1_000, 3_200, 3_584, 3_872, 4_096, 6_000] {
        assert_keeps_the_boost(still, &[(0, idle()), (elapsed, still)]);
        assert_keeps_the_boost(
            idle(),
            &[(0, still), (elapsed, idle()), (elapsed + 640, still)],
        );
    }
}

#[test]
fn reset_while_a_band_changes_sides_keeps_the_gain() {
    for elapsed in [32, 3_200, 3_584, 3_872, 8_000] {
        let mut filter = linear(&[boost()]);
        filter.set_dynamic(0, Some(boost()), idle());
        process_in_blocks(&mut filter, &mut tone(elapsed), 128);
        filter.reset();
        let mut after = tone(2 * TAPS);
        let settled = filter.latency() + TAPS / 2;
        process_in_blocks(&mut filter, &mut after, 128);
        assert_stays_boosted(&after[settled..]);
    }
}

#[test]
fn a_band_that_changed_sides_moves_with_the_level() {
    let loud = Dynamics {
        threshold_db: 20.0 * TONE.log10() - 12.0,
        ..idle()
    };
    let mut filter = linear(&[boost()]);
    filter.set_dynamic(0, Some(boost()), loud);
    let mut signal = tone(3 * TAPS);
    process_in_blocks(&mut filter, &mut signal, 128);
    let peak = signal[2 * TAPS..]
        .iter()
        .fold(0.0f32, |peak, frame| peak.max(frame[0].abs()));
    let gain_db = 20.0 * (peak / TONE).log10();
    assert!((gain_db - 6.0).abs() <= 0.2, "{gain_db} dB");
    assert!((filter.realtime.movements()[0] + 6.0).abs() <= 0.2);
}

#[test]
fn a_change_of_sides_does_not_depend_on_the_callback_size() {
    let input = noise(16_000);
    let run = |size: usize| {
        let mut filter = linear(&[boost()]);
        let mut output = input.clone();
        let (before, after) = output.split_at_mut(3_000);
        process_in_blocks(&mut filter, before, size);
        filter.set_dynamic(0, Some(boost()), idle());
        process_in_blocks(&mut filter, after, size);
        output
    };
    let whole = run(128);
    for size in [1, 7, 511, 513] {
        assert_same(&run(size), &whole, 1e-6);
    }
}

/// Run with `cargo test --release -p foil-dsp --lib benchmark_linear_callback -- --ignored --nocapture`.
#[test]
#[ignore = "release timing"]
fn benchmark_linear_callback() {
    const FRAMES: usize = 128;
    // Placed bands need all four kernels, the most work an update and a callback can have.
    let placements = [
        Placement::Stereo,
        Placement::Left,
        Placement::Right,
        Placement::Mid,
        Placement::Side,
    ];
    let bands: [Band; BANDS] = std::array::from_fn(|index| {
        let frequency = 30.0 * 1.3f64.powi(index as i32);
        placed(
            band(Shape::Bell, frequency, 3.0, 1.0),
            placements[index % placements.len()],
        )
    });
    let mut filter = linear(&bands);
    let input = noise(FRAMES);
    let mut block = [[0.0; 2]; FRAMES];
    let mut worst = std::time::Duration::ZERO;
    let callbacks = 10 * RATE as usize / FRAMES;
    for callback in 0..callbacks {
        block.copy_from_slice(&input);
        // Automation on every callback keeps a redesign running the whole time.
        let index = callback % BANDS;
        let gain_db = if (callback / BANDS).is_multiple_of(2) {
            -3.0
        } else {
            3.0
        };
        let change = Band {
            gain_db,
            ..bands[index]
        };
        let start = std::time::Instant::now();
        filter.set_band(index, Some(change));
        filter.process(std::hint::black_box(&mut block));
        worst = worst.max(start.elapsed());
    }
    let period = std::time::Duration::from_secs_f64(FRAMES as f64 / f64::from(RATE));
    println!(
        "worst {worst:?} of a {period:?} period ({:.1} %)",
        100.0 * worst.as_secs_f64() / period.as_secs_f64()
    );
    assert!(worst < period / 4);
}
