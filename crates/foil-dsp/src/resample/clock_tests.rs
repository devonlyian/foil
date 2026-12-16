use super::*;

fn peak_frame(samples: &[f32], channels: usize, channel: usize, range: Range<usize>) -> usize {
    range
        .max_by(|&a, &b| {
            samples[a * channels + channel]
                .abs()
                .total_cmp(&samples[b * channels + channel].abs())
        })
        .unwrap()
}

#[test]
fn unity_preserves_frame_count_and_flushes_the_last_impulse() {
    for frames in [1, 255, 256, 257, 512, 3_301] {
        let mut input = vec![0.0; frames];
        let impulse_frame = frames - 1;
        input[impulse_frame] = 1.0;
        let mut resampler = InputClockResampler::new(1).unwrap();
        let mut output = vec![2.0];
        let mut queued_frames = 0;
        for chunk_frames in [1, 63, 128, 257, 7, 997].into_iter().cycle() {
            let next = (queued_frames + chunk_frames).min(frames);
            resampler
                .process(&input[queued_frames..next], &mut output)
                .unwrap();
            queued_frames = next;
            if queued_frames == frames {
                break;
            }
        }
        assert!(output.len() < frames + 1);
        resampler.finish(&mut output).unwrap();
        resampler.finish(&mut output).unwrap();
        assert_eq!(output[0], 2.0);
        let output = &output[1..];
        assert_eq!(output.len(), frames);
        assert_eq!(peak_frame(output, 1, 0, 0..frames), impulse_frame);
        assert!(output[impulse_frame] > 0.9);
    }
}

#[test]
fn unity_aligns_the_first_frame_across_input_chunks() {
    let mut input = vec![0.0; 1_749];
    input[0] = 1.0;
    input[671] = -0.75;
    let mut continuous = InputClockResampler::new(1).unwrap();
    let mut expected = Vec::new();
    continuous.process(&input, &mut expected).unwrap();
    continuous.finish(&mut expected).unwrap();
    assert_eq!(peak_frame(&expected, 1, 0, 0..256), 0);
    assert_eq!(peak_frame(&expected, 1, 0, 543..799), 671);

    let mut split = InputClockResampler::new(1).unwrap();
    let (mut output, mut batch) = (Vec::new(), Vec::new());
    for piece in input.chunks(63) {
        split.process(piece, &mut batch).unwrap();
        output.append(&mut batch);
    }
    split.finish(&mut batch).unwrap();
    output.append(&mut batch);
    assert_eq!(output, expected);
}

#[test]
fn clock_ratios_track_drift_without_skewing_channels() {
    for frames in [44_100, 48_000] {
        for ratio in [0.9999, 1.0001] {
            let channels = 3;
            let impulses = [7, frames - 9];
            let mut input = vec![0.0; frames * channels];
            for frame in impulses {
                input[frame * channels..][..channels].copy_from_slice(&[1.0, -0.75, 0.5]);
            }
            let mut resampler = InputClockResampler::new(channels).unwrap();
            resampler.set_ratio(ratio).unwrap();
            let mut output = Vec::new();
            for block in input.chunks(511 * channels) {
                resampler.process(block, &mut output).unwrap();
            }
            resampler.finish(&mut output).unwrap();
            let output_frames = output.len() / channels;
            assert!(output_frames.abs_diff((frames as f64 * ratio).round() as usize) <= 1);
            for impulse_frame in impulses {
                let expected_frame = (impulse_frame as f64 * ratio).round() as usize;
                let range =
                    expected_frame.saturating_sub(256)..(expected_frame + 256).min(output_frames);
                let peak = peak_frame(&output, channels, 0, range.clone());
                assert!(
                    peak.abs_diff(expected_frame) <= 2,
                    "{ratio}: {peak} vs {expected_frame}"
                );
                for channel in 1..channels {
                    assert_eq!(peak_frame(&output, channels, channel, range.clone()), peak);
                }
                let frame = &output[peak * channels..][..channels];
                assert!(frame[0] > 0.5);
                assert!((frame[1] + frame[0] * 0.75).abs() < 1e-6);
                assert!((frame[2] - frame[0] * 0.5).abs() < 1e-6);
            }
        }
    }
}

#[test]
fn rejects_invalid_ratios_and_partial_frames_without_affecting_the_stream() {
    assert!(matches!(
        InputClockResampler::new(0),
        Err(ResampleError::ChannelCount(0))
    ));
    let mut resampler = InputClockResampler::new(2).unwrap();
    for ratio in [0.998, 1.0021, f64::NAN, f64::INFINITY] {
        assert!(matches!(
            resampler.set_ratio(ratio),
            Err(ResampleError::Resampling(
                rubato::ResampleError::RatioOutOfBounds { .. }
            ))
        ));
    }
    let mut output = Vec::new();
    assert!(matches!(
        resampler.process(&[1.0], &mut output),
        Err(ResampleError::PartialFrame)
    ));
    resampler.process(&[0.0, 1.0], &mut output).unwrap();
    resampler.finish(&mut output).unwrap();
    assert_eq!(output.len(), 2);
    assert_eq!(output[0], 0.0);
    assert!(output[1] > 0.9);
    assert!(matches!(
        resampler.process(&[0.0, 1.0], &mut output),
        Err(ResampleError::Finished)
    ));
}

#[test]
fn finishing_empty_input_does_not_emit_padding() {
    let mut resampler = InputClockResampler::new(1).unwrap();
    let mut output = Vec::new();
    resampler.finish(&mut output).unwrap();
    assert!(output.is_empty());
}
