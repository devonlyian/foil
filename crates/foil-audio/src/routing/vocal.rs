//! The vocal rack of one live preset: serial inserts, the mic fader, then a wet-only reverb and
//! delay beside it. Only [`VocalRack::prepare`] allocates, and dropping a rack joins the threads
//! of its plug-in hosts, so neither belongs on the audio thread.

use std::sync::Arc;

use foil_dsp::dynamics::Limiter;
use foil_project::session::{
    DeviceId,
    live::{RackSlot, Scene, SlotId, SongPreset, VocalPreset},
    routing::{PluginKey, PluginState, SEND_SILENCE_DB},
};

use super::{
    BuiltIn, ChainCurves, ChainRole, CurveTable, Delay, Fault, Insert, LiveChain, Processing,
    TransportClock,
};
use crate::{
    EffectFailureKind,
    plugin::{Cancellation, ChainConfig, ChainWorker, UnitSpec},
    recording::BeatGrid,
    render::BLOCK_FRAMES,
};

#[cfg(test)]
mod tests;

/// Levels and switches ramp over this much time.
const RAMP_MS: u32 = 10;

#[derive(Clone, Debug, thiserror::Error)]
pub enum VocalError {
    #[error("Preparing the vocal rack was cancelled.")]
    Cancelled,
    /// One insert cannot run. It may be excluded or replaced.
    #[error("{name}: {reason}")]
    Slot {
        slot: SlotId,
        name: Arc<str>,
        kind: EffectFailureKind,
        reason: String,
    },
    /// The loaded inserts and the limiter delay the voice by more than `limit` frames.
    #[error(
        "The vocal rack delays the voice by {frames} frames; the 30 ms limit is {limit}. Choose a smaller buffer or fewer effects."
    )]
    Budget {
        frames: usize,
        limit: usize,
        /// The delay of each loaded insert.
        slots: Vec<(SlotId, usize)>,
    },
    #[error("{0}")]
    Invalid(String),
}

/// The values of a rack that change while it plays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VocalMix {
    pub mic_db: f32,
    pub mic_mute: bool,
    pub reverb_db: f32,
    pub delay_db: f32,
    /// Bit `i` bypasses insert `i` of the preset.
    pub bypass: u8,
    /// `false` bypasses every insert and silences the reverb and delay.
    pub fx: bool,
}

impl VocalMix {
    pub fn scene(preset: &VocalPreset, scene: &Scene) -> Self {
        let bypass = preset
            .inserts()
            .iter()
            .enumerate()
            .filter(|(_, slot)| scene.bypassed.contains(&slot.id))
            .fold(0, |bits, (index, _)| bits | 1 << index);
        Self {
            mic_db: scene.mic_db,
            mic_mute: scene.mic_muted,
            reverb_db: scene.reverb_send_db,
            delay_db: scene.delay_send_db,
            bypass,
            fx: true,
        }
    }

    /// What a rack starts with: the talk level, or the initial scene of a song.
    pub fn talk(preset: &VocalPreset) -> Self {
        let dry = Self {
            mic_db: 0.,
            mic_mute: false,
            reverb_db: SEND_SILENCE_DB,
            delay_db: SEND_SILENCE_DB,
            bypass: 0,
            fx: true,
        };
        match preset {
            VocalPreset::Talk(talk) => Self {
                mic_db: talk.mic_db(),
                ..dry
            },
            VocalPreset::Song(song) => song
                .scene(song.initial_scene())
                .map_or(dry, |scene| Self::scene(preset, scene)),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Ramp {
    current: f32,
    target: f32,
    remaining: u32,
}

impl Ramp {
    /// Moves to `value` over `frames`, at once if that is 0.
    fn set(&mut self, value: f32, frames: u32) {
        if frames == 0 {
            self.target = value;
            self.snap();
        } else if self.target != value {
            self.target = value;
            self.remaining = frames;
        }
    }

    fn snap(&mut self) {
        self.current = self.target;
        self.remaining = 0;
    }

    #[inline]
    fn next(&mut self) -> f32 {
        if self.remaining != 0 {
            self.current += (self.target - self.current) / self.remaining as f32;
            self.remaining -= 1;
        }
        self.current
    }
}

enum Unit {
    BuiltIn(Box<BuiltIn>),
    External {
        chain: Box<LiveChain>,
        fault: Arc<Fault>,
        /// The input as late as the plug-in's output, which a bypass plays.
        dry: Delay,
    },
}

struct Slot {
    id: SlotId,
    /// Its place in the preset, which excluded inserts keep too.
    index: usize,
    unit: Unit,
    /// The share of the processed signal in the output.
    wet: Ramp,
}

impl Slot {
    fn process(&mut self, clock: TransportClock, grid: &BeatGrid, block: &mut [[f32; 2]]) {
        let len = block.len();
        let mut dry = [[0.; 2]; BLOCK_FRAMES];
        let dry = &mut dry[..len];
        // Whether the host answered in time for each frame.
        let mut answered = [true; BLOCK_FRAMES];
        let mut failed = false;
        match &mut self.unit {
            Unit::BuiltIn(effect) => {
                dry.copy_from_slice(block);
                let song_frame = |offset: usize, before: u64| {
                    clock.advance(offset as u64).timeline.saturating_sub(before)
                };
                effect.process(clock, grid, block, None, &song_frame, None);
            }
            Unit::External {
                chain,
                fault,
                dry: line,
            } => {
                for (out, &input) in dry.iter_mut().zip(block.iter()) {
                    *out = line.tick(input);
                }
                answered = [false; BLOCK_FRAMES];
                // The line above is the fallback, so the chain's own stays empty.
                chain.process(
                    clock,
                    block,
                    None,
                    &mut Delay::default(),
                    Some(&mut answered[..len]),
                );
                failed = fault.is_stopped();
            }
        }
        for ((frame, dry), answered) in block.iter_mut().zip(dry).zip(answered) {
            let wet = self.wet.next();
            // A failed plug-in stays silent even when bypassed: its dry signal returns only once
            // the user excludes or retries it.
            *frame = if failed {
                [0.; 2]
            } else {
                let processed = if answered { *frame } else { [0.; 2] };
                [0, 1].map(|side| dry[side] + (processed[side] - dry[side]) * wet)
            };
        }
    }

    fn reset(&mut self) {
        match &mut self.unit {
            Unit::BuiltIn(effect) => effect.reset(),
            Unit::External { chain, dry, .. } => {
                chain.reset();
                dry.reset();
            }
        }
        self.wet.snap();
    }
}

struct Spatial {
    effect: Box<BuiltIn>,
    send: Ramp,
}

pub(crate) struct VocalRack {
    grid: BeatGrid,
    slots: Vec<Slot>,
    /// Reverb and delay. A talk preset has none.
    spatial: Option<[Spatial; 2]>,
    gain: Ramp,
    /// The share of the reverb and delay returns that is heard.
    returns: Ramp,
    latency: usize,
    ramp_frames: u32,
    /// Frames processed, which is the sample clock the effects and hosts see.
    sample: u64,
    /// Nothing has played since the start or a reset, so there is nothing to ramp from.
    fresh: bool,
}

impl VocalRack {
    /// Loads every insert of `preset` but the `excluded` ones. Without `synced` the song has no
    /// beat map, so the delay keeps its own time.
    pub fn prepare(
        preset: &VocalPreset,
        grid: BeatGrid,
        synced: bool,
        processing: Processing,
        excluded: &[SlotId],
        cancel: &Cancellation,
    ) -> Result<Self, VocalError> {
        let rate_hz = processing.rate_hz;
        let table = CurveTable::new(&[]);
        let mut budget = 256 * 1024 * 1024 / size_of::<[f32; 2]>();
        let mut slots = Vec::with_capacity(preset.inserts().len());
        let mut delays = Vec::with_capacity(preset.inserts().len());
        let mut latency = 0_usize;
        for (index, insert) in preset.inserts().iter().enumerate() {
            if cancel.cancelled() {
                return Err(VocalError::Cancelled);
            }
            if excluded.contains(&insert.id) {
                continue;
            }
            let (unit, frames) = if insert.is_external() {
                external(
                    insert,
                    &grid,
                    &table,
                    latency,
                    processing,
                    cancel,
                    &mut budget,
                )?
            } else {
                let effect = built_in(
                    DeviceId::Plugin(insert.id.0),
                    insert.plugin.clone(),
                    latency,
                    processing,
                    &table,
                    &mut budget,
                )?;
                let frames = effect.latency();
                (Unit::BuiltIn(effect), frames)
            };
            latency = latency
                .checked_add(frames)
                .ok_or_else(|| VocalError::Invalid("Plug-in latency overflow.".into()))?;
            delays.push((insert.id, frames));
            slots.push(Slot {
                id: insert.id,
                index,
                unit,
                wet: Ramp::default(),
            });
        }
        let limit = rate_hz as usize * crate::live::PROCESSING_BUDGET.as_millis() as usize / 1000;
        let frames = latency.saturating_add(Limiter::new(rate_hz).latency());
        if frames > limit {
            return Err(VocalError::Budget {
                frames,
                limit,
                slots: delays,
            });
        }
        let spatial = match preset {
            VocalPreset::Talk(_) => None,
            VocalPreset::Song(song) => Some(spatial(
                song,
                synced,
                latency,
                processing,
                &table,
                &mut budget,
            )?),
        };
        if cancel.cancelled() {
            return Err(VocalError::Cancelled);
        }
        let mut rack = Self {
            grid,
            slots,
            spatial,
            gain: Ramp::default(),
            returns: Ramp::default(),
            latency,
            ramp_frames: (rate_hz * RAMP_MS / 1000).max(1),
            sample: 0,
            fresh: true,
        };
        rack.set_mix(VocalMix::talk(preset));
        Ok(rack)
    }

    /// Ramps to `mix`, or takes it at once if nothing has played.
    pub fn set_mix(&mut self, mix: VocalMix) {
        let frames = if self.fresh { 0 } else { self.ramp_frames };
        let linear = |db: f32| 10_f32.powf(db / 20.);
        let gain = if mix.mic_mute { 0. } else { linear(mix.mic_db) };
        self.gain.set(gain, frames);
        for slot in &mut self.slots {
            let on = mix.fx && mix.bypass & (1 << slot.index) == 0;
            slot.wet.set(f32::from(u8::from(on)), frames);
        }
        self.returns.set(f32::from(u8::from(mix.fx)), frames);
        if let Some(spatial) = &mut self.spatial {
            for (spatial, db) in spatial.iter_mut().zip([mix.reverb_db, mix.delay_db]) {
                let send = if mix.fx && db > SEND_SILENCE_DB {
                    linear(db)
                } else {
                    0.
                };
                spatial.send.set(send, frames);
            }
        }
    }

    /// Replaces the mic signal in `block` with what the rack plays. Every block a rack hears
    /// follows the one before; call [`Self::reset`] across a gap.
    pub fn process(&mut self, clock: TransportClock, block: &mut [[f32; 2]]) {
        self.fresh = false;
        let mut offset = 0;
        for block in block.chunks_mut(BLOCK_FRAMES) {
            let clock = TransportClock {
                sample: self.sample,
                ..clock.advance(offset)
            };
            self.render(clock, block);
            offset += block.len() as u64;
            self.sample += block.len() as u64;
        }
    }

    fn render(&mut self, clock: TransportClock, block: &mut [[f32; 2]]) {
        for slot in &mut self.slots {
            slot.process(clock, &self.grid, block);
        }
        for frame in block.iter_mut() {
            let gain = self.gain.next();
            *frame = frame.map(|sample| sample * gain);
        }
        let Some(spatial) = &mut self.spatial else {
            return;
        };
        let len = block.len();
        let mut wet = [[0.; 2]; BLOCK_FRAMES];
        let wet = &mut wet[..len];
        let mut bus = [[0.; 2]; BLOCK_FRAMES];
        let bus = &mut bus[..len];
        let song_frame = |offset: usize, before: u64| {
            clock.advance(offset as u64).timeline.saturating_sub(before)
        };
        for spatial in spatial {
            for (out, input) in bus.iter_mut().zip(block.iter()) {
                let send = spatial.send.next();
                *out = input.map(|sample| sample * send);
            }
            spatial
                .effect
                .process(clock, &self.grid, bus, None, &song_frame, None);
            for (sum, out) in wet.iter_mut().zip(bus.iter()) {
                *sum = [sum[0] + out[0], sum[1] + out[1]];
            }
        }
        for (frame, wet) in block.iter_mut().zip(wet) {
            let share = self.returns.next();
            *frame = [frame[0] + wet[0] * share, frame[1] + wet[1] * share];
        }
    }

    /// Drops everything still ringing or in flight. Plug-in inserts need [`Self::latency_frames`]
    /// of input again before they are heard.
    pub fn reset(&mut self) {
        for slot in &mut self.slots {
            slot.reset();
        }
        if let Some(spatial) = &mut self.spatial {
            for spatial in spatial {
                spatial.effect.reset();
                spatial.send.snap();
            }
        }
        self.gain.snap();
        self.returns.snap();
        self.fresh = true;
    }

    /// The delay of the inserts, without the limiter.
    pub fn latency_frames(&self) -> usize {
        self.latency
    }

    /// Whether a plug-in stopped, which silences the voice through this rack.
    pub fn failed(&self) -> bool {
        self.slots.iter().any(|slot| match &slot.unit {
            Unit::BuiltIn(_) => false,
            Unit::External { fault, .. } => fault.is_stopped(),
        })
    }

    /// The host of each plug-in insert. Reading more than whether it stopped can lock.
    pub fn faults(&self) -> impl Iterator<Item = (SlotId, Arc<Fault>)> + '_ {
        self.slots.iter().filter_map(|slot| match &slot.unit {
            Unit::BuiltIn(_) => None,
            Unit::External { fault, .. } => Some((slot.id, Arc::clone(fault))),
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn pump(&mut self) -> bool {
        let mut work = false;
        for slot in &mut self.slots {
            if let Unit::External { chain, .. } = &mut slot.unit {
                work |= chain.pump();
            }
        }
        work
    }
}

fn built_in(
    device: DeviceId,
    unit: PluginState,
    latency_before: usize,
    processing: Processing,
    table: &Arc<CurveTable>,
    budget: &mut usize,
) -> Result<Box<BuiltIn>, VocalError> {
    let insert = Insert {
        device,
        unit,
        bypassed: false,
        key: None,
    };
    BuiltIn::new(&insert, 0, latency_before, processing, table, budget)
        .map(Box::new)
        .map_err(VocalError::Invalid)
}

fn spatial(
    song: &SongPreset,
    synced: bool,
    latency_before: usize,
    processing: Processing,
    table: &Arc<CurveTable>,
    budget: &mut usize,
) -> Result<[Spatial; 2], VocalError> {
    let mut spatial = |device, unit| {
        built_in(device, unit, latency_before, processing, table, budget).map(|effect| Spatial {
            effect,
            send: Ramp::default(),
        })
    };
    let mut delay = song.delay().clone();
    if !synced {
        // Note 0 is the delay's own time in milliseconds.
        let mut own = delay.own().to_vec();
        if let Some(note) = own.first_mut() {
            note.1 = 0.;
        }
        delay = delay.with_own(own.into());
    }
    Ok([
        spatial(DeviceId::Plate, song.reverb().clone())?,
        spatial(DeviceId::Tape, delay)?,
    ])
}

/// Hosts one plug-in by itself, so that a scene can bypass it without reloading any. `upstream`
/// is the delay ahead of it.
fn external(
    insert: &RackSlot,
    grid: &BeatGrid,
    table: &Arc<CurveTable>,
    upstream: usize,
    processing: Processing,
    cancel: &Cancellation,
    budget: &mut usize,
) -> Result<(Unit, usize), VocalError> {
    let Processing {
        rate_hz,
        quantum,
        manual,
        ..
    } = processing;
    let name: Arc<str> = insert.plugin.name().into();
    let slot_error = |kind, reason: String| VocalError::Slot {
        slot: insert.id,
        name: Arc::clone(&name),
        kind,
        reason,
    };
    let host_error = |error: crate::plugin::Error| match error {
        crate::plugin::Error::Cancelled => VocalError::Cancelled,
        error => slot_error((&error).into(), error.to_string()),
    };
    let spec = UnitSpec::from(&insert.plugin);
    let config = ChainConfig::new(rate_hz, quantum, false);
    let mut worker = ChainWorker::prepare_cancellable(std::slice::from_ref(&spec), config, cancel)
        .map_err(host_error)?;
    let info = &worker.units()[0];
    if let PluginKey::Clap { version, .. } | PluginKey::Vst3 { version, .. } = insert.plugin.key()
        && let Some(installed) = info.version.as_deref()
        && installed != &**version
    {
        return Err(slot_error(
            EffectFailureKind::Version,
            format!("Version {installed} is installed; the preset was saved with {version}."),
        ));
    }
    let reported = (info.latency_seconds * f64::from(rate_hz)).round();
    if !(0.0..=(32 * 1024 * 1024) as f64).contains(&reported) {
        return Err(slot_error(
            EffectFailureKind::Render,
            "Invalid plug-in latency.".into(),
        ));
    }
    let latency = reported as usize + 2 * quantum as usize;
    let devices: Arc<[DeviceId]> = Arc::from([DeviceId::Plugin(insert.id.0)]);
    let fault = Arc::new(
        Fault::new(
            Arc::clone(&name),
            Arc::clone(&devices),
            ChainRole::LiveVocal,
            None,
        )
        .loaded(worker.units()),
    );
    let lifetime = Cancellation::default();
    worker.adopt(&lifetime).map_err(host_error)?;
    let chain = LiveChain::new(
        worker,
        ChainCurves {
            grid: grid.clone(),
            table: Arc::clone(table),
            driven: vec![Arc::default()],
            upstream,
            rate_hz,
        },
        quantum as usize,
        Arc::clone(&fault),
        lifetime,
        manual,
    )
    .map_err(|reason| slot_error(EffectFailureKind::Render, reason))?;
    let dry = Delay::new(latency, budget).map_err(VocalError::Invalid)?;
    Ok((
        Unit::External {
            chain: Box::new(chain),
            fault,
            dry,
        },
        latency,
    ))
}
