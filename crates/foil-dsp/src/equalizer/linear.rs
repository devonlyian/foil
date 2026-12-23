//! Linear-phase equalizer: all static bands as one FIR, run by partitioned overlap-save.
//!
//! The stereo input travels as `left + i·right` through one complex FFT per partition. A real
//! 2×2 filter matrix then becomes `y = a * x + b * conj(x)`, where `b` vanishes when every band
//! is stereo.
//!
//! Work is tied to the sample clock, one share every [`CONTROL_FRAMES`] frames, so the result
//! does not depend on how the audio is split into blocks: each share sums part of the older
//! partitions and, after a band changes, advances the design of the new FIR by one step. A
//! finished design is crossfaded in over one partition.

mod design;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use rustfft::{Fft, FftPlanner, num_complex::Complex32};

use super::{BANDS, Band, CONTROL_FRAMES};
use design::{Designer, Kernel};

/// Frames in one partition, which is also the buffering delay.
const PARTITION: usize = 512;
const FFT: usize = 2 * PARTITION;
/// Work shares in one partition.
const SHARES: usize = PARTITION / CONTROL_FRAMES;

fn taps(rate_hz: u32) -> usize {
    match rate_hz {
        176_400.. => 65_536,
        88_200.. => 32_768,
        _ => 16_384,
    }
}

/// Delay of [`LinearPhase`] in frames.
pub fn linear_latency(rate_hz: u32) -> usize {
    taps(rate_hz) / 2 + PARTITION
}

/// The static bands as a linear-phase FIR. Nothing allocates after [`Self::new`].
pub struct LinearPhase {
    bands: [Option<Band>; BANDS],
    latency: usize,
    partitions: usize,
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
    scratch: Box<[Complex32]>,
    active: Kernel,
    designer: Designer,
    /// The previous partition followed by the one being collected.
    input: Box<[Complex32]>,
    /// Ring of input spectra, one per partition.
    spectra: Box<[Complex32]>,
    /// The spectrum of the conjugated input, in step with `spectra`.
    mirrored: Box<[Complex32]>,
    /// Ring slot of the partition being collected.
    head: usize,
    /// Output spectrum of the active kernel, and of the incoming one while fading.
    sum: Box<[Complex32]>,
    incoming: Box<[Complex32]>,
    output: Box<[Complex32]>,
    /// Frames collected of the current partition.
    fill: usize,
    /// Older partitions already added to the sums.
    summed: usize,
}

impl LinearPhase {
    /// Allocates and designs the complete FIR for `bands`.
    pub fn new(rate_hz: u32, bands: [Option<Band>; BANDS]) -> Self {
        let taps = taps(rate_hz);
        let partitions = taps / PARTITION;
        let mut planner = FftPlanner::new();
        let forward = planner.plan_fft_forward(FFT);
        let inverse = planner.plan_fft_inverse(FFT);
        let mut designer = Designer::new(rate_hz, taps, &mut planner);
        let scratch_len = forward
            .get_inplace_scratch_len()
            .max(inverse.get_inplace_scratch_len())
            .max(designer.scratch_len());
        let mut scratch = vec![Complex32::default(); scratch_len].into_boxed_slice();
        let zeros = |len| vec![Complex32::default(); len].into_boxed_slice();

        let mut active = Kernel::new(partitions);
        designer.start(bands);
        while !designer.is_ready() {
            designer.step(forward.as_ref(), &mut scratch);
        }
        designer.take(&mut active);

        Self {
            bands,
            latency: linear_latency(rate_hz),
            partitions,
            forward,
            inverse,
            scratch,
            active,
            designer,
            input: zeros(FFT),
            spectra: zeros(partitions * FFT),
            mirrored: zeros(partitions * FFT),
            head: 0,
            sum: zeros(FFT),
            incoming: zeros(FFT),
            output: zeros(PARTITION),
            fill: 0,
            summed: 0,
        }
    }

    pub fn latency(&self) -> usize {
        self.latency
    }

    /// The new FIR is designed while [`Self::process`] runs and then faded in.
    pub fn set_band(&mut self, index: usize, band: Option<Band>) {
        if self.bands[index] != band {
            self.bands[index] = band;
            self.designer.invalidate();
        }
    }

    pub fn process(&mut self, block: &mut [[f32; 2]]) {
        let mut rest = block;
        while !rest.is_empty() {
            let frames = rest.len().min(CONTROL_FRAMES - self.fill % CONTROL_FRAMES);
            let (chunk, tail) = rest.split_at_mut(frames);
            let input = &mut self.input[PARTITION + self.fill..][..frames];
            let output = &self.output[self.fill..][..frames];
            for ((pair, input), output) in chunk.iter_mut().zip(input).zip(output) {
                *input = Complex32::new(pair[0], pair[1]);
                *pair = [output.re, output.im];
            }
            self.fill += frames;
            if self.fill.is_multiple_of(CONTROL_FRAMES) {
                self.share();
            }
            rest = tail;
        }
    }

    /// Clears the audio history. A design in progress continues, and finishes well before
    /// input heard after the reset leaves the FIR.
    pub fn reset(&mut self) {
        self.designer.take(&mut self.active);
        for buffer in [
            &mut self.input,
            &mut self.spectra,
            &mut self.mirrored,
            &mut self.sum,
            &mut self.incoming,
            &mut self.output,
        ] {
            buffer.fill(Complex32::default());
        }
        self.head = 0;
        self.fill = 0;
        self.summed = 0;
    }

    fn share(&mut self) {
        // Partition 0 needs the input still being collected; spread the others evenly.
        let end = (self.partitions - 1) * (self.fill / CONTROL_FRAMES) / SHARES;
        for partition in self.summed + 1..=end {
            self.add(partition);
        }
        self.summed = end;
        if self.fill == PARTITION {
            self.finish_partition();
        }
        if self.designer.is_idle() {
            if self.designer.is_invalid() {
                self.designer.start(self.bands);
            }
        } else {
            self.designer.step(self.forward.as_ref(), &mut self.scratch);
        }
    }

    /// Adds one partition's product to the output spectra.
    fn add(&mut self, partition: usize) {
        let slot = (self.head + self.partitions - partition) % self.partitions;
        let spectrum = &self.spectra[slot * FFT..][..FFT];
        let mirrored = &self.mirrored[slot * FFT..][..FFT];
        self.active
            .add(partition, spectrum, mirrored, &mut self.sum);
        if let Some(kernel) = self.designer.fading() {
            kernel.add(partition, spectrum, mirrored, &mut self.incoming);
        }
    }

    fn finish_partition(&mut self) {
        let start = self.head * FFT;
        let spectrum = &mut self.spectra[start..][..FFT];
        spectrum.copy_from_slice(&self.input);
        self.forward
            .process_with_scratch(spectrum, &mut self.scratch);
        let mirrored = &mut self.mirrored[start..][..FFT];
        for (bin, value) in mirrored.iter_mut().enumerate() {
            *value = spectrum[(FFT - bin) % FFT].conj();
        }
        self.add(0);

        self.inverse
            .process_with_scratch(&mut self.sum, &mut self.scratch);
        self.output.copy_from_slice(&self.sum[PARTITION..]);
        if self.designer.fading().is_some() {
            self.inverse
                .process_with_scratch(&mut self.incoming, &mut self.scratch);
            let incoming = &self.incoming[PARTITION..];
            for (frame, (output, new)) in self.output.iter_mut().zip(incoming).enumerate() {
                let mix = (frame + 1) as f32 / PARTITION as f32;
                *output += (new - *output) * mix;
            }
            self.designer.take(&mut self.active);
        }
        // A design finished by now is summed through the whole next partition.
        self.designer.begin_fade();

        self.input.copy_within(PARTITION.., 0);
        self.sum.fill(Complex32::default());
        self.incoming.fill(Complex32::default());
        self.head = (self.head + 1) % self.partitions;
        self.fill = 0;
        self.summed = 0;
    }
}
