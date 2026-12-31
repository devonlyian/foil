//! Signal tests: every pitch claim is measured from the output PCM, never from `reading()`.

use std::f64::consts::TAU;

use super::{Controls, PitchCorrector};

const RATES: [u32; 2] = [44_100, 48_000];
/// Weakly harmonic voice with a single upward zero crossing per period.
const VOICE: [f64; 3] = [0.3, 0.06, 0.03];

fn latency(rate: u32) -> usize {
    if rate == 44_100 { 706 } else { 768 }
}

fn shifted(hz: f64, cents: f64) -> f64 {
    hz * (cents / 1_200.0).exp2()
}

fn cents(hz: f64, reference: f64) -> f64 {
    1_200.0 * (hz / reference).log2()
}

fn frames(rate: u32, seconds: f64) -> usize {
    (f64::from(rate) * seconds).round() as usize
}

/// Phase-continuous voice whose fundamental is `hz(time)`, identical on both channels.
fn voice(rate: u32, seconds: f64, hz: impl Fn(f64) -> f64) -> Vec<[f32; 2]> {
    let mut phase = 0.0_f64;
    (0..frames(rate, seconds))
        .map(|n| {
            let value = VOICE
                .iter()
                .enumerate()
                .map(|(k, gain)| gain * (phase * (k + 1) as f64).sin())
                .sum::<f64>() as f32;
            phase = (phase + TAU * hz(n as f64 / f64::from(rate)) / f64::from(rate)) % TAU;
            [value; 2]
        })
        .collect()
}

fn tone(rate: u32, seconds: f64, hz: f64) -> Vec<[f32; 2]> {
    voice(rate, seconds, |_| hz)
}

/// Deterministic aperiodic breath-like noise.
fn noise(length: usize) -> Vec<[f32; 2]> {
    let mut state = 0x2545_f491_u32;
    (0..length)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let value = (state as f32 / u32::MAX as f32 - 0.5) * 0.1;
            [value; 2]
        })
        .collect()
}

fn corrector(rate: u32, controls: Controls) -> PitchCorrector {
    let mut corrector = PitchCorrector::new(rate).unwrap();
    corrector.set(controls).unwrap();
    corrector
}

fn process(corrector: &mut PitchCorrector, input: &[[f32; 2]], sizes: &[usize]) -> Vec<[f32; 2]> {
    let mut output = input.to_vec();
    let mut at = 0;
    for &size in sizes.iter().cycle() {
        if at == output.len() {
            break;
        }
        let end = output.len().min(at + size);
        corrector.process(&mut output[at..end]);
        at = end;
    }
    output
}

fn render(rate: u32, controls: Controls, input: &[[f32; 2]]) -> Vec<[f32; 2]> {
    process(&mut corrector(rate, controls), input, &[128])
}

fn left(pcm: &[[f32; 2]], rate: u32, from: f64, to: f64) -> Vec<f64> {
    pcm[frames(rate, from)..frames(rate, to)]
        .iter()
        .map(|frame| f64::from(frame[0]))
        .collect()
}

/// Mean frequency from linearly interpolated upward zero crossings.
fn crossing_hz(samples: &[f64], rate: u32) -> f64 {
    let crossings: Vec<f64> = samples
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| pair[0] < 0.0 && pair[1] >= 0.0)
        .map(|(n, pair)| n as f64 + pair[0] / (pair[0] - pair[1]))
        .collect();
    assert!(crossings.len() > 1, "no periodic output");
    let periods = (crossings.len() - 1) as f64;
    f64::from(rate) * periods / (crossings[crossings.len() - 1] - crossings[0])
}

/// Frequency of the strongest Hann-windowed spectral component within 80 cents of `near`.
fn peak_hz(samples: &[f64], rate: u32, near: f64) -> f64 {
    let length = samples.len() as f64;
    let windowed: Vec<f64> = samples
        .iter()
        .enumerate()
        .map(|(n, x)| x * (0.5 - 0.5 * (TAU * n as f64 / length).cos()))
        .collect();
    let power = |hz: f64| {
        let step = TAU * hz / f64::from(rate);
        let (sin, cos) = step.sin_cos();
        let (mut re, mut im, mut c, mut s) = (0.0, 0.0, 1.0_f64, 0.0_f64);
        for x in &windowed {
            re += x * c;
            im += x * s;
            (c, s) = (c * cos - s * sin, s * cos + c * sin);
        }
        re * re + im * im
    };
    let best = |center: f64, step: f64, count: i32| {
        (-count..=count)
            .map(|k| shifted(center, f64::from(k) * step))
            .map(|hz| (hz, power(hz)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap()
            .0
    };
    best(best(near, 4.0, 20), 0.25, 16)
}

#[track_caller]
fn assert_hz(actual: f64, expected: f64, tolerance: f64, label: &str) {
    let error = cents(actual, expected);
    assert!(
        error.abs() <= tolerance,
        "{label}: {actual:.3} Hz is {error:+.2} cents from {expected:.3} Hz"
    );
}

/// Both independent estimators must agree on the settled output pitch.
#[track_caller]
fn assert_pitch(pcm: &[[f32; 2]], rate: u32, from: f64, to: f64, expected: f64) {
    let samples = left(pcm, rate, from, to);
    assert_hz(crossing_hz(&samples, rate), expected, 5.0, "zero crossings");
    let fundamental = peak_hz(&samples, rate, expected);
    assert_hz(fundamental, expected, 5.0, "fundamental peak");
    let second = peak_hz(&samples, rate, expected * 2.0);
    assert_hz(second, expected * 2.0, 5.0, "second harmonic peak");
}

#[track_caller]
fn assert_delayed_dry(input: &[[f32; 2]], output: &[[f32; 2]], delay: usize, from: usize) {
    for (n, frame) in output.iter().enumerate().skip(from) {
        let expected = n.checked_sub(delay).map_or([0.0; 2], |at| input[at]);
        for channel in 0..2 {
            let error = (frame[channel] - expected[channel]).abs();
            assert!(error <= 1e-6, "frame {n} channel {channel}: error {error}");
        }
    }
}

#[test]
fn output_does_not_depend_on_block_partition() {
    for rate in RATES {
        let mut input = tone(rate, 0.3, 430.0);
        input.extend(vec![[0.0; 2]; frames(rate, 0.05)]);
        input.extend(noise(frames(rate, 0.05)));
        input.extend(tone(rate, 0.2, 300.0));
        let whole = render(rate, Controls::default(), &input);
        for sizes in [
            &[1][..],
            &[32],
            &[64],
            &[127],
            &[256],
            &[3, 0, 511, 1, 97, 4_096, 13],
        ] {
            let split = process(&mut corrector(rate, Controls::default()), &input, sizes);
            assert_eq!(split.len(), whole.len());
            let differs = whole.iter().zip(&split).position(|(a, b)| a != b);
            assert_eq!(differs, None, "rate {rate}, blocks {sizes:?}");
        }
    }
}

#[test]
fn dry_impulse_arrives_after_the_fixed_latency() {
    for rate in RATES {
        let mut corrector = corrector(rate, Controls::default());
        assert_eq!(corrector.latency_frames(), latency(rate));
        let mut input = vec![[0.0; 2]; 4_096];
        input[0] = [0.5, -0.25];
        let output = process(&mut corrector, &input, &[64]);
        assert_eq!(
            output.iter().position(|frame| *frame != [0.0; 2]),
            Some(latency(rate))
        );
        assert_delayed_dry(&input, &output, latency(rate), 0);
    }
}

#[test]
fn reset_leaves_no_past_audio_or_state() {
    for rate in RATES {
        let mut used = corrector(rate, Controls::default());
        process(&mut used, &tone(rate, 0.5, 430.0), &[128]);
        used.reset();
        let silence = vec![[0.0; 2]; 8_192];
        let output = process(&mut used, &silence, &[128]);
        assert!(output.iter().all(|frame| *frame == [0.0; 2]));

        process(&mut used, &tone(rate, 0.3, 430.0), &[128]);
        used.reset();
        let input = tone(rate, 0.3, 330.0);
        let after = process(&mut used, &input, &[128]);
        assert_eq!(after, render(rate, Controls::default(), &input));
    }
}

#[test]
fn silence_breath_and_empty_blocks_pass_as_delayed_dry() {
    for rate in RATES {
        let mut corrector = corrector(rate, Controls::default());
        corrector.process(&mut []);
        let mut input = vec![[0.0; 2]; frames(rate, 0.1)];
        input.extend(noise(frames(rate, 0.4)));
        let output = process(&mut corrector, &input, &[128, 0]);
        assert_delayed_dry(&input, &output, latency(rate), 0);
    }
}

#[test]
fn one_sided_and_antiphase_stereo_keep_their_image() {
    let rate = 48_000;
    let mono = tone(rate, 1.0, 430.0);
    for gains in [[1.0, -1.0], [1.0, 0.0], [0.0, 1.0]] {
        let input: Vec<[f32; 2]> = mono
            .iter()
            .map(|frame| [frame[0] * gains[0], frame[1] * gains[1]])
            .collect();
        let output = render(rate, Controls::default(), &input);
        let loud = usize::from(gains[0] == 0.0);
        for frame in &output {
            let expected = frame[loud] / gains[loud] * gains[1 - loud];
            assert!(
                (frame[1 - loud] - expected).abs() <= 1e-6,
                "gains {gains:?}"
            );
        }
        let voiced: Vec<[f32; 2]> = output.iter().map(|frame| [frame[loud]; 2]).collect();
        assert_pitch(&voiced, rate, 0.3, 1.0, 440.0);
    }
}

#[test]
fn non_finite_input_stays_contained() {
    let rate = 48_000;
    let mut input = tone(rate, 1.2, 430.0);
    for (offset, value) in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY]
        .into_iter()
        .enumerate()
    {
        input[4_000 + offset * 700] = [value; 2];
        input[4_001 + offset * 700][offset % 2] = value;
    }
    let output = render(rate, Controls::default(), &input);
    assert!(output.iter().flatten().all(|sample| sample.is_finite()));
    assert_pitch(&output, rate, 0.5, 1.2, 440.0);
}

#[test]
fn hard_chromatic_correction_reaches_the_reference_note() {
    for rate in RATES {
        for hz in [430.0, 450.0] {
            let output = render(rate, Controls::default(), &tone(rate, 1.0, hz));
            assert_pitch(&output, rate, 0.25, 1.0, 440.0);
        }
        let controls = Controls {
            reference_hz: 442.0,
            ..Controls::default()
        };
        let output = render(rate, controls, &tone(rate, 1.0, 430.0));
        assert_pitch(&output, rate, 0.25, 1.0, 442.0);
    }
}

#[test]
fn correction_covers_the_low_middle_and_high_voice() {
    let rate = 48_000;
    for note in [82.406_889, 220.0, 880.0] {
        let input = tone(rate, 1.0, shifted(note, 30.0));
        let output = render(rate, Controls::default(), &input);
        let samples = left(&output, rate, 0.3, 1.0);
        assert_hz(crossing_hz(&samples, rate), note, 5.0, "zero crossings");
        assert_hz(peak_hz(&samples, rate, note), note, 5.0, "fundamental peak");
    }
}

#[test]
fn amount_scales_the_correction() {
    let rate = 48_000;
    let input = tone(rate, 1.0, 430.0);
    let full = cents(440.0, 430.0);
    for amount in [0.0, 50.0, 100.0] {
        let controls = Controls {
            amount,
            ..Controls::default()
        };
        let output = render(rate, controls, &input);
        assert_pitch(
            &output,
            rate,
            0.25,
            1.0,
            shifted(430.0, full * amount / 100.0),
        );
    }
}

#[test]
fn included_removed_and_bypassed_notes_differ() {
    const A: u16 = 1 << 9;
    let rate = 48_000;
    let input = tone(rate, 1.0, 430.0);

    let included = Controls {
        targets: A,
        ..Controls::default()
    };
    let output = render(rate, included, &input);
    assert_pitch(&output, rate, 0.25, 1.0, 440.0);

    // With A removed, 430 Hz is closest to G#.
    let removed = Controls {
        targets: 0x0fff & !A,
        ..Controls::default()
    };
    let output = render(rate, removed, &input);
    assert_pitch(&output, rate, 0.25, 1.0, shifted(440.0, -100.0));

    let bypassed = Controls {
        targets: 0x0fff & !A,
        bypass: A,
        ..Controls::default()
    };
    let output = render(rate, bypassed, &input);
    assert_delayed_dry(&input, &output, latency(rate), 0);
}

#[test]
fn disabled_correction_is_exact_delayed_dry() {
    let rate = 48_000;
    let input = tone(rate, 0.5, 430.0);
    let controls = Controls {
        enabled: false,
        ..Controls::default()
    };
    let output = render(rate, controls, &input);
    assert_delayed_dry(&input, &output, latency(rate), 0);
}

#[test]
fn boundary_wobble_keeps_the_note_until_clearly_closer() {
    let rate = 48_000;
    // Settles 40 cents above A4, wobbles 44..56 cents (at most 12 cents nearer A#4), then leaves.
    let input = voice(rate, 3.0, |time| {
        let above = if time < 0.5 {
            40.0
        } else if time < 2.0 {
            50.0 - 5.5 * (TAU * 1.5 * (time - 0.5)).cos()
        } else {
            65.0
        };
        shifted(440.0, above)
    });
    let output = render(rate, Controls::default(), &input);
    for window in 0..34 {
        let from = 0.25 + f64::from(window) * 0.05;
        let hz = crossing_hz(&left(&output, rate, from, from + 0.05), rate);
        assert_hz(hz, 440.0, 8.0, "held note");
    }
    assert_pitch(&output, rate, 2.3, 3.0, shifted(440.0, 100.0));
}

#[test]
fn new_notes_retarget_and_glides_step_between_semitones() {
    let rate = 48_000;
    let c_sharp = shifted(220.0, 400.0);
    let input = voice(rate, 1.2, |time| {
        shifted(if time < 0.6 { 220.0 } else { c_sharp }, 20.0)
    });
    let output = render(rate, Controls::default(), &input);
    assert_pitch(&output, rate, 0.25, 0.6, 220.0);
    assert_pitch(&output, rate, 0.75, 1.2, c_sharp);

    let input = voice(rate, 2.5, |time| {
        shifted(220.0, 700.0 * (time / 2.0).min(1.0))
    });
    let output = render(rate, Controls::default(), &input);
    let windows = 40;
    let on_note = (0..windows)
        .filter(|window| {
            let from = 0.1 + f64::from(*window) * 0.045;
            let hz = crossing_hz(&left(&output, rate, from, from + 0.045), rate);
            let note = cents(hz, 220.0);
            (note - (note / 100.0).round() * 100.0).abs() <= 15.0
        })
        .count();
    // An uncorrected glide would sit within 15 cents of a semitone 30% of the time.
    assert!(
        on_note * 10 >= windows as usize * 7,
        "{on_note}/{windows} on a note"
    );
    assert_pitch(&output, rate, 2.1, 2.5, shifted(220.0, 700.0));
}

#[test]
fn humanize_lets_a_bend_in_a_long_note_through() {
    let rate = 48_000;
    let input = voice(rate, 2.0, |time| {
        shifted(440.0, if time < 1.0 { 0.0 } else { 30.0 })
    });
    let bend = 1.0 + f64::from(768_u16) / f64::from(rate);
    let early = |humanize| {
        let controls = Controls {
            humanize,
            ..Controls::default()
        };
        let output = render(rate, controls, &input);
        assert_pitch(&output, rate, 1.7, 2.0, 440.0);
        let samples = left(&output, rate, bend + 0.025, bend + 0.085);
        cents(crossing_hz(&samples, rate), 440.0)
    };
    let tight = early(0.0);
    let loose = early(100.0);
    assert!(tight.abs() <= 6.0, "humanize 0: {tight:+.2} cents");
    assert!(loose >= 12.0, "humanize 100: {loose:+.2} cents");
}

#[test]
fn flex_leaves_notes_away_from_the_target_alone() {
    let rate = 48_000;
    let run = |flex, offset| {
        let controls = Controls {
            flex,
            ..Controls::default()
        };
        render(rate, controls, &tone(rate, 1.0, shifted(440.0, offset)))
    };
    assert_pitch(&run(0.0, 45.0), rate, 0.25, 1.0, 440.0);
    assert_pitch(&run(100.0, 45.0), rate, 0.25, 1.0, shifted(440.0, 45.0));
    assert_pitch(&run(100.0, 10.0), rate, 0.25, 1.0, 440.0);
}

#[test]
fn invalid_setup_is_rejected_and_keeps_the_previous_controls() {
    assert!(PitchCorrector::new(0).is_err());

    let rate = 48_000;
    let good = Controls {
        reference_hz: 442.0,
        ..Controls::default()
    };
    let mut corrector = corrector(rate, good);
    let base = Controls::default();
    for bad in [
        Controls {
            reference_hz: f64::NAN,
            ..base
        },
        Controls {
            reference_hz: 0.0,
            ..base
        },
        Controls {
            min_hz: f64::INFINITY,
            ..base
        },
        Controls {
            min_hz: base.max_hz,
            ..base
        },
        Controls {
            amount: 101.0,
            ..base
        },
        Controls {
            retune_ms: -1.0,
            ..base
        },
        Controls {
            flex: f64::NAN,
            ..base
        },
        Controls {
            throat_percent: 0.0,
            ..base
        },
        Controls { targets: 0, ..base },
        Controls {
            targets: 0x1fff,
            ..base
        },
        Controls {
            bypass: 0x1000,
            ..base
        },
    ] {
        assert!(corrector.set(bad).is_err());
    }
    let output = process(&mut corrector, &tone(rate, 1.0, 430.0), &[128]);
    assert_pitch(&output, rate, 0.25, 1.0, 442.0);
}
