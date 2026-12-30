//! Note attacks in a stream, from the rise of its log power spectrum.

use std::collections::VecDeque;

use super::{BeatError, MAX_BEATS};
use crate::spectrum::PowerSpectrum;

pub(super) const HOPS_PER_SECOND: u32 = 200;

const WINDOW_SECONDS: f64 = 0.040;
const LOW_HZ: f64 = 40.0;
const BASS_HZ: f64 = 160.0;
const HIGH_HZ: f64 = 10_000.0;
const COMPRESSION: f32 = 1_000.0;
/// Hops on each side whose median and deviation a peak has to exceed: 150 ms.
const NEIGHBORHOOD: usize = 30;
const DEVIATIONS: f32 = 1.5;
/// Of two peaks closer than this, 60 ms, the stronger remains.
const SPACING: usize = 12;
/// Peaks below this share of the strongest one are numeric ripple of a held sound.
const RELATIVE_FLOOR: f32 = 0.02;
const ABSOLUTE_FLOOR: f32 = 1e-3;
/// Mean square of -60 dBFS.
const SILENCE: f64 = 1e-6;
/// Samples beyond this would overflow the power spectrum.
const MAX_SAMPLE: f32 = 1e6;
/// As long as [`MAX_BEATS`] peaks at the closest spacing, a little over an hour.
const MAX_HOPS: u64 = (MAX_BEATS * SPACING) as u64;

/// What one hop added.
#[derive(Debug, Clone, Copy)]
pub(super) struct Hop {
    /// Rise of the spectrum from 40 Hz to 10 kHz.
    pub flux: f32,
    /// The same from 40 to 160 Hz.
    pub low: f32,
    /// Frame of the steepest rise of 1 ms energy in the window.
    attack: u64,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Onset {
    pub hop: usize,
    pub frame: u64,
    pub strength: f32,
    pub low: f32,
}

pub(super) struct Onsets {
    spectrum: PowerSpectrum,
    /// The latest window of frames at the end; compacted when twice as long.
    frames: Vec<[f32; 2]>,
    /// First bin of the analyzed band and the last bin of the bass.
    first_bin: usize,
    bass_bin: usize,
    previous: Box<[f32]>,
    pub(super) hop_frames: u32,
    block_frames: u32,
    /// Energy of the latest whole 1 ms blocks.
    blocks: VecDeque<f64>,
    block: f64,
    hop_energy: f64,
    loudest_hop: f64,
    total: u64,
    hops: Vec<Hop>,
}

impl Onsets {
    pub(super) fn new(rate_hz: u32) -> Self {
        let len = ((f64::from(rate_hz) * WINDOW_SECONDS).ceil() as usize).next_power_of_two();
        let spectrum = PowerSpectrum::with_len(len);
        let bin_hz = f64::from(rate_hz) / len as f64;
        let first_bin = (LOW_HZ / bin_hz).ceil() as usize;
        let last_bin = ((HIGH_HZ.min(f64::from(rate_hz) / 2.0) / bin_hz) as usize).min(len / 2);
        let block_frames = rate_hz / 1_000;
        Self {
            spectrum,
            frames: Vec::with_capacity(len * 2),
            first_bin,
            bass_bin: (BASS_HZ / bin_hz) as usize,
            previous: vec![0.0; last_bin + 1 - first_bin].into_boxed_slice(),
            hop_frames: (rate_hz + HOPS_PER_SECOND / 2) / HOPS_PER_SECOND,
            block_frames,
            blocks: VecDeque::with_capacity(len / block_frames as usize + 2),
            block: 0.0,
            hop_energy: 0.0,
            loudest_hop: 0.0,
            total: 0,
            hops: Vec::new(),
        }
    }

    pub(super) fn push(&mut self, input: &[[f32; 2]]) -> Result<(), BeatError> {
        if input.iter().flatten().any(|sample| !sample.is_finite()) {
            return Err(BeatError::NonFinite);
        }
        if input
            .iter()
            .flatten()
            .any(|sample| sample.abs() > MAX_SAMPLE)
        {
            return Err(BeatError::InvalidInput);
        }
        if self.total + input.len() as u64 > MAX_HOPS * u64::from(self.hop_frames) {
            return Err(BeatError::Limit);
        }
        let window = self.spectrum.window_frames();
        for &[left, right] in input {
            if self.frames.len() == window * 2 {
                self.frames.copy_within(window.., 0);
                self.frames.truncate(window);
            }
            self.frames.push([left, right]);
            // Squares are summed per channel, so opposite channels do not cancel.
            let energy = (f64::from(left).powi(2) + f64::from(right).powi(2)) / 2.0;
            self.block += energy;
            self.hop_energy += energy;
            self.total += 1;
            if self.total.is_multiple_of(u64::from(self.block_frames)) {
                if self.blocks.len() == window / self.block_frames as usize + 2 {
                    self.blocks.pop_front();
                }
                self.blocks.push_back(self.block);
                self.block = 0.0;
            }
            if self.total.is_multiple_of(u64::from(self.hop_frames)) {
                self.hop();
            }
        }
        Ok(())
    }

    fn hop(&mut self) {
        let loudness = self.hop_energy / f64::from(self.hop_frames);
        self.loudest_hop = self.loudest_hop.max(loudness);
        self.hop_energy = 0.0;

        let attack = self.attack();
        let power = self.spectrum.measure(&self.frames);
        let (mut flux, mut low) = (0.0, 0.0);
        for (bin, (&power, previous)) in
            (self.first_bin..).zip(power[self.first_bin..].iter().zip(&mut self.previous))
        {
            let level = (power * COMPRESSION).ln_1p();
            let rise = (level - *previous).max(0.0);
            *previous = level;
            flux += rise;
            if bin <= self.bass_bin {
                low += rise;
            }
        }
        self.hops.push(Hop { flux, low, attack });
    }

    fn attack(&self) -> u64 {
        let block_frames = u64::from(self.block_frames);
        let whole = self.total / block_frames;
        let first = whole - self.blocks.len() as u64;
        let start = self
            .total
            .saturating_sub(self.spectrum.window_frames() as u64);
        // Before the stream there is silence.
        let mut before = if first == 0 { Some(0.0) } else { None };
        let mut steepest = (start, 0.0);
        for (index, &energy) in (first..).zip(&self.blocks) {
            if let Some(before) = before
                && index * block_frames >= start
                && energy - before > steepest.1
            {
                steepest = (index * block_frames, energy - before);
            }
            before = Some(energy);
        }
        steepest.0
    }

    /// As if the longest input had been pushed.
    #[cfg(test)]
    pub(super) fn fill(&mut self) {
        self.total = MAX_HOPS * u64::from(self.hop_frames);
    }

    /// The hops and the onsets among them.
    pub(super) fn finish(self) -> Result<(Vec<Hop>, Vec<Onset>), BeatError> {
        if self.loudest_hop < SILENCE {
            return Err(BeatError::Unmeasurable);
        }
        let onsets = pick(&self.hops);
        Ok((self.hops, onsets))
    }
}

fn pick(hops: &[Hop]) -> Vec<Onset> {
    let strongest = hops.iter().map(|hop| hop.flux).fold(0.0, f32::max);
    let floor = (strongest * RELATIVE_FLOOR).max(ABSOLUTE_FLOOR);
    let mut onsets: Vec<Onset> = Vec::new();
    let mut around = [0.0; NEIGHBORHOOD * 2 + 1];
    for (index, hop) in hops.iter().enumerate() {
        let below = index.checked_sub(1).map_or(0.0, |before| hops[before].flux);
        let above = hops.get(index + 1).map_or(0.0, |after| after.flux);
        if !(hop.flux >= floor && hop.flux > below && hop.flux >= above) {
            continue;
        }
        let start = index.saturating_sub(NEIGHBORHOOD);
        let end = (index + NEIGHBORHOOD + 1).min(hops.len());
        let around = &mut around[..end - start];
        for (value, hop) in around.iter_mut().zip(&hops[start..end]) {
            *value = hop.flux;
        }
        let median = median(around);
        for value in around.iter_mut() {
            *value = (*value - median).abs();
        }
        if hop.flux <= median + DEVIATIONS * self::median(around) {
            continue;
        }
        // The bass rises over more hops than the whole band.
        let low = hops[index.saturating_sub(4)..(index + 9).min(hops.len())]
            .iter()
            .map(|hop| hop.low)
            .fold(0.0, f32::max);
        let onset = Onset {
            hop: index,
            frame: hop.attack,
            strength: hop.flux,
            low,
        };
        match onsets.last_mut() {
            // Frames stay strictly increasing: two peaks may see the same attack.
            Some(last) if index - last.hop < SPACING || onset.frame <= last.frame => {
                if onset.strength > last.strength && onset.frame >= last.frame {
                    *last = onset;
                }
            }
            _ => onsets.push(onset),
        }
    }
    onsets
}

fn median(values: &mut [f32]) -> f32 {
    let middle = values.len() / 2;
    *values.select_nth_unstable_by(middle, f32::total_cmp).1
}
