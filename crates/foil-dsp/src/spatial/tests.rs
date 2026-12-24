use super::*;
use crate::equalizer::{Band, Equalizer, Placement, Shape};

const RATE: u32 = 48_000;

/// White noise between -1 and 1, the same on every run and unrelated between the sides.
fn noise(frames: usize) -> Vec<[f32; 2]> {
    let mut state = 0x2545_F491_4F6C_DD1D_u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 40) as f32 / (1_u32 << 23) as f32 - 1.0
    };
    (0..frames).map(|_| [next(), next()]).collect()
}

fn rms(block: &[[f32; 2]]) -> f32 {
    let power: f64 = block.iter().flatten().map(|&x| f64::from(x).powi(2)).sum();
    (power / (2 * block.len()) as f64).sqrt() as f32
}

fn largest_difference(a: &[[f32; 2]], b: &[[f32; 2]]) -> f32 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .flatten()
        .zip(b.iter().flatten())
        .fold(0.0, |largest, (a, b)| largest.max((a - b).abs()))
}

fn reverb(settings: ReverbSettings) -> Reverb {
    let mut reverb = Reverb::new(RATE);
    reverb.set(settings);
    reverb
}

fn filter(block: &mut [[f32; 2]], shapes: &[(Shape, f64, f64)]) {
    let mut equalizer = Equalizer::new(RATE);
    for (index, &(shape, frequency, q)) in shapes.iter().enumerate() {
        equalizer.set_band(
            index,
            Some(Band {
                shape,
                frequency,
                gain_db: 0.0,
                q,
                sections: 1,
                placement: Placement::Stereo,
            }),
        );
    }
    equalizer.process(block);
}

/// No damping or cut that is worth hearing.
fn open() -> ReverbSettings {
    ReverbSettings {
        damping_hz: 20_000.0,
        low_cut_hz: 20.0,
        high_cut_hz: 20_000.0,
        ..ReverbSettings::default()
    }
}

/// Seconds to fall by 60 dB around `hz`, from the fall between -5 and -35 dB.
fn decay_seconds(settings: ReverbSettings, hz: f64) -> f32 {
    let mut response = vec![[0.0; 2]; (RATE as f32 * (1.5 * settings.decay_s + 0.5)) as usize];
    response[0] = [1.0; 2];
    reverb(settings).process(&mut response);
    filter(&mut response, &[(Shape::BandPass, hz, 1.4)]);
    let mut left = 0.0;
    let mut energy: Vec<f64> = response
        .iter()
        .rev()
        .map(|&[a, b]| {
            left += f64::from(a).powi(2) + f64::from(b).powi(2);
            left
        })
        .collect();
    energy.reverse();
    let falls_to = |db: f64| {
        let level = energy[0] * 10_f64.powf(db / 10.0);
        energy.iter().position(|&left| left < level).unwrap() as f32
    };
    2.0 * (falls_to(-35.0) - falls_to(-5.0)) / RATE as f32
}

#[test]
fn a_reverb_decays_in_the_time_it_shows() {
    for decay_s in [1.0, 2.0] {
        let measured = decay_seconds(ReverbSettings { decay_s, ..open() }, 500.0);
        assert!(
            (measured / decay_s - 1.0).abs() <= 0.1,
            "{decay_s} s: {measured}"
        );
    }
}

#[test]
fn damping_shortens_the_highs() {
    let settings = ReverbSettings {
        damping_hz: 6_000.0,
        ..open()
    };
    let (low, high) = (
        decay_seconds(settings, 500.0),
        decay_seconds(settings, 8_000.0),
    );
    assert!(high < 0.6 * low, "{high} s against {low} s");
}

#[test]
fn a_steady_reverb_is_as_loud_as_its_input() {
    let input = noise(8 * RATE as usize);
    // The reverb always cuts its output, so the input it is held against takes the same cuts.
    let mut cut = input.clone();
    filter(
        &mut cut,
        &[(Shape::LowCut, 20.0, 1.0), (Shape::HighCut, 20_000.0, 1.0)],
    );
    for size_percent in [0.0, 100.0] {
        for decay_s in [0.5, 10.0] {
            let mut block = input.clone();
            reverb(ReverbSettings {
                size_percent,
                decay_s,
                ..open()
            })
            .process(&mut block);
            let settled = 6 * RATE as usize..;
            let db = 20.0 * (rms(&block[settled.clone()]) / rms(&cut[settled])).log10();
            assert!(
                db.abs() <= 2.5,
                "size {size_percent}, decay {decay_s}: {db} dB"
            );
        }
    }
}

#[test]
fn a_mono_input_comes_out_wide_unless_the_width_is_zero() {
    let input: Vec<[f32; 2]> = noise(4 * RATE as usize)
        .iter()
        .map(|&[left, _]| [left; 2])
        .collect();
    let mut wide = input.clone();
    reverb(open()).process(&mut wide);
    let settled = &wide[2 * RATE as usize..];
    let sum = |of: fn([f32; 2]) -> f32| settled.iter().map(|&x| f64::from(of(x))).sum::<f64>();
    let correlation = sum(|[l, r]| l * r) / (sum(|[l, _]| l * l) * sum(|[_, r]| r * r)).sqrt();
    assert!(correlation.abs() < 0.2, "{correlation}");

    let mut narrow = input;
    reverb(ReverbSettings {
        width_percent: 0.0,
        ..open()
    })
    .process(&mut narrow);
    assert!(narrow.iter().all(|[left, right]| left == right));
    assert!(rms(&narrow) > 0.1);
}

#[test]
fn a_dry_reverb_passes_its_input_and_a_reset_one_is_silent() {
    let input = noise(RATE as usize);
    let mut dry = input.clone();
    reverb(ReverbSettings {
        mix_percent: 0.0,
        ..open()
    })
    .process(&mut dry);
    assert_eq!(dry, input);

    let mut reverb = reverb(open());
    reverb.process(&mut input.clone());
    reverb.reset();
    let mut silence = vec![[0.0; 2]; RATE as usize];
    reverb.process(&mut silence);
    assert!(silence.iter().flatten().all(|&x| x == 0.0));
}

#[test]
fn a_reverb_does_not_depend_on_the_block_size() {
    let input = noise(RATE as usize / 2);
    let render = |frames: usize| {
        let mut reverb = reverb(ReverbSettings::default());
        let mut output = input.clone();
        let (before, after) = output.split_at_mut(8 * 1_792);
        for chunk in before.chunks_mut(frames) {
            reverb.process(chunk);
        }
        // A fade that is under way must not depend on it either.
        reverb.set(ReverbSettings {
            size_percent: 80.0,
            pre_delay_ms: 90.0,
            ..ReverbSettings::default()
        });
        for chunk in after.chunks_mut(frames) {
            reverb.process(chunk);
        }
        output
    };
    let whole = render(input.len());
    for frames in [1, 7, 32, 256] {
        let largest = largest_difference(&render(frames), &whole);
        assert!(largest <= 1e-6, "{frames}: {largest}");
    }
}

#[test]
fn a_moving_size_stays_bounded_at_the_longest_decay() {
    let mut settings = ReverbSettings {
        decay_s: 20.0,
        ..open()
    };
    let mut reverb = reverb(settings);
    let mut block = noise(10 * RATE as usize);
    for (second, chunk) in block.chunks_mut(RATE as usize).enumerate() {
        settings.size_percent = if second % 2 == 0 { 0.0 } else { 100.0 };
        reverb.set(settings);
        reverb.process(chunk);
        for sample in chunk.iter().flatten() {
            assert!(sample.abs() < 8.0, "{sample} in second {second}");
        }
    }
}

fn echo(settings: EchoSettings) -> Echo {
    let mut echo = Echo::new(RATE);
    echo.set(settings);
    echo
}

fn open_echo() -> EchoSettings {
    EchoSettings {
        low_cut_hz: 20.0,
        high_cut_hz: 20_000.0,
        ..EchoSettings::default()
    }
}

/// Ten periods of 1 kHz that start at their peak, then silence.
fn beep(frames: usize) -> Vec<[f32; 2]> {
    (0..frames)
        .map(|frame| {
            let phase = TAU * (frame % 48) as f32 / 48.0;
            [if frame < 480 { 0.5 * phase.cos() } else { 0.0 }; 2]
        })
        .collect()
}

#[test]
fn repeats_arrive_on_time_and_halve_at_half_feedback() {
    const APART: usize = 18_000;
    let mut block = beep(5 * APART);
    let dry = rms(&block[..480]);
    echo(EchoSettings {
        seconds: APART as f32 / RATE as f32,
        feedback_percent: 50.0,
        ..open_echo()
    })
    .process(&mut block);
    assert!(block[..APART].iter().all(|frame| *frame == [0.0; 2]));
    for repeat in 1..5 {
        let start = repeat * APART;
        // What the cuts leave of the repeat before has died away by now.
        assert!(rms(&block[start - 480..start]) < 1e-6, "repeat {repeat}");
        assert!(block[start][0].abs() > 0.01, "repeat {repeat}");
        let level = rms(&block[start..start + 480]) / dry;
        let expected = 0.5_f32.powi(repeat as i32 - 1);
        assert!(
            (level / expected - 1.0).abs() < 0.02,
            "repeat {repeat}: {level}"
        );
    }
}

#[test]
fn ping_pong_repeats_alternate_from_the_left() {
    let mut block = beep(3 * 24_000);
    echo(EchoSettings {
        ping_pong: true,
        ..open_echo()
    })
    .process(&mut block);
    for (repeat, heard, silent) in [(1, 0, 1), (2, 1, 0)] {
        let span = &block[repeat * 24_000..][..480];
        assert!(span.iter().any(|frame| frame[heard].abs() > 0.1));
        assert!(
            span.iter().all(|frame| frame[silent].abs() < 1e-6),
            "repeat {repeat} is on both sides"
        );
    }
}

#[test]
fn a_moved_echo_neither_clicks_nor_bends_the_pitch() {
    let mut block: Vec<[f32; 2]> = (0..4 * RATE as usize)
        .map(|frame| [0.5 * (TAU * (frame % 48) as f32 / 48.0).sin(); 2])
        .collect();
    let mut echo = echo(open_echo());
    let (before, after) = block.split_at_mut(2 * RATE as usize);
    echo.process(before);
    echo.set(EchoSettings {
        seconds: 0.375,
        ..open_echo()
    });
    echo.process(after);
    // The echo is steady well before and stays so: both distances are whole periods.
    for pair in block[RATE as usize..].windows(2) {
        let step = (pair[1][0] - pair[0][0]).abs();
        assert!(step < 0.12, "{step}");
    }
}

#[test]
fn a_dry_echo_passes_its_input_and_a_reset_one_is_silent() {
    let input = noise(RATE as usize);
    let mut dry = input.clone();
    echo(EchoSettings {
        mix_percent: 0.0,
        ..open_echo()
    })
    .process(&mut dry);
    assert_eq!(dry, input);

    let mut echo = echo(open_echo());
    echo.process(&mut input.clone());
    echo.reset();
    let mut silence = vec![[0.0; 2]; RATE as usize];
    echo.process(&mut silence);
    assert!(silence.iter().flatten().all(|&x| x == 0.0));
}

#[test]
fn an_echo_does_not_depend_on_the_block_size() {
    let input = noise(RATE as usize);
    let render = |frames: usize| {
        let mut echo = echo(EchoSettings {
            seconds: 0.1,
            ..EchoSettings::default()
        });
        let mut output = input.clone();
        let (before, after) = output.split_at_mut(8 * 1_792);
        for chunk in before.chunks_mut(frames) {
            echo.process(chunk);
        }
        echo.set(EchoSettings {
            seconds: 0.07,
            ping_pong: true,
            ..EchoSettings::default()
        });
        for chunk in after.chunks_mut(frames) {
            echo.process(chunk);
        }
        output
    };
    let whole = render(input.len());
    for frames in [1, 7, 32, 256] {
        let largest = largest_difference(&render(frames), &whole);
        assert!(largest <= 1e-6, "{frames}: {largest}");
    }
}

#[test]
fn an_echo_stays_bounded_at_the_most_feedback() {
    let mut echo = echo(EchoSettings {
        seconds: 0.01,
        feedback_percent: 95.0,
        ..open_echo()
    });
    let mut block = noise(60 * RATE as usize);
    echo.process(&mut block);
    let largest = block.iter().flatten().fold(0.0_f32, |largest, sample| {
        assert!(sample.is_finite());
        largest.max(sample.abs())
    });
    assert!((1.0..25.0).contains(&largest), "{largest}");
}
