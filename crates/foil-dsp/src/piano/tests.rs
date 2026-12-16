use super::*;

fn piano(rate: u32) -> Piano {
    Piano::new(NonZeroU32::new(rate).unwrap())
}

fn note(pitch: u8, velocity: u8, start: u64) -> Voice {
    Voice::new(pitch, velocity, start).unwrap()
}

fn render(voice: &Voice, piano: &Piano, start: u64, count: usize, end: Option<u64>) -> Vec<f32> {
    let mut samples = vec![0.0; count];
    piano.render_voice_add(voice, start, &mut samples, 1.0, end);
    samples
}

fn live(bank: &VoiceBank, piano: &Piano, start: u64, count: usize) -> Vec<f32> {
    let mut samples = vec![0.0; count];
    bank.render_add(piano, start, &mut samples);
    samples
}

#[test]
fn piano_a4_pitch_and_per_voice_ceiling_at_device_rates() {
    for rate in [44_100, 48_000] {
        let piano = piano(rate);
        let samples = render(&note(69, 127, 0), &piano, 0, 2048, None);
        let peak = samples.iter().map(|x| x.abs()).fold(0.0, f32::max);
        assert!(peak > 0.06 && peak <= 0.12, "peak at {rate} Hz: {peak}");
        let crossings: Vec<_> = samples
            .windows(2)
            .enumerate()
            .filter(|(_, pair)| pair[0] < 0.0 && pair[1] >= 0.0)
            .map(|(frame, pair)| frame as f32 - pair[0] / (pair[1] - pair[0]))
            .collect();
        assert!(crossings.len() > 10);
        for crossing in crossings.windows(2) {
            let measured = rate as f32 / (crossing[1] - crossing[0]);
            assert!(
                (measured - 440.0).abs() < 0.1,
                "pitch at {rate} Hz: {measured}"
            );
        }
    }
}

#[test]
fn piano_omits_partials_at_or_above_nyquist_and_scales_brightness() {
    for (rate, partials) in [
        (4800, 4),
        (3500, 3),
        (2600, 2),
        (1700, 1),
        (880, 0),
        (870, 0),
    ] {
        let piano = piano(rate);
        for velocity in [32, 127] {
            let samples = render(&note(69, velocity, 0), &piano, 100, 256, None);
            let velocity = f64::from(velocity) / 127.0;
            for (index, actual) in samples.into_iter().enumerate() {
                let time = (100 + index) as f64 / f64::from(rate);
                let phase = TAU * 440.0 * time;
                let expected: f64 = [1.0, 0.45, 0.2, 0.1][..partials]
                    .iter()
                    .enumerate()
                    .map(|(i, &weight)| {
                        let (tau, brightness) = if i == 0 { (2.0, 1.0) } else { (0.7, velocity) };
                        weight * brightness * (-time / tau).exp() * ((i + 1) as f64 * phase).sin()
                    })
                    .sum::<f64>()
                    * (0.12 / 1.75)
                    * velocity;
                assert!(
                    (f64::from(actual) - expected).abs() < 0.000_002,
                    "rate {rate}, partials {partials}, sample {index}: {actual} != {expected}"
                );
            }
        }
    }
}

#[test]
fn piano_schedule_seek_and_clip_tail_are_independent_of_render_range() {
    let piano = piano(48_000);
    let mut voice = note(69, 100, 97);
    voice.release_at(602);
    let natural = render(&voice, &piano, 0, 1200, None);
    let clipped = render(&voice, &piano, 0, 1200, Some(1000));
    assert_eq!(clipped[..=856], natural[..=856]);
    assert!((clipped[928] - natural[928] * (71.0 / 143.0)).abs() < 0.000_001);
    assert!(natural[999].abs() > 0.001);
    assert!(clipped[999..].iter().all(|&sample| sample == 0.0));
    for start in [31, 257, 599, 700, 950, 999, 1000] {
        assert_eq!(
            render(&voice, &piano, start, 127, Some(1000)),
            clipped[start as usize..start as usize + 127]
        );
    }

    let shift = 1_u64 << 54;
    let mut shifted = note(69, 100, shift + 97);
    shifted.release_at(shift + 602);
    assert_eq!(
        render(&shifted, &piano, shift + 599, 401, Some(shift + 1000)),
        clipped[599..1000]
    );

    // A hard stop earlier than the clip end must not gain an artificial clip fade.
    voice.stop_at(950);
    let hard_stop = render(&voice, &piano, 700, 400, Some(1000));
    assert_eq!(hard_stop[..250], natural[700..950]);
    assert!(hard_stop[250..].iter().all(|&sample| sample == 0.0));
}

#[test]
fn piano_release_is_linear_from_the_level_at_key_off() {
    let piano = piano(44_000);
    let mut voice = note(69, 127, 0);
    // A4 has a period of exactly 100 frames. Use the same phase at key-up (during
    // the attack) and 17 periods later to compare the release envelope directly.
    voice.release_at(125);
    let samples = render(&voice, &piano, 0, 3660, None);
    let later = 1825;
    let ratio = 1.0 - (later - 125) as f32 / 3520.0;
    assert!(samples[125].abs() > 0.04);
    assert!((samples[later] - samples[125] * ratio).abs() < 0.000_001);
    assert!(samples[3645..].iter().all(|&sample| sample == 0.0));
}

#[test]
fn piano_live_same_frame_off_on_matches_schedule_across_block_sizes() {
    let piano = piano(48_000);
    let mut first = note(69, 96, 0);
    first.release_at(257);
    let second = note(69, 103, 257);
    let mut expected = render(&first, &piano, 0, 4400, None);
    piano.render_voice_add(&second, 0, &mut expected, 1.0, None);

    for block_size in [1, 63, 128, 257, 4400] {
        let mut bank = VoiceBank::default();
        assert!(bank.note_on(&piano, 0, 0, 69, 96));
        let mut output = vec![0.0; expected.len()];
        for (block, output) in output[..257].chunks_mut(block_size).enumerate() {
            bank.render_add(&piano, (block * block_size) as u64, output);
        }
        assert!(bank.note_on(&piano, 257, 0, 69, 0));
        assert!(bank.note_on(&piano, 257, 0, 69, 103));
        for (block, output) in output[257..].chunks_mut(block_size).enumerate() {
            bank.render_add(&piano, (257 + block * block_size) as u64, output);
        }
        assert_eq!(output, expected);
    }
}

#[test]
fn piano_pedal_defers_key_up_and_all_notes_off_until_that_channel_releases_it() {
    let piano = piano(48_000);
    let mut bank = VoiceBank::default();
    assert!(bank.note_on(&piano, 0, 0, 60, 127));
    assert!(bank.note_on(&piano, 0, 0, 64, 127));
    assert!(bank.note_on(&piano, 0, 1, 69, 127));
    assert!(bank.control_change(200, 0, 64, 64));
    assert!(bank.control_change(200, 1, 64, 127));
    bank.note_off(300, 0, 60);
    assert!(bank.control_change(400, 0, 123, 0));
    bank.note_off(500, 1, 69);
    let held = [60, 64, 69].map(|pitch| note(pitch, 127, 0));
    let mut expected = vec![0.0; 97];
    for voice in &held {
        piano.render_voice_add(voice, 5000, &mut expected, 1.0, None);
    }
    assert_eq!(live(&bank, &piano, 5000, 97), expected);
    assert!(bank.control_change(5200, 0, 64, 63));
    for start in [5200, 5800, 9040] {
        expected.fill(0.0);
        for mut voice in held[..2].iter().copied() {
            voice.release_at(5200);
            piano.render_voice_add(&voice, start, &mut expected, 1.0, None);
        }
        piano.render_voice_add(&held[2], start, &mut expected, 1.0, None);
        assert_eq!(live(&bank, &piano, start, 97), expected);
    }
}

#[test]
fn piano_channel_gain_and_sound_off_are_isolated() {
    let piano = piano(48_000);
    let mut bank = VoiceBank::default();
    assert!(bank.note_on(&piano, 0, 0, 62, 127));
    assert!(bank.note_on(&piano, 0, 1, 65, 127));
    let other = note(65, 127, 0);
    for (frame, controller, value, gain) in [
        (145, 7, 64, 64.0 / 127.0),
        (401, 11, 31, 64.0 * 31.0 / (127.0 * 127.0)),
    ] {
        assert!(bank.control_change(frame, 0, controller, value));
        let mut expected = vec![0.0; 251];
        piano.render_voice_add(&note(62, 127, 0), frame, &mut expected, gain, None);
        piano.render_voice_add(&other, frame, &mut expected, 1.0, None);
        assert_eq!(live(&bank, &piano, frame, 251), expected);
    }
    assert!(bank.control_change(700, 0, 64, 127));
    bank.note_off(701, 0, 62);
    assert!(bank.control_change(702, 0, 120, 0));
    assert_eq!(
        live(&bank, &piano, 702, 251),
        render(&other, &piano, 702, 251, None)
    );
    assert!(!supports_cc(1));
    assert!(!bank.control_change(953, 1, 1, 100));
    assert_eq!(
        live(&bank, &piano, 953, 251),
        render(&other, &piano, 953, 251, None)
    );
    bank.clear();
    assert_eq!(live(&bank, &piano, 1204, 97), vec![0.0; 97]);
}

#[test]
fn piano_voice_stealing_prefers_oldest_release_then_oldest_onset() {
    let piano = piano(48_000);
    for releasing in [false, true] {
        let mut bank = VoiceBank::default();
        assert!(bank.control_change(0, 15, 7, 0));
        assert!(bank.note_on(&piano, 0, 0, 60, 127));
        assert!(bank.note_on(&piano, 0, 1, 69, 127));
        assert!(bank.note_on(&piano, 1, 2, 71, 127));
        for _ in 3..64 {
            assert!(bank.note_on(&piano, 2, 15, 60, 127));
        }
        if releasing {
            // Pitch 71 was struck last, but has been releasing longest.
            bank.note_off(190, 2, 71);
            bank.note_off(195, 1, 69);
        }
        assert!(bank.note_on(&piano, 200, 15, 60, 127));

        let mut expected = vec![0.0; 128];
        if releasing {
            piano.render_voice_add(&note(60, 127, 0), 200, &mut expected, 1.0, None);
        }
        let mut second = note(69, 127, 0);
        if releasing {
            second.release_at(195);
        }
        piano.render_voice_add(&second, 200, &mut expected, 1.0, None);
        if !releasing {
            piano.render_voice_add(&note(71, 127, 1), 200, &mut expected, 1.0, None);
        }
        assert_eq!(live(&bank, &piano, 200, 128), expected);
    }
}
