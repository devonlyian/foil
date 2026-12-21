use std::{ops::Range, sync::Arc};

use foil_project::session::{
    ChannelId, DeviceId,
    routing::{AuState, SEND_SILENCE_DB},
};

use crate::{
    MAX_TRACKS, TrackMix,
    au::{Cancellation, ChainConfig, ChainWorker, ComponentDescription, UnitSpec},
    render::BLOCK_FRAMES,
};

mod editor;
mod realtime;
pub use editor::{AuEditorState, EffectFailureKind, EffectSlotState, EffectSlotStatus};
pub(crate) use editor::{EditorAction, EditorControl, EditorTag};
pub use realtime::ChainStatus;
pub(crate) use realtime::Fault;
use realtime::LiveChain;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Insert {
    pub device: DeviceId,
    pub unit: AuState,
    pub bypassed: bool,
}

impl Insert {
    fn spec(&self) -> UnitSpec {
        let key = self.unit.key();
        UnitSpec::new(
            ComponentDescription::new(key.component_type, key.subtype, key.manufacturer),
            self.unit.version(),
            Arc::clone(self.unit.state()),
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Return {
    pub id: ChannelId,
    pub chain: Vec<Insert>,
    pub mix: TrackMix,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Send {
    pub source: usize,
    pub target: usize,
    pub level_db: f32,
    pub pan: f32,
    pub enabled: bool,
    pub pre: bool,
    pub locked: bool,
}

impl Send {
    pub fn level_valid(db: f32) -> bool {
        (SEND_SILENCE_DB..=10.).contains(&db)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RoutingPlan {
    pub sources: Vec<Vec<Insert>>,
    pub master: Vec<Insert>,
    pub returns: Vec<Return>,
    pub sends: Vec<Send>,
}

impl RoutingPlan {
    pub fn is_empty(&self) -> bool {
        self.returns.is_empty() && !self.has_active_inserts()
    }

    pub fn has_active_inserts(&self) -> bool {
        self.inserts().any(|insert| !insert.bypassed)
    }

    pub fn same_graph(&self, other: &Self) -> bool {
        self.sources == other.sources
            && self.master == other.master
            && self.returns.len() == other.returns.len()
            && self
                .returns
                .iter()
                .zip(&other.returns)
                .all(|(a, b)| a.id == b.id && a.chain == b.chain)
            && self.sends.len() == other.sends.len()
            && self
                .sends
                .iter()
                .zip(&other.sends)
                .all(|(a, b)| (a.source, a.target) == (b.source, b.target))
    }

    pub fn native(
        &self,
        rate_hz: u32,
        device_frames: u32,
        cancel: &Cancellation,
    ) -> Result<(Self, Vec<ChainStatus>), String> {
        let mut plan = self.clone();
        let mut exclusions = Vec::new();
        let config = ChainConfig::new(rate_hz, device_frames, false);
        for insert in plan
            .sources
            .iter_mut()
            .flatten()
            .chain(plan.master.iter_mut())
            .filter(|unit| !unit.bypassed)
        {
            let reason: Arc<str> =
                match crate::au::probe_cancellable(&insert.spec(), config, cancel) {
                    Err(crate::au::Error::Cancelled) => {
                        return Err(crate::au::Error::Cancelled.to_string());
                    }
                    Ok(info) if native_latency(info.latency_seconds) => continue,
                    Ok(_) => Arc::from(
                        "Reported latency exceeds 3 ms; excluded from Native Direct only.",
                    ),
                    Err(error) => {
                        format!("Native Direct could not validate this Audio Unit: {error}").into()
                    }
                };
            insert.bypassed = true;
            exclusions.push(ChainStatus {
                units: Arc::from(insert.unit.name()),
                dropouts: 0,
                error: Some(reason),
            });
        }
        Ok((plan, exclusions))
    }

    pub fn inserts(&self) -> impl Iterator<Item = &Insert> + Clone {
        self.sources
            .iter()
            .flatten()
            .chain(self.returns.iter().flat_map(|bus| &bus.chain))
            .chain(&self.master)
    }

    pub fn editor_state_only(
        &self,
        next: &Self,
        applied: impl Fn(DeviceId, &[u8]) -> bool,
    ) -> bool {
        let same_chain = |a: &[Insert], b: &[Insert]| {
            a.len() == b.len()
                && a.iter().zip(b).all(|(a, b)| {
                    a == b
                        || a.device == b.device
                            && a.bypassed == b.bypassed
                            && a.unit.key() == b.unit.key()
                            && a.unit.version() == b.unit.version()
                            && a.unit.name() == b.unit.name()
                            && applied(b.device, b.unit.state())
                })
        };
        self.sources.len() == next.sources.len()
            && self
                .sources
                .iter()
                .zip(&next.sources)
                .all(|(a, b)| same_chain(a, b))
            && same_chain(&self.master, &next.master)
            && self.returns.len() == next.returns.len()
            && self
                .returns
                .iter()
                .zip(&next.returns)
                .all(|(a, b)| a.id == b.id && same_chain(&a.chain, &b.chain))
            && self.sends.len() == next.sends.len()
            && self
                .sends
                .iter()
                .zip(&next.sends)
                .all(|(a, b)| (a.source, a.target) == (b.source, b.target))
    }

    pub fn valid(&self, tracks: usize) -> bool {
        let mut previous_source = None;
        let mut destinations = [0_u64; MAX_TRACKS.div_ceil(64)];
        (self.sources.len() == tracks || self.is_empty() && self.sources.is_empty())
            && self.returns.len() <= MAX_TRACKS
            && self.returns.iter().enumerate().all(|(i, bus)| {
                matches!(bus.id, ChannelId::Fx(_))
                    && !self.returns[..i]
                        .iter()
                        .any(|previous| previous.id == bus.id)
            })
            && self.sends.iter().all(|send| {
                if send.source >= tracks
                    || send.target >= self.returns.len()
                    || previous_source.is_some_and(|previous| send.source < previous)
                {
                    return false;
                }
                if previous_source != Some(send.source) {
                    destinations.fill(0);
                    previous_source = Some(send.source);
                }
                let word = &mut destinations[send.target / 64];
                let bit = 1 << (send.target % 64);
                let duplicate = *word & bit != 0;
                *word |= bit;
                !duplicate
            })
    }
}

fn native_latency(seconds: f64) -> bool {
    (0.0..=0.003).contains(&seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_direct_limit_is_per_unit_in_seconds() {
        let sample = 1. / 48_000.;
        assert!(native_latency(144. * sample));
        assert!(!native_latency(145. * sample));
        assert!(!native_latency(f64::NAN));
        assert!(!native_latency(f64::INFINITY));
    }

    #[test]
    fn compensated_delay_drops_previous_generation_without_clearing_the_line() {
        let mut budget = 64;
        let mut delay = Delay::new(2, &mut budget).unwrap();
        assert_eq!(delay.tick([1.; 2]), [0.; 2]);
        assert_eq!(delay.tick([2.; 2]), [0.; 2]);
        assert_eq!(delay.tick([3.; 2]), [1.; 2]);
        delay.reset();
        assert_eq!(delay.tick([4.; 2]), [0.; 2]);
        assert_eq!(delay.tick([5.; 2]), [0.; 2]);
        assert_eq!(delay.tick([6.; 2]), [4.; 2]);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TransportClock {
    pub sample: u64,
    pub timeline: u64,
    pub rate_hz: u32,
    pub bpm: u16,
    pub moving: bool,
    pub recording: bool,
    pub cycle: Option<[u64; 2]>,
}

impl TransportClock {
    fn advance(self, frames: u64) -> Self {
        let sample = self.sample + frames;
        let mut timeline = self.timeline;
        if self.moving {
            timeline += frames;
            if let Some([start, end]) = self.cycle
                && self.timeline < end
                && timeline >= end
            {
                timeline = start + (timeline - start) % (end - start);
            }
        }
        Self {
            sample,
            timeline,
            ..self
        }
    }

    fn update(self, previous: Option<Self>) -> Option<crate::au::Transport> {
        let unchanged = previous.is_some_and(|old| {
            let advanced = old.advance(self.sample.saturating_sub(old.sample));
            advanced == self && self.timeline >= old.timeline
        });
        if unchanged {
            return None;
        }
        let as_beats =
            |frames| frames as f64 * f64::from(self.bpm) / (f64::from(self.rate_hz) * 60.);
        let beat = as_beats(self.timeline);
        let beats = foil_project::time::TempoMap::BEATS_PER_BAR;
        let bar = f64::from(beats);
        Some(crate::au::Transport {
            anchor_frame: self.sample,
            tempo_bpm: f64::from(self.bpm),
            beat,
            bar_start_beat: (beat / bar).floor() * bar,
            numerator: u32::from(beats),
            denominator: 4,
            moving: self.moving,
            recording: self.recording,
            cycle: self
                .cycle
                .map(|[start, end]| (as_beats(start), as_beats(end))),
            changed: true,
        })
    }
}

#[derive(Debug, thiserror::Error)]
#[error("Audio Unit {units} at frames {first_frame}–{end_frame}: {reason}")]
pub(crate) struct RenderError {
    units: Arc<str>,
    first_frame: u64,
    end_frame: u64,
    reason: String,
}

#[derive(Default)]
pub(crate) struct Delay {
    samples: Vec<[f32; 2]>,
    at: usize,
    valid: usize,
}

impl Delay {
    fn new(frames: usize, budget: &mut usize) -> Result<Self, String> {
        *budget = budget
            .checked_sub(frames)
            .ok_or("Plug-in delay compensation exceeds 256 MiB.")?;
        let mut samples = Vec::new();
        samples
            .try_reserve_exact(frames)
            .map_err(|error| error.to_string())?;
        samples.resize(frames, [0.; 2]);
        Ok(Self {
            samples,
            ..Self::default()
        })
    }

    fn reset(&mut self) {
        self.at = 0;
        self.valid = 0;
    }

    #[inline]
    pub fn tick(&mut self, input: [f32; 2]) -> [f32; 2] {
        if self.samples.is_empty() {
            return input;
        }
        let old = std::mem::replace(&mut self.samples[self.at], input);
        self.at += 1;
        if self.at == self.samples.len() {
            self.at = 0;
        }
        if self.valid < self.samples.len() {
            self.valid += 1;
            [0.; 2]
        } else {
            old
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Processing {
    rate_hz: u32,
    quantum: u32,
    offline: bool,
    direct: bool,
    manual: bool,
}

impl Processing {
    pub fn offline(rate_hz: u32) -> Self {
        Self {
            rate_hz,
            quantum: BLOCK_FRAMES as u32,
            offline: true,
            direct: false,
            manual: false,
        }
    }

    pub fn live(rate_hz: u32, quantum: u32, manual: bool) -> Self {
        Self {
            rate_hz,
            quantum,
            offline: false,
            direct: false,
            manual,
        }
    }

    pub fn direct(mut self) -> Self {
        self.direct = true;
        self
    }
}

enum Processor {
    Offline {
        worker: Box<ChainWorker>,
        clock: Option<TransportClock>,
    },
    Live(Box<LiveChain>),
    Failed,
}

pub(crate) struct Chain {
    processor: Option<Processor>,
    dry: Delay,
    latency: usize,
    units: Arc<str>,
    statuses: Vec<Arc<Fault>>,
}

impl Chain {
    fn prepare(
        inserts: &[Insert],
        processing: Processing,
        bus: bool,
        budget: &mut usize,
        preparation: &Cancellation,
    ) -> Result<Self, String> {
        let Processing {
            rate_hz,
            quantum,
            offline,
            manual,
            ..
        } = processing;
        let config = ChainConfig::new(rate_hz, quantum, offline);
        let quantum = quantum as usize;
        let mut specs = Vec::new();
        let mut names = Vec::new();
        let mut devices = Vec::new();
        for insert in inserts.iter().filter(|insert| !insert.bypassed) {
            specs.push(insert.spec());
            names.push(insert.unit.name());
            devices.push(insert.device);
        }
        let mut statuses = Vec::new();
        let mut latency = 0;
        let mut units: Arc<str> = names.join(" → ").into();
        let processor = if specs.is_empty() {
            None
        } else {
            let mut worker = ChainWorker::prepare_cancellable(&specs, config, preparation);
            if matches!(worker, Err(crate::au::Error::Cancelled)) {
                return Err(crate::au::Error::Cancelled.to_string());
            }
            if worker.is_err() && !offline && !bus && specs.len() > 1 {
                // A failed source insert must not disable unrelated inserts. Probe only
                // on prepare failure; the successful path loads just one child per chain.
                let mut index = 0;
                let mut cancelled = false;
                specs.retain(|spec| {
                    if cancelled {
                        return false;
                    }
                    let i = index;
                    index += 1;
                    match crate::au::probe_cancellable(spec, config, preparation) {
                        Ok(_) => true,
                        Err(crate::au::Error::Cancelled) => {
                            cancelled = true;
                            false
                        }
                        Err(error) => {
                            let fault = Arc::new(Fault::new(
                                Arc::from(names[i]),
                                Arc::from([devices[i]]),
                                false,
                                None,
                            ));
                            fault.fail((&error).into(), error.to_string());
                            statuses.push(fault);
                            false
                        }
                    }
                });
                if cancelled {
                    return Err(crate::au::Error::Cancelled.to_string());
                }
                if !statuses.is_empty() && !specs.is_empty() {
                    let mut i = 0;
                    names.retain(|_| {
                        let keep = !statuses
                            .iter()
                            .any(|fault| fault.slot(devices[i]).is_some());
                        i += 1;
                        keep
                    });
                    devices.retain(|&device| {
                        !statuses.iter().any(|fault| fault.slot(device).is_some())
                    });
                    units = names.join(" → ").into();
                    worker = ChainWorker::prepare_cancellable(&specs, config, preparation);
                } else if specs.is_empty() {
                    return Ok(Self {
                        processor: Some(Processor::Failed),
                        dry: Delay::default(),
                        latency,
                        units,
                        statuses,
                    });
                }
            }
            match worker {
                Ok(mut worker) => {
                    for info in worker.units() {
                        let frames = (info.latency_seconds * f64::from(rate_hz)).round();
                        if !(0.0..=(32 * 1024 * 1024) as f64).contains(&frames) {
                            return Err(format!("{units}: invalid plug-in latency."));
                        }
                        latency = usize::checked_add(latency, frames as usize)
                            .ok_or("Plug-in latency overflow.")?;
                    }
                    if offline {
                        Some(Processor::Offline {
                            worker: Box::new(worker),
                            clock: None,
                        })
                    } else {
                        latency = latency
                            .checked_add(2 * quantum)
                            .ok_or("Plug-in latency overflow.")?;
                        let fault = Arc::new(Fault::new(
                            Arc::clone(&units),
                            devices.into(),
                            bus,
                            Some(!processing.direct),
                        ));
                        statuses.push(Arc::clone(&fault));
                        let lifetime = Cancellation::default();
                        worker.adopt(&lifetime).map_err(|error| error.to_string())?;
                        Some(Processor::Live(Box::new(LiveChain::new(
                            worker, quantum, fault, lifetime, manual,
                        )?)))
                    }
                }
                Err(error) if offline || matches!(error, crate::au::Error::Cancelled) => {
                    return Err(format!("{units}: {error}"));
                }
                Err(error) => {
                    let fault = Arc::new(Fault::new(Arc::clone(&units), devices.into(), bus, None));
                    fault.fail((&error).into(), error.to_string());
                    statuses.push(fault);
                    Some(Processor::Failed)
                }
            }
        };
        Ok(Self {
            processor,
            dry: Delay::new(if bus || offline { 0 } else { latency }, budget)?,
            latency,
            units,
            statuses,
        })
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self.processor,
            Some(Processor::Live(_) | Processor::Offline { .. })
        )
    }

    pub fn latency_frames(&self) -> u64 {
        self.latency as u64
    }

    fn reset(&mut self) {
        self.dry.reset();
        if let Some(Processor::Live(live)) = &mut self.processor {
            live.reset();
        }
    }

    pub fn process(
        &mut self,
        clock: TransportClock,
        block: &mut [[f32; 2]],
        bus: bool,
        wet: Option<&mut [bool]>,
    ) -> Result<(), RenderError> {
        match &mut self.processor {
            None => {}
            Some(Processor::Failed) if bus => block.fill([0.; 2]),
            Some(Processor::Failed) => {}
            Some(Processor::Offline {
                worker,
                clock: previous,
            }) => {
                let mut out = [[0.; 2]; BLOCK_FRAMES];
                let render = (|| {
                    if let Some(transport) = clock.update(*previous) {
                        worker.set_transport(Some(transport))?;
                    }
                    *previous = Some(clock);
                    worker.process(
                        0,
                        clock.sample,
                        clock.sample,
                        block.as_flattened(),
                        out[..block.len()].as_flattened_mut(),
                    )
                })();
                render.map_err(|error| RenderError {
                    units: Arc::clone(&self.units),
                    first_frame: clock.timeline,
                    end_frame: clock.timeline + block.len() as u64,
                    reason: error.to_string(),
                })?;
                block.copy_from_slice(&out[..block.len()]);
            }
            Some(Processor::Live(live)) => live.process(clock, block, &mut self.dry, bus, wet),
        }
        Ok(())
    }
}

pub(crate) struct SourcePath {
    pub chain: Chain,
    pub dry: Delay,
    pub mono_fallback: Delay,
    pub sends: Range<usize>,
}

pub(crate) struct SendPath {
    pub target: usize,
    pub delay: Delay,
}

pub(crate) struct ReturnPath {
    pub chain: Chain,
    pub delay: Delay,
    pub samples: [[f32; 2]; BLOCK_FRAMES],
}

pub(crate) struct Graph {
    pub sources: Vec<SourcePath>,
    pub returns: Vec<ReturnPath>,
    pub sends: Vec<SendPath>,
    pub master: Chain,
    pub latency: u64,
    pub rate_hz: u32,
    pub frame: Option<u64>,
}

impl Graph {
    pub fn prepare(
        plan: &RoutingPlan,
        processing: Processing,
        preparation: &Cancellation,
    ) -> Result<Option<Box<Self>>, String> {
        if preparation.cancelled() {
            return Err(crate::au::Error::Cancelled.to_string());
        }
        if plan.is_empty() {
            return Ok(None);
        }
        // Bound all compensation and fallback lines together, not per plug-in.
        let mut budget = 256 * 1024 * 1024 / size_of::<[f32; 2]>();
        let direct = processing.direct;
        let mut prepare = |inserts: &[Insert], bus| {
            Chain::prepare(inserts, processing, bus, &mut budget, preparation)
        };
        let source_chains = plan
            .sources
            .iter()
            .map(|chain| prepare(chain, false))
            .collect::<Result<Vec<_>, _>>()?;
        let return_chains = plan
            .returns
            .iter()
            .map(|bus| prepare(&bus.chain, true))
            .collect::<Result<Vec<_>, _>>()?;
        let master = prepare(&plan.master, false)?;
        let mut arrivals = vec![0; return_chains.len()];
        for send in &plan.sends {
            arrivals[send.target] = arrivals[send.target].max(source_chains[send.source].latency);
        }
        let mut summed = source_chains
            .iter()
            .map(|source| source.latency)
            .max()
            .unwrap_or(0);
        for (arrival, chain) in arrivals.iter().zip(&return_chains) {
            summed = summed.max(
                arrival
                    .checked_add(chain.latency)
                    .ok_or("Plug-in latency overflow.")?,
            );
        }
        let latency = summed
            .checked_add(master.latency)
            .ok_or("Plug-in latency overflow.")?;
        let mut next_send = 0;
        let mut sources = Vec::with_capacity(source_chains.len());
        let mut sends = Vec::with_capacity(plan.sends.len());
        for (slot, chain) in source_chains.into_iter().enumerate() {
            let first = next_send;
            while let Some(send) = plan.sends.get(next_send).filter(|send| send.source == slot) {
                sends.push(SendPath {
                    target: send.target,
                    delay: Delay::new(arrivals[send.target] - chain.latency, &mut budget)?,
                });
                next_send += 1;
            }
            let dry = Delay::new(if direct { 0 } else { summed - chain.latency }, &mut budget)?;
            let mono_fallback = Delay::new(
                if processing.offline { 0 } else { chain.latency },
                &mut budget,
            )?;
            sources.push(SourcePath {
                chain,
                dry,
                mono_fallback,
                sends: first..next_send,
            });
        }
        let returns = return_chains
            .into_iter()
            .zip(arrivals)
            .map(|(chain, arrival)| {
                Ok(ReturnPath {
                    delay: Delay::new(
                        if direct {
                            0
                        } else {
                            summed - arrival - chain.latency
                        },
                        &mut budget,
                    )?,
                    chain,
                    samples: [[0.; 2]; BLOCK_FRAMES],
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Some(Box::new(Self {
            sources,
            returns,
            sends,
            master,
            latency: latency as u64,
            rate_hz: processing.rate_hz,
            frame: None,
        })))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn pump(&mut self) -> bool {
        let mut work = false;
        for chain in self
            .sources
            .iter_mut()
            .map(|source| &mut source.chain)
            .chain(self.returns.iter_mut().map(|bus| &mut bus.chain))
            .chain(std::iter::once(&mut self.master))
        {
            if let Some(Processor::Live(worker)) = &mut chain.processor {
                work |= worker.pump();
            }
        }
        work
    }

    pub fn faults(&self) -> impl Iterator<Item = Arc<Fault>> + '_ {
        self.sources
            .iter()
            .map(|source| &source.chain)
            .chain(self.returns.iter().map(|bus| &bus.chain))
            .chain(std::iter::once(&self.master))
            .flat_map(|chain| chain.statuses.iter().cloned())
    }

    pub fn reset(&mut self) {
        self.frame = None;
        for source in &mut self.sources {
            source.chain.reset();
            source.dry.reset();
            source.mono_fallback.reset();
        }
        for send in &mut self.sends {
            send.delay.reset();
        }
        for bus in &mut self.returns {
            bus.chain.reset();
            bus.delay.reset();
        }
        self.master.reset();
    }
}
