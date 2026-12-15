use super::*;
use crate::test_wav::float_wave;

fn compare(a: &[[f32; 2]], b: &[[f32; 2]]) {
    assert_eq!(a.len(), b.len());
    for (index, (a, b)) in a.iter().zip(b).enumerate() {
        assert!(
            a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 1e-5),
            "frame {index}: {a:?} != {b:?}"
        );
    }
}

#[test]
fn random_reads_match_continuous_and_split_reads() {
    for (input_hz, output_hz, channels) in [
        (44_100, 48_000, 1),
        (48_000, 44_100, 2),
        (96_000, 48_000, 1),
        (48_000, 48_000, 1),
        (48_000, 48_000, 2),
    ] {
        const FRAMES: u64 = 13_037;
        let input = float_wave(
            input_hz,
            channels,
            (0..FRAMES * u64::from(channels)).map(|i| {
                let x = i as f32;
                (x * 0.317).sin() * 0.2 + (x * 0.041).cos() * 0.5
            }),
        );
        let source = WavReader::from_reader(input.clone()).unwrap();
        let mut reader = RateReader::new(source, output_hz).unwrap();
        let len = reader.output_frame_count() as usize;
        let expected_len = (FRAMES as f64 * f64::from(output_hz) / f64::from(input_hz)).round();
        assert_eq!(len, expected_len as usize);
        let boundary = match &reader.mode {
            Mode::Fft(state) => state.output_frames - state.fft.output_delay(),
            _ => CHUNK_FRAMES,
        };
        let mut continuous = vec![[0.0; 2]; len];
        assert_eq!(reader.read_at(0, &mut continuous).unwrap(), len);
        let mut split = RateReader::new(WavReader::from_reader(input).unwrap(), output_hz).unwrap();
        for (i, batch) in continuous.chunks(511).enumerate() {
            let mut got = [[0.0; 2]; 511];
            assert_eq!(
                split.read_at((i * 511) as u64, &mut got).unwrap(),
                batch.len()
            );
            compare(&got[..batch.len()], batch);
        }
        for offset in [
            boundary + 1,
            11,
            len - 37,
            boundary - 1,
            len / 2,
            boundary,
            0,
            len - 1,
            len,
        ] {
            let mut got = [[99.0; 2]; 79];
            let count = reader.read_at(offset as u64, &mut got).unwrap();
            assert_eq!(count, 79.min(len - offset));
            compare(&got[..count], &continuous[offset..offset + count]);
            assert!(got[count..].iter().all(|&frame| frame == [99.0; 2]));
        }
        let mut looped = [[0.0; 2]; 67];
        for _ in 0..100 {
            let offset = boundary - 19;
            assert_eq!(
                reader.read_at(offset as u64, &mut looped).unwrap(),
                looped.len()
            );
            compare(&looped, &continuous[offset..offset + looped.len()]);
        }
    }
}

#[test]
fn compensates_delay_and_keeps_the_tail_in_source_coordinates() {
    for (input_hz, output_hz) in [
        (44_100, 48_000),
        (48_000, 44_100),
        (96_000, 48_000),
        (48_000, 48_000),
    ] {
        for impulse in [1, 4077, 4092] {
            let input = float_wave(
                input_hz,
                1,
                (0..4094).map(|frame| if frame == impulse { 1.0 } else { 0.0 }),
            );
            let mut reader =
                RateReader::new(WavReader::from_reader(input).unwrap(), output_hz).unwrap();
            let len = reader.output_frame_count();
            let mut output = vec![[99.0; 2]; len as usize + 3];
            assert_eq!(
                reader.read_window(0..len + 2, &mut output).unwrap() as u64,
                len
            );
            assert_eq!(&output[len as usize..], &[[0.0; 2], [0.0; 2], [99.0; 2]]);
            assert!(output[..len as usize].iter().all(|[l, r]| l == r));
            let (peak_frame, peak) = output[..len as usize]
                .iter()
                .enumerate()
                .max_by(|(_, a), (_, b)| a[0].abs().total_cmp(&b[0].abs()))
                .unwrap();
            let expected =
                (f64::from(impulse) * f64::from(output_hz) / f64::from(input_hz)).round() as usize;
            assert!(
                peak[0].abs() > 0.25 && peak_frame.abs_diff(expected) <= 1,
                "{input_hz} → {output_hz}, impulse {impulse}: frame {peak_frame}, expected {expected}, peak {peak:?}"
            );
        }
    }
}

#[test]
fn half_frames_round_up_and_short_sources_can_round_to_zero() {
    let source = WavReader::from_reader(float_wave(96_000, 1, [0.5; 3])).unwrap();
    let mut reader = RateReader::new(source, 48_000).unwrap();
    assert_eq!(reader.output_frame_count(), 2);
    assert_eq!(reader.read_at(0, &mut [[0.0; 2]; 3]).unwrap(), 2);
    let source = WavReader::from_reader(float_wave(192_000, 1, [0.5])).unwrap();
    let mut reader = RateReader::new(source, 48_000).unwrap();
    let mut out = [[1.0; 2]; 1];
    assert_eq!(reader.read_window(0..1, &mut out).unwrap(), 0);
    assert_eq!(out, [[0.0; 2]]);
}
