use std::{
    fs::File,
    io::{Read, Seek},
    ops::Range,
};

use rubato::{
    Adjustable, Async, Fft, FixedAsync, FixedSync, Indexing, Resampler,
    SincInterpolationParameters, WindowFunction,
    audioadapter_buffers::{SizeError, direct::InterleavedSlice},
};

use crate::wav::{SAMPLE_RATES_HZ, WavError, WavReader};

const CHUNK_FRAMES: usize = 1024;

pub struct RateReader<R = File> {
    source: WavReader<R>,
    output_frame_count: u64,
    mode: Mode,
}

enum Mode {
    Stereo,
    Mono(Box<[f32]>),
    Fft(Box<FftReader>),
}

struct FftReader {
    fft: Fft<f32>,
    input: Vec<f32>,
    output: Vec<f32>,
    input_frames: usize,
    output_frames: usize,
    next_block: u64,
    next_output_frame: Option<u64>,
    offset_frames: usize,
}

impl<R: Read + Seek> RateReader<R> {
    pub fn new(source: WavReader<R>, output_hz: u32) -> Result<Self, WavError> {
        if !SAMPLE_RATES_HZ.contains(&output_hz) {
            return Err(WavError::UnsupportedOutputRate(output_hz));
        }
        let input_hz = source.info().sample_rate_hz;
        let channels = usize::from(source.info().channels);
        let output_frame_count =
            rounded_frame_count(source.info().frame_count, input_hz, output_hz)?;
        let mode = if input_hz == output_hz {
            if channels == 2 {
                Mode::Stereo
            } else {
                Mode::Mono(vec![0.0; CHUNK_FRAMES].into_boxed_slice())
            }
        } else {
            let fft = Fft::<f32>::new(
                input_hz as usize,
                output_hz as usize,
                CHUNK_FRAMES,
                channels,
                FixedSync::Both,
            )
            .map_err(|err| WavError::Resampling(err.to_string()))?;
            let input_frames = fft.input_frames_next();
            let output_frames = fft.output_frames_next();
            Mode::Fft(Box::new(FftReader {
                fft,
                input: vec![0.0; input_frames * channels],
                output: vec![0.0; output_frames * channels],
                input_frames,
                output_frames,
                next_block: 0,
                next_output_frame: None,
                offset_frames: 0,
            }))
        };
        Ok(Self {
            source,
            output_frame_count,
            mode,
        })
    }

    pub const fn output_frame_count(&self) -> u64 {
        self.output_frame_count
    }

    /// Reads output-rate stereo frames using source-local coordinates. Mono is duplicated.
    /// Returns a short count only at EOF and leaves the unused destination tail untouched.
    pub fn read_at(
        &mut self,
        first_output_frame: u64,
        out: &mut [[f32; 2]],
    ) -> Result<usize, WavError> {
        let frames = (out.len() as u64)
            .min(self.output_frame_count.saturating_sub(first_output_frame))
            as usize;
        let out = &mut out[..frames];
        if out.is_empty() {
            return Ok(0);
        }
        match &mut self.mode {
            Mode::Stereo => self
                .source
                .read_at(first_output_frame, out.as_flattened_mut()),
            Mode::Mono(scratch) => {
                let mut frame = first_output_frame;
                for batch in out.chunks_mut(scratch.len()) {
                    self.source.read_at(frame, &mut scratch[..batch.len()])?;
                    for (out, &value) in batch.iter_mut().zip(scratch.iter()) {
                        *out = [value; 2];
                    }
                    frame += batch.len() as u64;
                }
                Ok(frames)
            }
            Mode::Fft(fft) => {
                fft.read(&mut self.source, first_output_frame, out)?;
                Ok(frames)
            }
        }
    }

    /// Fills an exact source-local output frame window, padding beyond EOF with silence.
    /// The return value excludes the padding. Frames outside the requested window are untouched.
    pub fn read_window(
        &mut self,
        output_frames: Range<u64>,
        out: &mut [[f32; 2]],
    ) -> Result<usize, WavError> {
        let count = output_frames
            .end
            .checked_sub(output_frames.start)
            .filter(|&count| count <= out.len() as u64)
            .ok_or(WavError::OutputWindow)?;
        let out = &mut out[..count as usize];
        let read = self.read_at(output_frames.start, out)?;
        out[read..].fill([0.0; 2]);
        Ok(read)
    }
}

impl FftReader {
    fn read(
        &mut self,
        source: &mut WavReader<impl Read + Seek>,
        first_output_frame: u64,
        mut out: &mut [[f32; 2]],
    ) -> Result<(), WavError> {
        let end_frame = first_output_frame + out.len() as u64;
        let channels = usize::from(source.info().channels);
        if self.next_output_frame.take() != Some(first_output_frame) {
            let delayed_frame = u128::from(first_output_frame) + self.fft.output_delay() as u128;
            let target_block = (delayed_frame / self.output_frames as u128) as u64;
            self.fft.reset();
            self.next_block = target_block.saturating_sub(1);
            // The preceding block rebuilds the overlap needed by the block containing the seek.
            if self.next_block < target_block {
                self.process(source, channels)?;
            }
            self.process(source, channels)?;
            self.offset_frames = (delayed_frame % self.output_frames as u128) as usize;
        }
        while !out.is_empty() {
            if self.offset_frames == self.output_frames {
                self.process(source, channels)?;
                self.offset_frames = 0;
            }
            let frames = out.len().min(self.output_frames - self.offset_frames);
            let next_offset = self.offset_frames + frames;
            let input = &self.output[self.offset_frames * channels..next_offset * channels];
            let (head, tail) = out.split_at_mut(frames);
            if channels == 2 {
                head.as_flattened_mut().copy_from_slice(input);
            } else {
                for (out, &value) in head.iter_mut().zip(input) {
                    *out = [value; 2];
                }
            }
            self.offset_frames = next_offset;
            out = tail;
        }
        self.next_output_frame = Some(end_frame);
        Ok(())
    }

    fn process(
        &mut self,
        source: &mut WavReader<impl Read + Seek>,
        channels: usize,
    ) -> Result<(), WavError> {
        let first_input_frame = u128::from(self.next_block) * self.input_frames as u128;
        let frames = if first_input_frame < u128::from(source.info().frame_count) {
            source.read_at(first_input_frame as u64, &mut self.input)?
        } else {
            0
        };
        self.input[frames * channels..].fill(0.0);
        let input = InterleavedSlice::new(&self.input, channels, self.input_frames)
            .map_err(|err| WavError::Resampling(err.to_string()))?;
        let mut output = InterleavedSlice::new_mut(&mut self.output, channels, self.output_frames)
            .map_err(|err| WavError::Resampling(err.to_string()))?;
        self.fft
            .process_into_buffer(&input, &mut output, None)
            .map_err(|err| WavError::Resampling(err.to_string()))?;
        self.next_block += 1;
        Ok(())
    }
}

fn rounded_frame_count(input_frames: u64, input_hz: u32, output_hz: u32) -> Result<u64, WavError> {
    let twice_input_hz = 2 * u128::from(input_hz);
    let twice_scaled_frames = 2 * u128::from(input_frames) * u128::from(output_hz);
    u64::try_from((twice_scaled_frames + u128::from(input_hz)) / twice_input_hz)
        .map_err(|_| WavError::Overflow("Resampled length"))
}

const CLOCK_CHUNK_FRAMES: usize = 256;
const CLOCK_SINC_FRAMES: usize = 128;
const CLOCK_MAX_RELATIVE_RATIO: f64 = 1.002;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ResampleError {
    #[error("Invalid input clock channel count: {0}.")]
    ChannelCount(usize),
    #[error("Input clock samples must contain whole interleaved frames.")]
    PartialFrame,
    #[error("The input clock resampler has already finished.")]
    Finished,
    #[error("Could not initialize input clock resampling: {0}")]
    Construction(#[from] rubato::ResamplerConstructionError),
    #[error("Invalid input clock resampling buffer: {0}")]
    Buffer(#[from] SizeError),
    #[error("Input clock resampling failed: {0}")]
    Resampling(#[from] rubato::ResampleError),
}

/// Rate correction for channels sharing an input clock. Use on a worker, not an audio callback.
/// Output excludes the startup filter delay; call [`Self::finish`] to receive the final frames.
pub struct InputClockResampler {
    sinc: Async<f32>,
    pending: Vec<f32>,
    scratch: Vec<f32>,
    target_ratio: f64,
    startup_frames: usize,
    // Real input duration, in output frames, not yet emitted. Keep the fractional part
    // between chunks so rounding doesn't introduce drift.
    frames_due: f64,
    finished: bool,
}

impl InputClockResampler {
    pub fn new(channels: usize) -> Result<Self, ResampleError> {
        let max_channels =
            isize::MAX as usize / size_of::<f32>() / (CLOCK_CHUNK_FRAMES + 2 * CLOCK_SINC_FRAMES);
        if channels == 0 || channels > max_channels {
            return Err(ResampleError::ChannelCount(channels));
        }
        let sinc = Async::<f32>::new_sinc(
            1.0,
            CLOCK_MAX_RELATIVE_RATIO,
            &SincInterpolationParameters::new(CLOCK_SINC_FRAMES, WindowFunction::Blackman2),
            CLOCK_CHUNK_FRAMES,
            channels,
            FixedAsync::Input,
        )?;
        Ok(Self {
            pending: Vec::with_capacity(sinc.input_frames_max() * channels),
            scratch: vec![0.0; sinc.output_frames_max() * channels],
            target_ratio: 1.0,
            // In rubato 5.1.1's fixed-input sinc, the sampling index advances before
            // writing the first frame. The impulse center is one frame before output_delay().
            startup_frames: sinc.output_delay() - 1,
            frames_due: 0.0,
            finished: false,
            sinc,
        })
    }

    /// Changes the output/input rate ratio with a ramp over the next internal chunk.
    /// The supported range is `1.0 / 1.002 ..= 1.002`.
    pub fn set_ratio(&mut self, ratio: f64) -> Result<(), ResampleError> {
        if self.finished {
            return Err(ResampleError::Finished);
        }
        self.sinc.set_resample_ratio(ratio, true)?;
        self.target_ratio = ratio;
        Ok(())
    }

    /// Buffers and resamples any number of whole input frames, appending available output.
    pub fn process(
        &mut self,
        interleaved_in: &[f32],
        interleaved_out: &mut Vec<f32>,
    ) -> Result<(), ResampleError> {
        if self.finished {
            return Err(ResampleError::Finished);
        }
        let channels = self.sinc.nbr_channels();
        if !interleaved_in.len().is_multiple_of(channels) {
            return Err(ResampleError::PartialFrame);
        }

        let chunk_samples = CLOCK_CHUNK_FRAMES * channels;
        let mut input = interleaved_in;
        if !self.pending.is_empty() {
            let take = input.len().min(chunk_samples - self.pending.len());
            let (head, tail) = input.split_at(take);
            self.pending.extend_from_slice(head);
            if self.pending.len() < chunk_samples {
                return Ok(());
            }
            self.process_chunk(None, interleaved_out, false)?;
            self.pending.clear();
            input = tail;
        }

        let mut chunks = input.chunks_exact(chunk_samples);
        for chunk in &mut chunks {
            self.process_chunk(Some(chunk), interleaved_out, false)?;
        }
        self.pending.extend_from_slice(chunks.remainder());
        Ok(())
    }

    /// Appends the remaining resampled frames without extending the input duration with silence.
    /// After finishing, no more input or ratio changes are accepted.
    pub fn finish(&mut self, interleaved_out: &mut Vec<f32>) -> Result<(), ResampleError> {
        if !self.pending.is_empty() {
            self.process_chunk(None, interleaved_out, true)?;
            self.pending.clear();
        }
        while self.frames_due >= 0.5 {
            self.process_chunk(None, interleaved_out, true)?;
        }
        self.finished = true;
        Ok(())
    }

    fn process_chunk(
        &mut self,
        direct_input: Option<&[f32]>,
        out: &mut Vec<f32>,
        draining: bool,
    ) -> Result<(), ResampleError> {
        let channels = self.sinc.nbr_channels();
        let samples = direct_input.unwrap_or(&self.pending);
        let input_frames = samples.len() / channels;
        let indexing = (input_frames < CLOCK_CHUNK_FRAMES).then_some(Indexing {
            partial_len: Some(input_frames),
            ..Indexing::default()
        });
        let input = InterleavedSlice::new(samples, channels, input_frames)?;
        let mut output =
            InterleavedSlice::new_mut(&mut self.scratch, channels, self.sinc.output_frames_next())?;

        let initial_ratio = self.sinc.resample_ratio();
        let (_, produced_frames) =
            self.sinc
                .process_into_buffer(&input, &mut output, indexing.as_ref())?;
        // Rubato ramps the input step (the reciprocal of the ratio) over the chunk.
        let mean_ratio = 2.0 / (initial_ratio.recip() + self.target_ratio.recip());
        self.frames_due += input_frames as f64 * mean_ratio;
        let trim_frames = self.startup_frames.min(produced_frames);
        self.startup_frames -= trim_frames;
        let available_frames = produced_frames - trim_frames;
        let emit_frames = if draining {
            available_frames.min(self.frames_due.round() as usize)
        } else {
            available_frames
        };
        out.extend_from_slice(
            &self.scratch[trim_frames * channels..(trim_frames + emit_frames) * channels],
        );
        self.frames_due -= emit_frames as f64;
        Ok(())
    }
}

#[cfg(test)]
mod clock_tests;
#[cfg(test)]
mod tests;
