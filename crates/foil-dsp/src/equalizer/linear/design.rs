//! Incremental design of the linear-phase FIR from the analog response.
//!
//! The response matrix is sampled at every bin of a transform as long as the FIR, turned into a
//! centered impulse, Hann windowed and cut into partition spectra. [`Designer::step`] does one
//! bounded piece of that: a group of bins or a single FFT.

use std::{f64::consts::TAU, sync::Arc};

use rustfft::{Fft, FftPlanner, num_complex::Complex32};

use super::{FFT, PARTITION};
use crate::equalizer::{BANDS, Band, Placement, analog};

/// Response bins evaluated in one step.
const BINS_PER_STEP: usize = 128;

/// Partition spectra of the filter `y = direct * x + mirrored * conj(x)`.
pub(super) struct Kernel {
    direct: Box<[Complex32]>,
    mirrored: Box<[Complex32]>,
    /// Whether `mirrored` is in use: some band does not treat both channels alike.
    matrix: bool,
}

impl Kernel {
    pub(super) fn new(partitions: usize) -> Self {
        let zeros = || vec![Complex32::default(); partitions * FFT].into_boxed_slice();
        Self {
            direct: zeros(),
            mirrored: zeros(),
            matrix: false,
        }
    }

    /// Adds one partition applied to an input spectrum and its conjugate's spectrum.
    pub(super) fn add(
        &self,
        partition: usize,
        spectrum: &[Complex32],
        conjugate: &[Complex32],
        sum: &mut [Complex32],
    ) {
        multiply_add(sum, spectrum, &self.direct[partition * FFT..][..FFT]);
        if self.matrix {
            multiply_add(sum, conjugate, &self.mirrored[partition * FFT..][..FFT]);
        }
    }
}

fn multiply_add(sum: &mut [Complex32], x: &[Complex32], h: &[Complex32]) {
    for ((sum, x), h) in sum.iter_mut().zip(x).zip(h) {
        *sum += x * h;
    }
}

#[derive(Clone, Copy)]
enum Stage {
    Idle,
    Response {
        bin: usize,
    },
    Impulse {
        mirrored: bool,
    },
    /// Counts partitions, alternating between the two filters of a matrix kernel.
    Partition {
        index: usize,
    },
    Ready,
    /// The convolver is reading the finished kernel.
    Fading,
}

pub(super) struct Designer {
    rate_hz: u32,
    taps: usize,
    inverse: Arc<dyn Fft<f32>>,
    window: Box<[f32]>,
    /// Response, then impulse, of each filter.
    direct: Box<[Complex32]>,
    mirrored: Box<[Complex32]>,
    /// The bands of the design in progress, fixed while it runs.
    bands: [Option<Band>; BANDS],
    /// The bands it leaves to the dynamic equalizer.
    moving: u32,
    kernel: Kernel,
    stage: Stage,
    invalid: bool,
}

impl Designer {
    pub(super) fn new(rate_hz: u32, taps: usize, planner: &mut FftPlanner<f32>) -> Self {
        let zeros = || vec![Complex32::default(); taps].into_boxed_slice();
        Self {
            rate_hz,
            taps,
            inverse: planner.plan_fft_inverse(taps),
            window: (0..taps)
                .map(|n| (0.5 - 0.5 * (TAU * n as f64 / taps as f64).cos()) as f32)
                .collect(),
            direct: zeros(),
            mirrored: zeros(),
            bands: [None; BANDS],
            moving: 0,
            kernel: Kernel::new(taps / PARTITION),
            stage: Stage::Idle,
            invalid: false,
        }
    }

    pub(super) fn scratch_len(&self) -> usize {
        self.inverse.get_inplace_scratch_len()
    }

    /// Marks the bands as changed since the last [`Self::start`].
    pub(super) fn invalidate(&mut self) {
        self.invalid = true;
    }

    pub(super) fn is_invalid(&self) -> bool {
        self.invalid
    }

    pub(super) fn is_idle(&self) -> bool {
        matches!(self.stage, Stage::Idle)
    }

    pub(super) fn is_ready(&self) -> bool {
        matches!(self.stage, Stage::Ready)
    }

    /// The bands left out of the design last started.
    pub(super) fn moving(&self) -> u32 {
        self.moving
    }

    pub(super) fn start(&mut self, bands: [Option<Band>; BANDS], moving: u32) {
        self.bands = bands;
        self.moving = moving;
        self.kernel.matrix = bands
            .iter()
            .flatten()
            .any(|band| band.placement != Placement::Stereo);
        self.invalid = false;
        self.stage = Stage::Response { bin: 0 };
    }

    pub(super) fn begin_fade(&mut self) {
        if self.is_ready() {
            self.stage = Stage::Fading;
        }
    }

    pub(super) fn fading(&self) -> Option<&Kernel> {
        matches!(self.stage, Stage::Fading).then_some(&self.kernel)
    }

    /// Swaps a finished kernel into `active`, if there is one.
    pub(super) fn take(&mut self, active: &mut Kernel) -> bool {
        let finished = matches!(self.stage, Stage::Ready | Stage::Fading);
        if finished {
            std::mem::swap(&mut self.kernel, active);
            self.stage = Stage::Idle;
        }
        finished
    }

    pub(super) fn step(&mut self, forward: &dyn Fft<f32>, scratch: &mut [Complex32]) {
        self.stage = match self.stage {
            Stage::Response { bin } => self.sample_response(bin),
            Stage::Impulse { mirrored } => {
                let buffer = if mirrored {
                    &mut self.mirrored
                } else {
                    &mut self.direct
                };
                self.inverse.process_with_scratch(buffer, scratch);
                if !mirrored && self.kernel.matrix {
                    Stage::Impulse { mirrored: true }
                } else {
                    Stage::Partition { index: 0 }
                }
            }
            Stage::Partition { index } => {
                let filters = if self.kernel.matrix { 2 } else { 1 };
                let partition = index / filters;
                let (impulse, spectra) = if index.is_multiple_of(filters) {
                    (&self.direct, &mut self.kernel.direct)
                } else {
                    (&self.mirrored, &mut self.kernel.mirrored)
                };
                let taps = partition * PARTITION..(partition + 1) * PARTITION;
                let spectrum = &mut spectra[partition * FFT..][..FFT];
                let (head, padding) = spectrum.split_at_mut(PARTITION);
                // The convolver's inverse transform is not normalized.
                let scale = 1.0 / FFT as f32;
                for ((out, value), window) in head
                    .iter_mut()
                    .zip(&impulse[taps.clone()])
                    .zip(&self.window[taps])
                {
                    *out = value * (window * scale);
                }
                padding.fill(Complex32::default());
                forward.process_with_scratch(spectrum, scratch);
                if index + 1 == filters * self.taps / PARTITION {
                    Stage::Ready
                } else {
                    Stage::Partition { index: index + 1 }
                }
            }
            stage @ (Stage::Idle | Stage::Ready | Stage::Fading) => stage,
        };
    }

    fn sample_response(&mut self, start: usize) -> Stage {
        let half = self.taps / 2;
        let end = (start + BINS_PER_STEP).min(half + 1);
        let hz_per_bin = f64::from(self.rate_hz) / self.taps as f64;
        for bin in start..end {
            let [ll, lr, rl, rr] = analog::matrix(&self.bands, bin as f64 * hz_per_bin);
            // The alternating sign delays the impulse to the middle of the FIR.
            let sign = if bin.is_multiple_of(2) { 1.0 } else { -1.0 };
            let scale = 0.5 * sign / self.taps as f64;
            let mirror = (self.taps - bin) % self.taps;
            let direct = Complex32::new(((ll + rr) * scale) as f32, ((rl - lr) * scale) as f32);
            self.direct[bin] = direct;
            self.direct[mirror] = direct;
            if self.kernel.matrix {
                let mirrored =
                    Complex32::new(((ll - rr) * scale) as f32, ((rl + lr) * scale) as f32);
                self.mirrored[bin] = mirrored;
                self.mirrored[mirror] = mirrored;
            }
        }
        if end > half {
            Stage::Impulse { mirrored: false }
        } else {
            Stage::Response { bin: end }
        }
    }
}
