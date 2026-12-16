use std::{
    array,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*},
    },
    time::Duration,
};

use rtrb::{Consumer, Producer, PushError};

use crate::{
    MAX_TRACKS, MasterMix, MixSlot, MixState, TrackMix,
    streaming::{PAGE_COUNT, PAGE_FRAMES, Page, is_prereading},
};

const BLOCK_FRAMES: usize = 256;
const METER_SLOTS: usize = MAX_TRACKS + 1;

#[repr(u64)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Gate {
    Stopped,
    Waiting,
    Running,
    Starved,
    Ended,
    Fault,
}

impl Gate {
    fn unpack(word: u64) -> Self {
        match word & 7 {
            1 => Self::Waiting,
            2 => Self::Running,
            3 => Self::Starved,
            4 => Self::Ended,
            5 => Self::Fault,
            _ => Self::Stopped,
        }
    }
}

#[derive(Default)]
pub(crate) struct Signals {
    gate: AtomicU64,
    pub(crate) committing_epoch: AtomicU64,
    pub panic: AtomicBool,
    pub shutdown: AtomicBool,
    pub dropouts: AtomicU64,
    pub non_finite: AtomicU64,
    pub meter_serial: AtomicU64,
    position_seq: AtomicU64,
    position_epoch: AtomicU64,
    position_frame: AtomicU64,
    position_rate_hz: AtomicU32,
}

impl Signals {
    fn word(epoch: u64, gate: Gate) -> u64 {
        (epoch << 3) | gate as u64
    }

    pub fn state(&self) -> (u64, Gate) {
        let word = self.gate.load(Acquire);
        (word >> 3, Gate::unpack(word))
    }

    pub(crate) fn committing_state(&self) -> (u64, Gate) {
        let word = self.gate.load(SeqCst);
        (word >> 3, Gate::unpack(word))
    }

    pub fn request(&self, epoch: u64, mode: Gate) {
        self.gate.store(Self::word(epoch, mode), Release);
    }

    pub fn transition(&self, epoch: u64, from: Gate, to: Gate) -> bool {
        self.gate
            .compare_exchange(
                Self::word(epoch, from),
                Self::word(epoch, to),
                AcqRel,
                Acquire,
            )
            .is_ok()
    }

    pub fn close(&self) -> (u64, Gate) {
        let word = self.gate.fetch_and(!7, SeqCst);
        (word >> 3, Gate::unpack(word))
    }

    pub fn fault(&self, epoch: u64) -> bool {
        // A concurrent renderer can mark starvation or EOF between the individual attempts.
        let (current, mut mode) = self.state();
        if current != epoch {
            return false;
        }
        while is_prereading(mode) {
            match self.gate.compare_exchange(
                Self::word(epoch, mode),
                Self::word(epoch, Gate::Fault),
                AcqRel,
                Acquire,
            ) {
                Ok(_) => return true,
                Err(word) if word >> 3 == epoch => mode = Gate::unpack(word),
                Err(_) => break,
            }
        }
        false
    }

    pub fn can_read(&self, epoch: u64) -> bool {
        if self.panic.load(Acquire) || self.shutdown.load(Acquire) {
            return false;
        }
        let (current, mode) = self.state();
        current == epoch && is_prereading(mode)
    }

    pub fn open(&self, epoch: u64) {
        if !self.panic.load(Acquire)
            && !self.shutdown.load(Acquire)
            && !self.transition(epoch, Gate::Waiting, Gate::Running)
        {
            self.transition(epoch, Gate::Starved, Gate::Running);
        }
    }

    pub(crate) fn set_position(&self, epoch: u64, frame: u64, rate_hz: u32) {
        self.position_seq.fetch_add(1, SeqCst);
        self.position_epoch.store(epoch, SeqCst);
        self.position_frame.store(frame, SeqCst);
        self.position_rate_hz.store(rate_hz, SeqCst);
        self.position_seq.fetch_add(1, SeqCst);
    }

    pub fn position(&self, epoch: u64) -> Option<(u64, u32)> {
        let before = self.position_seq.load(SeqCst);
        let seen = self.position_epoch.load(SeqCst);
        let frame = self.position_frame.load(SeqCst);
        let rate_hz = self.position_rate_hz.load(SeqCst);
        (seen == epoch
            && rate_hz != 0
            && before & 1 == 0
            && self.position_seq.load(SeqCst) == before)
            .then_some((frame, rate_hz))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MeterReading {
    pub peak: [f32; 2],
    /// Serial of the last over-range sample incorporated into this reading, or zero.
    pub overload_serial: u64,
}

impl MeterReading {
    fn sample(&mut self, value: [f32; 2], serial: u64) {
        for (peak, sample) in self.peak.iter_mut().zip(value) {
            if sample.is_finite() {
                let magnitude = sample.abs();
                *peak = peak.max(magnitude);
                if magnitude > 1.0 {
                    self.overload_serial = serial;
                }
            }
        }
    }

    fn merge(&mut self, other: Self) {
        self.peak[0] = self.peak[0].max(other.peak[0]);
        self.peak[1] = self.peak[1].max(other.peak[1]);
        self.overload_serial = self.overload_serial.max(other.overload_serial);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeterFrame {
    pub epoch: u64,
    pub serial: u64,
    /// Entries in project track order; use `tracks()` to exclude the unused capacity and Master.
    pub(crate) readings: [MeterReading; METER_SLOTS],
    pub(crate) track_count: usize,
}

impl Default for MeterFrame {
    fn default() -> Self {
        Self {
            epoch: 0,
            serial: 0,
            readings: [MeterReading::default(); METER_SLOTS],
            track_count: 0,
        }
    }
}

impl MeterFrame {
    pub fn tracks(&self) -> &[MeterReading] {
        &self.readings[..self.track_count]
    }

    pub fn master(&self) -> MeterReading {
        self.readings[self.track_count]
    }

    pub(crate) fn merge(&mut self, other: Self) {
        if self.epoch == other.epoch && self.track_count == other.track_count {
            for (a, b) in self
                .readings
                .iter_mut()
                .zip(other.readings)
                .take(self.track_count + 1)
            {
                a.merge(b);
            }
            self.serial = self.serial.max(other.serial);
        } else {
            *self = other;
        }
    }
}

pub fn peak_db(peak: f32) -> f32 {
    if peak.is_finite() && peak > 0.0 {
        20.0 * peak.log10()
    } else {
        f32::NEG_INFINITY
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeterSide {
    pub level_db: f32,
    pub hold_db: f32,
    hold_for: Duration,
}

impl Default for MeterSide {
    fn default() -> Self {
        Self {
            level_db: f32::NEG_INFINITY,
            hold_db: f32::NEG_INFINITY,
            hold_for: Duration::ZERO,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MeterBallistics {
    pub sides: [MeterSide; 2],
    pub clipped: bool,
    reset_serial: u64,
}

impl MeterBallistics {
    pub fn advance(&mut self, reading: Option<MeterReading>, elapsed: Duration) {
        let reading = reading.unwrap_or_default();
        self.clipped |= reading.overload_serial > self.reset_serial;
        for (side, peak) in self.sides.iter_mut().zip(reading.peak) {
            let db = peak_db(peak);
            side.level_db = (side.level_db - 24.0 * elapsed.as_secs_f32()).max(db);
            let decay = elapsed.saturating_sub(side.hold_for);
            side.hold_for = side.hold_for.saturating_sub(elapsed);
            side.hold_db -= 24.0 * decay.as_secs_f32();
            if peak > 0.0 && db >= side.hold_db {
                side.hold_db = db;
                side.hold_for = Duration::from_secs(1);
            }
        }
    }

    pub fn reset_clip(&mut self, serial: u64) {
        self.clipped = false;
        self.reset_serial = self.reset_serial.max(serial);
    }

    pub fn number_db(&self) -> f32 {
        self.sides[0].hold_db.max(self.sides[1].hold_db)
    }
}

type TrackCoeffs = [f32; 4];

fn gain(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

fn blend(pan_percent: f32) -> [f32; 2] {
    let pan = pan_percent / 100.0;
    [1.0 - pan.max(0.0), 1.0 + pan.min(0.0)]
}

fn track_coeffs(track: TrackMix) -> TrackCoeffs {
    if !track.audible {
        return [0.0; 4];
    }
    let db_gain = gain(track.gain_db);
    let [l, r] = blend(track.pan_percent);
    let [mono_l, mono_r] = match track.pan_percent {
        -100.0 => [1.0, 0.0],
        100.0 => [0.0, 1.0],
        pan => {
            let (right, left) = ((pan / 100.0 + 1.0) * std::f32::consts::FRAC_PI_4).sin_cos();
            [left, right]
        }
    };
    [l * db_gain, r * db_gain, mono_l * db_gain, mono_r * db_gain]
}

fn master_coeffs(master: MasterMix) -> [f32; 2] {
    if master.mute {
        [0.0; 2]
    } else {
        blend(master.balance_percent).map(|part| part * gain(master.gain_db))
    }
}

fn effective_track(mut track: TrackMix, index: usize, live: Option<(MixSlot, f32)>) -> TrackMix {
    match live {
        Some((MixSlot::TrackGain(i), db)) if i == index => track.gain_db = db,
        Some((MixSlot::TrackPan(i), pan)) if i == index => track.pan_percent = pan,
        _ => {}
    }
    track
}

fn effective_master(mut master: MasterMix, live: Option<(MixSlot, f32)>) -> MasterMix {
    match live {
        Some((MixSlot::MasterGain, db)) => master.gain_db = db,
        Some((MixSlot::MasterBalance, pan)) => master.balance_percent = pan,
        _ => {}
    }
    master
}

fn effective_clip(db: f32, index: usize, live: Option<(MixSlot, f32)>) -> f32 {
    match live {
        Some((MixSlot::ClipGain(i), value)) if i == index => value,
        _ => db,
    }
}

pub(crate) struct Coefficients {
    sequence: AtomicU64,
    tracks: Box<[[AtomicU32; 4]]>,
    master: [AtomicU32; 2],
    clips: Box<[AtomicU32]>,
}

impl Coefficients {
    pub fn new(mix: &MixState) -> Self {
        Self {
            sequence: AtomicU64::new(0),
            tracks: mix
                .tracks
                .iter()
                .map(|&track| track_coeffs(track).map(|v| AtomicU32::new(v.to_bits())))
                .collect(),
            master: master_coeffs(mix.master).map(|v| AtomicU32::new(v.to_bits())),
            clips: mix
                .clip_gains_db
                .iter()
                .map(|&db| AtomicU32::new(gain(db).to_bits()))
                .collect(),
        }
    }

    pub fn publish(
        &self,
        previous: &MixState,
        previous_live: Option<(MixSlot, f32)>,
        next: &MixState,
        live: Option<(MixSlot, f32)>,
    ) {
        let channel_live = |slot: &(MixSlot, f32)| !matches!(slot.0, MixSlot::ClipGain(_));
        if previous.tracks != next.tracks
            || previous.master != next.master
            || previous_live.filter(channel_live) != live.filter(channel_live)
        {
            self.sequence.fetch_add(1, SeqCst);
            for (index, (old, new)) in previous.tracks.iter().zip(&next.tracks).enumerate() {
                let old = effective_track(*old, index, previous_live);
                let new = effective_track(*new, index, live);
                if old != new {
                    store(&self.tracks[index], track_coeffs(new));
                }
            }
            let old = effective_master(previous.master, previous_live);
            let new = effective_master(next.master, live);
            if old != new {
                store(&self.master, master_coeffs(new));
            }
            self.sequence.fetch_add(1, SeqCst);
        }
        for (index, (old, new)) in previous
            .clip_gains_db
            .iter()
            .zip(&next.clip_gains_db)
            .enumerate()
        {
            let old = effective_clip(*old, index, previous_live);
            let new = effective_clip(*new, index, live);
            if old != new {
                self.clips[index].store(gain(new).to_bits(), Relaxed);
            }
        }
    }

    pub fn publish_preview(
        &self,
        mix: &MixState,
        previous: Option<(MixSlot, f32)>,
        live: Option<(MixSlot, f32)>,
    ) {
        if previous == live {
            return;
        }
        let channel = |(slot, _)| !matches!(slot, MixSlot::ClipGain(_));
        let channels_changed = previous.is_some_and(channel) || live.is_some_and(channel);
        if channels_changed {
            self.sequence.fetch_add(1, SeqCst);
        }
        let before = previous.map(|(slot, _)| slot);
        let after = live.map(|(slot, _)| slot);
        for slot in before.filter(|_| before != after).into_iter().chain(after) {
            match slot {
                MixSlot::TrackGain(i) | MixSlot::TrackPan(i) => {
                    let track = effective_track(mix.tracks[i], i, live);
                    store(&self.tracks[i], track_coeffs(track));
                }
                MixSlot::MasterGain | MixSlot::MasterBalance => {
                    store(
                        &self.master,
                        master_coeffs(effective_master(mix.master, live)),
                    );
                }
                MixSlot::ClipGain(i) => {
                    let db = effective_clip(mix.clip_gains_db[i], i, live);
                    self.clips[i].store(gain(db).to_bits(), Relaxed);
                }
            }
        }
        if channels_changed {
            self.sequence.fetch_add(1, SeqCst);
        }
    }

    fn snapshot(&self, into: &mut TrackSnapshot) -> Option<u64> {
        let before = self.sequence.load(SeqCst);
        if before & 1 != 0 {
            return None;
        }
        for (dst, src) in into.tracks.iter_mut().zip(&self.tracks) {
            *dst = load(src);
        }
        into.master = load(&self.master);
        (before == self.sequence.load(SeqCst)).then_some(before)
    }

    fn clip_gain(&self, slot: usize) -> f32 {
        f32::from_bits(self.clips[slot].load(Relaxed))
    }
}

fn load<const N: usize>(from: &[AtomicU32; N]) -> [f32; N] {
    array::from_fn(|i| f32::from_bits(from[i].load(SeqCst)))
}

fn store<const N: usize>(to: &[AtomicU32; N], coeffs: [f32; N]) {
    for (to, coeff) in to.iter().zip(coeffs) {
        to.store(coeff.to_bits(), SeqCst);
    }
}

struct TrackSnapshot {
    tracks: [TrackCoeffs; MAX_TRACKS],
    master: [f32; 2],
}

impl Default for TrackSnapshot {
    fn default() -> Self {
        Self {
            tracks: [[0.0; 4]; MAX_TRACKS],
            master: [0.0; 2],
        }
    }
}

#[derive(Clone, Copy)]
struct Ramp<const N: usize> {
    now: [f32; N],
    target: [f32; N],
    step: [f32; N],
    remaining: u32,
}

impl<const N: usize> Default for Ramp<N> {
    fn default() -> Self {
        Self {
            now: [0.0; N],
            target: [0.0; N],
            step: [0.0; N],
            remaining: 0,
        }
    }
}

impl<const N: usize> Ramp<N> {
    fn retarget(&mut self, target: [f32; N], frames: u32) {
        if frames == 0 {
            self.now = target;
            self.target = target;
            self.remaining = 0;
        } else if self.target != target {
            self.step = array::from_fn(|i| (target[i] - self.now[i]) / frames as f32);
            self.target = target;
            self.remaining = frames;
        }
    }

    fn advance(&mut self, frames: u32) {
        if self.remaining <= frames {
            self.now = self.target;
            self.remaining = 0;
        } else {
            for (value, step) in self.now.iter_mut().zip(self.step) {
                *value += step * frames as f32;
            }
            self.remaining -= frames;
        }
    }

    fn next(&mut self) -> [f32; N] {
        if self.remaining != 0 {
            self.advance(1);
        }
        self.now
    }
}

#[derive(Clone, Copy, Default)]
struct TrackRamps {
    fader: Ramp<4>,
    clip: Ramp<1>,
    clip_slot: Option<usize>,
}

struct Mixing {
    tracks: [TrackRamps; MAX_TRACKS],
    master: Ramp<2>,
    snapshot: TrackSnapshot,
    sequence: Option<u64>,
    ramp_frames: u32,
}

impl Mixing {
    fn new(rate_hz: u32) -> Self {
        Self {
            tracks: [TrackRamps::default(); MAX_TRACKS],
            master: Ramp::default(),
            snapshot: TrackSnapshot::default(),
            sequence: None,
            ramp_frames: ((rate_hz + 100) / 200).max(1),
        }
    }

    fn sync(&mut self, controls: &Coefficients) {
        if self.sequence == Some(controls.sequence.load(SeqCst)) {
            return;
        }
        let Some(sequence) = controls.snapshot(&mut self.snapshot) else {
            return;
        };
        let frames = if self.sequence.is_some() {
            self.ramp_frames
        } else {
            0
        };
        for (track, target) in self
            .tracks
            .iter_mut()
            .zip(self.snapshot.tracks)
            .take(controls.tracks.len())
        {
            track.fader.retarget(target, frames);
        }
        self.master.retarget(self.snapshot.master, frames);
        self.sequence = Some(sequence);
    }

    fn mix(
        &mut self,
        page: &Page,
        offset: usize,
        mixed: &mut [[f32; 2]],
        meter: &mut MeterFrame,
    ) -> bool {
        let Some(controls) = &page.controls else {
            return false;
        };
        self.sync(controls);
        // Never emit the default coefficients if the very first snapshot coincides with a writer.
        if self.sequence.is_none() {
            return false;
        }
        let end = offset + mixed.len();
        mixed.fill([0.0; 2]);
        for (index, track) in self.tracks.iter_mut().enumerate().take(meter.track_count) {
            let spans = &page.spans[page.span_starts[index]..page.span_starts[index + 1]];
            let first = spans.partition_point(|span| span.end <= offset);
            let mut pos = offset;
            let input = &page.samples[index * PAGE_FRAMES..][..PAGE_FRAMES];
            for span in spans[first..].iter().take_while(|span| span.start < end) {
                let a = span.start.max(offset);
                let b = span.end.min(end);
                if pos < a {
                    track.fader.advance((a - pos) as u32);
                    track.clip_slot = None;
                }
                track.clip.retarget(
                    [controls.clip_gain(span.clip_slot)],
                    if track.clip_slot == Some(span.clip_slot) {
                        self.ramp_frames
                    } else {
                        0
                    },
                );
                track.clip_slot = Some(span.clip_slot);
                let pan_slot = if span.mono { 2 } else { 0 };
                for (&[in_l, in_r], mix) in
                    input[a..b].iter().zip(&mut mixed[a - offset..b - offset])
                {
                    let fader = track.fader.next();
                    let [clip] = track.clip.next();
                    let out = [
                        in_l * clip * fader[pan_slot],
                        in_r * clip * fader[pan_slot + 1],
                    ];
                    meter.readings[index].sample(out, meter.serial);
                    mix[0] += out[0];
                    mix[1] += out[1];
                }
                pos = b;
            }
            if pos < end {
                track.fader.advance((end - pos) as u32);
                track.clip_slot = None;
            }
        }
        let master = &mut meter.readings[meter.track_count];
        for sample in mixed {
            let [l, r] = self.master.next();
            *sample = [sample[0] * l, sample[1] * r];
            master.sample(*sample, meter.serial);
        }
        true
    }
}

/// The playback mix without a device callback.
pub(crate) struct OfflineMix {
    mixing: Mixing,
    meter: MeterFrame,
}

impl OfflineMix {
    pub fn new(rate_hz: u32) -> Self {
        Self {
            mixing: Mixing::new(rate_hz),
            meter: MeterFrame {
                serial: 1,
                ..MeterFrame::default()
            },
        }
    }

    /// Mixes `out.len()` frames of `page` from `offset`. Returns false if the page has no controls.
    pub fn mix(&mut self, page: &Page, offset: usize, out: &mut [[f32; 2]]) -> bool {
        // `Mixing::mix` visits only `track_count` tracks, as in `Renderer::render_into`.
        self.meter.track_count = page
            .controls
            .as_ref()
            .map_or(0, |controls| controls.tracks.len());
        self.mixing.mix(page, offset, out, &mut self.meter)
    }

    /// The largest absolute Master sample mixed so far, before any output clipping.
    pub fn peak(&self) -> f32 {
        let [left, right] = self.meter.master().peak;
        left.max(right)
    }
}

/// Clip events survive a full meter queue and even closure before the next callback.
pub(crate) struct Overloads([AtomicU64; METER_SLOTS]);

impl Default for Overloads {
    fn default() -> Self {
        Self(array::from_fn(|_| AtomicU64::new(0)))
    }
}

impl Overloads {
    fn record(&self, peaks: &MeterFrame) {
        for (serial, reading) in self
            .0
            .iter()
            .zip(&peaks.readings)
            .take(peaks.track_count + 1)
        {
            if reading.overload_serial == peaks.serial {
                serial.store(peaks.serial, Release);
            }
        }
    }

    pub fn take(&self, epoch: u64, track_count: usize) -> Option<MeterFrame> {
        let mut frame = MeterFrame {
            epoch,
            track_count,
            ..MeterFrame::default()
        };
        for (reading, serial) in frame.readings.iter_mut().zip(&self.0).take(track_count + 1) {
            if serial.load(Acquire) != 0 {
                reading.overload_serial = serial.swap(0, AcqRel);
            }
            frame.serial = frame.serial.max(reading.overload_serial);
        }
        (frame.serial != 0).then_some(frame)
    }
}

pub(crate) struct RenderPipe {
    pub ready: Consumer<Box<Page>>,
    pub recycle: Producer<Box<Page>>,
}

pub(crate) struct Renderer {
    pipe: RenderPipe,
    meters: Producer<MeterFrame>,
    overloads: Arc<Overloads>,
    signals: Arc<Signals>,
    current: Option<Box<Page>>,
    held: Option<Box<Page>>,
    offset: usize,
    expected: Option<u64>,
    epoch: u64,
    mixing: Mixing,
    scratch: [[f32; 2]; BLOCK_FRAMES],
    peaks: MeterFrame,
    meter_frames: u32,
    meter_period: u32,
    rate_hz: u32,
    meter_due: bool,
}

impl Renderer {
    pub fn new(
        pipe: RenderPipe,
        meters: Producer<MeterFrame>,
        overloads: Arc<Overloads>,
        signals: Arc<Signals>,
        rate_hz: u32,
    ) -> Self {
        Self {
            pipe,
            meters,
            overloads,
            signals,
            current: None,
            held: None,
            offset: 0,
            expected: None,
            epoch: 0,
            mixing: Mixing::new(rate_hz),
            scratch: [[0.0; 2]; BLOCK_FRAMES],
            peaks: MeterFrame::default(),
            meter_frames: 0,
            meter_period: (rate_hz / 30).max(1),
            rate_hz,
            meter_due: false,
        }
    }

    fn recycle(&mut self, page: Box<Page>) -> bool {
        match self.pipe.recycle.push(page) {
            Ok(()) => true,
            Err(PushError::Full(page)) => {
                self.held = Some(page);
                false
            }
        }
    }

    fn prepare(&mut self, epoch: u64) -> bool {
        if let Some(page) = self.held.take()
            && !self.recycle(page)
        {
            return false;
        }
        if self.current.as_ref().is_some_and(|page| page.epoch < epoch)
            && let Some(page) = self.current.take()
            && !self.recycle(page)
        {
            return false;
        }
        for _ in 0..PAGE_COUNT {
            if !self.pipe.ready.peek().is_ok_and(|page| page.epoch < epoch) {
                break;
            }
            if let Ok(page) = self.pipe.ready.pop()
                && !self.recycle(page)
            {
                return false;
            }
        }
        if self.epoch != epoch {
            self.meter_due |= self.meter_frames != 0;
            self.send_meter();
            self.epoch = epoch;
            self.offset = 0;
            self.expected = None;
            self.mixing.sequence = None;
            for track in &mut self.mixing.tracks {
                track.clip_slot = None;
            }
            self.peaks = MeterFrame {
                epoch,
                ..MeterFrame::default()
            };
            self.meter_frames = 0;
            self.meter_due = false;
        }
        true
    }

    fn send_meter(&mut self) {
        if self.meter_due && self.meters.push(self.peaks).is_ok() {
            self.peaks.readings[..=self.peaks.track_count].fill(MeterReading::default());
            self.meter_due = false;
        }
    }

    fn starve(&self, epoch: u64) {
        if self.signals.transition(epoch, Gate::Running, Gate::Starved) {
            self.signals.dropouts.fetch_add(1, Relaxed);
        }
    }

    pub fn render(&mut self, out: &mut [f32], channels: usize) {
        self.render_into(out, channels, 0.0, |sample| sample);
    }

    pub fn render_into<T: Copy>(
        &mut self,
        out: &mut [T],
        channels: usize,
        silence: T,
        convert: impl Fn(f32) -> T,
    ) {
        out.fill(silence);
        if channels < 2 {
            return;
        }
        let (epoch, mode) = self.signals.state();
        if !self.prepare(epoch) {
            return;
        }
        self.send_meter();
        if mode != Gate::Running {
            return;
        }
        let frames = out.len() / channels;
        let mut written = 0;
        while written < frames {
            if self.signals.panic.load(Acquire)
                || self.signals.shutdown.load(Acquire)
                || self.signals.state() != (epoch, Gate::Running)
            {
                break;
            }
            if self.current.is_none() {
                match self.pipe.ready.peek() {
                    Ok(page) if page.epoch > epoch => break,
                    Ok(_) => {}
                    Err(_) => {
                        self.starve(epoch);
                        break;
                    }
                }
                let Ok(next) = self.pipe.ready.pop() else {
                    break;
                };
                if next.epoch != epoch
                    || self.expected.is_some_and(|expected| expected != next.first)
                {
                    self.recycle(next);
                    self.starve(epoch);
                    break;
                }
                self.current = Some(next);
                self.offset = 0;
            }
            let Some(page) = &self.current else { break };
            let n = (frames - written)
                .min(page.len - self.offset)
                .min(BLOCK_FRAMES)
                .min((self.meter_period - self.meter_frames) as usize);
            if n != 0 {
                self.peaks.track_count = page
                    .controls
                    .as_ref()
                    .map_or(0, |controls| controls.tracks.len());
                let samples = &mut self.scratch[..n];
                self.peaks.serial = self.signals.meter_serial.fetch_add(1, Relaxed) + 1;
                if !self.mixing.mix(page, self.offset, samples, &mut self.peaks) {
                    break;
                }
                // A block that passes the final gate check must be visible to
                // the control thread after close until its position is published.
                self.signals.committing_epoch.store(epoch, SeqCst);
                if self.signals.committing_state() != (epoch, Gate::Running)
                    || self.signals.panic.load(Acquire)
                    || self.signals.shutdown.load(Acquire)
                {
                    self.signals.committing_epoch.store(0, SeqCst);
                    break;
                }
                self.overloads.record(&self.peaks);
                let mut non_finite = 0;
                let out = &mut out[written * channels..(written + n) * channels];
                for (dst, &src) in out.chunks_exact_mut(channels).zip(samples.iter()) {
                    for (out, input) in dst.iter_mut().zip(src) {
                        *out = if input.is_finite() {
                            convert(input.clamp(-1.0, 1.0))
                        } else {
                            non_finite += 1;
                            silence
                        };
                    }
                }
                if non_finite != 0 {
                    self.signals.non_finite.fetch_add(non_finite, Relaxed);
                }
                self.offset += n;
                self.signals
                    .set_position(epoch, page.position(self.offset), self.rate_hz);
                self.signals.committing_epoch.store(0, SeqCst);
                written += n;
                self.meter_frames += n as u32;
            }
            let finished = self.offset == page.len;
            let eof = finished && page.eof;
            if self.meter_frames == self.meter_period || eof {
                self.meter_frames = 0;
                self.meter_due = true;
                self.send_meter();
            }
            if finished && let Some(page) = self.current.take() {
                self.expected = Some(page.next);
                if eof {
                    self.signals.transition(epoch, Gate::Running, Gate::Ended);
                }
                if !self.recycle(page) {
                    out.fill(silence);
                    break;
                }
                if eof {
                    break;
                }
            }
        }
    }
}
