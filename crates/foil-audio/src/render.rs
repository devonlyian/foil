use std::{
    array,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*},
    },
    time::{Duration, Instant},
};

use foil_dsp::click::ClickSounds;
use foil_project::session::MAX_WAV_VOICES_PER_TRACK;
use rtrb::{Consumer, Producer, PushError};

use crate::{
    MAX_BUSES, MAX_TRACKS, MasterMix, MixSlot, MixState, TrackMix,
    engine::LiveSink,
    midi::{MIDI_BLOCK_EVENTS, MidiBlock, MidiOutput, MidiRenderer, MidiSignals},
    preview::{PreviewGate, PreviewRender},
    recording::{
        BeatGrid, CaptureSignals, CommitBlock, LiveTrack, Monitor, MonitorBlock, MonitorMask,
        RecordingRun, StopCause, audio_offset_ns,
    },
    streaming::{Auxiliary, PAGE_COUNT, PAGE_FRAMES, Page, is_prereading},
};

mod automation;
use automation::{AutomationClock, AutomationTables, FaderCursor};
mod routed;
pub(crate) use routed::RoutedMix;
use routed::{RoutingCoefficients, effect_changed};

pub(crate) const BLOCK_FRAMES: usize = 256;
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
    pub(crate) automation_anchor_ticks: AtomicU64,
    gate: AtomicU64,
    pub(crate) committing_epoch: AtomicU64,
    pub panic: AtomicBool,
    pub shutdown: AtomicBool,
    pub dropouts: AtomicU64,
    pub non_finite: AtomicU64,
    pub meter_serial: AtomicU64,
    pub arrangement: AtomicU64,
    pub rendered_layout: AtomicU64,
    pub audition_epoch: AtomicU64,
    pub audition_b: AtomicBool,
    pub audition_heard_b: AtomicU64,
    pub audition_fault: AtomicU64,
    pub preview: Arc<PreviewGate>,
    pub output_generation: AtomicU64,
    pub click: AtomicBool,
    pub(crate) midi: MidiSignals,
    pub monitor_mask: Arc<MonitorMask>,
    pub monitor_underruns: Arc<AtomicU64>,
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
    pub(crate) layout: u64,
    /// Entries in project track order; use `tracks()` to exclude the unused capacity and Master.
    pub(crate) readings: [MeterReading; METER_SLOTS],
    pub(crate) track_count: usize,
    pub(crate) buses: [MeterReading; MAX_BUSES],
    pub(crate) bus_count: usize,
}

impl Default for MeterFrame {
    fn default() -> Self {
        Self {
            epoch: 0,
            serial: 0,
            layout: 0,
            readings: [MeterReading::default(); METER_SLOTS],
            track_count: 0,
            buses: [MeterReading::default(); MAX_BUSES],
            bus_count: 0,
        }
    }
}

impl MeterFrame {
    pub fn tracks(&self) -> &[MeterReading] {
        &self.readings[..self.track_count]
    }

    pub fn buses(&self) -> &[MeterReading] {
        &self.buses[..self.bus_count]
    }

    pub fn master(&self) -> MeterReading {
        self.readings[self.track_count]
    }

    pub(crate) fn merge(&mut self, other: Self) {
        if self.epoch == other.epoch
            && self.layout == other.layout
            && self.track_count == other.track_count
            && self.bus_count == other.bus_count
        {
            for (a, b) in self
                .readings
                .iter_mut()
                .zip(other.readings)
                .take(self.track_count + 1)
            {
                a.merge(b);
            }
            for (a, b) in self.buses[..self.bus_count].iter_mut().zip(other.buses()) {
                a.merge(*b);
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

struct ChannelCoefficients {
    sequence: AtomicU64,
    tracks: Box<[[AtomicU32; 4]]>,
    master: [AtomicU32; 2],
    routing: RoutingCoefficients,
}

#[derive(Default)]
pub(crate) struct RenderLayout {
    pub id: u64,
    pub tracks: Arc<[u64]>,
    pub buses: Arc<[foil_project::session::ChannelId]>,
    pub overloads: Overloads,
}

pub(crate) struct Coefficients {
    pub(crate) grid: Option<BeatGrid>,
    plugin_instruments: [u64; 2],
    pub(crate) has_built_ins: bool,
    automation: Arc<[crate::TrackAutomation]>,
    bus_automation: Arc<[crate::TrackAutomation]>,
    tables: Option<&'static AutomationTables>,
    channels: Arc<ChannelCoefficients>,
    clips: Arc<[AtomicU32]>,
    pub layout: Arc<RenderLayout>,
}

impl Coefficients {
    pub fn new(mix: &MixState, rate_hz: u32) -> Self {
        Self::for_layout(mix, Arc::default(), rate_hz)
    }

    pub fn for_layout(mix: &MixState, layout: Arc<RenderLayout>, rate_hz: u32) -> Self {
        let channels = Arc::new(ChannelCoefficients {
            sequence: AtomicU64::new(0),
            tracks: mix
                .tracks
                .iter()
                .map(|&track| track_coeffs(track).map(|v| AtomicU32::new(v.to_bits())))
                .collect(),
            master: master_coeffs(mix.master).map(|v| AtomicU32::new(v.to_bits())),
            routing: RoutingCoefficients::new(mix),
        });
        Self::with_channels(
            channels,
            mix,
            layout,
            mix.tempo.as_ref().map(|map| BeatGrid::new(rate_hz, map)),
        )
    }

    fn with_channels(
        channels: Arc<ChannelCoefficients>,
        mix: &MixState,
        layout: Arc<RenderLayout>,
        grid: Option<BeatGrid>,
    ) -> Self {
        let mut plugin_instruments = [0; 2];
        for (slot, instrument) in mix.routing.instruments.iter().enumerate() {
            if instrument.is_some() {
                plugin_instruments[slot / 64] |= 1 << (slot % 64);
            }
        }
        Self {
            grid,
            plugin_instruments,
            has_built_ins: mix.routing.built_ins().next().is_some(),
            channels,
            layout,
            automation: mix.automation.as_slice().into(),
            bus_automation: mix.bus_automation.as_slice().into(),
            tables: (!mix.automation.is_empty() || !mix.bus_automation.is_empty())
                .then(AutomationTables::get),
            clips: mix
                .clip_gains_db
                .iter()
                .map(|&db| AtomicU32::new(gain(db).to_bits()))
                .collect(),
        }
    }

    /// Rate changes must not disconnect the device from published mix controls.
    pub(crate) fn for_rate(self: &Arc<Self>, rate_hz: u32) -> Arc<Self> {
        let Some(grid) = self.grid.as_ref().filter(|grid| grid.rate_hz != rate_hz) else {
            return Arc::clone(self);
        };
        Arc::new(Self {
            grid: Some(BeatGrid::new(rate_hz, &grid.tempo)),
            plugin_instruments: self.plugin_instruments,
            has_built_ins: self.has_built_ins,
            automation: Arc::clone(&self.automation),
            bus_automation: Arc::clone(&self.bus_automation),
            tables: self.tables,
            channels: Arc::clone(&self.channels),
            clips: Arc::clone(&self.clips),
            layout: Arc::clone(&self.layout),
        })
    }

    pub(crate) fn is_plugin_instrument(&self, slot: usize) -> bool {
        self.plugin_instruments[slot / 64] & (1 << (slot % 64)) != 0
    }

    fn automated_axes(&self, slot: usize) -> (bool, bool) {
        self.automation.get(slot).map_or((false, false), |track| {
            (track.gain.is_some(), track.pan.is_some())
        })
    }

    /// Only the clip slots change. The device's standby monitor and new pages
    /// continue reading the same track and Master controls.
    pub(crate) fn for_clip_edit(
        &self,
        previous: &MixState,
        previous_live: Option<(MixSlot, f32)>,
        mix: &MixState,
    ) -> Self {
        self.publish_channels(previous, previous_live, mix, None);
        Self::with_channels(
            Arc::clone(&self.channels),
            mix,
            Arc::clone(&self.layout),
            self.grid.clone(),
        )
    }

    /// Lets the playback graph show the signal of one of [`crate::routing::RoutingPlan::built_ins`].
    pub fn install_monitor(&self, slot: usize, monitor: Arc<crate::EffectMonitor>) {
        self.channels.routing.install_monitor(slot, monitor);
    }

    /// Lets the playback graph show the post-fader signal of a channel. Returns whether the
    /// routed mix has the channel; a slot keeps its first monitor.
    pub fn install_channel_monitor(
        &self,
        channel: foil_project::session::ChannelId,
        monitor: Arc<crate::EffectMonitor>,
    ) -> bool {
        use foil_project::session::ChannelId;
        let routing = &self.channels.routing;
        let slot = match channel {
            ChannelId::Master => routing.master_monitor.as_ref(),
            ChannelId::Track(id) => self
                .layout
                .tracks
                .iter()
                .position(|&track| track == id)
                .and_then(|index| routing.track_monitors.get(index)),
            _ => self
                .layout
                .buses
                .iter()
                .position(|&bus| bus == channel)
                .and_then(|index| routing.bus_monitors.get(index)),
        };
        slot.map(|slot| slot.get_or_init(|| monitor)).is_some()
    }

    pub fn publish(
        &self,
        previous: &MixState,
        previous_live: Option<(MixSlot, f32)>,
        next: &MixState,
        live: Option<(MixSlot, f32)>,
    ) {
        self.publish_channels(previous, previous_live, next, live);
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

    fn publish_channels(
        &self,
        previous: &MixState,
        previous_live: Option<(MixSlot, f32)>,
        next: &MixState,
        live: Option<(MixSlot, f32)>,
    ) {
        let channel_live = |slot: &(MixSlot, f32)| !matches!(slot.0, MixSlot::ClipGain(_));
        if previous.tracks != next.tracks
            || previous.master != next.master
            || previous.routing.sends != next.routing.sends
            || previous.routing.buses != next.routing.buses
            || previous
                .routing
                .built_ins()
                .zip(next.routing.built_ins())
                .any(|(old, new)| effect_changed(old, new))
            || previous_live.filter(channel_live) != live.filter(channel_live)
        {
            self.channels.sequence.fetch_add(1, SeqCst);
            for (index, (old, new)) in previous.tracks.iter().zip(&next.tracks).enumerate() {
                let old = effective_track(*old, index, previous_live);
                let new = effective_track(*new, index, live);
                if old != new {
                    store(&self.channels.tracks[index], track_coeffs(new));
                    self.channels.routing.write_track(index, new);
                }
            }
            let old = effective_master(previous.master, previous_live);
            let new = effective_master(next.master, live);
            if old != new {
                store(&self.channels.master, master_coeffs(new));
            }
            self.channels
                .routing
                .publish(previous, previous_live, next, live);
            self.channels.sequence.fetch_add(1, SeqCst);
        }
    }

    /// Previews values of the built-in effect at `slot` without changing the project. The caller
    /// restores the committed values the same way.
    pub fn publish_effect(&self, slot: usize, values: &[(u64, f32)]) {
        self.channels.sequence.fetch_add(1, SeqCst);
        self.channels.routing.write_effect(slot, values);
        self.channels.sequence.fetch_add(1, SeqCst);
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
            self.channels.sequence.fetch_add(1, SeqCst);
        }
        let before = previous.map(|(slot, _)| slot);
        let after = live.map(|(slot, _)| slot);
        for slot in before.filter(|_| before != after).into_iter().chain(after) {
            match slot {
                MixSlot::TrackGain(i) | MixSlot::TrackPan(i) => {
                    let track = effective_track(mix.tracks[i], i, live);
                    store(&self.channels.tracks[i], track_coeffs(track));
                    self.channels.routing.write_track(i, track);
                }
                MixSlot::SendLevel(i) | MixSlot::SendPan(i) => {
                    self.channels
                        .routing
                        .write_send(i, mix.routing.sends[i], live);
                }
                MixSlot::BusGain(i) | MixSlot::BusPan(i) => {
                    self.channels
                        .routing
                        .write_bus(i, mix.routing.buses[i].mix, live);
                }
                MixSlot::MasterGain | MixSlot::MasterBalance => {
                    store(
                        &self.channels.master,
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
            self.channels.sequence.fetch_add(1, SeqCst);
        }
    }

    fn snapshot(&self, into: &mut TrackSnapshot) -> Option<u64> {
        let before = self.channels.sequence.load(SeqCst);
        if before & 1 != 0 {
            return None;
        }
        for (dst, src) in into.tracks.iter_mut().zip(&self.channels.tracks) {
            *dst = load(src);
        }
        into.master = load(&self.channels.master);
        (before == self.channels.sequence.load(SeqCst)).then_some(before)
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
    /// The first `voices` entries ramp the clips of the current span, main first.
    clips: [ClipRamp; MAX_WAV_VOICES_PER_TRACK],
    voices: usize,
}

#[derive(Clone, Copy, Default)]
struct ClipRamp {
    gain: Ramp<1>,
    slot: usize,
}

impl TrackRamps {
    fn clear_clips(&mut self) {
        self.voices = 0;
    }

    /// Orders the ramps like the span's voices. A clip that stays audible keeps its
    /// ramp by slot wherever it moves; a new clip starts at its gain.
    fn retarget_clips(
        &mut self,
        main: usize,
        auxiliary: &[Auxiliary],
        controls: &Coefficients,
        frames: u32,
    ) {
        let wanted = || std::iter::once(main).chain(auxiliary.iter().map(|aux| aux.clip_slot));
        let mut kept = 0;
        for index in 0..self.voices {
            if wanted().any(|slot| slot == self.clips[index].slot) {
                self.clips.swap(kept, index);
                kept += 1;
            }
        }
        for (index, slot) in wanted().enumerate() {
            let found = (index..kept).find(|&at| self.clips[at].slot == slot);
            if let Some(at) = found {
                self.clips.swap(index, at);
            } else {
                if index < kept {
                    self.clips[kept] = self.clips[index];
                    kept += 1;
                }
                self.clips[index].slot = slot;
            }
            self.clips[index].gain.retarget(
                [controls.clip_gain(slot)],
                if found.is_some() { frames } else { 0 },
            );
        }
        self.voices = 1 + auxiliary.len();
    }
}

type RoutedMidi<'a> = Option<(usize, MidiOutput<'a>)>;
type MidiRouteStamp = Option<(u64, u64)>;

struct MixBlock<'a> {
    clock: AutomationClock<'a>,
    page: Option<(&'a Page, usize)>,
    controls: &'a Coefficients,
    live: Option<MonitorBlock<'a>>,
    midi: RoutedMidi<'a>,
    midi_route: MidiRouteStamp,
    suppressed: [u64; 2],
    click: Option<&'a [f32]>,
    grid: Option<&'a BeatGrid>,
    position: u64,
    recording: bool,
}

#[derive(Clone, Copy)]
struct LiveSources<'a> {
    audio: Option<LiveTrack<'a>>,
    midi: Option<&'a [f32]>,
}

impl LiveSources<'_> {
    fn add(self, frame: usize, fader: TrackCoeffs, mut signal: [f32; 2]) -> [f32; 2] {
        if let Some(live) = self.audio {
            let [l, r] = live.mix(frame, fader);
            signal[0] += l;
            signal[1] += r;
        }
        if let Some(midi) = self.midi {
            let mono = midi[frame];
            signal[0] += mono * fader[2];
            signal[1] += mono * fader[3];
        }
        signal
    }
}

fn mix_gap(
    fader: (&mut Ramp<4>, &mut FaderCursor<'_>),
    mixed: &mut [[f32; 2]],
    frames: std::ops::Range<usize>,
    live: LiveSources<'_>,
    meter: &mut MeterReading,
    serial: u64,
) {
    let (base, cursor) = fader;
    if live.audio.is_some() || live.midi.is_some() {
        for frame in frames {
            let signal = live.add(frame, cursor.next(frame, base.next()).0, [0.; 2]);
            meter.sample(signal, serial);
            mixed[frame][0] += signal[0];
            mixed[frame][1] += signal[1];
        }
    } else {
        base.advance(frames.len() as u32);
    }
}

struct Mixing {
    rate_hz: u32,
    reset_fader: [bool; MAX_TRACKS],
    /// Heap storage: every track holds a ramp for each possible voice.
    tracks: Box<[TrackRamps]>,
    /// Holds the old layout while `rearrange` moves ramps, without allocating.
    previous: Box<[TrackRamps]>,
    master: Ramp<2>,
    snapshot: TrackSnapshot,
    sequence: Option<u64>,
    force_snapshot: bool,
    ramp_frames: u32,
}

impl Mixing {
    fn new(rate_hz: u32) -> Self {
        Self {
            rate_hz,
            reset_fader: [false; MAX_TRACKS],
            tracks: vec![TrackRamps::default(); MAX_TRACKS].into_boxed_slice(),
            previous: vec![TrackRamps::default(); MAX_TRACKS].into_boxed_slice(),
            master: Ramp::default(),
            snapshot: TrackSnapshot::default(),
            sequence: None,
            force_snapshot: false,
            ramp_frames: ((rate_hz + 100) / 200).max(1),
        }
    }

    fn rearrange(&mut self, change: Option<(&[u8], &Coefficients, &Coefficients)>) {
        if let Some((slots, old, new)) = change {
            self.previous.copy_from_slice(&self.tracks);
            for (slot, (track, &old_ix)) in self.tracks.iter_mut().zip(slots).enumerate() {
                // An automated axis has a neutral base. Never ramp the old base through the new curve.
                self.reset_fader[slot] =
                    old.automated_axes(old_ix.into()) != new.automated_axes(slot);
                *track = self
                    .previous
                    .get(usize::from(old_ix))
                    .copied()
                    .unwrap_or_default();
                track.clear_clips();
            }
            self.force_snapshot = true;
        } else {
            // A seek can move straight to the latest layout without consuming its swap page.
            self.sequence = None;
        }
    }

    fn sync(&mut self, controls: &Coefficients) {
        if !self.force_snapshot && self.sequence == Some(controls.channels.sequence.load(SeqCst)) {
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
        for ((track, target), reset) in self
            .tracks
            .iter_mut()
            .zip(self.snapshot.tracks)
            .zip(&mut self.reset_fader)
            .take(controls.channels.tracks.len())
        {
            track
                .fader
                .retarget(target, if std::mem::take(reset) { 0 } else { frames });
        }
        self.master.retarget(self.snapshot.master, frames);
        self.sequence = Some(sequence);
        self.force_snapshot = false;
    }

    fn mix(&mut self, block: MixBlock<'_>, mixed: &mut [[f32; 2]], meter: &mut MeterFrame) -> bool {
        self.sync(block.controls);
        // A concurrent writer must not expose uninitialized or previous-layout faders.
        if self.sequence.is_none() || self.force_snapshot {
            return false;
        }
        mixed.fill([0.0; 2]);
        for (index, track) in self.tracks.iter_mut().enumerate().take(meter.track_count) {
            let automation = block.controls.automation.get(index);
            let mut cursor = FaderCursor::new(&block, automation, self.rate_hz, 0);
            let live = LiveSources {
                audio: block.live.as_ref().and_then(|live| live.track(index)),
                midi: match block.midi {
                    Some((slot, MidiOutput::Piano(mono))) if slot == index => Some(mono),
                    _ => None,
                },
            };
            let reading = &mut meter.readings[index];
            let mut pos = 0;
            if let Some((page, offset)) = block.page
                && !MonitorMask::contains(block.suppressed, index)
            {
                let end = offset + mixed.len();
                let spans = &page.spans[page.span_starts[index]..page.span_starts[index + 1]];
                let first = spans.partition_point(|span| span.end <= offset);
                let input = &page.samples[index * PAGE_FRAMES..][..PAGE_FRAMES];
                for span in spans[first..].iter().take_while(|span| span.start < end) {
                    let a = span.start.max(offset);
                    let b = span.end.min(end);
                    if pos < a - offset {
                        mix_gap(
                            (&mut track.fader, &mut cursor),
                            mixed,
                            pos..a - offset,
                            live,
                            reading,
                            meter.serial,
                        );
                        track.clear_clips();
                    }
                    let (first_voice, count) = span.auxiliary;
                    let auxiliary = &page.auxiliary[first_voice..][..count];
                    track.retarget_clips(
                        span.clip_slot,
                        auxiliary,
                        block.controls,
                        self.ramp_frames,
                    );
                    let pan = if span.mono { 2 } else { 0 };
                    let [main, peers @ ..] = &mut track.clips;
                    let mut add = |frame, fader, input| {
                        let signal = live.add(frame, fader, input);
                        reading.sample(signal, meter.serial);
                        let mixed: &mut [f32; 2] = &mut mixed[frame];
                        mixed[0] += signal[0];
                        mixed[1] += signal[1];
                    };
                    let frames = a - offset..b - offset;
                    if !auxiliary.is_empty() {
                        for (frame, at) in frames.zip(a..b) {
                            let fader = cursor.next(frame, track.fader.next()).0;
                            let [clip] = main.gain.next();
                            let [l, r] = input[at];
                            let mut sum = [l * clip * fader[pan], r * clip * fader[pan + 1]];
                            for (voice, peer) in auxiliary.iter().zip(peers.iter_mut()) {
                                let [l, r] = page.auxiliary_samples[voice.offset + at - span.start];
                                let [clip] = peer.gain.next();
                                let pan = if voice.mono { 2 } else { 0 };
                                sum[0] += l * clip * fader[pan];
                                sum[1] += r * clip * fader[pan + 1];
                            }
                            add(frame, fader, sum);
                        }
                    } else {
                        for (frame, &[l, r]) in frames.zip(&input[a..b]) {
                            let fader = cursor.next(frame, track.fader.next()).0;
                            let [clip] = main.gain.next();
                            add(
                                frame,
                                fader,
                                [l * clip * fader[pan], r * clip * fader[pan + 1]],
                            );
                        }
                    }
                    pos = b - offset;
                }
            }
            if pos < mixed.len() {
                mix_gap(
                    (&mut track.fader, &mut cursor),
                    mixed,
                    pos..mixed.len(),
                    live,
                    reading,
                    meter.serial,
                );
                track.clear_clips();
            }
        }
        let master = &mut meter.readings[meter.track_count];
        for (frame, sample) in mixed.iter_mut().enumerate() {
            let [l, r] = self.master.next();
            let [left, right] = *sample;
            master.sample([left * l, right * r], meter.serial);
            let click = block.click.map_or(0.0, |click| click[frame]);
            *sample = [(left + click) * l, (right + click) * r];
        }
        true
    }
}

fn compensated_frame(page: &Page, anchor: u64, consumed: u64, latency: u64) -> u64 {
    let cycle = page.transport_loop.as_ref();
    let cycle = cycle.map(|range| [range.start, range.end]);
    crate::routing::compensated(anchor, consumed, latency, cycle)
}

fn device_mix(
    mixing: &mut Mixing,
    routing: Option<&mut RoutedMix>,
    block: MixBlock<'_>,
    samples: &mut [[f32; 2]],
    meter: &mut MeterFrame,
    recover_score: bool,
) -> bool {
    if let Some(routing) = routing {
        match routing.mix_recovering(mixing, block, samples, meter, recover_score) {
            Ok(ready) => ready,
            Err(_) => unreachable!("the device graph never uses an offline processor"),
        }
    } else {
        mixing.mix(block, samples, meter)
    }
}

/// The playback mix without a device callback. Its per-channel state is boxed because
/// moving it through results by value can overflow the small stack of a worker thread.
pub(crate) struct OfflineMix {
    mixing: Box<Mixing>,
    meter: Box<MeterFrame>,
    routing: Option<Box<RoutedMix>>,
}

impl OfflineMix {
    pub fn new(rate_hz: u32, plan: &MixState) -> Result<Self, String> {
        Ok(Self {
            mixing: Box::new(Mixing::new(rate_hz)),
            routing: RoutedMix::prepare(
                &plan.routing,
                &crate::routing::CurveTable::new(&plan.routing.curves),
                crate::routing::Processing::offline(rate_hz),
                &crate::plugin::Cancellation::default(),
            )?,
            meter: Box::new(MeterFrame {
                bus_count: plan.routing.buses.len(),
                serial: 1,
                ..MeterFrame::default()
            }),
        })
    }

    pub fn latency(&self) -> u64 {
        self.routing.as_ref().map_or(0, |routing| routing.latency())
    }

    /// What the stems of the plan heard in the last call to `mix`. Empty without stems.
    pub fn stems(&self) -> &[crate::routing::StemPath] {
        self.routing
            .as_ref()
            .map_or(&[], |routing| &routing.graph.stems)
    }

    /// Mixes `out.len()` frames of `page` from `offset`. Returns false if the page has no controls.
    pub fn mix(
        &mut self,
        page: &Page,
        offset: usize,
        out: &mut [[f32; 2]],
    ) -> Result<bool, crate::routing::RenderError> {
        let Some(controls) = &page.controls else {
            return Ok(false);
        };
        self.meter.track_count = controls.channels.tracks.len();
        if let Some(routing) = &mut self.routing {
            for stem in &mut routing.graph.stems {
                stem.samples.clear();
            }
        }
        for (chunk, samples) in out.chunks_mut(BLOCK_FRAMES).enumerate() {
            let block = MixBlock {
                clock: AutomationClock::Moving {
                    page,
                    anchor: 0,
                    advanced: page.first + (offset + chunk * BLOCK_FRAMES) as u64,
                    direct_delay: None,
                },
                page: Some((page, offset + chunk * BLOCK_FRAMES)),
                controls,
                live: None,
                midi: None,
                midi_route: None,
                suppressed: [0; 2],
                click: None,
                grid: controls.grid.as_ref(),
                position: page.first + (offset + chunk * BLOCK_FRAMES) as u64,
                recording: false,
            };
            let ready = if let Some(routing) = &mut self.routing {
                routing.mix(&mut self.mixing, block, samples, &mut self.meter)?
            } else {
                self.mixing.mix(block, samples, &mut self.meter)
            };
            if !ready {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Clip events survive a full meter queue and even closure before the next callback.
pub(crate) struct Overloads {
    tracks: [AtomicU64; METER_SLOTS],
    buses: [AtomicU64; MAX_BUSES],
}

impl Default for Overloads {
    fn default() -> Self {
        Self {
            tracks: array::from_fn(|_| AtomicU64::new(0)),
            buses: array::from_fn(|_| AtomicU64::new(0)),
        }
    }
}

impl Overloads {
    fn record(&self, peaks: &MeterFrame) {
        for (serial, reading) in self
            .tracks
            .iter()
            .zip(&peaks.readings[..=peaks.track_count])
            .chain(self.buses.iter().zip(peaks.buses()))
        {
            if reading.overload_serial == peaks.serial {
                serial.store(peaks.serial, Release);
            }
        }
    }

    pub fn take(
        &self,
        epoch: u64,
        layout: u64,
        track_count: usize,
        bus_count: usize,
    ) -> Option<MeterFrame> {
        let mut frame = MeterFrame {
            epoch,
            layout,
            track_count,
            bus_count,
            ..MeterFrame::default()
        };
        for (reading, serial) in frame.readings[..=track_count]
            .iter_mut()
            .zip(&self.tracks)
            .chain(frame.buses[..bus_count].iter_mut().zip(&self.buses))
        {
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

pub(crate) struct RenderRecording {
    pub(crate) run: Arc<RecordingRun>,
    pub(crate) commits: Producer<CommitBlock>,
    pub(crate) file_limit: u64,
    pub(crate) capture: Option<Arc<CaptureSignals>>,
    pub(crate) midi_tap: Option<Producer<crate::midi::MidiTapEvent>>,
    pub(crate) midi_playback: Option<Consumer<crate::midi::MidiPlaybackEvent>>,
}

#[derive(Default)]
pub(crate) struct EffectGraphs {
    playback: Option<Box<RoutedMix>>,
    native: Option<Box<RoutedMix>>,
    native_monitor: bool,
    native_instruments: bool,
    #[cfg(test)]
    on_reap: Option<Box<dyn FnOnce() + Send>>,
}

struct RetiredGraphs {
    graphs: [Option<Box<RoutedMix>>; 2],
    #[cfg(test)]
    on_reap: Option<Box<dyn FnOnce() + Send>>,
}

enum Retirement {
    Graphs(RetiredGraphs),
    Drain(std::sync::mpsc::SyncSender<()>),
}

static GRAPH_REAPER: std::sync::LazyLock<Result<std::sync::mpsc::Sender<Retirement>, String>> =
    std::sync::LazyLock::new(|| {
        let (send, receive) = std::sync::mpsc::channel::<Retirement>();
        std::thread::Builder::new()
            .name("foil-plugin-reaper".into())
            .spawn(move || {
                for work in receive {
                    match work {
                        Retirement::Graphs(retired) => {
                            #[cfg(test)]
                            if let Some(run) = retired.on_reap {
                                run();
                            }
                            drop(retired.graphs);
                        }
                        Retirement::Drain(done) => {
                            if let Err(error) = done.send(()) {
                                eprintln!("Could not acknowledge plug-in cleanup: {error}");
                            }
                        }
                    }
                }
            })
            .map_err(|error| format!("Could not start the plug-in reaper: {error}"))?;
        Ok(send)
    });

pub(crate) fn drain_retired_graphs() -> Result<(), String> {
    let Some(reaper) = std::sync::LazyLock::get(&GRAPH_REAPER) else {
        return Ok(());
    };
    let (done, drained) = std::sync::mpsc::sync_channel(1);
    reaper
        .as_ref()
        .map_err(Clone::clone)?
        .send(Retirement::Drain(done))
        .map_err(|error| format!("Could not drain retired plug-ins: {error}"))?;
    drained
        .recv()
        .map_err(|error| format!("Could not finish plug-in cleanup: {error}"))
}

impl Drop for EffectGraphs {
    fn drop(&mut self) {
        #[cfg(test)]
        let test = self.on_reap.is_some();
        #[cfg(not(test))]
        let test = false;
        if !test && self.playback.is_none() && self.native.is_none() {
            return;
        }
        // This ownership reaches the disk pump through both accepted and discarded pages.
        // Cleaning up a plug-in process must not take a disk or capture deadline with it.
        let retired = RetiredGraphs {
            graphs: [self.playback.take(), self.native.take()],
            #[cfg(test)]
            on_reap: self.on_reap.take(),
        };
        match GRAPH_REAPER.as_ref() {
            Ok(reaper) => {
                if let Err(error) = reaper.send(Retirement::Graphs(retired)) {
                    eprintln!("Could not retire plug-ins: {error}");
                }
            }
            Err(error) => eprintln!("{error}"),
        }
    }
}

impl EffectGraphs {
    pub fn new(
        playback: Option<Box<RoutedMix>>,
        native: Option<Box<RoutedMix>>,
        native_monitor: bool,
        native_instruments: bool,
    ) -> Result<Self, String> {
        if playback.is_some() || native.is_some() {
            GRAPH_REAPER.as_ref().map_err(Clone::clone)?;
        }
        Ok(Self {
            playback,
            native,
            native_monitor,
            native_instruments,
            #[cfg(test)]
            on_reap: None,
        })
    }

    pub fn faults(&self) -> impl Iterator<Item = Arc<crate::routing::Fault>> + '_ {
        [&self.playback, &self.native]
            .into_iter()
            .flatten()
            .flat_map(|graph| graph.faults())
    }

    #[cfg(test)]
    pub fn with_reap_callback(callback: impl FnOnce() + Send + 'static) -> Self {
        GRAPH_REAPER.as_ref().unwrap();
        let mut graphs = Self::default();
        graphs.on_reap = Some(Box::new(callback));
        graphs
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn pump(&mut self) -> bool {
        let mut work = false;
        for graph in [&mut self.playback, &mut self.native].into_iter().flatten() {
            work |= graph.pump();
        }
        work
    }

    pub fn latency(&self) -> u64 {
        self.playback.as_ref().map_or(0, |graph| graph.latency())
    }

    pub(crate) fn prime(&mut self, page: &Page, rate_hz: u32, wanted: impl Fn() -> bool) -> bool {
        let mut mix = OfflineMix {
            mixing: Box::new(Mixing::new(rate_hz)),
            meter: Box::default(),
            routing: self.playback.take(),
        };
        let mut scratch = [[0.; 2]; BLOCK_FRAMES];
        let mut offset = 0;
        // The disk pump also feeds the playing arrangement. Bound a stalled
        // batch across all its chains to one page of the existing read-ahead.
        let budget = Duration::from_secs_f64(PAGE_FRAMES as f64 / f64::from(rate_hz));
        // What is primed has not been heard yet.
        let monitored = mix
            .routing
            .as_mut()
            .is_some_and(|routed| std::mem::replace(&mut routed.monitored, false));
        while offset < page.len && wanted() {
            let routed = mix.routing.as_mut().expect("latency requires a live graph");
            let count = (page.len - offset).min(routed.graph.prime_frames());
            match mix.mix(page, offset, &mut scratch[..count]) {
                Ok(true) => {}
                Ok(false) => {
                    // A control snapshot was being published. No chain advanced.
                    std::thread::yield_now();
                    continue;
                }
                Err(error) => unreachable!("only live chains are primed: {error}"),
            }
            let routed = mix.routing.as_mut().expect("live graph");
            if !routed.graph.finish_prime(Instant::now() + budget, &wanted) {
                break;
            }
            offset += count;
        }
        if let Some(routed) = &mut mix.routing {
            routed.monitored = monitored;
        }
        self.playback = mix.routing;
        offset == page.len
    }

    fn take_native_midi<'a>(&self, block: &mut MixBlock<'a>) -> (RoutedMidi<'a>, MidiRouteStamp) {
        if self.native_instruments
            && block.midi.is_some_and(|(slot, output)| match output {
                MidiOutput::Piano(_) => true,
                MidiOutput::Instrument(_) => self
                    .native
                    .as_deref()
                    .is_some_and(|graph| graph.has_instrument(slot)),
            })
        {
            (block.midi.take(), block.midi_route.take())
        } else {
            (None, None)
        }
    }

    fn reset(&mut self) {
        for graph in [&mut self.playback, &mut self.native].into_iter().flatten() {
            graph.reset();
        }
    }

    fn reusable_with(&self, next: &Self) -> bool {
        self.playback.is_none()
            && self.native.is_none()
            && next.playback.is_none()
            && next.native.is_none()
            && self.native_monitor == next.native_monitor
            && self.native_instruments == next.native_instruments
    }
}

pub(crate) struct RenderSetup {
    pub(crate) controls: Arc<Coefficients>,
    pub(crate) graphs: EffectGraphs,
    pub(crate) monitor: Option<Monitor>,
    pub(crate) recording: Option<RenderRecording>,
    pub(crate) clock_origin: Instant,
    pub(crate) midi: Box<MidiRenderer>,
}

pub(crate) struct Click {
    sounds: ClickSounds,
    samples: [f32; BLOCK_FRAMES],
    tail: Option<(bool, usize)>,
    expected: Option<(bool, u64)>,
}

impl Click {
    pub(crate) fn new(rate_hz: u32) -> Self {
        Self {
            sounds: ClickSounds::new(rate_hz),
            samples: [0.; BLOCK_FRAMES],
            tail: None,
            expected: None,
        }
    }

    pub(crate) fn block(
        &mut self,
        grid: &BeatGrid,
        first: u64,
        frames: usize,
        count_in: bool,
        enabled: bool,
    ) -> Option<&[f32]> {
        if self.expected != Some((count_in, first)) || !enabled {
            self.tail = None;
        }
        self.expected = enabled.then_some((count_in, first + frames as u64));
        if !enabled {
            return None;
        }
        let mut next = grid.next_click(first);
        if self.tail.is_none() && next.is_none_or(|(frame, _)| frame >= first + frames as u64) {
            return None;
        }
        for (frame, out) in (first..).zip(&mut self.samples[..frames]) {
            if let Some((at, accent)) = next
                && frame == at
            {
                self.tail = Some((accent, 0));
                next = grid.next_click(frame + 1);
            }
            *out = if let Some((accent, offset)) = self.tail {
                let waveform = if accent {
                    self.sounds.accent()
                } else {
                    self.sounds.normal()
                };
                self.tail = (offset + 1 < waveform.len()).then_some((accent, offset + 1));
                waveform[offset]
            } else {
                0.
            };
        }
        Some(&self.samples[..frames])
    }
}

pub(crate) struct Renderer {
    pipe: RenderPipe,
    meters: Producer<MeterFrame>,
    signals: Arc<Signals>,
    current: Option<Box<Page>>,
    held: Option<Box<Page>>,
    offset: usize,
    expected: Option<u64>,
    epoch: u64,
    mixing: Mixing,
    native_mixing: Mixing,
    routing_position: Option<(u64, u64)>,
    routing_idle: bool,
    recover_score: bool,
    audition_blend: Ramp<1>,
    scratch: [[f32; 2]; BLOCK_FRAMES],
    preview: Option<PreviewRender>,
    peaks: MeterFrame,
    meter_frames: u32,
    meter_period: u32,
    rate_hz: u32,
    meter_due: bool,
    setup: Option<RenderSetup>,
    click: Click,
    fallback_frame: u64,
    midi_start_generation: u64,
    midi_committed_generation: u64,
    fallback_ns: Option<i64>,
    previous_playback_ns: Option<i64>,
    /// A Live stream plays this instead of the arrangement.
    live: Option<LiveSink>,
}

impl Renderer {
    pub fn new(
        pipe: RenderPipe,
        meters: Producer<MeterFrame>,
        signals: Arc<Signals>,
        rate_hz: u32,
    ) -> Self {
        Self {
            pipe,
            meters,
            signals,
            current: None,
            held: None,
            offset: 0,
            expected: None,
            epoch: 0,
            mixing: Mixing::new(rate_hz),
            native_mixing: Mixing::new(rate_hz),
            routing_position: None,
            routing_idle: false,
            recover_score: false,
            audition_blend: Ramp::default(),
            scratch: [[0.0; 2]; BLOCK_FRAMES],
            preview: None,
            peaks: MeterFrame::default(),
            meter_frames: 0,
            meter_period: (rate_hz / 30).max(1),
            rate_hz,
            meter_due: false,
            setup: None,
            click: Click::new(rate_hz),
            fallback_frame: 0,
            midi_start_generation: 0,
            midi_committed_generation: 0,
            fallback_ns: None,
            previous_playback_ns: None,
            live: None,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn pump_effects(&mut self) -> bool {
        if let Some(live) = &mut self.live {
            return live.pump_effects();
        }
        self.setup.as_mut().is_some_and(|setup| setup.graphs.pump())
    }

    pub(crate) fn set_live(&mut self, live: LiveSink) {
        self.live = Some(live);
    }

    pub(crate) fn set_preview(&mut self, preview: PreviewRender) {
        self.preview = Some(preview);
    }

    fn render_preview_only<T: Copy>(
        &mut self,
        out: &mut [T],
        channels: usize,
        convert: &impl Fn(f32) -> T,
        state: (u64, Gate),
    ) {
        let Some(preview) = &mut self.preview else {
            return;
        };
        for chunk in out.chunks_mut(BLOCK_FRAMES * channels) {
            let generation = self.signals.preview.generation();
            if self.signals.state() != state
                || self.signals.panic.load(Acquire)
                || self.signals.shutdown.load(Acquire)
                || !preview.has_audio(generation)
            {
                break;
            }
            let samples = &mut self.scratch[..chunk.len() / channels];
            samples.fill([0.0; 2]);
            let preview_rendered = preview.add(&self.signals.preview, generation, samples);
            if self.signals.committing_state() != state
                || self.signals.panic.load(Acquire)
                || self.signals.shutdown.load(Acquire)
                || self.signals.preview.generation() != generation
            {
                break;
            }
            for (dst, src) in chunk.chunks_exact_mut(channels).zip(samples) {
                for (output, input) in dst.iter_mut().zip(src) {
                    if input.is_finite() {
                        *output = convert(input.clamp(-1., 1.));
                    }
                }
            }
            if preview_rendered {
                self.signals.preview.mark_rendered(generation);
            }
        }
    }

    pub(crate) fn configure(&mut self, setup: RenderSetup) {
        self.midi_start_generation = self.signals.midi.generation.load(Acquire);
        self.midi_committed_generation = self.midi_start_generation;
        if self.signals.midi.manual.load(Relaxed) && setup.recording.is_none() {
            self.fallback_ns = Some(self.signals.midi.manual_ns.load(Relaxed));
        }
        self.setup = Some(setup);
    }

    pub(crate) fn clock_origin(&self) -> Option<Instant> {
        if let Some(live) = &self.live {
            return Some(live.clock_origin());
        }
        let setup = self.setup.as_ref()?;
        (setup.recording.is_some() || self.signals.midi.has_route()).then_some(setup.clock_origin)
    }

    pub(crate) fn rate_hz(&self) -> u32 {
        self.rate_hz
    }

    pub(crate) fn output_fault(&self, xrun: bool) {
        let (epoch, _) = self.signals.state();
        if !xrun && epoch != 0 && self.signals.audition_epoch.load(Acquire) == epoch {
            self.signals.audition_fault.store(epoch, Release);
            self.signals.fault(epoch);
        }
        if let Some(recording) = self
            .setup
            .as_ref()
            .and_then(|setup| setup.recording.as_ref())
        {
            recording.run.stop(if xrun {
                StopCause::OutputXrun
            } else {
                StopCause::Output
            });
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
            self.routing_position = None;
            self.recover_score = false;
            self.reset_routing();
            self.native_mixing.rearrange(None);
            self.audition_blend = Ramp::default();
            self.mixing.sequence = None;
            self.click.tail = None;
            self.click.expected = None;
            for track in &mut self.mixing.tracks {
                track.clear_clips();
            }
            self.peaks = MeterFrame {
                epoch,
                layout: self
                    .setup
                    .as_ref()
                    .map_or(0, |setup| setup.controls.layout.id),
                ..MeterFrame::default()
            };
            self.meter_frames = 0;
            self.meter_due = false;
        }
        true
    }

    fn reset_routing(&mut self) {
        if let Some(setup) = &mut self.setup {
            setup.graphs.reset();
        }
        self.routing_idle = false;
    }

    fn pause_monitor(&mut self) {
        if let Some(monitor) = self.setup.as_mut().and_then(|setup| setup.monitor.as_mut()) {
            monitor.pause();
        }
    }

    fn send_meter(&mut self) {
        if self.meter_due && self.meters.push(self.peaks).is_ok() {
            self.peaks.readings[..=self.peaks.track_count].fill(MeterReading::default());
            self.peaks.buses[..self.peaks.bus_count].fill(MeterReading::default());
            self.meter_due = false;
        }
    }

    fn starve(&mut self, epoch: u64) {
        if let Some(recording) = self
            .setup
            .as_ref()
            .and_then(|setup| setup.recording.as_ref())
        {
            recording.run.stop(StopCause::Starved);
        }
        if self.signals.transition(epoch, Gate::Running, Gate::Starved) {
            self.recover_score = true;
            self.signals.dropouts.fetch_add(1, Relaxed);
        }
    }

    fn render_audition<T: Copy>(
        &mut self,
        out: &mut [T],
        channels: usize,
        convert: impl Fn(f32) -> T,
        epoch: u64,
    ) {
        let ramp_frames = (self.rate_hz * 5).div_ceil(1000);
        let mut written = 0;
        let frames = out.len() / channels;
        while written < frames
            && self.signals.state() == (epoch, Gate::Running)
            && !self.signals.panic.load(Acquire)
            && !self.signals.shutdown.load(Acquire)
        {
            if self.current.is_none() {
                if !self.pipe.ready.peek().is_ok_and(|page| page.epoch <= epoch) {
                    self.starve(epoch);
                    break;
                }
                let Ok(page) = self.pipe.ready.pop() else {
                    break;
                };
                if page.epoch != epoch
                    || !page.audition
                    || self.expected.is_some_and(|offset| offset != page.first)
                {
                    self.recycle(page);
                    self.starve(epoch);
                    break;
                }
                self.current = Some(page);
                self.offset = 0;
            }
            let page = self.current.as_ref().expect("a comparison page is ready");
            let n = (frames - written)
                .min(BLOCK_FRAMES)
                .min(page.len - self.offset);
            let range = self.offset..self.offset + n;
            let target = if self.signals.audition_b.load(Acquire) {
                1.
            } else {
                0.
            };
            self.audition_blend.retarget([target], ramp_frames);
            let mut heard_b = false;
            for ((sample, &[al, ar]), &[bl, br]) in self.scratch[..n]
                .iter_mut()
                .zip(&page.samples[range.clone()])
                .zip(&page.auxiliary_samples[range])
            {
                let [b] = self.audition_blend.next();
                heard_b |= b > 0.;
                let a = 1. - b;
                *sample = [al * a + bl * b, ar * a + br * b];
            }
            // The audition mix is already through Master. Only the same final
            // safety/commit boundary as song playback may touch these samples.
            self.signals.committing_epoch.store(epoch, SeqCst);
            if self.signals.committing_state() != (epoch, Gate::Running)
                || self.signals.panic.load(Acquire)
                || self.signals.shutdown.load(Acquire)
            {
                self.signals.committing_epoch.store(0, SeqCst);
                break;
            }
            for (dst, [l, r]) in out[written * channels..(written + n) * channels]
                .chunks_exact_mut(channels)
                .zip(self.scratch[..n].iter().copied())
            {
                dst[0] = convert(l.clamp(-1., 1.));
                dst[1] = convert(r.clamp(-1., 1.));
            }
            self.offset += n;
            self.signals
                .set_position(epoch, page.position(self.offset), self.rate_hz);
            if heard_b && self.signals.audition_heard_b.load(Relaxed) != epoch {
                self.signals.audition_heard_b.store(epoch, Release);
            }
            self.signals.committing_epoch.store(0, SeqCst);
            written += n;
            if self.offset == page.len {
                let eof = page.eof;
                self.expected = Some(page.next);
                if eof {
                    self.signals.transition(epoch, Gate::Running, Gate::Ended);
                }
                let page = self.current.take().expect("finished comparison page");
                if !self.recycle(page) || eof {
                    break;
                }
            }
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn render(&mut self, out: &mut [f32], channels: usize) {
        self.render_into(out, channels, 0.0, |sample| sample, None);
    }

    pub fn render_into<T: Copy>(
        &mut self,
        out: &mut [T],
        channels: usize,
        silence: T,
        convert: impl Fn(f32) -> T,
        timestamp: Option<(i64, bool)>,
    ) {
        out.fill(silence);
        if channels < 2 {
            self.pause_monitor();
            return;
        }
        if let Some(live) = &mut self.live {
            live.render_into(out, channels, silence, convert, &self.signals, timestamp);
            return;
        }
        let frames = out.len() / channels;
        if let Some(preview) = &mut self.preview {
            preview.discard_stale(self.signals.preview.generation());
        }
        let (epoch, mode) = self.signals.state();
        if epoch != 0 && self.signals.audition_epoch.load(Acquire) == epoch {
            if self.prepare(epoch) && mode == Gate::Running {
                self.render_audition(out, channels, convert, epoch);
            }
            return;
        }
        let midi_signals = &self.signals.midi;
        let callback_frame = self.fallback_frame;
        self.fallback_frame += frames as u64;
        let (playback_ns, estimated) = timestamp.unwrap_or_else(|| {
            (
                self.fallback_ns
                    .unwrap_or_else(|| audio_offset_ns(callback_frame, self.rate_hz)),
                true,
            )
        });
        if timestamp.is_some() || self.fallback_ns.is_some() {
            self.fallback_ns =
                Some(playback_ns.saturating_add(audio_offset_ns(frames as u64, self.rate_hz)));
        }
        if midi_signals.manual.load(Relaxed) {
            midi_signals.manual_ns.store(
                playback_ns.saturating_add(audio_offset_ns(frames as u64, self.rate_hz)),
                Relaxed,
            );
        }
        if midi_signals.has_route() && frames != 0 {
            if estimated {
                midi_signals.estimated.store(true, Relaxed);
            }
            if let Some(previous) = self.previous_playback_ns
                && (playback_ns < previous || playback_ns.abs_diff(previous) > 2_000_000_000)
            {
                midi_signals.report_timing_fault();
            }
            self.previous_playback_ns = Some(playback_ns);
        } else {
            self.previous_playback_ns = None;
        }
        if !self.prepare(epoch) {
            self.pause_monitor();
            self.render_preview_only(out, channels, &convert, (epoch, mode));
            return;
        }
        self.send_meter();
        if frames == 0 {
            self.pause_monitor();
            return;
        }
        let playing = mode == Gate::Running;
        let monitor_only = matches!(mode, Gate::Stopped | Gate::Ended)
            && self
                .setup
                .as_ref()
                .is_some_and(|setup| setup.recording.is_none() && setup.monitor.is_some())
            && self.signals.monitor_mask.load() != [0; 2];
        let midi_only = matches!(
            mode,
            Gate::Stopped | Gate::Ended | Gate::Waiting | Gate::Starved
        ) && self
            .setup
            .as_ref()
            .is_some_and(|setup| setup.recording.is_none())
            && self.signals.midi.route().is_some_and(|route| route.monitor);
        if !playing && !monitor_only && !midi_only {
            if let Some(setup) = &mut self.setup {
                setup.midi.clear();
            }
            // There is no graph block to carry releases while the callback is idle.
            self.routing_idle = true;
            self.pause_monitor();
            self.render_preview_only(out, channels, &convert, (epoch, mode));
            return;
        }
        if self.routing_idle {
            self.reset_routing();
        }
        let mut written = 0;
        let mut midi_budget = MIDI_BLOCK_EVENTS;
        while written < frames {
            if written.is_multiple_of(BLOCK_FRAMES) {
                midi_budget = MIDI_BLOCK_EVENTS;
            }
            let recording = self
                .setup
                .as_ref()
                .and_then(|setup| setup.recording.as_ref());
            if let Some((recording, fault)) = recording.and_then(|recording| {
                recording
                    .capture
                    .as_ref()?
                    .fault()
                    .map(|fault| (recording, fault))
            }) {
                recording.run.report_input_fault(fault.stop_cause());
            }
            if let Some(recording) = recording.filter(|rec| rec.midi_tap.is_some())
                && let Some(fault) = self.signals.midi.fault_since(self.midi_start_generation)
            {
                recording.run.stop(fault);
            }
            if self.signals.panic.load(Acquire)
                || self.signals.shutdown.load(Acquire)
                || self.signals.state() != (epoch, mode)
                || recording.is_some_and(|recording| recording.run.cause().is_some())
            {
                break;
            }
            let elapsed =
                recording.map_or(0, |recording| recording.run.elapsed_frames.load(Relaxed));
            let count_end =
                recording.map_or(0, |recording| recording.run.schedule.count_in_frames());
            let count_in = elapsed < count_end;
            if playing && !count_in && self.current.is_none() {
                match self.pipe.ready.peek() {
                    Ok(page) if page.epoch > epoch => break,
                    Ok(_) => {}
                    Err(_) => {
                        self.starve(epoch);
                        break;
                    }
                }
                let Ok(mut next) = self.pipe.ready.pop() else {
                    break;
                };
                if next.epoch != epoch
                    || next.audition
                    || self.expected.is_some_and(|expected| {
                        expected
                            != next
                                .layout_change
                                .as_ref()
                                .map_or(next.first, |change| change.expected)
                    })
                {
                    self.recycle(next);
                    self.starve(epoch);
                    break;
                }
                if let Some(setup) = &mut self.setup
                    && let Some(controls) = &next.controls
                    && setup.controls.layout.id != controls.layout.id
                {
                    self.click.tail = None;
                    self.click.expected = None;
                    let reuse = next
                        .routing
                        .as_ref()
                        .is_none_or(|graphs| setup.graphs.reusable_with(graphs));
                    let slots = next
                        .layout_change
                        .as_ref()
                        .filter(|change| change.from == setup.controls.layout.id && reuse)
                        .map(|change| &change.slots[..controls.layout.tracks.len()]);
                    let change =
                        slots.map(|slots| (slots, setup.controls.as_ref(), controls.as_ref()));
                    self.mixing.rearrange(change);
                    if reuse && setup.graphs.native_monitor {
                        self.native_mixing.rearrange(change);
                    }
                    if !reuse && let Some(graphs) = next.routing.take() {
                        let old_latency = setup.graphs.latency();
                        if let Some(anchor) = next
                            .layout_change
                            .as_ref()
                            .and_then(|change| change.primed_at)
                        {
                            self.routing_position = Some((anchor, graphs.latency()));
                            // This graph already consumed its own entry chase during priming.
                            self.recover_score = false;
                        } else if old_latency != graphs.latency() {
                            self.routing_position = None;
                        }
                        next.retired_routing = Some(std::mem::replace(&mut setup.graphs, graphs));
                        self.native_mixing.rearrange(None);
                    }
                    // Recycle the last reference with the page, never release it in the callback.
                    next.retired_controls =
                        Some(std::mem::replace(&mut setup.controls, Arc::clone(controls)));
                    self.peaks = MeterFrame {
                        epoch,
                        layout: controls.layout.id,
                        ..MeterFrame::default()
                    };
                    self.meter_frames = 0;
                    self.meter_due = false;
                }
                self.current = Some(next);
                self.offset = 0;
            }
            let recording = self
                .setup
                .as_ref()
                .and_then(|setup| setup.recording.as_ref());
            let page = if playing && !count_in {
                self.current.as_deref()
            } else {
                None
            };
            let click_enabled = self.signals.click.load(Acquire);
            let position = page.map_or(elapsed, |page| page.position(self.offset));
            let limit = if self.signals.midi.has_route() {
                BLOCK_FRAMES - written % BLOCK_FRAMES
            } else {
                BLOCK_FRAMES
            };
            let mut n = (frames - written)
                .min(limit)
                .min((self.meter_period - self.meter_frames) as usize);
            if let Some(page) = page {
                n = n.min(page.len - self.offset);
                if (click_enabled || recording.is_some())
                    && let Some(range) = &page.loop_range
                {
                    n = n.min((range.end - position) as usize);
                }
            } else if count_in {
                n = n.min((count_end - elapsed) as usize);
            }
            let delay = self
                .setup
                .as_ref()
                .map_or(0, |setup| setup.graphs.latency());
            let (anchor, advanced) = self.routing_position.unwrap_or((position, 0));
            let leading = delay.saturating_sub(advanced);
            if page.is_some() && leading != 0 {
                n = n.min(leading as usize);
            }
            let audible = page.map_or(position, |page| {
                if delay == 0 {
                    position
                } else {
                    compensated_frame(page, anchor, advanced, delay)
                }
            });
            if let Some(range) = page
                .and_then(|page| page.transport_loop.as_ref())
                .filter(|range| range.contains(&audible))
            {
                n = n.min((range.end - audible) as usize);
            }
            let mut file_frames = 0;
            let mut writing = false;
            let mut suppress = [0; 2];
            if let Some(recording) = recording
                && page.is_some()
            {
                let (source_gate, source_n) = recording.run.schedule.gate(position, n);
                n = n.min(source_n);
                if source_gate {
                    suppress = recording.run.suppressed;
                }
                if leading == 0 {
                    (writing, n) = recording.run.schedule.gate(audible, n);
                    if writing {
                        file_frames = recording.run.recorded_frames.load(Relaxed);
                        n = n.min((recording.file_limit - file_frames) as usize);
                    }
                }
            }
            if n != 0 {
                let (standby, recording, monitor, midi_renderer, routing) = self
                    .setup
                    .as_mut()
                    .map_or((None, None, None, None, None), |setup| {
                        (
                            Some(setup.controls.as_ref()),
                            setup.recording.as_mut(),
                            setup.monitor.as_mut(),
                            Some(setup.midi.as_mut()),
                            Some(&mut setup.graphs),
                        )
                    });
                let controls = page.and_then(|page| page.controls.as_deref()).or(standby);
                let Some(controls) = controls else { break };
                self.peaks.track_count = controls.channels.tracks.len();
                self.peaks.bus_count = controls.layout.buses.len();
                let samples = &mut self.scratch[..n];
                self.peaks.serial = self.signals.meter_serial.fetch_add(1, Relaxed) + 1;
                let click_grid = if count_in {
                    recording
                        .as_ref()
                        .map(|recording| &recording.run.schedule.count_in_grid)
                } else {
                    controls.grid.as_ref()
                };
                let click = click_grid.and_then(|grid| {
                    self.click.block(
                        grid,
                        audible,
                        n,
                        count_in,
                        count_in || playing && leading == 0 && click_enabled,
                    )
                });
                let live = monitor.and_then(|monitor| monitor.render(n, frames, written == 0));
                let playback_ns =
                    playback_ns.saturating_add(audio_offset_ns(written as u64, self.rate_hz));
                let mut recording = recording;
                let mut midi_renderer = midi_renderer;
                let midi_generation = self.signals.midi.generation.load(Acquire);
                let route = self.signals.midi.route().and_then(|route| {
                    let slot = controls
                        .layout
                        .tracks
                        .iter()
                        .position(|&id| id == route.track)?;
                    Some((route, slot))
                });
                let midi = midi_renderer.as_deref_mut().and_then(|midi| {
                    let Some((route, slot)) = route else {
                        midi.clear();
                        return None;
                    };
                    midi.render(
                        route,
                        &self.signals.midi,
                        MidiBlock {
                            playback_ns,
                            stream_frame: elapsed,
                            voice_frame: callback_frame + written as u64,
                            rate_hz: self.rate_hz,
                            len: n,
                            monitor: route.monitor,
                            instrument: controls.is_plugin_instrument(slot),
                            generation: midi_generation,
                        },
                        &mut midi_budget,
                        recording
                            .as_deref_mut()
                            .and_then(|rec| rec.midi_playback.as_mut()),
                    )
                    .map(|output| (slot, output))
                });
                let midi_route = midi.and_then(|_| {
                    route
                        .filter(|(route, _)| route.monitor)
                        .map(|(route, _)| (route.sequence, midi_generation))
                });
                let using_midi =
                    midi.is_some() || recording.as_ref().is_some_and(|rec| rec.midi_tap.is_some());
                let clock = if let Some(page) = page {
                    AutomationClock::Moving {
                        page,
                        anchor: if delay == 0 { position } else { anchor },
                        advanced: if delay == 0 { 0 } else { advanced },
                        direct_delay: None,
                    }
                } else if controls.tables.is_none() && !controls.has_built_ins {
                    AutomationClock::Held { frame: 0 }
                } else {
                    let frame = self
                        .signals
                        .position(epoch)
                        .filter(|&(_, hz)| hz == self.rate_hz)
                        .map_or_else(
                            || {
                                crate::frame_at(
                                    self.signals.automation_anchor_ticks.load(Acquire),
                                    self.rate_hz,
                                )
                            },
                            |(frame, _)| frame,
                        );
                    AutomationClock::Held { frame }
                };
                let mut block = MixBlock {
                    clock,
                    page: page.map(|page| (page, self.offset)),
                    controls,
                    live,
                    midi,
                    midi_route,
                    suppressed: suppress,
                    click,
                    grid: controls.grid.as_ref(),
                    position,
                    recording: recording.is_some(),
                };
                let mut direct = None;
                let (ready, latency) = if let Some(graphs) = routing {
                    let latency = graphs.latency();
                    if graphs.native_monitor {
                        let monitor = block.live.take();
                        let (native_midi, native_midi_route) = graphs.take_native_midi(&mut block);
                        if monitor.is_some() || native_midi.is_some() || graphs.native.is_some() {
                            direct = Some((
                                graphs.native.as_deref_mut(),
                                MixBlock {
                                    clock: match clock {
                                        AutomationClock::Moving {
                                            page,
                                            anchor,
                                            advanced,
                                            ..
                                        } => AutomationClock::Moving {
                                            page,
                                            anchor,
                                            advanced,
                                            direct_delay: Some(latency),
                                        },
                                        held => held,
                                    },
                                    page: None,
                                    live: monitor,
                                    midi: native_midi,
                                    midi_route: native_midi_route,
                                    suppressed: [0; 2],
                                    click: None,
                                    ..block
                                },
                            ));
                        }
                    }
                    (
                        device_mix(
                            &mut self.mixing,
                            graphs.playback.as_deref_mut(),
                            block,
                            samples,
                            &mut self.peaks,
                            self.recover_score,
                        ),
                        latency,
                    )
                } else {
                    (self.mixing.mix(block, samples, &mut self.peaks), 0)
                };
                if !ready {
                    break;
                }
                if let Some((graph, block)) = direct {
                    let mut direct_samples = [[0.; 2]; BLOCK_FRAMES];
                    if device_mix(
                        &mut self.native_mixing,
                        graph,
                        block,
                        &mut direct_samples[..n],
                        &mut self.peaks,
                        false,
                    ) {
                        for (out, [left, right]) in samples.iter_mut().zip(direct_samples) {
                            out[0] += left;
                            out[1] += right;
                        }
                    }
                }
                let preview_generation = self.signals.preview.generation();
                let mut preview_samples;
                let preview = if let Some(preview) = self
                    .preview
                    .as_mut()
                    .filter(|preview| preview.has_audio(preview_generation))
                {
                    preview_samples = [[0.; 2]; BLOCK_FRAMES];
                    preview
                        .add(
                            &self.signals.preview,
                            preview_generation,
                            &mut preview_samples[..n],
                        )
                        .then_some(&preview_samples[..n])
                } else {
                    None
                };
                // A claim survives Stop/Panic racing the final check. Publish time,
                // position and audio on the same side of that boundary.
                self.signals.committing_epoch.store(epoch, SeqCst);
                if self.signals.committing_state() != (epoch, mode)
                    || self.signals.panic.load(Acquire)
                    || self.signals.shutdown.load(Acquire)
                    || recording.as_ref().is_some_and(|recording| {
                        if let Some(fault) = recording
                            .capture
                            .as_ref()
                            .and_then(|capture| capture.fault())
                        {
                            recording.run.report_input_fault(fault.stop_cause());
                        }
                        if recording.midi_tap.is_some()
                            && let Some(fault) =
                                self.signals.midi.fault_since(self.midi_start_generation)
                        {
                            recording.run.stop(fault);
                        }
                        recording.run.cause().is_some()
                    })
                    || using_midi
                        && midi_renderer
                            .as_deref()
                            .is_some_and(|midi| !midi.still_current(&self.signals.midi))
                {
                    self.signals.committing_epoch.store(0, SeqCst);
                    break;
                }
                let recording_transport = recording.is_some();
                if let Some(recording) = recording {
                    let Ok(commit_slot) = recording.commits.write_chunk_uninit(1) else {
                        recording.run.stop(StopCause::CommitOverflow);
                        self.signals.committing_epoch.store(0, SeqCst);
                        break;
                    };
                    let mut midi_events = 0;
                    let mut midi_reset = false;
                    if let (Some(tap), Some(midi)) = (&mut recording.midi_tap, midi_renderer) {
                        let count = midi.tap(delay).count();
                        let Ok(tap_slots) = tap.write_chunk_uninit(count) else {
                            let generation = self.signals.midi.generation.load(Acquire);
                            self.signals.midi.overflow(generation, count);
                            midi.clear();
                            recording.run.stop(StopCause::MidiOverflow);
                            self.signals.committing_epoch.store(0, SeqCst);
                            break;
                        };
                        // Publish the complete batch before releasing the commit.
                        debug_assert!(count <= MIDI_BLOCK_EVENTS);
                        midi_events = tap_slots.fill_from_iter(midi.tap(delay)) as u16;
                        midi_reset = self.midi_committed_generation != midi.generation();
                        self.midi_committed_generation = midi.generation();
                    }
                    let block = CommitBlock {
                        stream_frame: elapsed,
                        playback_ns,
                        frames: n,
                        writing,
                        callback_start: written == 0,
                        midi_events,
                        midi_reset,
                    };
                    commit_slot.fill_from_iter([block]);
                    let end = elapsed + n as u64;
                    recording.run.elapsed_frames.store(end, Release);
                    if estimated {
                        recording.run.output_estimated.store(true, Relaxed);
                    }
                    if recording.midi_tap.is_some() && self.signals.midi.estimated.load(Relaxed) {
                        recording.run.input_estimated.store(true, Relaxed);
                    }
                    if writing {
                        file_frames += n as u64;
                        recording.run.last_write_end.store(end, Release);
                        recording.run.recorded_frames.store(file_frames, Release);
                        if file_frames == recording.file_limit {
                            recording.run.stop(StopCause::SizeLimit);
                        }
                    }
                }
                controls.layout.overloads.record(&self.peaks);
                let preview =
                    preview.filter(|_| self.signals.preview.generation() == preview_generation);
                if let Some(preview) = preview {
                    for (sample, &[left, right]) in samples.iter_mut().zip(preview) {
                        sample[0] += left;
                        sample[1] += right;
                    }
                }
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
                if preview.is_some() {
                    self.signals.preview.mark_rendered(preview_generation);
                }
                if non_finite != 0 {
                    self.signals.non_finite.fetch_add(non_finite, Relaxed);
                }
                if let Some(page) = page {
                    self.recover_score = false;
                    self.offset += n;
                    let position = if latency == 0 {
                        page.position(self.offset)
                    } else {
                        let (anchor, elapsed) = self
                            .routing_position
                            .get_or_insert((page.position(self.offset - n), 0));
                        *elapsed += n as u64;
                        let position = compensated_frame(page, *anchor, *elapsed, latency);
                        if recording_transport {
                            position
                        } else {
                            position.min(page.song_end)
                        }
                    };
                    self.signals.set_position(epoch, position, self.rate_hz);
                    if self.offset == n {
                        self.signals
                            .rendered_layout
                            .store(self.peaks.layout, Release);
                    }
                }
                self.signals.committing_epoch.store(0, SeqCst);
                written += n;
                self.meter_frames += n as u32;
            }
            let finished = page.is_some_and(|page| self.offset == page.len);
            let eof = finished
                && page.is_some_and(|page| {
                    page.eof
                        && !self.pipe.ready.peek().is_ok_and(|next| {
                            next.epoch == epoch
                                && next
                                    .layout_change
                                    .as_ref()
                                    .map_or(next.first, |change| change.expected)
                                    == page.next
                                && next.len != 0
                        })
                });
            if self.meter_frames == self.meter_period || eof {
                self.meter_frames = 0;
                self.meter_due = true;
                self.send_meter();
            }
            if finished && let Some(page) = self.current.take() {
                self.expected = Some(page.next);
                if eof {
                    if let Some(recording) = self
                        .setup
                        .as_ref()
                        .and_then(|setup| setup.recording.as_ref())
                    {
                        recording.run.stop(StopCause::ScheduleEnd);
                    }
                    self.signals
                        .rendered_layout
                        .store(self.peaks.layout, Release);
                    let waiting_for_layout = || {
                        let pending = self.signals.arrangement.load(Acquire);
                        pending != 0 && pending != self.peaks.layout
                    };
                    let next = if waiting_for_layout() {
                        Gate::Waiting
                    } else {
                        Gate::Ended
                    };
                    if self.signals.transition(epoch, Gate::Running, next)
                        && next == Gate::Ended
                        && waiting_for_layout()
                    {
                        // The client can reserve a new layout concurrently with the last block.
                        self.signals.transition(epoch, Gate::Ended, Gate::Waiting);
                    }
                }
                if !self.recycle(page) || eof {
                    break;
                }
            } else if n == 0 {
                break;
            }
        }
        if written != frames {
            self.pause_monitor();
            self.render_preview_only(
                &mut out[written * channels..],
                channels,
                &convert,
                (epoch, mode),
            );
        }
    }
}

#[cfg(test)]
mod instrument_tests {
    use super::*;
    use crate::instrument::{EventKind, EventLayer, SourceEvent};

    #[test]
    fn tempo_map_click_observes_half_open_blocks_and_restarts_after_seek() {
        use foil_project::time::{MeterChange, TempoMap, TempoPoint, TempoRate, Transition};
        let map = TempoMap::new(
            vec![
                TempoPoint::new(0, TempoRate::from_bpm(120.).unwrap(), Transition::Hold),
                TempoPoint::new(7680, TempoRate::from_bpm(60.).unwrap(), Transition::Hold),
            ],
            vec![
                MeterChange::new(1, 4, 4).unwrap(),
                MeterChange::new(3, 6, 8).unwrap(),
            ],
        )
        .unwrap();
        for rate in [44_100, 48_000] {
            let grid = BeatGrid::new(rate, &map);
            let mut click = Click::new(rate);
            let sounds = ClickSounds::new(rate);
            let first = u64::from(rate) * 4;
            assert!(click.block(&grid, first - 1, 1, false, true).is_none());
            assert_eq!(
                click.block(&grid, first, 32, false, true).unwrap(),
                &sounds.accent()[..32]
            );
            assert_eq!(
                click.block(&grid, first + 32, 32, false, true).unwrap(),
                &sounds.accent()[32..64]
            );
            let second = first + u64::from(rate) / 2;
            assert!(click.block(&grid, second - 1, 1, false, true).is_none());
            assert_eq!(
                click.block(&grid, second, 32, false, true).unwrap(),
                &sounds.normal()[..32]
            );
            assert_eq!(
                click.block(&grid, first, 32, false, true).unwrap(),
                &sounds.accent()[..32]
            );
        }
    }

    #[test]
    fn au_instrument_render_direct_keeps_au_events_on_standard_without_slot_mirror() {
        let graphs = EffectGraphs::new(None, None, true, true).unwrap();
        let controls = Coefficients::new(&MixState::default(), 48_000);
        let events = [SourceEvent {
            offset: 3,
            source: EventLayer::Live,
            event: EventKind::Message(crate::MidiMessage::from_bytes(&[0x90, 60, 100]).unwrap()),
        }];
        let mut block = MixBlock {
            clock: AutomationClock::Held { frame: 0 },
            page: None,
            controls: &controls,
            live: None,
            midi: Some((0, MidiOutput::Instrument(&events))),
            midi_route: Some((2, 1)),
            suppressed: [0; 2],
            click: None,
            grid: controls.grid.as_ref(),
            position: 0,
            recording: false,
        };
        let (direct, direct_route) = graphs.take_native_midi(&mut block);
        assert!(direct.is_none() && direct_route.is_none());
        let Some((0, MidiOutput::Instrument(standard))) = block.midi else {
            panic!("AU events must stay on the Standard route");
        };
        assert_eq!(standard, &events);
        assert_eq!(block.midi_route, Some((2, 1)));

        block.midi = Some((0, MidiOutput::Piano(&[0.25])));
        let (direct, direct_route) = graphs.take_native_midi(&mut block);
        let Some((0, MidiOutput::Piano(samples))) = direct else {
            panic!("Foil Piano still uses native routing without an AU mirror");
        };
        assert_eq!(samples, &[0.25]);
        assert_eq!(direct_route, Some((2, 1)));
        assert!(block.midi.is_none() && block.midi_route.is_none());
    }
}
