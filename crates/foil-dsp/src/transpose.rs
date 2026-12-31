//! Transposes stereo audio by whole semitones without changing its length.
//!
//! The signal is time-stretched by the pitch ratio and then resampled back to its own length.

use rubato::{
    Async, FixedAsync, Resampler, SincInterpolationParameters, WindowFunction,
    audioadapter_buffers::direct::InterleavedSlice,
};

use crate::stretch::{StretchError, TimeStretch};

/// Changes whenever the same input can produce different output, for keying cached results.
pub const ALGORITHM_VERSION: u32 = 1;
/// Largest shift in either direction.
pub const MAX_SEMITONES: i8 = 6;

/// Input and resampler block size. Fixed, so output does not depend on the caller's block sizes.
const CHUNK_FRAMES: usize = 1024;
const SINC_FRAMES: usize = 128;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TransposeError {
    #[error("Unsupported transposition: {0} semitones")]
    Semitones(i8),
    #[error(transparent)]
    Stretch(#[from] StretchError),
    #[error("Could not transpose audio: {0}")]
    Resampling(String),
    #[error("Transposing has already finished")]
    Finished,
}

fn resampling(error: impl std::fmt::Display) -> TransposeError {
    TransposeError::Resampling(error.to_string())
}

/// A streaming pitch shifter. After [`Self::finish`], exactly as many frames have been written
/// as were pushed, aligned with the input. Use on a worker, not an audio callback.
pub struct PitchShift {
    /// `None` for no shift, which passes audio through untouched.
    shifter: Option<Box<Shifter>>,
    finished: bool,
}

struct Shifter {
    ratio: f64,
    stretch: TimeStretch,
    sinc: Async<f32>,
    input: Vec<[f32; 2]>,
    stretched: Vec<[f32; 2]>,
    resampled: Vec<[f32; 2]>,
    /// Frames given to the stretcher, including the silence that drains it.
    stretch_input_frames: u64,
    stretch_output_frames: u64,
    /// Leading output frames that hold only the processing delay.
    delay_frames: usize,
    /// Pushed frames that have no output yet.
    due_frames: u64,
}

impl PitchShift {
    /// `semitones` is within -6..=6. `rate_hz` is the rate of the pushed audio.
    pub fn new(rate_hz: u32, semitones: i8) -> Result<Self, TransposeError> {
        if !(-MAX_SEMITONES..=MAX_SEMITONES).contains(&semitones) {
            return Err(TransposeError::Semitones(semitones));
        }
        let stretch = TimeStretch::new(2, rate_hz)?;
        if semitones == 0 {
            return Ok(Self {
                shifter: None,
                finished: false,
            });
        }
        let ratio = (f64::from(semitones) / 12.0).exp2();
        let sinc = Async::<f32>::new_sinc(
            ratio.recip(),
            1.0,
            &SincInterpolationParameters::new(SINC_FRAMES, WindowFunction::Blackman2),
            CHUNK_FRAMES,
            2,
            FixedAsync::Input,
        )
        .map_err(resampling)?;
        // The stretcher delays by `input_latency * ratio + output_latency` of its own output
        // frames. Rubato's fixed-input sinc reads stretched position `(k + 1) * ratio - len / 2`
        // for its output frame `k`.
        let delay_frames = (stretch.input_latency() as f64
            + (stretch.output_latency() + SINC_FRAMES / 2) as f64 / ratio)
            .round() as usize
            - 1;
        Ok(Self {
            shifter: Some(Box::new(Shifter {
                ratio,
                stretch,
                input: Vec::with_capacity(CHUNK_FRAMES),
                stretched: Vec::new(),
                resampled: vec![[0.0; 2]; sinc.output_frames_max()],
                sinc,
                stretch_input_frames: 0,
                stretch_output_frames: 0,
                delay_frames,
                due_frames: 0,
            })),
            finished: false,
        })
    }

    /// Consumes all of `input` and appends the frames that are ready to `out`.
    /// An error leaves the shifter unusable.
    pub fn push(
        &mut self,
        mut input: &[[f32; 2]],
        out: &mut Vec<[f32; 2]>,
    ) -> Result<(), TransposeError> {
        if self.finished {
            return Err(TransposeError::Finished);
        }
        if !input.as_flattened().iter().all(|sample| sample.is_finite()) {
            return Err(StretchError::NonFinite.into());
        }
        let Some(shifter) = &mut self.shifter else {
            out.extend_from_slice(input);
            return Ok(());
        };
        shifter.due_frames += input.len() as u64;
        while !input.is_empty() {
            let take = input.len().min(CHUNK_FRAMES - shifter.input.len());
            let (head, tail) = input.split_at(take);
            shifter.input.extend_from_slice(head);
            input = tail;
            if shifter.input.len() == CHUNK_FRAMES {
                shifter.process(out)?;
            }
        }
        Ok(())
    }

    /// Appends the remaining frames. No more input is accepted afterwards.
    pub fn finish(&mut self, out: &mut Vec<[f32; 2]>) -> Result<(), TransposeError> {
        if self.finished {
            return Err(TransposeError::Finished);
        }
        self.finished = true;
        if let Some(shifter) = &mut self.shifter {
            while shifter.due_frames > 0 {
                shifter.input.resize(CHUNK_FRAMES, [0.0; 2]);
                shifter.process(out)?;
            }
        }
        Ok(())
    }
}

impl Shifter {
    /// Runs one full input chunk through both stages.
    fn process(&mut self, out: &mut Vec<[f32; 2]>) -> Result<(), TransposeError> {
        self.stretch_input_frames += self.input.len() as u64;
        // Rounding the running total keeps the error below one frame however long the audio is.
        let end = (self.stretch_input_frames as f64 * self.ratio).round() as u64;
        let pending = self.stretched.len();
        self.stretched.resize(
            pending + (end - self.stretch_output_frames) as usize,
            [0.0; 2],
        );
        self.stretch_output_frames = end;
        self.stretch
            .push(&self.input, &mut self.stretched[pending..])?;
        self.input.clear();

        let mut used = 0;
        while self.stretched.len() - used >= self.sinc.input_frames_next() {
            let frames = self.sinc.input_frames_next();
            let capacity = self.resampled.len();
            let input = InterleavedSlice::new(
                self.stretched[used..used + frames].as_flattened(),
                2,
                frames,
            )
            .map_err(resampling)?;
            let mut output =
                InterleavedSlice::new_mut(self.resampled.as_flattened_mut(), 2, capacity)
                    .map_err(resampling)?;
            let (_, produced) = self
                .sinc
                .process_into_buffer(&input, &mut output, None)
                .map_err(resampling)?;
            used += frames;
            let skip = self.delay_frames.min(produced);
            self.delay_frames -= skip;
            let emit = ((produced - skip) as u64).min(self.due_frames) as usize;
            out.extend_from_slice(&self.resampled[skip..skip + emit]);
            self.due_frames -= emit as u64;
        }
        self.stretched.drain(..used);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;

    use super::*;

    const TONE_HZ: f64 = 440.0;

    fn tone(rate_hz: u32, frames: usize) -> Vec<[f32; 2]> {
        (0..frames)
            .map(|frame| {
                let phase = TAU * TONE_HZ * frame as f64 / f64::from(rate_hz);
                [(0.5 * phase.sin()) as f32, (0.25 * phase.sin()) as f32]
            })
            .collect()
    }

    fn shift(rate_hz: u32, semitones: i8, input: &[[f32; 2]], block: usize) -> Vec<[f32; 2]> {
        let mut shift = PitchShift::new(rate_hz, semitones).unwrap();
        let mut out = Vec::new();
        for block in input.chunks(block) {
            shift.push(block, &mut out).unwrap();
        }
        shift.finish(&mut out).unwrap();
        out
    }

    fn rms(frames: &[[f32; 2]]) -> f64 {
        (frames
            .iter()
            .map(|frame| f64::from(frame[0]).powi(2))
            .sum::<f64>()
            / frames.len() as f64)
            .sqrt()
    }

    #[test]
    fn shifting_keeps_the_length_and_moves_the_pitch() {
        for rate_hz in [44_100, 48_000] {
            let frames = 2 * rate_hz as usize + 37;
            let input = tone(rate_hz, frames);
            for semitones in [-6, 6] {
                let out = shift(rate_hz, semitones, &input, 4096);
                assert_eq!(out.len(), frames);
                let steady = &out[rate_hz as usize / 2..3 * rate_hz as usize / 2];
                let crossings = steady
                    .windows(2)
                    .filter(|pair| pair[0][0] < 0.0 && pair[1][0] >= 0.0)
                    .count();
                let expected = TONE_HZ * (f64::from(semitones) / 12.0).exp2();
                assert!(
                    (crossings as f64 - expected).abs() <= 3.0,
                    "{rate_hz} Hz, {semitones}: {crossings} Hz, expected {expected}"
                );
                // The delay is removed from the start and the tail is drained, not padded.
                let window = rate_hz as usize / 20;
                for part in [&out[window..2 * window], &out[frames - 2 * window..]] {
                    assert!(rms(part) > 0.2, "{rate_hz} Hz, {semitones}: {}", rms(part));
                }
            }
        }
    }

    #[test]
    fn a_sound_stays_where_it_was() {
        let rate_hz = 48_000;
        let burst = 24_000..28_800;
        let mut input = vec![[0.0; 2]; 48_000];
        input[burst.clone()].copy_from_slice(&tone(rate_hz, burst.len()));
        for semitones in [-6, 6] {
            let out = shift(rate_hz, semitones, &input, 4096);
            let (weighted, energy) =
                out.iter()
                    .enumerate()
                    .fold((0.0, 0.0), |(weighted, energy), (at, frame)| {
                        let power = f64::from(frame[0]).powi(2);
                        (weighted + at as f64 * power, energy + power)
                    });
            let centre = weighted / energy;
            let expected = (burst.start + burst.end) as f64 / 2.0;
            assert!(
                (centre - expected).abs() < f64::from(rate_hz) * 0.03,
                "{semitones}: {centre}"
            );
        }
    }

    #[test]
    fn output_does_not_depend_on_block_sizes_and_short_audio_keeps_its_length() {
        let input = tone(48_000, 9_001);
        assert_eq!(
            shift(48_000, 3, &input, 9_001),
            shift(48_000, 3, &input, 127)
        );
        for frames in [0, 1, 100] {
            assert_eq!(shift(48_000, -3, &input[..frames], 64).len(), frames);
        }
    }

    #[test]
    fn no_shift_is_bit_identical_and_invalid_input_is_refused() {
        let input = tone(44_100, 5_000);
        assert_eq!(shift(44_100, 0, &input, 333), input);
        for semitones in [-7, 7] {
            assert!(matches!(
                PitchShift::new(48_000, semitones),
                Err(TransposeError::Semitones(value)) if value == semitones
            ));
        }
        for semitones in [0, 1] {
            let mut shift = PitchShift::new(48_000, semitones).unwrap();
            let mut out = Vec::new();
            assert!(shift.push(&[[f32::NAN, 0.0]], &mut out).is_err());
            shift.finish(&mut out).unwrap();
            assert!(matches!(
                shift.push(&input[..1], &mut out),
                Err(TransposeError::Finished)
            ));
        }
    }
}
