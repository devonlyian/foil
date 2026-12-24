//! Single-writer audio taps. A slow display may lose old frames but never holds up playback.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*, fence};

const CAPACITY: usize = 16_384;

struct Tap {
    frames: Box<[AtomicU64]>,
    reserved: AtomicU64,
    start: AtomicU64,
    published: AtomicU64,
}

impl Default for Tap {
    fn default() -> Self {
        Self {
            frames: (0..CAPACITY).map(|_| AtomicU64::new(0)).collect(),
            reserved: AtomicU64::new(0),
            start: AtomicU64::new(0),
            published: AtomicU64::new(0),
        }
    }
}

impl Tap {
    fn write(&self, block: &[[f32; 2]]) {
        let start = self.published.load(Relaxed);
        let end = start + block.len() as u64;
        // Announce overwrites before touching the ring, even if a reader finishes
        // copying before this block is published. Each stereo pair is indivisible.
        self.reserved.store(end, Relaxed);
        fence(Release);
        for (offset, &[left, right]) in block.iter().enumerate() {
            let bits = u64::from(left.to_bits()) | (u64::from(right.to_bits()) << 32);
            self.frames[(start as usize + offset) % CAPACITY].store(bits, Relaxed);
        }
        self.published.store(end, Release);
    }

    fn read(&self, dest: &mut [[f32; 2]]) -> usize {
        let end = self.published.load(Acquire);
        let available = end.saturating_sub(self.start.load(Relaxed));
        let len = dest.len().min(CAPACITY).min(available as usize);
        let start = end - len as u64;
        for (offset, pair) in dest[..len].iter_mut().enumerate() {
            let bits = self.frames[(start as usize + offset) % CAPACITY].load(Relaxed);
            *pair = [
                f32::from_bits(bits as u32),
                f32::from_bits((bits >> 32) as u32),
            ];
        }
        fence(Acquire);
        let oldest = self.reserved.load(Relaxed).saturating_sub(CAPACITY as u64);
        let lost = oldest.saturating_sub(start).min(len as u64) as usize;
        if lost != 0 {
            dest.copy_within(lost..len, 0);
        }
        len - lost
    }
}

#[derive(Default)]
pub struct EffectMonitor {
    enabled: AtomicBool,
    listening: AtomicBool,
    reduction: AtomicU32,
    input_peak: AtomicU32,
    output_peak: AtomicU32,
    bands: [AtomicU32; foil_dsp::equalizer::BANDS],
    input: Tap,
    output: Tap,
}

impl EffectMonitor {
    pub fn enabled(&self) -> bool {
        self.enabled.load(Relaxed)
    }

    pub(crate) fn set_enabled(&self, enabled: bool) {
        if enabled && !self.enabled() {
            self.restart();
        }
        self.enabled.store(enabled, Release);
        if !enabled {
            self.set_listening(false);
        }
    }

    /// Whether the effect plays what its detector hears instead of its output.
    pub fn listening(&self) -> bool {
        self.listening.load(Relaxed)
    }

    /// Only an effect with a detector listens, and only while the monitor is on: turning the
    /// monitor off ends it. Exports never read a monitor.
    pub fn set_listening(&self, listening: bool) {
        self.listening.store(listening, Relaxed);
    }

    pub(crate) fn restart(&self) {
        self.reduction.store(0, Relaxed);
        self.input_peak.store(0, Relaxed);
        self.output_peak.store(0, Relaxed);
        self.record_bands(&[0.; foil_dsp::equalizer::BANDS]);
        for tap in [&self.input, &self.output] {
            tap.start.store(tap.published.load(Relaxed), Relaxed);
        }
    }

    pub(crate) fn record_bands(&self, movements: &[f32; foil_dsp::equalizer::BANDS]) {
        for (cell, db) in self.bands.iter().zip(movements) {
            cell.store(db.to_bits(), Relaxed);
        }
    }

    /// Current signed change from each band's static gain, in dB.
    pub fn band_movements(&self) -> [f32; foil_dsp::equalizer::BANDS] {
        self.bands
            .each_ref()
            .map(|cell| f32::from_bits(cell.load(Relaxed)))
    }

    pub(crate) fn record_input(&self, peak: f32) {
        self.input_peak.fetch_max(peak.to_bits(), Relaxed);
    }

    pub(crate) fn record_reduction(&self, db: f32) {
        // Nonnegative IEEE-754 bit patterns sort in the same order as their values.
        self.reduction.fetch_max(db.abs().to_bits(), Relaxed);
    }

    /// For an effect whose reduction is shown as it is now: replaces what has not been read.
    pub(crate) fn set_reduction(&self, db: f32) {
        self.reduction.store(db.to_bits(), Relaxed);
    }

    /// Maximum gain reduction since the last read, as a positive dB value.
    pub fn take_reduction_db(&self) -> f32 {
        f32::from_bits(self.reduction.swap(0, Relaxed))
    }

    pub(crate) fn record_output(&self, peak: f32) {
        self.output_peak.fetch_max(peak.to_bits(), Relaxed);
    }

    /// Maximum linear output true peak since the last read.
    pub fn take_output_peak(&self) -> f32 {
        f32::from_bits(self.output_peak.swap(0, Relaxed))
    }

    /// Maximum linear input amplitude (true peak for the limiter) since the last read. For an
    /// effect that reports what its detector hears, 0 means that nothing has played since, and
    /// silence is a little more.
    pub fn take_input_peak(&self) -> f32 {
        f32::from_bits(self.input_peak.swap(0, Relaxed))
    }

    pub(crate) fn write_input(&self, block: &[[f32; 2]]) {
        if self.enabled() {
            self.input.write(block);
        }
    }

    pub(crate) fn write_output(&self, block: &[[f32; 2]]) {
        if self.enabled() {
            self.output.write(block);
        }
    }

    /// Copies the latest input in time order and returns the number of valid frames.
    pub fn input(&self, dest: &mut [[f32; 2]]) -> usize {
        self.input.read(dest)
    }

    /// Copies the latest output in time order and returns the number of valid frames.
    pub fn output(&self, dest: &mut [[f32; 2]]) -> usize {
        self.output.read(dest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resumed_display_excludes_the_old_playhead() {
        let monitor = EffectMonitor::default();
        monitor.set_enabled(true);
        monitor.write_input(&[[1., 1.]; 32]);
        monitor.restart();
        monitor.write_input(&[[0., 0.]; 4]);
        let mut input = [[1.; 2]; 32];
        assert_eq!(monitor.input(&mut input), 4);
        assert_eq!(input[..4], [[0.; 2]; 4]);
    }

    #[test]
    fn wrapped_tap_discards_only_the_frames_already_reserved_for_overwrite() {
        let tap = Tap::default();
        let samples: Vec<_> = (0..CAPACITY + 7).map(|i| [i as f32, -(i as f32)]).collect();
        tap.write(&samples[..7]);
        let mut result = vec![[0.; 2]; CAPACITY];
        assert_eq!(tap.read(&mut result), 7);
        assert_eq!(result[..7], samples[..7]);
        tap.write(&samples[7..]);
        tap.reserved.store((samples.len() + 3) as u64, Relaxed);
        let count = tap.read(&mut result);
        assert_eq!(&result[..count], &samples[10..]);
        assert_eq!(tap.read(&mut result[..4]), 4);
        assert_eq!(result[..4], samples[samples.len() - 4..]);
    }
}
