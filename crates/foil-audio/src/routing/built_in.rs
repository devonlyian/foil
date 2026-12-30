//! Runs a built-in effect on the audio thread. Only [`BuiltIn::new`] allocates.

use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering::SeqCst},
};

use foil_dsp::dynamics::{
    Compressor, CompressorSettings, DeEsser, DeEsserSettings, Gate, GateSettings, Limiter,
    LimiterQuality, TruePeak, look_ahead_frames,
};
use foil_dsp::equalizer::{
    BANDS, Band, CONTROL_FRAMES, DynamicEqualizer, Dynamics, LinearPhase, Placement, Shape,
};
use foil_dsp::spatial::{ECHO_LIMIT_SECONDS, Echo, EchoSettings, Reverb, ReverbSettings};
use foil_project::session::{
    DeviceId,
    effects::{BuiltInEffect, EffectParameter, LONGEST_DELAY_SECONDS, Scale, delay_seconds},
};

use super::{CurveTable, DeviceCurves, Insert, Processing, TransportClock};
use crate::EffectMonitor;
use crate::recording::BeatGrid;

/// Parameters ahead of the first band, and in each band.
const GLOBAL: usize = 2;
const BAND_ITEMS: usize = 11;
/// The bit of [`BuiltIn::dirty`] for the output gain. The bits below it are the bands.
const GAIN: u32 = 1 << BANDS;
const ALL_DIRTY: u32 = GAIN | (GAIN - 1);
// The time the project allows is the time the DSP can keep.
const _: () = assert!(LONGEST_DELAY_SECONDS == ECHO_LIMIT_SECONDS);

struct Value {
    parameter: EffectParameter,
    logarithmic: bool,
    stepped: bool,
    /// What the DSP hears.
    current: f32,
    /// What it moves to without a curve.
    target: f32,
    /// What [`BuiltIn::stage`] read and [`BuiltIn::sync`] has yet to apply.
    staged: f32,
    /// Frames left until `current` reaches `target`.
    remaining: u32,
    /// The index of the curve that moves this parameter among those of its device.
    curve: Option<usize>,
}

impl Value {
    fn bit(&self) -> u32 {
        self.parameter.band().map_or(GAIN, |band| 1 << band)
    }

    fn snap(&mut self) {
        self.current = self.target;
        self.remaining = 0;
    }

    /// Moves `frames` along the ramp: in equal steps, or equal ratios on a logarithmic scale.
    fn advance(&mut self, frames: u32) {
        if self.remaining <= frames {
            self.snap();
            return;
        }
        let part = frames as f32 / self.remaining as f32;
        self.current = if self.logarithmic {
            self.current * (self.target / self.current).powf(part)
        } else {
            self.current + (self.target - self.current) * part
        };
        self.remaining -= frames;
    }
}

struct Eq {
    linear: Option<LinearPhase>,
    realtime: DynamicEqualizer,
}

impl Eq {
    fn new(values: &[Value], processing: Processing) -> Self {
        let mut realtime = DynamicEqualizer::new(processing.rate_hz);
        let linear = (!processing.direct && values[1].current == 1.).then(|| {
            let (bands, _) = values[GLOBAL..].as_chunks::<BAND_ITEMS>();
            LinearPhase::new(
                processing.rate_hz,
                std::array::from_fn(|i| band(&bands[i])),
                std::array::from_fn(|i| dynamics(&bands[i])),
                &mut realtime,
            )
        });
        Self { linear, realtime }
    }

    fn set_band(&mut self, index: usize, values: &[Value; BAND_ITEMS]) {
        let (filter, dynamics) = (band(values), dynamics(values));
        if let Some(linear) = &mut self.linear {
            linear.set_band(index, filter, dynamics, &mut self.realtime);
        } else {
            self.realtime.set_band(index, filter, dynamics);
        }
    }

    fn reset(&mut self) {
        if let Some(linear) = &mut self.linear {
            linear.reset(&mut self.realtime);
        } else {
            self.realtime.reset();
        }
    }

    /// The dynamic bands hear `side`, or else the input, which `dry` holds late if the phase is
    /// linear.
    fn process(&mut self, block: &mut [[f32; 2]], dry: &[[f32; 2]], side: Option<&[[f32; 2]]>) {
        if let Some(linear) = &mut self.linear {
            linear.process(block, side.unwrap_or(dry), &mut self.realtime);
        } else if let Some(side) = side {
            self.realtime.process_with_detector(block, side);
        } else {
            self.realtime.process(block);
        }
    }
}

// Both modes have the same latency. Replacing the whole graph here would
// discard unrelated upstream filter tails and compressor envelopes.
struct LimiterPair {
    modes: [Limiter; 2],
    high: Blend,
    warmup: usize,
}

impl LimiterPair {
    fn new(rate: u32, quality: f32) -> Self {
        let modes = [LimiterQuality::Standard, LimiterQuality::HighQuality]
            .map(|quality| Limiter::with_quality(rate, quality));
        debug_assert_eq!(modes[0].latency(), modes[1].latency());
        Self {
            modes,
            high: Blend {
                wet: quality,
                target: quality,
                remaining: 0,
            },
            warmup: 0,
        }
    }

    fn latency(&self) -> usize {
        self.modes[0].latency()
    }

    fn reset(&mut self) {
        self.high.snap();
        self.warmup = 0;
        self.modes[self.high.target as usize].reset();
    }

    fn set(&mut self, values: &[Value], ramp: u32) {
        let quality = values[3].current;
        if quality != self.high.target {
            self.high.target = quality;
            if ramp == 0 {
                self.reset();
            } else if self.warmup != 0 {
                // Reversed before the first mixed frame: the old mode is still playing.
                self.high.snap();
                self.warmup = 0;
            } else {
                if self.high.remaining == 0 {
                    self.modes[quality as usize].reset();
                    self.warmup = self.latency();
                }
                self.high.remaining = ramp;
            }
        }
        for (index, mode) in self.modes.iter_mut().enumerate() {
            if self.high.remaining != 0 || index == quality as usize {
                mode.set(
                    values[0].current + values[4].current,
                    values[1].current,
                    values[2].current,
                );
            }
        }
    }

    fn process(&mut self, block: &mut [[f32; 2]]) {
        if self.high.remaining == 0 {
            self.modes[self.high.target as usize].process(block);
            return;
        }
        let mut hq = [[0.; 2]; CONTROL_FRAMES];
        let hq = &mut hq[..block.len()];
        hq.copy_from_slice(block);
        self.modes[0].process(block);
        self.modes[1].process(hq);
        for (frame, high) in block.iter_mut().zip(hq) {
            let weight = if self.warmup != 0 {
                self.warmup -= 1;
                self.high.wet
            } else {
                self.high.next()
            };
            for (sample, &mut value) in frame.iter_mut().zip(high) {
                *sample = *sample * (1. - weight) + value * weight;
            }
        }
    }

    fn take_reduction_db(&mut self) -> f32 {
        self.modes[0]
            .take_reduction_db()
            .max(self.modes[1].take_reduction_db())
    }
}

enum Dsp {
    Equalizer(Box<Eq>),
    Compressor(Compressor),
    Gate(Box<Gate>),
    DeEsser(Box<DeEsser>),
    Limiter(Box<LimiterPair>),
    Reverb(Box<Reverb>),
    Echo(Box<Echo>),
}

impl Dsp {
    fn reset(&mut self) {
        match self {
            Self::Equalizer(eq) => eq.reset(),
            Self::Compressor(compressor) => compressor.reset(),
            Self::Gate(gate) => gate.reset(),
            Self::DeEsser(de_esser) => de_esser.reset(),
            Self::Limiter(limiter) => limiter.reset(),
            Self::Reverb(reverb) => reverb.reset(),
            Self::Echo(echo) => echo.reset(),
        }
    }
}

/// A share that ramps: of the processed signal in the output, which crossfades a bypass, or of
/// the detector's signal.
struct Blend {
    wet: f32,
    target: f32,
    remaining: u32,
}

impl Blend {
    fn snap(&mut self) {
        self.wet = self.target;
        self.remaining = 0;
    }

    fn next(&mut self) -> f32 {
        if self.remaining != 0 {
            self.wet += (self.target - self.wet) / self.remaining as f32;
            self.remaining -= 1;
        }
        self.wet
    }
}

pub(crate) struct BuiltIn {
    pub(crate) slot: usize,
    device: DeviceId,
    /// Frames of delay between the timeline and what this effect hears.
    latency_before: usize,
    /// In the order of the effect's parameters.
    values: Box<[Value]>,
    staged_bypass: bool,
    blend: Blend,
    /// The share of what the detector hears, which replaces the output while listening to it.
    listen: Blend,
    dsp: Dsp,
    dry: super::Delay,
    /// Keeps a sidechain in line with what the detector of a linear-phase EQ would hear. A gate
    /// has none: its detector is meant to hear sooner than its input arrives.
    side: super::Delay,
    peaks: Option<Box<[TruePeak; 2]>>,
    /// The linear output gain.
    gain: f32,
    /// The tempo a delay was last set for.
    bpm: f64,
    /// The parts of the DSP whose values changed.
    dirty: u32,
    /// Nothing has played since the start or a reset, so there is nothing to ramp from.
    fresh: bool,
    /// Length of the ramp back to a parameter's own value when its curve goes away.
    ramp_frames: u32,
    table: Arc<CurveTable>,
    revision: u64,
    curves: Arc<[DeviceCurves]>,
    /// Where this device's curves are in `curves`.
    entry: Option<usize>,
}

impl BuiltIn {
    pub(crate) fn new(
        insert: &Insert,
        slot: usize,
        latency_before: usize,
        processing: Processing,
        table: &Arc<CurveTable>,
        budget: &mut usize,
    ) -> Result<Self, String> {
        let effect = insert
            .unit
            .key()
            .built_in()
            .expect("only built-in effects run in the engine");
        let values: Box<[Value]> = effect
            .parameters()
            .map(|parameter| {
                let value = insert
                    .unit
                    .setting(parameter)
                    .expect("the session validates built-in settings");
                let scale = parameter.spec().scale;
                Value {
                    parameter,
                    logarithmic: scale == Scale::Logarithmic,
                    stepped: scale == Scale::Stepped,
                    current: value,
                    target: value,
                    staged: value,
                    remaining: 0,
                    curve: None,
                }
            })
            .collect();
        let dsp = match effect {
            BuiltInEffect::Equalizer => Dsp::Equalizer(Box::new(Eq::new(&values, processing))),
            BuiltInEffect::Compressor => Dsp::Compressor(Compressor::new(processing.rate_hz)),
            BuiltInEffect::Gate => Dsp::Gate(Box::new(Gate::new(processing.rate_hz))),
            BuiltInEffect::DeEsser => Dsp::DeEsser(Box::new(DeEsser::new(processing.rate_hz))),
            BuiltInEffect::Limiter => Dsp::Limiter(Box::new(LimiterPair::new(
                processing.rate_hz,
                values[3].current,
            ))),
            BuiltInEffect::Reverb => Dsp::Reverb(Box::new(Reverb::new(processing.rate_hz))),
            BuiltInEffect::Delay => Dsp::Echo(Box::new(Echo::new(processing.rate_hz))),
        };
        let latency = match &dsp {
            Dsp::Limiter(limiter) => limiter.latency(),
            Dsp::Equalizer(eq) => eq.linear.as_ref().map_or(0, LinearPhase::latency),
            Dsp::Gate(_) if values[7].current == 1. && !processing.direct => {
                look_ahead_frames(processing.rate_hz)
            }
            Dsp::Gate(_) | Dsp::DeEsser(_) | Dsp::Compressor(_) | Dsp::Reverb(_) | Dsp::Echo(_) => {
                0
            }
        };
        let wet = if insert.bypassed { 0. } else { 1. };
        let (revision, curves) = table.read();
        let mut built_in = Self {
            slot,
            device: insert.device,
            latency_before,
            values,
            staged_bypass: insert.bypassed,
            blend: Blend {
                wet,
                target: wet,
                remaining: 0,
            },
            listen: Blend {
                wet: 0.,
                target: 0.,
                remaining: 0,
            },
            dry: super::Delay::new(latency, budget)?,
            side: super::Delay::new(
                if insert.unit.sidechain().is_some() && !matches!(dsp, Dsp::Gate(_)) {
                    latency
                } else {
                    0
                },
                budget,
            )?,
            dsp,
            peaks: (effect == BuiltInEffect::Limiter && processing.feeds_monitors())
                .then(Box::default),
            gain: 1.,
            bpm: 0.,
            dirty: ALL_DIRTY,
            fresh: true,
            ramp_frames: ((processing.rate_hz + 100) / 200).max(1),
            table: Arc::clone(table),
            revision,
            curves,
            entry: None,
        };
        built_in.assign_curves();
        Ok(built_in)
    }

    /// The delay this effect adds, bypassed or not.
    pub(crate) fn latency(&self) -> usize {
        self.dry.samples.len()
    }

    pub(crate) fn reset(&mut self) {
        self.dsp.reset();
        self.dry.reset();
        self.side.reset();
        if let Some(peaks) = &mut self.peaks {
            for peak in peaks.iter_mut() {
                peak.reset();
            }
        }
        self.fresh = true;
    }

    /// Reads new values without applying them, so the caller can first check that they belong
    /// together.
    pub(crate) fn stage(&mut self, values: &[AtomicU32], bypassed: bool) {
        debug_assert_eq!(values.len(), self.values.len());
        for (value, staged) in self.values.iter_mut().zip(values) {
            value.staged = f32::from_bits(staged.load(SeqCst));
        }
        self.staged_bypass = bypassed;
    }

    /// Applies the staged values over `frames`, at once if that is 0 or nothing has played.
    pub(crate) fn sync(&mut self, frames: u32) {
        let frames = if self.fresh { 0 } else { frames };
        for value in &mut self.values {
            if value.target == value.staged {
                continue;
            }
            value.target = value.staged;
            if value.curve.is_some() {
                continue;
            }
            if frames == 0 || value.stepped {
                value.snap();
                self.dirty |= value.bit();
            } else {
                value.remaining = frames;
            }
        }
        let wet = if self.staged_bypass { 0. } else { 1. };
        if self.blend.target != wet {
            self.blend.target = wet;
            self.blend.remaining = frames;
        }
        if frames == 0 {
            self.blend.snap();
        }
    }

    /// `song_frame` gives the song position that the frame at an offset of `block` plays, for
    /// material with a delay ahead of it. Values change only where the sample clock is a multiple
    /// of [`CONTROL_FRAMES`], so the output does not depend on how the callbacks split the song.
    /// A `monitor` that is on gets what goes in and comes out, bypassed or not. The detector hears
    /// `side`, as long as `block`, in place of it.
    pub(crate) fn process(
        &mut self,
        clock: TransportClock,
        grid: &BeatGrid,
        block: &mut [[f32; 2]],
        side: Option<&[[f32; 2]]>,
        song_frame: &dyn Fn(usize, u64) -> u64,
        monitor: Option<&EffectMonitor>,
    ) {
        let monitor = monitor.filter(|monitor| monitor.enabled());
        if let Some(monitor) = monitor {
            if self.fresh {
                monitor.restart();
            }
            monitor.write_input(block);
            if let Some(peaks) = &mut self.peaks {
                monitor.record_input(peaks[0].process(block));
            } else if matches!(self.dsp, Dsp::Compressor(_)) {
                // The dot on the curve shows what the compressor reacts to.
                monitor.record_input(
                    side.unwrap_or(block)
                        .iter()
                        .flatten()
                        .fold(0_f32, |peak, x| peak.max(x.abs())),
                );
            }
        }
        let listen = if monitor.is_some_and(EffectMonitor::listening) {
            1.
        } else {
            0.
        };
        if self.listen.target != listen {
            self.listen.target = listen;
            self.listen.remaining = self.ramp_frames;
        }
        if self.fresh {
            self.listen.snap();
        }
        let synced = matches!(self.dsp, Dsp::Echo(_));
        let before = self.latency_before as u64;
        let mut offset = 0;
        while offset < block.len() {
            let phase = ((clock.sample + offset as u64) % CONTROL_FRAMES as u64) as usize;
            let mut end = block.len().min(offset + CONTROL_FRAMES - phase);
            let control = self.fresh || phase == 0;
            if synced {
                // A delay also changes on the very frame of a new tempo.
                let position = song_frame(offset, before);
                let changes = position
                    .checked_sub(1)
                    .is_some_and(|last| grid.next_boundary(last) == Some(position));
                if control || changes {
                    let bpm = grid.bpm_at_frame(position);
                    if self.bpm != bpm {
                        self.bpm = bpm;
                        self.dirty |= GAIN;
                    }
                }
                if let Some(next) = grid.next_boundary(position) {
                    end = end.min(offset.saturating_add((next - position) as usize));
                }
            }
            if control {
                self.control(grid, offset, song_frame);
            } else if self.dirty != 0 {
                self.apply(false);
            }
            self.render(&mut block[offset..end], side.map(|side| &side[offset..end]));
            offset = end;
        }
        let (level, reduction) = match &mut self.dsp {
            Dsp::Compressor(compressor) => (None, compressor.take_reduction_db()),
            Dsp::Gate(gate) => (Some(gate.take_level()), gate.reduction_db()),
            Dsp::DeEsser(de_esser) => (Some(de_esser.take_level()), de_esser.reduction_db()),
            Dsp::Limiter(limiter) => (None, limiter.take_reduction_db()),
            Dsp::Equalizer(_) | Dsp::Reverb(_) | Dsp::Echo(_) => (None, 0.),
        };
        if let Some(monitor) = monitor {
            if let Dsp::Equalizer(eq) = &self.dsp {
                monitor.record_bands(eq.realtime.movements());
            }
            let reduction = if self.blend.wet > 0. { reduction } else { 0. };
            if matches!(self.dsp, Dsp::Gate(_)) {
                monitor.set_reduction(reduction);
            } else {
                monitor.record_reduction(reduction);
            }
            // After the reduction, so that a reader who sees this level has the reduction with it.
            if let Some(level) = level {
                monitor.record_input(level.max(f32::MIN_POSITIVE));
            }
            if let Some(peaks) = &mut self.peaks {
                monitor.record_output(peaks[1].process(block));
            }
            monitor.write_output(block);
        }
    }

    /// Finds the curve of each parameter in the table that was last read.
    fn assign_curves(&mut self) {
        self.entry = self
            .curves
            .iter()
            .position(|entry| entry.device == self.device);
        let curves = self.entry.map(|entry| &self.curves[entry].curves);
        for value in &mut self.values {
            let address = value.parameter.address();
            let curve = curves.and_then(|curves| {
                curves
                    .binary_search_by_key(&address, |&(address, _)| address)
                    .ok()
            });
            if value.curve.is_some() && curve.is_none() && value.current != value.target {
                if value.stepped {
                    value.snap();
                    self.dirty |= value.bit();
                } else {
                    value.remaining = self.ramp_frames;
                }
            }
            value.curve = curve;
        }
    }

    /// Takes a newly published table. A held lock is tried again at the next control point.
    fn refresh_curves(&mut self) {
        if self.table.revision() != self.revision
            && let Some((revision, curves)) = self.table.try_read()
        {
            self.revision = revision;
            // The table keeps what it has published, so this never frees on the audio thread.
            self.curves = curves;
            self.assign_curves();
        }
    }

    /// Sets the values for the frames from `offset` to the next control point.
    fn control(&mut self, grid: &BeatGrid, offset: usize, song_frame: &dyn Fn(usize, u64) -> u64) {
        self.refresh_curves();
        let fresh = std::mem::take(&mut self.fresh);
        if fresh {
            self.blend.snap();
            self.dirty = ALL_DIRTY;
        }
        let entry = self.entry.map(|entry| &self.curves[entry]);
        let before = self.latency_before as u64;
        let linear = matches!(&self.dsp, Dsp::Equalizer(eq) if eq.linear.is_some());
        let (input, output) = entry.map_or((0., 0.), |_| {
            let input = grid.pulse_at_frame(song_frame(offset, before));
            let output = if linear {
                grid.pulse_at_frame(song_frame(offset, before + self.latency() as u64))
            } else {
                input
            };
            (input, output)
        });
        let mut update = |value: &mut Value, pulse| {
            let previous = value.current;
            if let (Some(entry), Some(curve)) = (entry, value.curve) {
                let envelope = &entry.curves[curve].1;
                if let Some(parameter) = envelope.parameter() {
                    value.current = parameter.plain(envelope.value_at(pulse)) as f32;
                    value.remaining = 0;
                }
            } else if fresh {
                value.snap();
            } else if value.remaining != 0 {
                value.advance(CONTROL_FRAMES as u32);
            }
            if value.current != previous {
                self.dirty |= value.bit();
            }
        };
        if linear && entry.is_some() {
            // Static bands feed the FIR designer. Output gain and the dynamic
            // filters act on the delayed signal, including their range curves.
            let (globals, bands) = self.values.split_at_mut(GLOBAL);
            for value in globals {
                update(value, output);
            }
            for values in bands.as_chunks_mut::<BAND_ITEMS>().0 {
                for value in &mut values[7..] {
                    update(value, output);
                }
                let dynamic = band(values).is_some_and(|b| dynamics(values).is_active(b.shape));
                for value in &mut values[..7] {
                    update(value, if dynamic { output } else { input });
                }
            }
        } else {
            for value in &mut self.values {
                update(value, input);
            }
        }
        self.apply(fresh);
    }

    fn apply(&mut self, fresh: bool) {
        let dirty = std::mem::take(&mut self.dirty);
        if dirty == 0 {
            return;
        }
        match &mut self.dsp {
            Dsp::Limiter(limiter) => {
                limiter.set(&self.values, if fresh { 0 } else { self.ramp_frames })
            }
            Dsp::Compressor(compressor) => {
                let [
                    threshold_db,
                    ratio,
                    attack_ms,
                    release_ms,
                    knee_db,
                    makeup_db,
                    mix_percent,
                    low_cut_hz,
                ] = std::array::from_fn(|i| self.values[i].current);
                compressor.set(CompressorSettings {
                    threshold_db,
                    ratio,
                    attack_ms,
                    release_ms,
                    knee_db,
                    makeup_db,
                    mix_percent,
                    low_cut_hz,
                });
            }
            Dsp::Gate(gate) => {
                let [
                    threshold_db,
                    range_db,
                    attack_ms,
                    hold_ms,
                    release_ms,
                    low_cut_hz,
                    high_cut_hz,
                ] = std::array::from_fn(|i| self.values[i].current);
                gate.set(GateSettings {
                    threshold_db,
                    range_db,
                    attack_ms,
                    hold_ms,
                    release_ms,
                    low_cut_hz,
                    high_cut_hz,
                });
            }
            Dsp::DeEsser(de_esser) => {
                let [frequency_hz, threshold_db, range_db, shape] =
                    std::array::from_fn(|i| self.values[i].current);
                de_esser.set(DeEsserSettings {
                    frequency_hz,
                    threshold_db,
                    range_db,
                    narrow: shape == 1.,
                });
            }
            Dsp::Reverb(reverb) => {
                let [
                    size_percent,
                    decay_s,
                    pre_delay_ms,
                    damping_hz,
                    low_cut_hz,
                    high_cut_hz,
                    width_percent,
                    mix_percent,
                ] = std::array::from_fn(|i| self.values[i].current);
                reverb.set(ReverbSettings {
                    size_percent,
                    decay_s,
                    pre_delay_ms,
                    damping_hz,
                    low_cut_hz,
                    high_cut_hz,
                    width_percent,
                    mix_percent,
                });
            }
            Dsp::Echo(echo) => {
                let [
                    note,
                    time_ms,
                    feedback_percent,
                    mode,
                    low_cut_hz,
                    high_cut_hz,
                    mix_percent,
                ] = std::array::from_fn(|i| self.values[i].current);
                echo.set(EchoSettings {
                    seconds: delay_seconds(note, time_ms, self.bpm),
                    feedback_percent,
                    ping_pong: mode == 1.,
                    low_cut_hz,
                    high_cut_hz,
                    mix_percent,
                });
            }
            Dsp::Equalizer(equalizer) => {
                if dirty & GAIN != 0 {
                    self.gain = 10_f32.powf(self.values[0].current / 20.);
                }
                let (bands, _) = self.values[GLOBAL..].as_chunks::<BAND_ITEMS>();
                for (index, values) in bands.iter().enumerate() {
                    if dirty & (1 << index) != 0 {
                        equalizer.set_band(index, values);
                    }
                }
            }
        }
    }

    /// Processes at most [`CONTROL_FRAMES`] frames.
    fn render(&mut self, block: &mut [[f32; 2]], side: Option<&[[f32; 2]]>) {
        let settled = self.blend.remaining == 0;
        // Delayed processors stay warm so re-enabling never fades into an empty delay line.
        let delayed = self.latency() != 0;
        if !delayed && settled && self.blend.wet == 0. {
            return;
        }
        let crossfades = !settled || self.blend.wet != 1.;
        let mut dry = [[0.; 2]; CONTROL_FRAMES];
        if delayed {
            for (out, &input) in dry.iter_mut().zip(block.iter()) {
                *out = self.dry.tick(input);
            }
        } else if crossfades {
            dry[..block.len()].copy_from_slice(block);
        }
        let mut heard = [[0.; 2]; CONTROL_FRAMES];
        let side = side.map(|side| {
            for (out, &input) in heard.iter_mut().zip(side) {
                *out = self.side.tick(input);
            }
            &heard[..block.len()]
        });
        // What the detector hears, for the effects that can play it.
        let mut key = [[0.; 2]; CONTROL_FRAMES];
        let key = &mut key[..block.len()];
        match &mut self.dsp {
            Dsp::Equalizer(equalizer) => equalizer.process(block, &dry[..block.len()], side),
            Dsp::Compressor(compressor) => match side {
                Some(side) => compressor.process_with_detector(block, side),
                None => compressor.process(block),
            },
            Dsp::Gate(gate) => {
                key.copy_from_slice(side.unwrap_or(block));
                if delayed {
                    block.copy_from_slice(&dry[..block.len()]);
                }
                gate.process(block, key);
            }
            Dsp::DeEsser(de_esser) => {
                key.copy_from_slice(block);
                de_esser.process(block, key);
            }
            Dsp::Limiter(limiter) => limiter.process(block),
            Dsp::Reverb(reverb) => reverb.process(block),
            Dsp::Echo(echo) => echo.process(block),
        }
        if matches!(self.dsp, Dsp::Gate(_) | Dsp::DeEsser(_))
            && (self.listen.remaining != 0 || self.listen.wet != 0.)
        {
            for (frame, key) in block.iter_mut().zip(key) {
                let share = self.listen.next();
                *frame = [0, 1].map(|side| frame[side] + (key[side] - frame[side]) * share);
            }
        }
        if self.gain != 1. {
            for sample in block.iter_mut().flatten() {
                *sample *= self.gain;
            }
        }
        if !crossfades {
            return;
        }
        for (frame, dry) in block.iter_mut().zip(dry) {
            let wet = self.blend.next();
            *frame = [0, 1].map(|side| dry[side] + (frame[side] - dry[side]) * wet);
        }
        // A bypassed effect stops running, so it must not resume from old filter states.
        if !delayed && self.blend.remaining == 0 && self.blend.wet == 0. {
            self.dsp.reset();
        }
    }
}

fn dynamics(values: &[Value; BAND_ITEMS]) -> Dynamics {
    Dynamics {
        range_db: values[7].current,
        threshold_db: values[8].current,
        attack_ms: values[9].current,
        release_ms: values[10].current,
        ..Dynamics::default()
    }
}

/// The static filter, or none if the band is absent or disabled.
fn band(values: &[Value]) -> Option<Band> {
    let [state, shape, frequency, gain, q, slope, placement] =
        std::array::from_fn(|item| values[item].current);
    if state != 1. {
        return None;
    }
    let shape = match shape as u8 {
        0 => Shape::Bell,
        1 => Shape::LowShelf,
        2 => Shape::HighShelf,
        3 => Shape::LowCut,
        4 => Shape::HighCut,
        5 => Shape::Notch,
        6 => Shape::BandPass,
        _ => Shape::Tilt,
    };
    let sections = if matches!(shape, Shape::LowCut | Shape::HighCut) {
        [1, 2, 3, 4, 6, 8][slope as usize]
    } else {
        1
    };
    let placement = match placement as u8 {
        0 => Placement::Stereo,
        1 => Placement::Left,
        2 => Placement::Right,
        3 => Placement::Mid,
        _ => Placement::Side,
    };
    Some(Band {
        shape,
        frequency: frequency.into(),
        gain_db: gain.into(),
        q: q.into(),
        sections,
        placement,
    })
}

#[cfg(test)]
mod tests {
    use foil_project::session::{
        Command, Param, Session,
        automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
        routing::{RoutingEdit, RoutingOp},
    };
    use foil_project::time::{MeterChange, TempoMap, TempoPoint, TempoRate, Transition};

    use super::*;

    const RATE: u32 = 48_000;
    /// At this tempo and rate one pulse is 25 frames.
    const BPM: f64 = 120.;

    /// Holds each tempo from its pulse on.
    fn grid(tempos: &[(u64, f64)]) -> BeatGrid {
        let points = tempos.iter().map(|&(pulse, bpm)| {
            let rate = TempoRate::from_bpm(bpm).unwrap();
            TempoPoint::new(pulse, rate, Transition::Hold)
        });
        let meters = vec![MeterChange::new(1, 4, 4).unwrap()];
        BeatGrid::new(RATE, &TempoMap::new(points.collect(), meters).unwrap())
    }

    /// An effect on a track, with its parameters' values as the engine shares them.
    struct Device {
        session: Session,
        insert: Insert,
        table: Arc<CurveTable>,
        values: Vec<AtomicU32>,
    }

    impl Device {
        fn new() -> Self {
            Self::with(BuiltInEffect::Equalizer)
        }

        fn with(effect: BuiltInEffect) -> Self {
            let mut session = Session::empty();
            session.execute(Command::AddAudioTrack).unwrap();
            let channel = session.channels()[0].id();
            let unit = effect.unit();
            let op = RoutingOp::Insert {
                channel,
                index: 0,
                unit: unit.clone(),
            };
            let edit = RoutingEdit::new(&session, op);
            session.execute(Command::Routing(edit)).unwrap();
            let values = unit
                .own()
                .iter()
                .map(|&(_, value)| AtomicU32::new((value as f32).to_bits()))
                .collect();
            let insert = Insert {
                device: session.channels()[0].inserts()[0],
                unit,
                bypassed: false,
                key: None,
            };
            Self {
                session,
                insert,
                table: Arc::default(),
                values,
            }
        }

        fn set(&self, address: u64, value: f32) {
            let parameter = BuiltInEffect::Equalizer.parameter(address).unwrap();
            self.values[parameter.index()].store(value.to_bits(), SeqCst);
        }

        /// Points are normalized values at pulses.
        fn draw(&mut self, address: u64, points: &[(u64, f32)]) {
            let DeviceId::Plugin(device) = self.insert.device else {
                unreachable!()
            };
            let parameter = BuiltInEffect::Equalizer.parameter(address).unwrap();
            let description = Arc::new(parameter.description().unwrap());
            for &(pulse, value) in points {
                let point = AutomationPoint::new(pulse, value, Interpolation::Linear);
                let edit = AutomationEdit::plugin(
                    &self.session,
                    Param::Plugin { device, address },
                    Arc::clone(&description),
                    AutomationOp::Insert(point),
                );
                self.session.execute(Command::Automation(edit)).unwrap();
            }
            let (_, plan, _) = crate::project::SessionMix::prepare(&self.session).unwrap();
            self.table.publish(&plan.mix.routing.curves);
        }

        fn effect(&self, latency_before: usize) -> BuiltIn {
            BuiltIn::new(
                &self.insert,
                0,
                latency_before,
                Processing::offline(RATE),
                &self.table,
                &mut 0,
            )
            .unwrap()
        }
    }

    #[test]
    fn direct_monitoring_uses_zero_latency_even_for_a_linear_eq() {
        let mut device = Device::new();
        let mut settings = device.insert.unit.own().to_vec();
        settings[1].1 = 1.;
        settings[2].1 = 1.;
        settings[5].1 = 6.;
        device.insert.unit = device.insert.unit.with_own(settings.into());
        let mut direct = BuiltIn::new(
            &device.insert,
            0,
            0,
            Processing::live(RATE, 128, true).direct(),
            &device.table,
            &mut 0,
        )
        .unwrap();
        assert_eq!(direct.latency(), 0);
        let mut impulse = [[0.; 2]; 128];
        impulse[0] = [1.; 2];
        play(&mut direct, 0, &mut impulse);
        assert!(impulse[0][0] > 1.);
        assert!(impulse[1..].iter().any(|p| p[0].abs() > 0.001));
    }

    #[test]
    fn a_look_ahead_delays_a_gate_except_while_monitoring_directly() {
        for (look_ahead, processing, expected) in [
            (1., Processing::offline(RATE), 96),
            (0., Processing::offline(RATE), 0),
            (1., Processing::live(RATE, 128, true).direct(), 0),
        ] {
            let mut device = Device::with(BuiltInEffect::Gate);
            let mut settings = device.insert.unit.own().to_vec();
            settings[7].1 = look_ahead;
            device.insert.unit = device.insert.unit.with_own(settings.into());
            let mut budget = 1_024;
            let gate =
                BuiltIn::new(&device.insert, 0, 0, processing, &device.table, &mut budget).unwrap();
            assert_eq!(gate.latency(), expected);
        }
    }

    /// Plays `block` from `sample`, where the song position is the sample less the delay.
    fn play(effect: &mut BuiltIn, sample: u64, block: &mut [[f32; 2]]) {
        play_at(effect, &grid(&[(0, BPM)]), sample, block);
    }

    fn play_at(effect: &mut BuiltIn, grid: &BeatGrid, sample: u64, block: &mut [[f32; 2]]) {
        let clock = TransportClock {
            sample,
            timeline: sample,
            rate_hz: RATE,
            moving: true,
            recording: false,
            cycle: None,
        };
        let song_frame = |offset: usize, latency| (sample + offset as u64).saturating_sub(latency);
        effect.process(clock, grid, block, None, &song_frame, None);
    }

    fn gain(db: f32) -> f32 {
        10_f32.powf(db / 20.)
    }

    #[test]
    fn a_change_ramps_unless_nothing_has_played() {
        let device = Device::new();
        let mut effect = device.effect(0);
        device.set(0, 12.);
        effect.stage(&device.values, false);
        effect.sync(240);
        let mut first = [[1.; 2]; 32];
        play(&mut effect, 0, &mut first);
        assert!((first[0][0] - gain(12.)).abs() < 1e-6, "{}", first[0][0]);

        device.set(0, 0.);
        effect.stage(&device.values, false);
        effect.sync(240);
        let mut ramp = [[1.; 2]; 288];
        play(&mut effect, 32, &mut ramp);
        assert!((ramp[0][0] - gain(12. * (1. - 32. / 240.))).abs() < 1e-5);
        assert!(ramp.windows(2).all(|pair| pair[1][0] <= pair[0][0]));
        assert_eq!(ramp[287], [1.; 2]);

        device.set(0, -6.);
        effect.reset();
        effect.stage(&device.values, false);
        effect.sync(240);
        let mut after = [[1.; 2]; 8];
        play(&mut effect, 320, &mut after);
        assert!((after[0][0] - gain(-6.)).abs() < 1e-6);
    }

    #[test]
    fn a_curve_is_read_behind_the_delay_ahead_of_the_effect() {
        let mut device = Device::new();
        // Output gain from -24 dB to 24 dB across 100 pulses.
        device.draw(0, &[(0, 0.), (100, 1.)]);
        let mut effect = device.effect(100);
        let mut block = [[1.; 2]; 1_024];
        play(&mut effect, 0, &mut block);
        for (cell, frame) in [(0, 0), (2, 64), (20, 640)] {
            let position = f32::from(u16::try_from(frame).unwrap());
            let pulse = (position - 100.).max(0.) / 25.;
            let expected = gain(-24. + 48. * pulse / 100.);
            assert!(
                (block[cell * 32][0] / expected - 1.).abs() < 1e-5,
                "{frame}"
            );
            assert_eq!(block[cell * 32][0], block[cell * 32 + 31][0]);
        }
    }

    #[test]
    fn output_gain_follows_the_audio_leaving_the_linear_filter() {
        let mut device = Device::new();
        device.draw(0, &[(0, 0.5), (100, 0.75)]);
        let mut settings = device.insert.unit.own().to_vec();
        settings[1].1 = 1.;
        device.insert.unit = device.insert.unit.with_own(settings.into());
        let upstream = 128;
        let mut budget = 16_384;
        let mut effect = BuiltIn::new(
            &device.insert,
            0,
            upstream,
            Processing::offline(RATE),
            &device.table,
            &mut budget,
        )
        .unwrap();
        let start = effect.latency() + upstream;
        let mut block = vec![[0.25; 2]; start + 3000];
        play(&mut effect, 0, &mut block);
        for offset in [0, 640, 1280, 2560] {
            let db = 12. * (offset as f32 / 2500.).min(1.);
            assert!((block[start + offset][0] - 0.25 * gain(db)).abs() < 1e-5);
        }
    }

    #[test]
    fn a_delay_follows_a_tempo_change_while_it_plays() {
        let device = Device::with(BuiltInEffect::Delay);
        let mut effect = device.effect(0);
        let mut sample = 0;
        // A quarter note at each tempo.
        for (bpm, frames) in [(120., 24_000), (60., 48_000)] {
            let grid = grid(&[(0, bpm)]);
            // Long enough for the new time to fade in and the last repeats to go.
            let mut silence = vec![[0.; 2]; 20 * RATE as usize];
            play_at(&mut effect, &grid, sample, &mut silence);
            sample += silence.len() as u64;
            let mut block = vec![[0.; 2]; frames + 32];
            block[0] = [1.; 2];
            play_at(&mut effect, &grid, sample, &mut block);
            sample += block.len() as u64;
            let first = block.iter().position(|frame| frame[0].abs() > 0.1);
            assert_eq!(first, Some(frames), "{bpm} BPM");
        }
    }

    #[test]
    fn tempo_map_delay_changes_the_same_way_however_the_song_is_split() {
        let device = Device::with(BuiltInEffect::Delay);
        // Frame 24_025 is between two control points.
        let grid = grid(&[(0, 120.), (961, 60.)]);
        let input: Vec<[f32; 2]> = (0..96_000)
            .map(|frame| [((frame * 37 % 101) as f32 / 101.) - 0.5; 2])
            .collect();
        let render = |cuts: &[usize]| {
            let mut effect = device.effect(0);
            let mut output = input.clone();
            let mut at = 0;
            for &size in cuts.iter().cycle() {
                let end = output.len().min(at + size);
                play_at(&mut effect, &grid, at as u64, &mut output[at..end]);
                at = end;
                if at == output.len() {
                    break;
                }
            }
            output
        };
        let whole = render(&[96_000]);
        for cuts in [&[24_025, 71_975][..], &[7], &[256]] {
            for (frame, (a, b)) in render(cuts).iter().zip(&whole).enumerate() {
                assert!((a[0] - b[0]).abs() < 1e-6, "{cuts:?} at {frame}");
            }
        }
    }

    #[test]
    fn tempo_map_curves_follow_the_song_across_a_tempo_change() {
        let mut device = Device::new();
        device.draw(0, &[(0, 0.), (100, 1.)]);
        let grid = grid(&[(0, 120.), (10, 60.)]);
        let mut effect = device.effect(0);
        let mut block = [[1.; 2]; 1_024];
        play_at(&mut effect, &grid, 0, &mut block);
        // Ten pulses of 25 frames, then pulses of 50 frames.
        for frame in [192_u16, 256, 640] {
            let position = f32::from(frame);
            let pulse = if frame < 250 {
                position / 25.
            } else {
                10. + (position - 250.) / 50.
            };
            let expected = gain(-24. + 48. * pulse / 100.);
            let out = block[usize::from(frame)][0];
            assert!((out / expected - 1.).abs() < 1e-5, "{frame}");
        }
    }

    #[test]
    fn bypass_crossfades_and_then_passes_the_input() {
        let device = Device::new();
        device.set(0, 12.);
        let mut effect = device.effect(0);
        effect.stage(&device.values, false);
        effect.sync(0);
        play(&mut effect, 0, &mut [[0.25; 2]; 32]);

        effect.stage(&device.values, true);
        effect.sync(240);
        let mut block = [[0.25; 2]; 256];
        play(&mut effect, 32, &mut block);
        let mut previous = 0.25 * gain(12.);
        for [left, _] in block {
            assert!((previous - left).abs() < 0.01);
            previous = left;
        }
        assert_eq!(block[255], [0.25; 2]);
    }

    #[test]
    fn output_does_not_depend_on_how_the_callbacks_split_the_song() {
        let mut device = Device::new();
        // Band 1: an enabled bell whose frequency follows a curve.
        device.set(32, 1.);
        device.set(35, 12.);
        device.draw(34, &[(0, 0.3), (40, 0.8)]);
        let input: Vec<[f32; 2]> = (0..1_500)
            .map(|frame| [((frame * 37 % 101) as f32 / 101.) - 0.5; 2])
            .collect();
        let render = |size: usize| {
            let mut effect = device.effect(17);
            effect.stage(&device.values, false);
            effect.sync(0);
            let mut output = input.clone();
            let mut at = 0;
            while at < output.len() {
                // A change arrives at frame 500 however the callbacks fall.
                if at == 500 {
                    device.set(35, -9.);
                    effect.stage(&device.values, false);
                    effect.sync(240);
                }
                let limit = if at < 500 { 500 } else { output.len() };
                let end = limit.min(at + size);
                play(&mut effect, at as u64, &mut output[at..end]);
                at = end;
            }
            device.set(35, 12.);
            output
        };
        let whole = render(1_500);
        assert_ne!(whole, input);
        for size in [1, 7, 32, 256] {
            for (frame, (a, b)) in render(size).iter().zip(&whole).enumerate() {
                assert!((a[0] - b[0]).abs() < 1e-6, "{size} at {frame}");
            }
        }
    }
}
