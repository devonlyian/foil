//! Linear-phase equalizer: all static bands as one FIR, run by partitioned overlap-save, and
//! the bands that move with the level behind it in a [`DynamicEqualizer`].
//!
//! The stereo input travels as `left + i·right` through one complex FFT per partition. A real
//! 2×2 filter matrix then becomes `y = a * x + b * conj(x)`, where `b` vanishes when every band
//! is stereo.
//!
//! Work is tied to the sample clock, one share every [`CONTROL_FRAMES`] frames, so the result
//! does not depend on how the audio is split into blocks: each share sums part of the older
//! partitions and, after a band changes, advances the design of the new FIR by one step. A
//! finished design is crossfaded in over one partition, together with the dynamic equalizer that
//! matches it. A dynamic equalizer that differs from the old one first runs unheard on the new
//! FIR's output for a partition, so that its filters have settled when the fade starts.

mod branches;
mod design;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use rustfft::{Fft, FftPlanner, num_complex::Complex32};

use super::{BANDS, Band, CONTROL_FRAMES, DynamicEqualizer, Dynamics};
use branches::Branches;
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

/// How far the change to a newly designed FIR has come, for the partition being played.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    None,
    /// `faded` only feeds the incoming dynamic equalizer.
    Warming,
    Fading,
}

/// The new FIR's share at a frame of the partition that fades it in.
fn fade(frame: usize) -> f32 {
    (frame + 1) as f32 / PARTITION as f32
}

/// The static bands as a linear-phase FIR. Nothing allocates after [`Self::new`].
///
/// The dynamic equalizer behind the FIR is the caller's, so that its movements can be read. It
/// has to be passed to every call and must not be changed by anything else.
pub struct LinearPhase {
    branches: Branches,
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
    /// Output spectrum of the active kernel, and of the incoming one before a fade.
    sum: Box<[Complex32]>,
    incoming: Box<[Complex32]>,
    output: Box<[Complex32]>,
    /// The new kernel's output, unless `change` is `None`.
    faded: Box<[Complex32]>,
    change: Change,
    /// Frames collected of the current partition.
    fill: usize,
    /// Older partitions already added to the sums.
    summed: usize,
}

impl LinearPhase {
    /// Allocates, designs the complete FIR for the static `bands` and sets the moving ones up
    /// in `equalizer`, which must be new.
    pub fn new(
        rate_hz: u32,
        bands: [Option<Band>; BANDS],
        dynamics: [Dynamics; BANDS],
        equalizer: &mut DynamicEqualizer,
    ) -> Self {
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
        let branches = Branches::new(rate_hz, bands, dynamics, equalizer);
        designer.start(branches.static_bands(), branches.moving());
        while !designer.is_ready() {
            designer.step(forward.as_ref(), &mut scratch);
        }
        designer.take(&mut active);

        Self {
            branches,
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
            faded: zeros(PARTITION),
            change: Change::None,
            fill: 0,
            summed: 0,
        }
    }

    pub fn latency(&self) -> usize {
        self.latency
    }

    /// The new FIR is designed while [`Self::process`] runs and then faded in. A band that
    /// starts or stops moving changes over to or from `equalizer` in that same fade.
    pub fn set_band(
        &mut self,
        index: usize,
        band: Option<Band>,
        dynamics: Dynamics,
        equalizer: &mut DynamicEqualizer,
    ) {
        if self.branches.set_band(index, band, dynamics, equalizer) {
            self.designer.invalidate();
        }
        self.retarget(equalizer);
    }

    /// Runs the FIR and then `equalizer`, whose detectors hear `detector`.
    ///
    /// # Panics
    ///
    /// If `detector` and `block` differ in length.
    pub fn process(
        &mut self,
        block: &mut [[f32; 2]],
        mut detector: &[[f32; 2]],
        equalizer: &mut DynamicEqualizer,
    ) {
        assert_eq!(block.len(), detector.len());
        let mut rest = block;
        while !rest.is_empty() {
            let frames = rest.len().min(CONTROL_FRAMES - self.fill % CONTROL_FRAMES);
            let (chunk, tail) = rest.split_at_mut(frames);
            let heard = detector.split_off(..frames).expect("lengths match");
            let split = self.branches.is_split();
            // The second branch hears the new FIR, or warms up on the old one until then.
            let mut next = [[0.0; 2]; CONTROL_FRAMES];
            let next = &mut next[..frames];
            let input = &mut self.input[PARTITION + self.fill..][..frames];
            for (frame, ((pair, input), next)) in
                chunk.iter_mut().zip(input).zip(next.iter_mut()).enumerate()
            {
                *input = Complex32::new(pair[0], pair[1]);
                let at = self.fill + frame;
                let old = self.output[at];
                let new = if self.change == Change::None {
                    old
                } else {
                    self.faded[at]
                };
                // Without a second branch both FIRs share one equalizer, so fade ahead of it.
                let out = if split || self.change != Change::Fading {
                    old
                } else {
                    old + (new - old) * fade(at)
                };
                *pair = [out.re, out.im];
                *next = [new.re, new.im];
            }
            equalizer.process_with_detector(chunk, heard);
            if split {
                self.branches.incoming().process_with_detector(next, heard);
            }
            if split && self.change == Change::Fading {
                for (frame, (pair, next)) in chunk.iter_mut().zip(next.iter()).enumerate() {
                    for (out, new) in pair.iter_mut().zip(next) {
                        *out += (new - *out) * fade(self.fill + frame);
                    }
                }
            }
            self.fill += frames;
            if self.fill.is_multiple_of(CONTROL_FRAMES) {
                self.share(equalizer);
            }
            rest = tail;
        }
    }

    /// Clears the audio history of the FIR and `equalizer`. A design in progress continues, and
    /// finishes well before input heard after the reset leaves the FIR.
    pub fn reset(&mut self, equalizer: &mut DynamicEqualizer) {
        if self.change == Change::Fading {
            self.finish_fade(equalizer);
        }
        if self.designer.take(&mut self.active) {
            self.finish_fade(equalizer);
        }
        equalizer.reset();
        self.branches.reset();
        for buffer in [
            &mut self.input,
            &mut self.spectra,
            &mut self.mirrored,
            &mut self.sum,
            &mut self.incoming,
            &mut self.output,
            &mut self.faded,
        ] {
            buffer.fill(Complex32::default());
        }
        self.head = 0;
        self.fill = 0;
        self.summed = 0;
    }

    /// The bands of the next FIR are fixed once its design starts or its fade is playing.
    fn retarget(&mut self, equalizer: &DynamicEqualizer) {
        if self.change == Change::Fading {
            return;
        }
        let next = if self.designer.is_idle() {
            self.branches.moving()
        } else {
            self.designer.moving()
        };
        self.branches.retarget(next, equalizer);
    }

    /// Leaves only the new FIR and the dynamic equalizer that matches it.
    fn finish_fade(&mut self, equalizer: &mut DynamicEqualizer) {
        self.change = Change::None;
        self.branches.commit(equalizer);
        self.retarget(equalizer);
    }

    fn share(&mut self, equalizer: &mut DynamicEqualizer) {
        // Partition 0 needs the input still being collected; spread the others evenly.
        let end = (self.partitions - 1) * (self.fill / CONTROL_FRAMES) / SHARES;
        for partition in self.summed + 1..=end {
            self.add(partition);
        }
        self.summed = end;
        if self.fill == PARTITION {
            if self.change == Change::Fading {
                self.finish_fade(equalizer);
            }
            self.finish_partition();
        }
        if self.designer.is_idle() {
            if self.designer.is_invalid() {
                self.designer
                    .start(self.branches.static_bands(), self.branches.moving());
                self.retarget(equalizer);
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
            self.faded.copy_from_slice(&self.incoming[PARTITION..]);
            if self.branches.is_split() && self.change == Change::None {
                self.change = Change::Warming;
            } else {
                self.designer.take(&mut self.active);
                self.change = Change::Fading;
            }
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
