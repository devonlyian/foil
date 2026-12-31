//! Expression and formant behaviour, judged from output PCM with measurements that share nothing
//! with the corrector's own detector.

use std::f64::consts::TAU;

use super::{Controls, PitchCorrector, VibratoShape};

const RATE: u32 = 48_000;
const SR: f64 = RATE as f64;
const BLOCK: usize = 128;
const FORMANTS: [f64; 3] = [700.0, 1200.0, 2500.0];

/// A processed take with the corrector's latency, so measurements are in input time.
struct Take {
    output: Vec<f64>,
    latency: usize,
}

impl Take {
    fn span(&self, from: f64, to: f64) -> &[f64] {
        let at = |seconds: f64| (seconds * SR) as usize + self.latency;
        &self.output[at(from)..at(to)]
    }
}

fn run(controls: Controls, input: &[f64]) -> Take {
    let mut corrector = PitchCorrector::new(RATE).expect("supported rate");
    corrector.set(controls).expect("valid controls");
    let mut frames: Vec<[f32; 2]> = input.iter().map(|&x| [x as f32; 2]).collect();
    for block in frames.chunks_mut(BLOCK) {
        corrector.process(block);
    }
    Take {
        output: frames.iter().map(|frame| f64::from(frame[0])).collect(),
        latency: corrector.latency_frames(),
    }
}

/// A harmonic tone around 220 Hz with a sinusoidal vibrato.
fn tone(seconds: f64, offset_cents: f64, depth_cents: f64, vibrato_hz: f64) -> Vec<f64> {
    let mut phase = 0.0_f64;
    (0..(seconds * SR) as usize)
        .map(|n| {
            let cents = offset_cents + depth_cents * (TAU * vibrato_hz * n as f64 / SR).sin();
            phase += TAU * 220.0 * (cents / 1200.0).exp2() / SR;
            0.25 * (1..=5)
                .map(|h| (f64::from(h) * phase).sin() / f64::from(h))
                .sum::<f64>()
        })
        .collect()
}

/// `(input seconds, cents from 220 Hz)` for every period of the output fundamental.
fn pitch_track(take: &Take) -> Vec<(f64, f64)> {
    // Three moving averages of one 440 Hz period: linear phase, nulls on the even harmonics.
    const WIDTH: usize = 109;
    let mut signal = take.output.clone();
    for _ in 0..3 {
        let mut sum = 0.0;
        let mut smoothed = Vec::with_capacity(signal.len());
        for (n, &x) in signal.iter().enumerate() {
            sum += x;
            if n >= WIDTH {
                sum -= signal[n - WIDTH];
            }
            smoothed.push(sum / WIDTH as f64);
        }
        signal = smoothed;
    }
    let delay = (3 * (WIDTH - 1) / 2 + take.latency) as f64;
    let crossings: Vec<f64> = signal
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| pair[0] < 0.0 && pair[1] >= 0.0)
        .map(|(n, pair)| n as f64 - pair[0] / (pair[1] - pair[0]))
        .collect();
    crossings
        .windows(2)
        .map(|pair| {
            (
                ((pair[0] + pair[1]) / 2.0 - delay) / SR,
                1200.0 * (SR / (pair[1] - pair[0]) / 220.0).log2(),
            )
        })
        .collect()
}

fn between(track: &[(f64, f64)], from: f64, to: f64) -> Vec<(f64, f64)> {
    let points: Vec<_> = track
        .iter()
        .copied()
        .filter(|&(t, _)| t >= from && t < to)
        .collect();
    // A silent or broken take must not satisfy a "stays flat" bound vacuously.
    assert!(
        points.len() as f64 > (to - from) * 180.0,
        "only {} periods between {from} and {to} s",
        points.len()
    );
    points
}

fn deviation(points: &[(f64, f64)]) -> f64 {
    let mean = points.iter().map(|p| p.1).sum::<f64>() / points.len() as f64;
    (points.iter().map(|p| (p.1 - mean).powi(2)).sum::<f64>() / points.len() as f64).sqrt()
}

/// Least-squares `offset + a sin + b cos` at `hz`: returns `(offset, amplitude, residual)`.
fn fit(points: &[(f64, f64)], hz: f64) -> (f64, f64, f64) {
    let basis = |t: f64| [1.0, (TAU * hz * t).sin(), (TAU * hz * t).cos()];
    let mut m = [[0.0_f64; 4]; 3];
    for &(t, y) in points {
        let b = basis(t);
        for row in 0..3 {
            for column in 0..3 {
                m[row][column] += b[row] * b[column];
            }
            m[row][3] += b[row] * y;
        }
    }
    for pivot in 0..3 {
        for row in 0..3 {
            if row != pivot {
                let factor = m[row][pivot] / m[pivot][pivot];
                for column in pivot..4 {
                    m[row][column] -= factor * m[pivot][column];
                }
            }
        }
    }
    let x = [m[0][3] / m[0][0], m[1][3] / m[1][1], m[2][3] / m[2][2]];
    let residual = points
        .iter()
        .map(|&(t, y)| {
            let b = basis(t);
            (y - x[0] * b[0] - x[1] * b[1] - x[2] * b[2]).powi(2)
        })
        .sum();
    (x[0], x[1].hypot(x[2]), residual)
}

/// The best sinusoid between 4 and 6 Hz: `(rate, amplitude)`.
fn modulation(points: &[(f64, f64)]) -> (f64, f64) {
    (400..=600)
        .map(|step| f64::from(step) / 100.0)
        .map(|hz| (hz, fit(points, hz)))
        .min_by(|a, b| a.1.2.total_cmp(&b.1.2))
        .map(|(hz, (_, amplitude, _))| (hz, amplitude))
        .expect("candidates")
}

#[test]
fn natural_vibrato_narrows_keeps_and_widens_the_sung_vibrato() {
    let input = tone(3.0, 0.0, 35.0, 5.5);
    let width = |natural_vibrato: f64| {
        let controls = Controls {
            amount: 0.,
            natural_vibrato,
            ..Controls::default()
        };
        let track = pitch_track(&run(controls, &input));
        fit(&between(&track, 1.0, 2.8), 5.5).1
    };
    let (less, neutral, more) = (width(-100.0), width(0.0), width(100.0));
    assert!((neutral - 35.0).abs() < 6.0, "neutral {neutral}");
    assert!(less < neutral - 15.0, "reduced {less} against {neutral}");
    assert!(more > neutral + 15.0, "widened {more} against {neutral}");
}

#[test]
fn ignoring_vibrato_stops_the_target_alternating_between_semitones() {
    // Centred 20 cents above A3, the swing reaches well past the A3/A#3 boundary.
    let input = tone(3.0, 20.0, 80.0, 5.5);
    let on_upper_note = |ignore_vibrato: bool| {
        let controls = Controls {
            ignore_vibrato,
            ..Controls::default()
        };
        let track = pitch_track(&run(controls, &input));
        let points = between(&track, 1.0, 2.8);
        points.iter().filter(|p| (p.1 - 100.0).abs() < 25.0).count() as f64 / points.len() as f64
    };
    let followed = on_upper_note(false);
    let ignored = on_upper_note(true);
    assert!(followed > 0.1, "vibrato never reached A#3: {followed}");
    assert!(ignored < 0.02, "target still alternates: {ignored}");
}

#[test]
fn natural_vibrato_adds_nothing_to_a_steady_note() {
    let input = tone(2.5, 0.0, 0.0, 0.0);
    for natural_vibrato in [-100.0, 100.0] {
        let controls = Controls {
            natural_vibrato,
            ..Controls::default()
        };
        let track = pitch_track(&run(controls, &input));
        let spread = deviation(&between(&track, 0.5, 2.3));
        assert!(spread < 3.0, "{natural_vibrato}: {spread} cents");
    }
}

fn generator(shape: VibratoShape) -> Controls {
    let mut controls = Controls::default();
    controls.vibrato.shape = shape;
    controls.vibrato.rate_hz = 5.0;
    controls.vibrato.delay_ms = 300.0;
    controls.vibrato.onset_ms = 200.0;
    controls.vibrato.variation = 0.0;
    controls.vibrato.pitch_cents = 30.0;
    controls.vibrato.amplitude_percent = 0.0;
    controls.vibrato.formant_percent = 0.0;
    controls
}

#[test]
fn generated_vibrato_waits_then_reaches_the_set_rate_and_depth() {
    let input = tone(3.0, 0.0, 0.0, 0.0);
    let track = pitch_track(&run(generator(VibratoShape::Sine), &input));
    let waiting = between(&track, 0.1, 0.29);
    assert!(
        waiting.iter().all(|p| p.1.abs() < 5.0),
        "modulated during the delay: {waiting:?}"
    );
    let (rate, depth) = modulation(&between(&track, 0.7, 2.8));
    assert!((rate - 5.0).abs() <= 0.3, "rate {rate}");
    assert!((depth - 30.0).abs() <= 5.0, "depth {depth}");
}

#[test]
fn square_holds_both_extremes_and_saw_only_ramps_upwards() {
    let input = tone(3.0, 0.0, 0.0, 0.0);
    let square = pitch_track(&run(generator(VibratoShape::Square), &input));
    let square = between(&square, 0.7, 2.8);
    let held = square
        .iter()
        .filter(|p| (p.1.abs() - 30.0).abs() < 8.0)
        .count() as f64
        / square.len() as f64;
    assert!(held > 0.8, "square sits at its extremes {held}");
    assert!(square.iter().any(|p| p.1 > 22.0) && square.iter().any(|p| p.1 < -22.0));

    let saw = pitch_track(&run(generator(VibratoShape::Saw), &input));
    let saw = between(&saw, 0.7, 2.8);
    // About 20 ms apart at 220 periods per second.
    let steps: Vec<f64> = saw.iter().zip(&saw[4..]).map(|(a, b)| b.1 - a.1).collect();
    let rising = steps.iter().filter(|&&step| step > 0.0).count() as f64 / steps.len() as f64;
    assert!(rising > 0.75, "saw rises {rising}");
    assert!(
        steps.iter().any(|&step| step < -30.0),
        "saw never falls back"
    );
}

#[test]
fn variation_is_reproducible_and_stays_within_ten_percent() {
    let input = tone(3.0, 0.0, 0.0, 0.0);
    let mut controls = generator(VibratoShape::Sine);
    let plain = run(controls, &input);
    controls.vibrato.variation = 100.0;
    let first = run(controls, &input);
    let second = run(controls, &input);
    assert!(
        first.output == second.output,
        "same take, different variation"
    );
    assert!(first.output != plain.output, "variation had no effect");
    let (rate, depth) = modulation(&between(&pitch_track(&first), 0.7, 2.8));
    assert!((4.4..=5.6).contains(&rate), "rate {rate}");
    assert!((24.0..=36.0).contains(&depth), "depth {depth}");
}

#[test]
fn amplitude_depth_modulates_level_by_the_set_percentage() {
    let input = tone(3.0, 0.0, 0.0, 0.0);
    let swing = |amplitude_percent: f64| {
        let mut controls = generator(VibratoShape::Sine);
        controls.vibrato.pitch_cents = 0.0;
        controls.vibrato.amplitude_percent = amplitude_percent;
        let take = run(controls, &input);
        // One 220 Hz period per level reading.
        let levels: Vec<(f64, f64)> = take
            .span(0.7, 2.8)
            .windows(218)
            .step_by(240)
            .enumerate()
            .map(|(i, window)| {
                let power = window.iter().map(|x| x * x).sum::<f64>() / window.len() as f64;
                (i as f64 * 240.0 / SR, power.sqrt())
            })
            .collect();
        let (mean, amplitude, _) = fit(&levels, 5.0);
        assert!(mean > 0.05, "output level {mean}");
        amplitude / mean
    };
    let still = swing(0.0);
    let moving = swing(40.0);
    assert!(still < 0.03, "level moves without depth: {still}");
    assert!((moving - 0.4).abs() < 0.08, "level swing {moving}");
}

/// The vowel's spectral envelope: three resonances over a small floor.
fn envelope(hz: f64) -> f64 {
    FORMANTS
        .iter()
        .zip([1.0, 0.7, 0.5])
        .map(|(&centre, gain)| gain / (1.0 + ((hz - centre) / 110.0).powi(2)))
        .sum::<f64>()
        + 0.005
}

/// A pulse-like 110 Hz (A2) vowel.
fn vowel(seconds: f64) -> Vec<f64> {
    let amplitudes: Vec<f64> = (1..=40).map(|h| envelope(f64::from(h) * 110.0)).collect();
    let scale = 0.5 / amplitudes.iter().sum::<f64>();
    (0..(seconds * SR) as usize)
        .map(|n| {
            let phase = TAU * 110.0 * n as f64 / SR;
            scale
                * amplitudes
                    .iter()
                    .zip(1..)
                    .map(|(a, h)| a * (f64::from(h) * phase).cos())
                    .sum::<f64>()
        })
        .collect()
}

/// Hann-windowed magnitude of `signal` at `hz`.
fn magnitude(signal: &[f64], hz: f64) -> f64 {
    let step = TAU * hz / SR;
    let coefficient = 2.0 * step.cos();
    let (mut a, mut b) = (0.0, 0.0);
    for (n, &x) in signal.iter().enumerate() {
        let window = 0.5 - 0.5 * (TAU * n as f64 / signal.len() as f64).cos();
        (a, b) = (x * window + coefficient * a - b, a);
    }
    (a * a + b * b - coefficient * a * b).max(0.0).sqrt() * 4.0 / signal.len() as f64
}

fn harmonics(signal: &[f64], f0: f64) -> Vec<(f64, f64)> {
    (1..)
        .map(|h| f64::from(h) * f0)
        .take_while(|&hz| hz < 3600.0)
        .map(|hz| (hz, magnitude(signal, hz)))
        .collect()
}

/// The factor by which the vowel's envelope has been stretched along frequency.
fn formant_scale(signal: &[f64], f0: f64) -> f64 {
    let measured = harmonics(signal, f0);
    let total: f64 = measured.iter().map(|&(_, m)| m).sum();
    assert!(total > 0.05, "no voice to measure: {total}");
    (700..=1350)
        .map(|step| f64::from(step) / 1000.0)
        .map(|scale| {
            // Weighted by level so the resonances, not the valleys between them, decide.
            let errors: Vec<(f64, f64)> = measured
                .iter()
                .map(|&(hz, m)| (m, (m.max(1e-9) / envelope(hz / scale)).ln()))
                .collect();
            let gain = errors.iter().map(|(w, e)| w * e).sum::<f64>() / total;
            let error: f64 = errors.iter().map(|(w, e)| w * (e - gain).powi(2)).sum();
            (scale, error)
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(scale, _)| scale)
        .expect("candidates")
}

/// The envelope peak between `low` and `high`, interpolated between the sampled harmonics.
fn peak(measured: &[(f64, f64)], low: f64, high: f64) -> f64 {
    let index = (1..measured.len() - 1)
        .filter(|&i| (low..=high).contains(&measured[i].0))
        .max_by(|&a, &b| measured[a].1.total_cmp(&measured[b].1))
        .expect("harmonics in range");
    // A resonance's reciprocal magnitude is a parabola in frequency.
    let [a, b, c] = [index - 1, index, index + 1].map(|i| measured[i].1.powi(-1));
    let spacing = measured[1].0 - measured[0].0;
    measured[index].0 + spacing * (0.5 * (a - c) / (a - 2.0 * b + c)).clamp(-1.0, 1.0)
}

#[test]
fn formants_stay_put_when_preserved_and_move_with_shift_or_throat_length() {
    let input = vowel(1.5);
    let target = 110.0 * (3.0_f64 / 12.0).exp2();
    let shifted = |preserve_formants: bool, throat_percent: f64| {
        // Only C is allowed, so A2 is forced up three semitones to C3.
        let controls = Controls {
            targets: 1,
            preserve_formants,
            throat_percent,
            ..Controls::default()
        };
        let take = run(controls, &input);
        let signal = take.span(0.5, 1.0);
        let f0 = (1200..=1420)
            .map(|step| f64::from(step) / 10.0)
            .max_by_key(|&f0| {
                let power: f64 = (1..=12)
                    .map(|h| magnitude(signal, f64::from(h) * f0).powi(2))
                    .sum();
                (power * 1e12) as u64
            })
            .expect("candidates");
        assert!((f0 - target).abs() < 1.0, "output fundamental {f0}");
        (harmonics(signal, target), formant_scale(signal, target))
    };

    let (preserved, scale) = shifted(true, 100.0);
    for formant in FORMANTS {
        let found = peak(&preserved, formant - 250.0, formant + 250.0);
        assert!(
            (found - formant).abs() <= target,
            "formant {formant} moved to {found}"
        );
    }
    assert!((scale - 1.0).abs() < 0.08, "preserved envelope {scale}");

    let ratio = target / 110.0;
    let (resampled, scale) = shifted(false, 100.0);
    assert!((scale - ratio).abs() < 0.09, "unpreserved envelope {scale}");
    for formant in &FORMANTS[1..] {
        let found = peak(&resampled, formant * ratio - 150.0, formant * ratio + 150.0);
        assert!(found > formant + 100.0, "formant {formant} at {found}");
    }

    let (longer, scale) = shifted(true, 125.0);
    assert!((scale - 0.8).abs() < 0.08, "lengthened throat {scale}");
    for formant in &FORMANTS[1..] {
        let found = peak(&longer, formant * 0.8 - 150.0, formant * 0.8 + 150.0);
        assert!(found < formant - 100.0, "formant {formant} at {found}");
    }
}

#[test]
fn formant_depth_sweeps_the_resonances_only_when_set() {
    let input = vowel(2.5);
    let range = |formant_percent: f64| {
        let mut controls = generator(VibratoShape::Sine);
        controls.vibrato.rate_hz = 1.0;
        controls.vibrato.delay_ms = 0.0;
        controls.vibrato.onset_ms = 0.0;
        controls.vibrato.pitch_cents = 0.0;
        controls.vibrato.formant_percent = formant_percent;
        let take = run(controls, &input);
        let scales: Vec<f64> = (0..28)
            .map(|i| {
                let from = 0.3 + f64::from(i) * 0.05;
                formant_scale(take.span(from, from + 0.1), 110.0)
            })
            .collect();
        (
            scales.iter().copied().fold(f64::INFINITY, f64::min),
            scales.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        )
    };
    let (low, high) = range(0.0);
    assert!(low > 0.94 && high < 1.06, "static voice {low}..{high}");
    let (low, high) = range(20.0);
    assert!(low < 0.88 && high > 1.12, "swept voice {low}..{high}");
}
