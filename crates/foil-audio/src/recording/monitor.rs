use std::{
    array,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::*},
    },
};

use foil_project::session::ChannelId;

use crate::{MAX_TRACKS, device::Telemetry, render::BLOCK_FRAMES};

use super::{CaptureConsumer, CapturePipes, CaptureRead, InputRoute, audio_offset_ns};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InputMeter {
    pub track: ChannelId,
    pub peak: [f32; 2],
    pub overloads: u64,
}

#[derive(Default)]
pub(crate) struct MonitorMask([AtomicU64; 2]);

impl MonitorMask {
    pub(crate) fn load(&self) -> [u64; 2] {
        array::from_fn(|i| self.0[i].load(Acquire))
    }
    pub(crate) fn set(&self, mask: [u64; 2]) {
        for (slot, bits) in self.0.iter().zip(mask) {
            slot.store(bits, Release);
        }
    }
    pub(crate) fn disable(&self, slot: usize) {
        self.0[slot / 64].fetch_and(!(1 << (slot % 64)), AcqRel);
    }
    pub(crate) fn contains(mask: [u64; 2], slot: usize) -> bool {
        mask[slot / 64] & (1 << (slot % 64)) != 0
    }
}

#[derive(Clone, Copy)]
pub(crate) struct DenseRoute {
    pub(crate) left: usize,
    pub(crate) right: Option<usize>,
}

impl DenseRoute {
    pub(crate) fn resolve(route: InputRoute, capture: &CapturePipes) -> Option<Self> {
        Some(match route {
            InputRoute::Mono(left) => Self {
                left: capture.channel_slot(left)?,
                right: None,
            },
            InputRoute::Stereo(left, right) => Self {
                left: capture.channel_slot(left)?,
                right: Some(capture.channel_slot(right)?),
            },
        })
    }
}

pub(crate) struct MonitorBlock<'a> {
    /// When the input heard in the block's first frame was captured, on the stream origin's
    /// clock. None unless the device timed it, the block is whole and the capture timestamps
    /// did not jump.
    pub(crate) captured_ns: Option<i64>,
    samples: &'a [f32],
    routes: &'a [Option<DenseRoute>; MAX_TRACKS],
    mask: [u64; 2],
    channels: usize,
}

impl MonitorBlock<'_> {
    pub(crate) fn track(&self, slot: usize) -> Option<LiveTrack<'_>> {
        MonitorMask::contains(self.mask, slot).then_some(())?;
        let route = self.routes[slot]?;
        Some(LiveTrack {
            samples: self.samples,
            route,
            channels: self.channels,
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct LiveTrack<'a> {
    samples: &'a [f32],
    route: DenseRoute,
    channels: usize,
}

impl LiveTrack<'_> {
    pub(crate) fn input(self, frame: usize) -> ([f32; 2], bool) {
        let pos = frame * self.channels;
        let left = self.samples[pos + self.route.left];
        match self.route.right {
            Some(right) => ([left, self.samples[pos + right]], false),
            None => ([left; 2], true),
        }
    }

    pub(crate) fn mix(self, frame: usize, fader: [f32; 4]) -> [f32; 2] {
        let ([left, right], mono) = self.input(frame);
        let side = if mono { 2 } else { 0 };
        [left * fader[side], right * fader[side + 1]]
    }
}

/// Callback timestamps come from the host clock and carry scheduling jitter. A gap this long, or
/// half a callback if that is longer, is a discontinuity.
const TIMESTAMP_JITTER_NS: u64 = 2_000_000;

/// The input and output callbacks are independent; interpolate one common phase for all
/// dense channels. Do not catch up by jumping through the middle of a discontinuity.
pub(crate) struct Monitor {
    consumer: CaptureConsumer,
    telemetry: Arc<Telemetry>,
    underruns: Arc<AtomicU64>,
    mask: Arc<MonitorMask>,
    routes: [Option<DenseRoute>; MAX_TRACKS],
    channels: usize,
    rate_hz: u32,
    block: Vec<f32>,
    scratch: Vec<f32>,
    past: Vec<f32>,
    next: Vec<f32>,
    at: usize,
    end: usize,
    /// Capture time of `block`'s first frame; None if the device did not report it.
    block_ns: Option<i64>,
    /// When the next block was captured if the input has no gap.
    next_block_ns: Option<i64>,
    /// The capture timestamps jumped since the last rendered block.
    broken: bool,
    /// The `block_ns` and sample offset of `past` and `next`.
    past_at: (Option<i64>, usize),
    next_at: (Option<i64>, usize),
    expected: Option<u64>,
    phase: f64,
    ratio: f64,
    primed: bool,
}

impl Monitor {
    pub(crate) fn new(
        consumer: CaptureConsumer,
        telemetry: Arc<Telemetry>,
        underruns: Arc<AtomicU64>,
        mask: Arc<MonitorMask>,
        routes: [Option<DenseRoute>; MAX_TRACKS],
        (channels, rate_hz): (usize, u32),
    ) -> Self {
        Self {
            consumer,
            telemetry,
            underruns,
            mask,
            routes,
            channels,
            rate_hz,
            block: vec![0.; channels * BLOCK_FRAMES],
            scratch: vec![0.; channels * BLOCK_FRAMES],
            past: vec![0.; channels],
            next: vec![0.; channels],
            at: 0,
            end: 0,
            block_ns: None,
            next_block_ns: None,
            broken: false,
            past_at: (None, 0),
            next_at: (None, 0),
            expected: None,
            phase: 0.,
            ratio: 1.,
            primed: false,
        }
    }

    pub(crate) fn pause(&mut self) {
        self.at = 0;
        self.end = 0;
        self.expected = None;
        self.next_block_ns = None;
        self.broken = false;
        self.phase = 0.;
        self.primed = false;
    }

    /// Whether a callback stamped `actual_ns` follows on from one expected at `expected_ns`.
    pub(crate) fn continues(
        expected_ns: i64,
        actual_ns: i64,
        callback_frames: usize,
        rate_hz: u32,
    ) -> bool {
        let half = audio_offset_ns(callback_frames as u64 / 2, rate_hz) as u64;
        actual_ns.abs_diff(expected_ns) <= half.max(TIMESTAMP_JITTER_NS)
    }

    fn next_block(&mut self) -> bool {
        let CaptureRead::Block(block) = self.consumer.read(&mut self.block) else {
            return false;
        };
        if self
            .expected
            .is_some_and(|frame| frame != block.first_frame)
        {
            return false;
        }
        self.expected = Some(block.first_frame + block.frames as u64);
        self.block_ns = (!block.estimated).then_some(block.capture_ns);
        let period = self
            .telemetry
            .frames()
            .map_or(block.frames, |frames| frames as usize);
        self.broken |= self
            .next_block_ns
            .zip(self.block_ns)
            .is_some_and(|(expected, actual)| {
                !Self::continues(expected, actual, period, self.rate_hz)
            });
        self.next_block_ns = self
            .block_ns
            .map(|ns| ns.saturating_add(audio_offset_ns(block.frames as u64, self.rate_hz)));
        self.at = 0;
        self.end = block.frames * self.channels;
        true
    }

    fn advance(&mut self) -> bool {
        if self.at == self.end && !self.next_block() {
            return false;
        }
        std::mem::swap(&mut self.past, &mut self.next);
        self.next
            .copy_from_slice(&self.block[self.at..self.at + self.channels]);
        self.past_at = self.next_at;
        self.next_at = (self.block_ns, self.at);
        self.at += self.channels;
        true
    }

    /// Capture time of what interpolating at `phase` between `past` and `next` plays.
    fn capture_time(&self, phase: f64) -> Option<i64> {
        let time = |(block_ns, at): (Option<i64>, usize)| {
            let offset = audio_offset_ns((at / self.channels) as u64, self.rate_hz);
            Some(block_ns?.saturating_add(offset))
        };
        let (past, next) = (time(self.past_at)?, time(self.next_at)?);
        Some(past.saturating_add((next.saturating_sub(past) as f64 * phase) as i64))
    }

    pub(crate) fn render(
        &mut self,
        frames: usize,
        callback_frames: usize,
        first: bool,
    ) -> Option<MonitorBlock<'_>> {
        let mask = self.mask.load();
        if mask == [0; 2] {
            self.pause();
            return None;
        }
        if self.consumer.reprime() {
            self.pause();
        }
        if first {
            // At the callback boundary the queue must cover a full output callback
            // plus one ADC block of headroom. The interpolator needs a further sample.
            let target = self
                .telemetry
                .frames()
                .map_or(BLOCK_FRAMES, |frames| frames as usize)
                .saturating_add(callback_frames)
                .saturating_add(1)
                .min(super::MONITOR_FRAMES);
            let queued = self.consumer.queued_frames() + (self.end - self.at) / self.channels;
            if self.primed {
                let error = (queued + 1) as f64 - target as f64;
                self.ratio = (1.0 + error / (f64::from(self.rate_hz) * 2.0)).clamp(0.999, 1.001);
            } else {
                if queued < target {
                    return None;
                }
                let skip = self.consumer.discard_monitor_prefix(queued - target);
                if skip != 0 {
                    if !self.next_block() {
                        self.pause();
                        return None;
                    }
                    self.at = skip * self.channels;
                    self.consumer.note_monitor_drop(skip);
                }
                if !self.advance() || !self.advance() {
                    self.pause();
                    return None;
                }
                self.primed = true;
                self.ratio = 1.;
            }
        }
        if !self.primed {
            return None;
        }
        let mut done = 0;
        let mut captured_ns = None;
        'output: while done < frames {
            while self.phase >= 1.0 {
                if !self.advance() {
                    break 'output;
                }
                self.phase -= 1.0;
            }
            if done == 0 {
                captured_ns = self.capture_time(self.phase);
            }
            let phase = self.phase as f32;
            let out = &mut self.scratch[done * self.channels..][..self.channels];
            for ((dst, &left), &right) in out.iter_mut().zip(&self.past).zip(&self.next) {
                *dst = left + phase * (right - left);
            }
            self.phase += self.ratio;
            done += 1;
        }
        if self.consumer.reprime() {
            self.pause();
            return None;
        }
        if std::mem::take(&mut self.broken) {
            captured_ns = None;
        }
        if done < frames {
            captured_ns = None;
            self.underruns.fetch_add(1, Relaxed);
            self.scratch[done * self.channels..frames * self.channels].fill(0.);
            self.pause();
        }
        Some(MonitorBlock {
            captured_ns,
            samples: &self.scratch[..frames * self.channels],
            routes: &self.routes,
            mask,
            channels: self.channels,
        })
    }
}
