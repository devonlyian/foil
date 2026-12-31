use crate::live::LiveHealth;
use std::{
    sync::atomic::{
        AtomicU32, AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    },
    time::Duration,
};

/// One callback writer, one control-thread reader. Time includes preemption and host scheduling
/// on the output thread. It is deadline usage, not process-wide CPU utilization.
#[derive(Default)]
pub(super) struct Load {
    frames: AtomicU64,
    recent: AtomicU32,
    peak: AtomicU32,
    overruns: AtomicU64,
    mismatches: AtomicU64,
}

#[derive(Default)]
pub(super) struct Average {
    frames: u64,
    nanos: u64,
}

impl Load {
    pub(super) fn record(
        &self,
        average: &mut Average,
        frames: usize,
        expected: usize,
        rate: u32,
        elapsed: Duration,
    ) {
        if frames == 0 {
            return;
        }
        if frames != expected {
            self.mismatches.fetch_add(1, Relaxed);
        }
        let frames = frames as u64;
        let nanos = elapsed.as_nanos().min(u128::from(u64::MAX)) as u64;
        let work = nanos.saturating_mul(u64::from(rate));
        if work > frames * 1_000_000_000 {
            self.overruns.fetch_add(1, Relaxed);
        }
        // Nonnegative IEEE floats have the same order as their bit patterns.
        let percent = (work as f64 / (frames as f64 * 10_000_000.)) as f32;
        self.peak.fetch_max(percent.to_bits(), Relaxed);
        average.nanos = average.nanos.saturating_add(nanos);
        average.frames += frames;
        if average.frames >= u64::from(rate) / 4 {
            let percent = (average.nanos as f64 * f64::from(rate)
                / (average.frames as f64 * 10_000_000.)) as f32;
            self.recent.store(percent.to_bits(), Relaxed);
            *average = Average::default();
        }
        self.frames.fetch_add(frames, Release);
    }

    pub(super) fn read(&self, rate: u32, health: &mut LiveHealth) -> f32 {
        health.rendered_frames = self.frames.load(Acquire);
        health.load_percent = (health.rendered_frames >= u64::from(rate) / 4)
            .then(|| f32::from_bits(self.recent.load(Relaxed)));
        health.overruns = self.overruns.load(Relaxed);
        health.block_mismatches = self.mismatches.load(Relaxed);
        let peak = f32::from_bits(self.peak.swap(0, Relaxed));
        health.peak_percent = health.peak_percent.max(peak);
        peak
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_load_weights_by_audio_time_and_counts_deadline_failures_separately() {
        let load = Load::default();
        let mut average = Average::default();
        let mut status = LiveHealth::default();
        for _ in 0..62 {
            load.record(&mut average, 192, 192, 48000, Duration::from_millis(2));
        }
        assert_eq!(load.read(48000, &mut status), 50.);
        assert!(status.load_percent.is_none());
        load.record(&mut average, 96, 192, 48000, Duration::from_millis(3));
        assert_eq!(load.read(48000, &mut status), 150.);
        assert_eq!(status.load_percent, Some(50.8));
        assert_eq!((status.overruns, status.block_mismatches), (1, 1));
        load.record(&mut average, 192, 192, 48000, Duration::from_millis(4));
        assert_eq!(load.read(48000, &mut status), 100.);
        assert_eq!(status.overruns, 1);
        assert_eq!(status.peak_percent, 150.);
    }
}
