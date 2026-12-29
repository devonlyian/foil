use std::{cmp::Reverse, collections::BinaryHeap, ops::Range, sync::Arc};

use foil_project::session::{
    ChannelId, DeviceId,
    routing::{PluginState, SEND_SILENCE_DB},
};

use crate::{
    EffectMonitor, MAX_BUSES, TrackMix,
    instrument::{INSTRUMENT_OVERFLOW, InstrumentEvents, MAX_INSTRUMENT_EVENTS, SourceEvent},
    plugin::{Cancellation, ChainConfig, ChainWorker, UnitSpec},
    render::BLOCK_FRAMES,
    streaming::PAGE_FRAMES,
};

mod built_in;
use built_in::BuiltIn;
mod curves;
mod editor;
mod realtime;
use curves::BlockCurves;
pub(crate) use curves::{CurveTable, DeviceCurves, compensated};
pub(crate) use editor::{EditorAction, EditorControl, EditorTag, answer};
pub use editor::{
    EffectFailureKind, EffectSlotState, EffectSlotStatus, ParameterList, PluginEditorState,
};
pub use realtime::ChainStatus;
pub(crate) use realtime::Fault;
use realtime::LiveChain;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Insert {
    pub device: DeviceId,
    pub unit: PluginState,
    pub bypassed: bool,
    /// What its sidechain hears. A sidechain without one hears silence.
    pub key: Option<Node>,
}

impl Insert {
    fn same_key(&self, other: &Self) -> bool {
        self.key == other.key && self.unit.sidechain() == other.unit.sidechain()
    }

    fn same_processor(&self, other: &Self) -> bool {
        let Some(effect) = self.unit.key().built_in() else {
            return self == other;
        };
        self.device == other.device
            && self.same_key(other)
            && other.unit.key().built_in() == Some(effect)
            && effect
                .parameters()
                .filter(|p| p.spec().structural)
                .all(|p| self.unit.setting(p) == other.unit.setting(p))
    }
    fn spec(&self) -> UnitSpec {
        UnitSpec::from(&self.unit)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Bus {
    pub id: ChannelId,
    pub chain: Vec<Insert>,
    pub mix: TrackMix,
    /// The bus this one plays into. `None` is Master.
    pub output: Option<usize>,
}

/// A channel that plays into Master or a bus, by its slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Node {
    Source(usize),
    Bus(usize),
}

impl Default for Node {
    fn default() -> Self {
        Self::Source(0)
    }
}

impl Node {
    fn index(self, sources: usize) -> usize {
        match self {
            Self::Source(slot) => slot,
            Self::Bus(slot) => sources + slot,
        }
    }

    fn at(index: usize, sources: usize) -> Self {
        index
            .checked_sub(sources)
            .map_or(Self::Source(index), Self::Bus)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Send {
    pub source: Node,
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

/// A channel whose signal after its fader an offline render keeps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Stem {
    /// `None` is Master.
    pub node: Option<Node>,
    /// Keeps silence, whatever the channel plays.
    pub silent: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RoutingPlan {
    pub sources: Vec<Vec<Insert>>,
    /// The bus each source plays into. `None` is Master.
    pub outputs: Vec<Option<usize>>,
    /// Empty when no source has a plug-in instrument; otherwise indexed by source slot.
    pub instruments: Vec<Option<Insert>>,
    pub master: Vec<Insert>,
    /// Plays after the fader of Master. Empty while mastering is off.
    pub mastering: Vec<Insert>,
    pub buses: Vec<Bus>,
    /// Sorted by source.
    pub sends: Vec<Send>,
    /// In device order. A graph that is already running can play others.
    pub curves: Vec<DeviceCurves>,
    /// Empty in a live plan.
    pub stems: Vec<Stem>,
}

/// What a chain needs to play its curves.
struct ChainCurves {
    table: Arc<CurveTable>,
    /// The parameters it was prepared to move, for each unit.
    driven: Vec<Arc<[u64]>>,
    /// Frames of delay before the first unit of this run.
    upstream: usize,
    rate_hz: u32,
}

impl RoutingPlan {
    pub fn is_empty(&self) -> bool {
        self.buses.is_empty() && self.stems.is_empty() && !self.has_active_devices()
    }

    pub fn has_active_devices(&self) -> bool {
        self.devices()
            .any(|insert| !insert.bypassed || insert.unit.key().built_in().is_some())
    }

    /// Every source and bus after all the channels it hears, otherwise by slot, sources first.
    /// `None` if a channel would hear itself.
    pub fn order(&self) -> Option<Vec<Node>> {
        let sources = self.sources.len();
        let outputs = self
            .outputs
            .iter()
            .copied()
            .chain(self.buses.iter().map(|bus| bus.output))
            .enumerate()
            .filter_map(|(from, output)| Some((from, sources + output?)));
        let sends = self
            .sends
            .iter()
            .map(|send| (send.source.index(sources), sources + send.target));
        // Nothing hears Master, so its own keys never decide the order.
        let chains = self
            .sources
            .iter()
            .chain(self.buses.iter().map(|bus| &bus.chain));
        let keys = chains.enumerate().flat_map(|(to, chain)| {
            chain
                .iter()
                .filter_map(move |insert| Some((insert.key?.index(sources), to)))
        });
        let mut edges: Vec<_> = outputs.chain(sends).chain(keys).collect();
        edges.sort_unstable();
        let mut inputs = vec![0_usize; sources + self.buses.len()];
        for &(_, to) in &edges {
            inputs[to] += 1;
        }
        let mut ready: BinaryHeap<_> = (0..inputs.len())
            .filter(|&index| inputs[index] == 0)
            .map(Reverse)
            .collect();
        let mut order = Vec::with_capacity(inputs.len());
        while let Some(Reverse(at)) = ready.pop() {
            order.push(Node::at(at, sources));
            let first = edges.partition_point(|&(from, _)| from < at);
            for &(_, to) in edges[first..].iter().take_while(|&&(from, _)| from == at) {
                inputs[to] -= 1;
                if inputs[to] == 0 {
                    ready.push(Reverse(to));
                }
            }
        }
        (order.len() == inputs.len()).then_some(order)
    }

    pub fn same_graph(&self, other: &Self) -> bool {
        self.editor_state_only(other, |_, _| false)
    }

    pub fn native(
        self,
        rate_hz: u32,
        device_frames: u32,
        instruments: bool,
        cancel: &Cancellation,
    ) -> Result<(Self, Vec<ChainStatus>), String> {
        let config = ChainConfig::new(rate_hz, device_frames, false);
        self.native_with(instruments, |insert| {
            crate::plugin::probe_cancellable(&insert.spec(), config, cancel)
                .map(|info| info.latency_seconds)
        })
    }

    fn native_with(
        mut self,
        instruments: bool,
        mut probe: impl FnMut(&Insert) -> Result<f64, crate::plugin::Error>,
    ) -> Result<(Self, Vec<ChainStatus>), String> {
        // Direct monitoring bypasses mastering.
        self.mastering.clear();
        let mut exclusions = Vec::new();
        let mut exclude = |insert: &Insert, instrument: bool| -> Result<bool, String> {
            let reason: Arc<str> = if instrument && !instruments {
                Arc::from("Low-latency instrument monitoring is disabled.")
            } else {
                match probe(insert) {
                    Err(crate::plugin::Error::Cancelled) => {
                        return Err(crate::plugin::Error::Cancelled.to_string());
                    }
                    Ok(seconds) if native_latency(seconds) => return Ok(false),
                    Ok(_) => Arc::from(NATIVE_LATENCY_EXCLUSION),
                    Err(error) => {
                        format!("Native Direct could not validate this plug-in: {error}").into()
                    }
                }
            };
            exclusions.push(ChainStatus {
                units: Arc::from(insert.unit.name()),
                dropouts: 0,
                error: Some(reason),
                standard_monitoring: instrument,
            });
            Ok(true)
        };
        // Returns are late with their sends anyway, but groups are in the direct path.
        let groups = self
            .buses
            .iter_mut()
            .filter(|bus| bus.id.is_group())
            .flat_map(|bus| &mut bus.chain);
        for insert in self
            .sources
            .iter_mut()
            .flatten()
            .chain(groups)
            .chain(self.master.iter_mut())
            .filter(|unit| !unit.bypassed && unit.unit.key().built_in().is_none())
        {
            insert.bypassed = exclude(insert, false)?;
        }
        for slot in &mut self.instruments {
            if let Some(insert) = slot.as_ref()
                && exclude(insert, true)?
            {
                *slot = None;
            }
        }
        // The direct graph does not play the song, so there is nothing to key from.
        for insert in self.inserts_mut() {
            if insert.unit.sidechain().is_none() {
                continue;
            }
            insert.key = None;
            if !insert.bypassed {
                exclusions.push(ChainStatus {
                    units: Arc::from(insert.unit.name()),
                    dropouts: 0,
                    error: Some(Arc::from(NATIVE_SIDECHAIN_EXCLUSION)),
                    standard_monitoring: false,
                });
            }
        }
        if self.instruments.iter().all(Option::is_none) {
            self.instruments.clear();
        }
        Ok((self, exclusions))
    }

    pub fn inserts(&self) -> impl Iterator<Item = &Insert> + Clone {
        self.sources
            .iter()
            .flatten()
            .chain(self.buses.iter().flat_map(|bus| &bus.chain))
            .chain(&self.master)
            .chain(&self.mastering)
    }

    pub fn built_ins(&self) -> impl Iterator<Item = &Insert> + Clone {
        self.inserts()
            .filter(|insert| insert.unit.key().built_in().is_some())
    }

    pub fn inserts_mut(&mut self) -> impl Iterator<Item = &mut Insert> {
        self.sources
            .iter_mut()
            .flatten()
            .chain(self.buses.iter_mut().flat_map(|bus| &mut bus.chain))
            .chain(&mut self.master)
            .chain(&mut self.mastering)
    }

    pub fn built_ins_mut(&mut self) -> impl Iterator<Item = &mut Insert> {
        self.inserts_mut()
            .filter(|insert| insert.unit.key().built_in().is_some())
    }

    pub fn devices(&self) -> impl Iterator<Item = &Insert> + Clone {
        self.inserts().chain(self.instruments.iter().flatten())
    }

    pub fn editor_state_only(
        &self,
        next: &Self,
        applied: impl Fn(DeviceId, &PluginState) -> bool,
    ) -> bool {
        let same_device = |a: &Insert, b: &Insert| {
            a.same_processor(b)
                || a.unit.key().built_in().is_none()
                    && a.device == b.device
                    && a.bypassed == b.bypassed
                    && a.same_key(b)
                    && a.unit.key().same_plugin(b.unit.key())
                    && a.unit.name() == b.unit.name()
                    && applied(b.device, &b.unit)
        };
        let same_chain = |a: &[Insert], b: &[Insert]| {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_device(a, b))
        };
        self.instruments.len() == next.instruments.len()
            && self
                .instruments
                .iter()
                .zip(&next.instruments)
                .all(|(a, b)| same_chain(a.as_slice(), b.as_slice()))
            && self.sources.len() == next.sources.len()
            && self
                .sources
                .iter()
                .zip(&next.sources)
                .all(|(a, b)| same_chain(a, b))
            && self.outputs == next.outputs
            && same_chain(&self.master, &next.master)
            && same_chain(&self.mastering, &next.mastering)
            && self.buses.len() == next.buses.len()
            && self.buses.iter().zip(&next.buses).all(|(a, b)| {
                (a.id, a.output) == (b.id, b.output) && same_chain(&a.chain, &b.chain)
            })
            && self.sends.len() == next.sends.len()
            && self
                .sends
                .iter()
                .zip(&next.sends)
                .all(|(a, b)| (a.source, a.target) == (b.source, b.target))
    }

    pub fn valid(&self, tracks: usize) -> bool {
        let mut previous_source = None;
        let mut destinations = [0_u64; MAX_BUSES.div_ceil(64)];
        let output = |slot: Option<usize>| slot.is_none_or(|slot| slot < self.buses.len());
        let known = |node| match node {
            Node::Source(slot) => slot < tracks,
            Node::Bus(slot) => slot < self.buses.len(),
        };
        (self.sources.len() == tracks || self.is_empty() && self.sources.is_empty())
            && self.outputs.len() == self.sources.len()
            && self.outputs.iter().all(|&slot| output(slot))
            && (self.instruments.is_empty()
                || self.instruments.len() == self.sources.len()
                    && self.instruments.iter().any(Option::is_some)
                    && self
                        .instruments
                        .iter()
                        .flatten()
                        .all(|insert| !insert.bypassed && insert.unit.key().is_instrument()))
            && self
                .inserts()
                .all(|insert| !insert.unit.key().is_instrument() && insert.key.is_none_or(known))
            && self.buses.len() <= MAX_BUSES
            && self.buses.iter().enumerate().all(|(i, bus)| {
                matches!(bus.id, ChannelId::Group(_) | ChannelId::Fx(_))
                    && output(bus.output)
                    && !self.buses[..i].iter().any(|previous| previous.id == bus.id)
            })
            && self.sends.iter().all(|send| {
                if !known(send.source)
                    || send.target >= self.buses.len()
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
            && self.order().is_some()
    }
}

const NATIVE_LATENCY_EXCLUSION: &str =
    "Reported latency exceeds 3 ms; excluded from Native Direct only.";

const NATIVE_SIDECHAIN_EXCLUSION: &str =
    "Native Direct monitoring does not hear the sidechain source.";

fn native_latency(seconds: f64) -> bool {
    (0.0..=0.003).contains(&seconds)
}

#[cfg(test)]
mod tests {
    use foil_project::session::effects::{BuiltInEffect, MASTERING_LIMITER};

    use super::*;

    fn bus(id: u128, output: Option<usize>) -> Bus {
        Bus {
            id: ChannelId::Fx(format!("{id:032x}").parse().unwrap()),
            chain: Vec::new(),
            mix: TrackMix::default(),
            output,
        }
    }

    #[test]
    fn the_order_follows_slots_unless_an_input_comes_later() {
        use Node::{Bus as B, Source as S};
        let plan = RoutingPlan {
            sources: vec![vec![]; 3],
            outputs: vec![None; 3],
            buses: vec![bus(1, None), bus(2, Some(0))],
            sends: vec![Send {
                source: S(0),
                target: 1,
                ..Send::default()
            }],
            ..RoutingPlan::default()
        };
        assert!(plan.valid(3));
        assert_eq!(plan.order(), Some(vec![S(0), S(1), S(2), B(1), B(0)]));
    }

    #[test]
    fn a_cycle_has_no_order() {
        let plan = RoutingPlan {
            buses: vec![bus(1, Some(1)), bus(2, Some(0))],
            ..RoutingPlan::default()
        };
        assert_eq!(plan.order(), None);
        assert!(!plan.valid(0));
    }

    #[test]
    fn connecting_a_sidechain_is_never_a_change_of_settings_alone() {
        use foil_project::session::routing::{AuKey, PluginKey};

        let external = PluginState::new(
            PluginKey::AudioUnit {
                component: AuKey::new(u32::from_be_bytes(*b"aufx"), 1, 1),
                version: 1,
            },
            "Gate",
            Arc::from([]),
        );
        for unit in [external, BuiltInEffect::Compressor.unit()] {
            let plan = |unit, key| RoutingPlan {
                buses: vec![bus(1, None)],
                master: vec![Insert {
                    device: DeviceId::Plugin(
                        "b7ede567-f6a5-48fd-8bf5-80f719efc3e9".parse().unwrap(),
                    ),
                    unit,
                    bypassed: false,
                    key,
                }],
                ..RoutingPlan::default()
            };
            let own = plan(unit.clone(), None);
            let source = own.buses[0].id;
            let missing = plan(unit.clone().with_sidechain(Some(source)), None);
            let connected = plan(unit.with_sidechain(Some(source)), Some(Node::Bus(0)));
            for (old, new) in [(&own, &missing), (&missing, &connected), (&connected, &own)] {
                assert!(!old.editor_state_only(new, |_, _| true));
            }
        }
    }

    #[test]
    fn native_direct_limit_is_per_unit_in_seconds() {
        let sample = 1. / 48_000.;
        assert!(native_latency(144. * sample));
        assert!(!native_latency(145. * sample));
        assert!(!native_latency(f64::NAN));
        assert!(!native_latency(f64::INFINITY));
    }

    #[test]
    fn au_instrument_native_excludes_only_unsupported_slots_and_keeps_primary() {
        use foil_project::session::routing::{AuKey, PluginKey};

        let instrument = |name| Insert {
            device: DeviceId::Plugin("b7ede567-f6a5-48fd-8bf5-80f719efc3e9".parse().unwrap()),
            unit: PluginState::new(
                PluginKey::AudioUnit {
                    component: AuKey::new(u32::from_be_bytes(*b"aumu"), 1, 1),
                    version: 1,
                },
                name,
                Arc::from([]),
            ),
            bypassed: false,
            key: None,
        };
        let plan = RoutingPlan {
            sources: vec![vec![]; 4],
            instruments: vec![
                Some(instrument("Eligible")),
                None,
                Some(instrument("Too slow")),
                Some(instrument("Unsupported")),
            ],
            ..RoutingPlan::default()
        };
        let (direct, exclusions) = plan
            .clone()
            .native_with(true, |slot| match slot.unit.name() {
                "Eligible" => Ok(0.003),
                "Too slow" => Ok(0.004),
                "Unsupported" => Err(crate::plugin::Error::Invalid("unsupported device block")),
                _ => unreachable!(),
            })
            .unwrap();
        assert_eq!(
            direct
                .instruments
                .iter()
                .map(|slot| slot.as_ref().map(|i| i.unit.name()))
                .collect::<Vec<_>>(),
            [Some("Eligible"), None, None, None]
        );
        assert_eq!(plan.instruments.iter().flatten().count(), 3);
        assert_eq!(exclusions.len(), 2);
        assert!(exclusions.iter().all(|slot| slot.standard_monitoring));
        assert_eq!(
            exclusions[0].error.as_deref(),
            Some(NATIVE_LATENCY_EXCLUSION)
        );
        assert!(
            exclusions[1]
                .error
                .as_deref()
                .unwrap()
                .contains("unsupported device block")
        );

        let (direct, exclusions) = plan
            .clone()
            .native_with(false, |_| panic!("Disabled instrument must not be probed"))
            .unwrap();
        assert!(direct.is_empty());
        assert_eq!(exclusions.len(), 3);
        assert!(exclusions.iter().all(|slot| slot.standard_monitoring));
        assert!(
            plan.native_with(true, |_| Err(crate::plugin::Error::Cancelled))
                .is_err()
        );
    }

    #[test]
    fn native_direct_monitoring_bypasses_mastering() {
        let plan = RoutingPlan {
            mastering: vec![Insert {
                device: DeviceId::Plugin(MASTERING_LIMITER),
                unit: BuiltInEffect::Limiter.unit(),
                bypassed: false,
                key: None,
            }],
            ..RoutingPlan::default()
        };
        assert!(!plan.is_empty());
        let (direct, exclusions) = plan.native_with(true, |_| Ok(0.)).unwrap();
        assert!(direct.mastering.is_empty());
        assert!(direct.is_empty());
        assert!(exclusions.is_empty());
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

    fn update(self, previous: Option<Self>) -> Option<crate::plugin::Transport> {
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
        Some(crate::plugin::Transport {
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
#[error("Plug-in {units} at frames {first_frame}–{end_frame}: {reason}")]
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

    /// Direct monitoring and offline renders are not what the effect views show.
    pub(crate) fn feeds_monitors(self) -> bool {
        !self.offline && !self.direct
    }

    pub fn direct(mut self) -> Self {
        self.direct = true;
        self
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChainRole {
    Insert,
    Return,
    Instrument,
}

impl ChainRole {
    fn silent_on_failure(self) -> bool {
        self != Self::Insert
    }
}

struct OfflineChain {
    worker: ChainWorker,
    clock: Option<TransportClock>,
    generation: u64,
    reset_pending: bool,
    instrument: Option<InstrumentEvents>,
    curves: BlockCurves,
}

impl OfflineChain {
    fn reset(&mut self) {
        self.clock = None;
        self.curves.reset();
        self.generation = self.generation.wrapping_add(1);
        self.reset_pending = true;
        if let Some(events) = &mut self.instrument {
            events.reset();
        }
    }

    fn update(&mut self, clock: TransportClock, frames: usize) -> Result<(), crate::plugin::Error> {
        if self.reset_pending {
            self.worker.reset(self.generation)?;
            self.reset_pending = false;
        }
        if let Some(transport) = clock.update(self.clock) {
            self.worker.set_transport(Some(transport))?;
        }
        self.worker.schedule(self.curves.block(clock, frames));
        self.clock = Some(clock);
        Ok(())
    }
}

enum Processor {
    Offline(Box<OfflineChain>),
    Live(Box<LiveChain>),
    Failed,
}

pub(crate) struct Chain {
    role: ChainRole,
    stages: Vec<Stage>,
    latency: usize,
}

enum Stage {
    /// Waits for the signal that keys the next stage.
    Align(Delay),
    Plugins(PluginRun, StageKey),
    BuiltIn(Box<BuiltIn>, StageKey),
}

/// What the detector of a stage hears.
#[derive(Clone, Copy)]
enum StageKey {
    /// Its own input.
    Own,
    /// A sidechain without a source.
    Silent,
    /// One of [`Graph::keys`].
    Tap(usize),
}

impl StageKey {
    fn samples(self, keys: &[KeyPath], frames: usize) -> Option<&[[f32; 2]]> {
        const SILENCE: &[[f32; 2]] = &[[0.; 2]; BLOCK_FRAMES];
        match self {
            Self::Own => None,
            Self::Silent => Some(&SILENCE[..frames]),
            Self::Tap(index) => Some(&keys[index].samples[..frames]),
        }
    }
}

/// What all chains of a graph are prepared with.
struct Preparation<'a> {
    table: &'a Arc<CurveTable>,
    processing: Processing,
    cancel: &'a Cancellation,
    /// Bounds all compensation and fallback lines together, not per plug-in.
    delay_frames: usize,
    /// Of each node that is prepared, indexed by [`Node::index`].
    latencies: Vec<usize>,
    /// The number of sources.
    sources: usize,
    keys: Vec<KeyPath>,
}

impl Preparation<'_> {
    /// What keys `insert`, whose input is `before` frames late, and how many frames that input
    /// has to wait for it.
    fn key(&mut self, insert: &Insert, before: usize) -> Result<(StageKey, usize), String> {
        if insert.unit.sidechain().is_none() {
            return Ok((StageKey::Own, 0));
        }
        let Some(source) = insert.key else {
            return Ok((StageKey::Silent, 0));
        };
        let latency = self.latencies[source.index(self.sources)];
        let delay = Delay::new(before.saturating_sub(latency), &mut self.delay_frames)?;
        self.keys.push(KeyPath {
            source,
            delay,
            samples: [[0.; 2]; BLOCK_FRAMES],
        });
        let key = StageKey::Tap(self.keys.len() - 1);
        Ok((key, latency.saturating_sub(before)))
    }
}

struct PluginRun {
    processor: Processor,
    dry: Delay,
    latency: usize,
    units: Arc<str>,
    statuses: Vec<Arc<Fault>>,
}

impl Chain {
    /// `effect` is the slot of the first built-in insert among [`RoutingPlan::built_ins`].
    fn prepare(
        mut inserts: &[Insert],
        mut effect: usize,
        upstream: usize,
        role: ChainRole,
        preparation: &mut Preparation<'_>,
    ) -> Result<Self, String> {
        let mut chain = Self {
            role,
            stages: Vec::new(),
            latency: 0,
        };
        while let Some((first, rest)) = inserts.split_first() {
            let before = upstream
                .checked_add(chain.latency)
                .ok_or("Plug-in latency overflow.")?;
            let (stage, latency) = if first.unit.key().built_in().is_some() {
                let (key, before) = chain.align(first, before, preparation)?;
                let built_in = Box::new(BuiltIn::new(
                    first,
                    effect,
                    before,
                    preparation.processing,
                    preparation.table,
                    &mut preparation.delay_frames,
                )?);
                effect += 1;
                inserts = rest;
                let latency = built_in.latency();
                (Stage::BuiltIn(built_in, key), latency)
            } else {
                // Only the first plug-in of a run can hear a sidechain.
                let end = inserts
                    .iter()
                    .skip(1)
                    .position(|insert| {
                        insert.unit.key().built_in().is_some()
                            || !insert.bypassed && insert.unit.sidechain().is_some()
                    })
                    .map_or(inserts.len(), |index| index + 1);
                let (external, rest) = inserts.split_at(end);
                inserts = rest;
                let Some(first) = external.iter().find(|insert| !insert.bypassed) else {
                    continue;
                };
                let (key, before) = chain.align(first, before, preparation)?;
                let run = PluginRun::prepare(external, before, role, preparation)?;
                let latency = run.latency;
                (Stage::Plugins(run, key), latency)
            };
            chain.latency = chain
                .latency
                .checked_add(latency)
                .ok_or("Plug-in latency overflow.")?;
            chain.stages.push(stage);
        }
        Ok(chain)
    }

    /// Delays the chain until the signal that keys `insert` arrives, if it is later than `before`.
    /// Returns that key and how late the input of `insert` is then.
    fn align(
        &mut self,
        insert: &Insert,
        before: usize,
        preparation: &mut Preparation<'_>,
    ) -> Result<(StageKey, usize), String> {
        let (key, wait) = preparation.key(insert, before)?;
        if wait > 0 {
            let delay = Delay::new(wait, &mut preparation.delay_frames)?;
            self.stages.push(Stage::Align(delay));
            self.latency += wait;
        }
        Ok((key, before + wait))
    }

    pub fn is_active(&self) -> bool {
        self.stages.iter().any(|stage| match stage {
            Stage::Plugins(run, _) => !matches!(run.processor, Processor::Failed),
            Stage::Align(_) | Stage::BuiltIn(..) => true,
        })
    }

    fn reset(&mut self) {
        for stage in &mut self.stages {
            match stage {
                Stage::Plugins(run, _) => run.reset(),
                Stage::BuiltIn(effect, _) => effect.reset(),
                Stage::Align(delay) => delay.reset(),
            }
        }
    }

    pub fn process<'a>(
        &mut self,
        clock: TransportClock,
        block: &mut [[f32; 2]],
        mut wet: Option<&mut [bool]>,
        song_frame: &dyn Fn(usize, u64) -> u64,
        monitor: &dyn Fn(usize) -> Option<&'a EffectMonitor>,
        keys: &[KeyPath],
    ) -> Result<(), RenderError> {
        debug_assert!(self.role != ChainRole::Instrument);
        if let Some(wet) = wet.as_deref_mut() {
            wet.fill(false);
        }
        for stage in &mut self.stages {
            match stage {
                Stage::Plugins(run, key) => {
                    let side = key.samples(keys, block.len());
                    run.process(self.role, clock, block, side, wet.as_deref_mut())?;
                }
                Stage::Align(delay) => {
                    for sample in block.iter_mut() {
                        *sample = delay.tick(*sample);
                    }
                }
                Stage::BuiltIn(effect, key) => {
                    let side = key.samples(keys, block.len());
                    effect.process(clock, block, side, song_frame, monitor(effect.slot));
                    if let Some(wet) = wet.as_deref_mut() {
                        wet.fill(true);
                    }
                }
            }
        }
        Ok(())
    }

    pub fn process_instrument(
        &mut self,
        clock: TransportClock,
        events: &[SourceEvent],
        block: &mut [[f32; 2]],
    ) -> Result<(), RenderError> {
        debug_assert!(self.role == ChainRole::Instrument);
        match &mut self.stages[0] {
            Stage::Plugins(run, _) => run.process_instrument(clock, events, block),
            _ => unreachable!("an instrument is a single plug-in"),
        }
    }

    pub fn instrument_overflow(
        &self,
        clock: TransportClock,
        frames: usize,
    ) -> Result<(), RenderError> {
        debug_assert!(self.role == ChainRole::Instrument);
        match &self.stages[0] {
            Stage::Plugins(run, _) => run.instrument_overflow(clock, frames),
            _ => unreachable!("an instrument is a single plug-in"),
        }
    }
}

impl PluginRun {
    fn prepare(
        inserts: &[Insert],
        upstream: usize,
        role: ChainRole,
        preparation: &mut Preparation<'_>,
    ) -> Result<Self, String> {
        let Preparation {
            table,
            processing,
            cancel,
            ref mut delay_frames,
            ..
        } = *preparation;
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
        let mut driven = table.addresses(&devices);
        for (spec, driven) in specs.iter_mut().zip(&driven) {
            *spec = spec.clone().driven(Arc::clone(driven));
        }
        let mut statuses = Vec::new();
        let mut latency = 0;
        let mut units: Arc<str> = names.join(" → ").into();
        let processor = {
            let mut worker = ChainWorker::prepare_cancellable(&specs, config, cancel);
            if matches!(worker, Err(crate::plugin::Error::Cancelled)) {
                return Err(crate::plugin::Error::Cancelled.to_string());
            }
            if worker.is_err() && !offline && role == ChainRole::Insert && specs.len() > 1 {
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
                    match crate::plugin::probe_cancellable(spec, config, cancel) {
                        Ok(_) => true,
                        Err(crate::plugin::Error::Cancelled) => {
                            cancelled = true;
                            false
                        }
                        Err(error) => {
                            let fault = Arc::new(Fault::new(
                                Arc::from(names[i]),
                                Arc::from([devices[i]]),
                                role,
                                None,
                            ));
                            fault.fail((&error).into(), error.to_string());
                            statuses.push(fault);
                            false
                        }
                    }
                });
                if cancelled {
                    return Err(crate::plugin::Error::Cancelled.to_string());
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
                    driven = specs.iter().map(UnitSpec::driven_addresses).collect();
                    units = names.join(" → ").into();
                    worker = ChainWorker::prepare_cancellable(&specs, config, cancel);
                } else if specs.is_empty() {
                    return Ok(Self {
                        processor: Processor::Failed,
                        dry: Delay::default(),
                        latency,
                        units,
                        statuses,
                    });
                }
            }
            let worker = match worker {
                Ok(worker)
                    if processing.direct
                        && role == ChainRole::Instrument
                        && !native_latency(worker.units()[0].latency_seconds) =>
                {
                    Err(crate::plugin::Error::Invalid(NATIVE_LATENCY_EXCLUSION))
                }
                Ok(worker) => {
                    let frames = worker.units().iter().try_fold(0_usize, |acc, info| {
                        let frames = (info.latency_seconds * f64::from(rate_hz)).round();
                        if !(0.0..=(32 * 1024 * 1024) as f64).contains(&frames) {
                            return Err(crate::plugin::Error::Invalid("Invalid plug-in latency."));
                        }
                        acc.checked_add(frames as usize)
                            .ok_or(crate::plugin::Error::Invalid("Plug-in latency overflow."))
                    });
                    match frames {
                        Ok(frames) => Ok((worker, frames)),
                        Err(error) if !offline && role == ChainRole::Instrument => Err(error),
                        Err(error) => return Err(format!("{units}: {error}")),
                    }
                }
                Err(error) => Err(error),
            };
            match worker {
                Ok((mut worker, frames)) => {
                    latency = frames;
                    if offline {
                        let curves = BlockCurves::new(
                            Arc::clone(table),
                            Arc::default(),
                            &devices,
                            worker.units(),
                            upstream,
                            rate_hz,
                        );
                        Processor::Offline(Box::new(OfflineChain {
                            worker,
                            curves,
                            clock: None,
                            generation: 0,
                            reset_pending: false,
                            instrument: (role == ChainRole::Instrument).then(InstrumentEvents::new),
                        }))
                    } else {
                        latency = latency
                            .checked_add(2 * quantum)
                            .ok_or("Plug-in latency overflow.")?;
                        let devices: Arc<[_]> = devices.into();
                        let fault = Arc::new(
                            Fault::new(
                                Arc::clone(&units),
                                Arc::clone(&devices),
                                role,
                                Some(!processing.direct),
                            )
                            .loaded(worker.units()),
                        );
                        let lifetime = Cancellation::default();
                        let live = match worker.adopt(&lifetime) {
                            Ok(()) => LiveChain::new(
                                worker,
                                ChainCurves {
                                    table: Arc::clone(table),
                                    driven,
                                    upstream,
                                    rate_hz,
                                },
                                quantum,
                                Arc::clone(&fault),
                                lifetime,
                                manual,
                            )
                            .map_err(|reason| (EffectFailureKind::Render, reason)),
                            Err(error @ crate::plugin::Error::Cancelled) => {
                                return Err(error.to_string());
                            }
                            Err(error) => Err(((&error).into(), error.to_string())),
                        };
                        match live {
                            Ok(live) => {
                                statuses.push(fault);
                                Processor::Live(Box::new(live))
                            }
                            Err((kind, reason)) if role == ChainRole::Instrument => {
                                statuses.push(Arc::new(Fault::preparation_failed(
                                    Arc::clone(&units),
                                    devices,
                                    role,
                                    processing.direct,
                                    kind,
                                    reason,
                                )));
                                latency = 0;
                                Processor::Failed
                            }
                            Err((_, reason)) => return Err(reason),
                        }
                    }
                }
                Err(error) if offline || matches!(error, crate::plugin::Error::Cancelled) => {
                    return Err(format!("{units}: {error}"));
                }
                Err(error) => {
                    statuses.push(Arc::new(Fault::preparation_failed(
                        Arc::clone(&units),
                        devices.into(),
                        role,
                        processing.direct,
                        (&error).into(),
                        error.to_string(),
                    )));
                    Processor::Failed
                }
            }
        };
        Ok(Self {
            processor,
            dry: Delay::new(
                if offline || role.silent_on_failure() {
                    0
                } else {
                    latency
                },
                delay_frames,
            )?,
            latency,
            units,
            statuses,
        })
    }

    fn reset(&mut self) {
        self.dry.reset();
        match &mut self.processor {
            Processor::Live(live) => live.reset(),
            Processor::Offline(offline) => offline.reset(),
            Processor::Failed => {}
        }
    }

    fn render_error(&self, clock: TransportClock, frames: usize, reason: String) -> RenderError {
        RenderError {
            units: Arc::clone(&self.units),
            first_frame: clock.timeline,
            end_frame: clock.timeline + frames as u64,
            reason,
        }
    }

    fn process(
        &mut self,
        role: ChainRole,
        clock: TransportClock,
        block: &mut [[f32; 2]],
        side: Option<&[[f32; 2]]>,
        wet: Option<&mut [bool]>,
    ) -> Result<(), RenderError> {
        match &mut self.processor {
            Processor::Failed if role.silent_on_failure() => block.fill([0.; 2]),
            Processor::Failed => {}
            Processor::Offline(offline) => {
                if let Some(wet) = wet {
                    wet.fill(true);
                }
                let mut out = [[0.; 2]; BLOCK_FRAMES];
                let render = (|| {
                    offline.update(clock, block.len())?;
                    offline.worker.process(
                        offline.generation,
                        clock.sample,
                        clock.sample,
                        block.as_flattened(),
                        side.map(<[_]>::as_flattened),
                        out[..block.len()].as_flattened_mut(),
                    )
                })();
                render.map_err(|error| self.render_error(clock, block.len(), error.to_string()))?;
                block.copy_from_slice(&out[..block.len()]);
            }
            Processor::Live(live) => live.process(clock, block, side, &mut self.dry, wet),
        }
        Ok(())
    }

    pub fn process_instrument(
        &mut self,
        clock: TransportClock,
        events: &[SourceEvent],
        block: &mut [[f32; 2]],
    ) -> Result<(), RenderError> {
        match &mut self.processor {
            Processor::Failed => block.fill([0.; 2]),
            Processor::Live(live) => live.process_instrument(clock, events, block),
            Processor::Offline(offline) => {
                let frames = block.len();
                let render = (|| {
                    if events.len() > MAX_INSTRUMENT_EVENTS {
                        return Err(crate::plugin::Error::Invalid(INSTRUMENT_OVERFLOW));
                    }
                    offline.update(clock, frames)?;
                    let events = offline
                        .instrument
                        .as_mut()
                        .unwrap()
                        .translate(events)
                        .map_err(crate::plugin::Error::Invalid)?;
                    offline.worker.process_instrument(
                        offline.generation,
                        clock.sample,
                        clock.sample,
                        events,
                        block.as_flattened_mut(),
                    )
                })();
                render.map_err(|error| self.render_error(clock, frames, error.to_string()))?;
            }
        }
        Ok(())
    }

    pub fn instrument_overflow(
        &self,
        clock: TransportClock,
        frames: usize,
    ) -> Result<(), RenderError> {
        if matches!(self.processor, Processor::Offline(_)) {
            return Err(self.render_error(clock, frames, INSTRUMENT_OVERFLOW.into()));
        }
        if let Some(fault) = self.statuses.first()
            && !fault.is_stopped()
        {
            fault.instrument_overflow();
        }
        Ok(())
    }
}

/// Where a channel plays after its fader, delayed until everything else arriving there.
pub(crate) struct OutPath {
    /// The slot of a bus. `None` is Master.
    pub target: Option<usize>,
    pub delay: Delay,
}

pub(crate) struct SourcePath {
    pub chain: Chain,
    pub instrument: Option<Chain>,
    pub score_allowed: bool,
    pub live_route: Option<(u64, u64)>,
    pub overdub_allowed: bool,
    pub out: OutPath,
    pub mono_fallback: Delay,
    pub sends: Range<usize>,
    /// Whether another channel's effect hears this source, even while it is silent.
    pub keyed: bool,
    latency: usize,
}

impl SourcePath {
    pub fn latency_frames(&self) -> u64 {
        self.latency as u64
    }
}

pub(crate) struct SendPath {
    pub target: usize,
    pub delay: Delay,
}

pub(crate) struct BusPath {
    pub chain: Chain,
    pub out: OutPath,
    pub sends: Range<usize>,
    /// What the inputs of this bus have added up to in the current block.
    pub samples: [[f32; 2]; BLOCK_FRAMES],
    latency: usize,
}

impl BusPath {
    pub fn latency_frames(&self) -> u64 {
        self.latency as u64
    }
}

/// The signal of a channel after its inserts and before its fader, as one effect hears it.
pub(crate) struct KeyPath {
    pub source: Node,
    /// Lines it up with the input of the effect.
    pub delay: Delay,
    pub samples: [[f32; 2]; BLOCK_FRAMES],
}

/// What a [`Stem`] has heard since the current page began.
pub(crate) struct StemPath {
    pub node: Option<Node>,
    pub silent: bool,
    /// Lines it up with the output of Master.
    pub delay: Delay,
    pub samples: Vec<[f32; 2]>,
}

/// The devices of one source or bus while the rest of the graph is prepared.
struct PreparedNode {
    instrument: Option<Chain>,
    chain: Chain,
}

pub(crate) struct Graph {
    /// Each source and bus after its inputs.
    pub order: Vec<Node>,
    pub sources: Vec<SourcePath>,
    pub buses: Vec<BusPath>,
    pub sends: Vec<SendPath>,
    pub keys: Vec<KeyPath>,
    pub stems: Vec<StemPath>,
    pub master: Chain,
    pub mastering: Chain,
    pub latency: u64,
    pub rate_hz: u32,
    pub frame: Option<u64>,
}

impl Graph {
    /// Plays the curves of `table`, whatever they are by then, not those of `plan`.
    pub fn prepare(
        plan: &RoutingPlan,
        table: &Arc<CurveTable>,
        processing: Processing,
        cancel: &Cancellation,
    ) -> Result<Option<Box<Self>>, String> {
        if cancel.cancelled() {
            return Err(crate::plugin::Error::Cancelled.to_string());
        }
        if plan.is_empty() {
            return Ok(None);
        }
        let order = plan.order().ok_or("The channel routing has a cycle.")?;
        let mut preparation = Preparation {
            table,
            processing,
            cancel,
            delay_frames: 256 * 1024 * 1024 / size_of::<[f32; 2]>(),
            latencies: vec![0; order.len()],
            sources: plan.sources.len(),
            keys: Vec::new(),
        };
        let direct = processing.direct;
        let count = plan.sources.len();
        let mut next_effect = 0;
        let mut effects = Vec::with_capacity(order.len());
        for chain in plan
            .sources
            .iter()
            .chain(plan.buses.iter().map(|bus| &bus.chain))
        {
            effects.push(next_effect);
            next_effect += chain
                .iter()
                .filter(|insert| insert.unit.key().built_in().is_some())
                .count();
        }
        let sends_of = |node| {
            let first = plan.sends.partition_point(|send| send.source < node);
            let end = plan.sends.partition_point(|send| send.source <= node);
            first..end
        };
        let output_of = |node| match node {
            Node::Source(slot) => plan.outputs[slot],
            Node::Bus(slot) => plan.buses[slot].output,
        };
        // When the latest input of each bus, and of Master, arrives.
        let mut arrivals = vec![0; plan.buses.len()];
        let mut summed = 0;
        let mut nodes: Vec<_> = order.iter().map(|_| None).collect();
        for &node in &order {
            let index = node.index(count);
            let (instrument, chain, arrival, role) = match node {
                Node::Source(slot) => (
                    plan.instruments.get(slot).and_then(Option::as_ref),
                    &plan.sources[slot],
                    0,
                    ChainRole::Insert,
                ),
                Node::Bus(slot) => {
                    let bus = &plan.buses[slot];
                    // A plug-in that fails must not silence everything playing into a group.
                    let role = if bus.id.is_group() {
                        ChainRole::Insert
                    } else {
                        ChainRole::Return
                    };
                    (None, &bus.chain, arrivals[slot], role)
                }
            };
            let instrument = instrument
                .map(|unit| {
                    Chain::prepare(
                        std::slice::from_ref(unit),
                        0,
                        0,
                        ChainRole::Instrument,
                        &mut preparation,
                    )
                })
                .transpose()?;
            let upstream = instrument
                .as_ref()
                .map_or(arrival, |instrument| instrument.latency);
            let chain = Chain::prepare(chain, effects[index], upstream, role, &mut preparation)?;
            let latency = upstream
                .checked_add(chain.latency)
                .ok_or("Plug-in latency overflow.")?;
            let output = output_of(node).map_or(&mut summed, |slot| &mut arrivals[slot]);
            *output = latency.max(*output);
            for send in &plan.sends[sends_of(node)] {
                arrivals[send.target] = arrivals[send.target].max(latency);
            }
            preparation.latencies[index] = latency;
            nodes[index] = Some(PreparedNode { instrument, chain });
        }
        let master = Chain::prepare(
            &plan.master,
            next_effect,
            summed,
            ChainRole::Insert,
            &mut preparation,
        )?;
        next_effect += plan
            .master
            .iter()
            .filter(|insert| insert.unit.key().built_in().is_some())
            .count();
        let mastered = summed
            .checked_add(master.latency)
            .ok_or("Plug-in latency overflow.")?;
        let mastering = Chain::prepare(
            &plan.mastering,
            next_effect,
            mastered,
            ChainRole::Insert,
            &mut preparation,
        )?;
        let Preparation {
            delay_frames: mut budget,
            latencies,
            keys,
            ..
        } = preparation;
        let latency = mastered
            .checked_add(mastering.latency)
            .ok_or("Plug-in latency overflow.")?;
        let mut sources = Vec::with_capacity(count);
        let mut buses = Vec::with_capacity(plan.buses.len());
        let mut sends = Vec::with_capacity(plan.sends.len());
        for (index, prepared) in nodes.into_iter().flatten().enumerate() {
            let PreparedNode { instrument, chain } = prepared;
            let latency = latencies[index];
            let node = Node::at(index, count);
            let range = sends_of(node);
            for send in &plan.sends[range.clone()] {
                sends.push(SendPath {
                    target: send.target,
                    delay: Delay::new(arrivals[send.target] - latency, &mut budget)?,
                });
            }
            let target = output_of(node);
            let arrival = target.map_or(summed, |slot| arrivals[slot]);
            let out = OutPath {
                target,
                delay: Delay::new(if direct { 0 } else { arrival - latency }, &mut budget)?,
            };
            match node {
                Node::Source(_) => sources.push(SourcePath {
                    mono_fallback: Delay::new(
                        if processing.offline || instrument.is_some() {
                            0
                        } else {
                            chain.latency
                        },
                        &mut budget,
                    )?,
                    chain,
                    instrument,
                    score_allowed: false,
                    live_route: None,
                    overdub_allowed: false,
                    out,
                    sends: range,
                    keyed: keys.iter().any(|key| key.source == node),
                    latency,
                }),
                Node::Bus(_) => buses.push(BusPath {
                    chain,
                    out,
                    sends: range,
                    samples: [[0.; 2]; BLOCK_FRAMES],
                    latency,
                }),
            }
        }
        let stems = plan
            .stems
            .iter()
            .map(|stem| {
                // Every node plays into Master in the end, so none is later than its output.
                // The Master stem is taken ahead of mastering.
                let own = stem
                    .node
                    .map_or(mastered, |node| latencies[node.index(count)]);
                Ok(StemPath {
                    node: stem.node,
                    silent: stem.silent,
                    delay: Delay::new(latency - own, &mut budget)?,
                    samples: Vec::with_capacity(PAGE_FRAMES),
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(Some(Box::new(Self {
            order,
            sources,
            buses,
            sends,
            keys,
            stems,
            master,
            mastering,
            latency: latency as u64,
            rate_hz: processing.rate_hz,
            frame: None,
        })))
    }

    fn stages_mut(&mut self) -> impl Iterator<Item = &mut Stage> {
        self.sources
            .iter_mut()
            .flat_map(|source| source.instrument.iter_mut().chain([&mut source.chain]))
            .chain(self.buses.iter_mut().map(|bus| &mut bus.chain))
            .chain([&mut self.master, &mut self.mastering])
            .flat_map(|chain| &mut chain.stages)
    }

    pub fn built_ins_mut(&mut self) -> impl Iterator<Item = &mut BuiltIn> {
        self.stages_mut().filter_map(|stage| match stage {
            Stage::BuiltIn(effect, _) => Some(effect.as_mut()),
            _ => None,
        })
    }

    fn live_chains(&mut self) -> impl Iterator<Item = &mut LiveChain> {
        self.stages_mut().filter_map(|stage| match stage {
            Stage::Plugins(
                PluginRun {
                    processor: Processor::Live(worker),
                    ..
                },
                _,
            ) => Some(worker.as_mut()),
            _ => None,
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn pump(&mut self) -> bool {
        let mut work = false;
        for worker in self.live_chains() {
            work |= worker.pump();
        }
        work
    }

    pub(crate) fn prime_frames(&mut self) -> usize {
        // All live chains in this graph share a quantum and advance in lockstep.
        self.live_chains()
            .find_map(|worker| worker.frames_until_submit())
            .map_or(BLOCK_FRAMES, |frames| frames.min(BLOCK_FRAMES))
    }

    pub(crate) fn finish_prime(
        &mut self,
        deadline: std::time::Instant,
        wanted: &impl Fn() -> bool,
    ) -> bool {
        self.live_chains()
            .all(|worker| worker.finish_prime(deadline, wanted))
    }

    pub fn faults(&self) -> impl Iterator<Item = Arc<Fault>> + '_ {
        self.sources
            .iter()
            .flat_map(|source| source.instrument.iter().chain([&source.chain]))
            .chain(self.buses.iter().map(|bus| &bus.chain))
            .chain([&self.master, &self.mastering])
            .flat_map(|chain| &chain.stages)
            .filter_map(|stage| match stage {
                Stage::Plugins(run, _) => Some(&run.statuses),
                _ => None,
            })
            .flatten()
            .cloned()
    }

    pub fn reset(&mut self) {
        self.frame = None;
        for source in &mut self.sources {
            if let Some(instrument) = &mut source.instrument {
                instrument.reset();
            }
            source.score_allowed = false;
            source.live_route = None;
            source.overdub_allowed = false;
            source.chain.reset();
            source.out.delay.reset();
            source.mono_fallback.reset();
        }
        for send in &mut self.sends {
            send.delay.reset();
        }
        for key in &mut self.keys {
            key.delay.reset();
        }
        for stem in &mut self.stems {
            stem.delay.reset();
            stem.samples.clear();
        }
        for bus in &mut self.buses {
            bus.chain.reset();
            bus.out.delay.reset();
        }
        self.master.reset();
        self.mastering.reset();
    }
}

#[cfg(all(test, not(target_os = "macos")))]
mod instrument_tests {
    use super::*;
    use foil_project::session::routing::{AuKey, PluginKey};

    #[test]
    fn au_instrument_render_unavailable_slot_is_silent_only_in_live_mix() {
        let device = DeviceId::Plugin("b7ede567-f6a5-48fd-8bf5-80f719efc3e9".parse().unwrap());
        let key = AuKey::new(
            u32::from_be_bytes(*b"aumu"),
            u32::from_be_bytes(*b"test"),
            u32::from_be_bytes(*b"foil"),
        );
        let plan = RoutingPlan {
            sources: vec![vec![], vec![]],
            outputs: vec![None; 2],
            instruments: vec![
                Some(Insert {
                    device,
                    unit: PluginState::new(
                        PluginKey::AudioUnit {
                            component: key,
                            version: 1,
                        },
                        "Test instrument",
                        Arc::from([]),
                    ),
                    bypassed: false,
                    key: None,
                }),
                None,
            ],
            ..RoutingPlan::default()
        };
        let cancel = Cancellation::default();
        let mut live = Graph::prepare(
            &plan,
            &Arc::default(),
            Processing::live(48_000, 256, true),
            &cancel,
        )
        .unwrap()
        .unwrap();
        let status = live.faults().find_map(|fault| fault.slot(device)).unwrap();
        assert_eq!(status.state, EffectSlotState::Failed);
        assert_eq!(status.failure, Some(EffectFailureKind::Unavailable));

        let clock = TransportClock {
            sample: 0,
            timeline: 0,
            rate_hz: 48_000,
            bpm: 120,
            moving: true,
            recording: false,
            cycle: None,
        };
        let mut samples = [[0.5, -0.5]; 64];
        live.sources[0]
            .instrument
            .as_mut()
            .unwrap()
            .process_instrument(clock, &[], &mut samples)
            .unwrap();
        assert_eq!(samples, [[0.; 2]; 64]);

        samples.fill([0.5, -0.5]);
        live.sources[1]
            .chain
            .process(clock, &mut samples, None, &|_, _| 0, &|_| None, &[])
            .unwrap();
        assert_eq!(samples, [[0.5, -0.5]; 64]);

        let error = Graph::prepare(&plan, &Arc::default(), Processing::offline(48_000), &cancel)
            .err()
            .unwrap();
        assert!(error.contains("Test instrument"), "{error}");
        assert!(error.contains("unavailable"), "{error}");
    }
}
