use std::sync::OnceLock;

use super::*;
use crate::EffectMonitor;
use crate::instrument::{EventKind, EventLayer, MAX_INSTRUMENT_EVENTS, SourceEvent};
use crate::routing::{
    BusPath, CurveTable, Graph, Insert, KeyPath, Node, Processing, RenderError, RoutingPlan, Send,
    StemPath, TransportClock,
};
use foil_project::session::{effects::BuiltInEffect, routing::SEND_SILENCE_DB};

pub(super) struct RoutingCoefficients {
    track: Box<[[AtomicU32; 6]]>,
    sends: Box<[[AtomicU32; 7]]>,
    buses: Box<[[AtomicU32; 2]]>,
    /// What `track` holds, for the sends of each bus.
    bus_pre: Box<[[AtomicU32; 6]]>,
    /// Indexed like [`RoutingPlan::built_ins`].
    effects: Box<[EffectCoefficients]>,
    /// Post-fader signal of each channel, set once a view asks for it. Tracks and buses are
    /// indexed like the render layout; an unrouted mix has no slots.
    pub(super) track_monitors: Box<[OnceLock<Arc<EffectMonitor>>]>,
    pub(super) bus_monitors: Box<[OnceLock<Arc<EffectMonitor>>]>,
    pub(super) master_monitor: Option<OnceLock<Arc<EffectMonitor>>>,
}

struct EffectCoefficients {
    effect: BuiltInEffect,
    /// Set once a view asks for the effect's signal.
    monitor: OnceLock<Arc<EffectMonitor>>,
    /// Every parameter of the effect, in address order.
    values: Box<[AtomicU32]>,
    bypassed: AtomicU32,
}

impl EffectCoefficients {
    fn new(insert: &Insert) -> Self {
        Self {
            effect: insert
                .unit
                .key()
                .built_in()
                .expect("a built-in insert has a built-in key"),
            monitor: OnceLock::new(),
            values: insert
                .unit
                .own()
                .iter()
                .map(|_| AtomicU32::default())
                .collect(),
            bypassed: AtomicU32::default(),
        }
    }

    fn write(&self, insert: &Insert) {
        for (to, &(_, value)) in self.values.iter().zip(insert.unit.own().iter()) {
            to.store((value as f32).to_bits(), SeqCst);
        }
        self.bypassed.store(u32::from(insert.bypassed), SeqCst);
    }
}

impl RoutingCoefficients {
    pub fn new(mix: &MixState) -> Self {
        let result = Self {
            track: (0..if mix.routing.is_empty() {
                0
            } else {
                mix.tracks.len()
            })
                .map(|_| array::from_fn(|_| AtomicU32::default()))
                .collect(),
            sends: mix
                .routing
                .sends
                .iter()
                .map(|_| array::from_fn(|_| AtomicU32::default()))
                .collect(),
            buses: mix
                .routing
                .buses
                .iter()
                .map(|_| array::from_fn(|_| AtomicU32::default()))
                .collect(),
            bus_pre: mix
                .routing
                .buses
                .iter()
                .map(|_| array::from_fn(|_| AtomicU32::default()))
                .collect(),
            effects: mix
                .routing
                .built_ins()
                .map(EffectCoefficients::new)
                .collect(),
            track_monitors: (0..if mix.routing.is_empty() {
                0
            } else {
                mix.tracks.len()
            })
                .map(|_| OnceLock::new())
                .collect(),
            bus_monitors: mix.routing.buses.iter().map(|_| OnceLock::new()).collect(),
            master_monitor: (!mix.routing.is_empty()).then(OnceLock::new),
        };
        result.write(mix, None);
        result
    }

    pub fn write(&self, mix: &MixState, live: Option<(MixSlot, f32)>) {
        for (slot, &track) in mix.tracks.iter().take(self.track.len()).enumerate() {
            self.write_track(slot, effective_track(track, slot, live));
        }
        for (slot, send) in mix.routing.sends.iter().enumerate() {
            self.write_send(slot, *send, live);
        }
        for (slot, bus) in mix.routing.buses.iter().enumerate() {
            self.write_bus(slot, bus.mix, live);
        }
        for (effect, insert) in self.effects.iter().zip(mix.routing.built_ins()) {
            effect.write(insert);
        }
    }

    /// Keeps the first monitor of a slot. The engine hands the same one to every later call.
    pub fn install_monitor(&self, slot: usize, monitor: Arc<EffectMonitor>) {
        if let Some(effect) = self.effects.get(slot) {
            effect.monitor.get_or_init(|| monitor);
        }
    }

    /// Replaces the given values of one effect until the next write of that effect.
    pub fn write_effect(&self, slot: usize, values: &[(u64, f32)]) {
        let Some(effect) = self.effects.get(slot) else {
            return;
        };
        for &(address, value) in values {
            if let Some(to) = effect
                .effect
                .parameter(address)
                .and_then(|parameter| effect.values.get(parameter.index()))
            {
                to.store(value.to_bits(), SeqCst);
            }
        }
    }

    pub fn write_track(&self, slot: usize, track: TrackMix) {
        if let Some(coeffs) = self.track.get(slot) {
            store(coeffs, pre_coeffs(track));
        }
    }

    pub fn publish(
        &self,
        previous: &MixState,
        previous_live: Option<(MixSlot, f32)>,
        next: &MixState,
        live: Option<(MixSlot, f32)>,
    ) {
        let override_changed = |slot, predicate: fn(MixSlot, usize) -> bool| {
            previous_live != live
                && previous_live
                    .into_iter()
                    .chain(live)
                    .any(|(id, _)| predicate(id, slot))
        };
        for (slot, (old, new)) in previous
            .routing
            .sends
            .iter()
            .zip(&next.routing.sends)
            .enumerate()
        {
            if old != new
                || override_changed(
                    slot,
                    |id, slot| matches!(id, MixSlot::SendLevel(i) | MixSlot::SendPan(i) if i == slot),
                )
            {
                self.write_send(slot, *new, live);
            }
        }
        for (slot, (old, new)) in previous
            .routing
            .buses
            .iter()
            .zip(&next.routing.buses)
            .enumerate()
        {
            if old.mix != new.mix
                || override_changed(
                    slot,
                    |id, slot| matches!(id, MixSlot::BusGain(i) | MixSlot::BusPan(i) if i == slot),
                )
            {
                self.write_bus(slot, new.mix, live);
            }
        }
        for (effect, (old, new)) in self
            .effects
            .iter()
            .zip(previous.routing.built_ins().zip(next.routing.built_ins()))
        {
            if effect_changed(old, new) {
                effect.write(new);
            }
        }
    }

    pub fn write_send(&self, slot: usize, mut send: Send, live: Option<(MixSlot, f32)>) {
        match live {
            Some((MixSlot::SendLevel(i), level)) if i == slot => send.level_db = level,
            Some((MixSlot::SendPan(i), pan)) if i == slot => send.pan = pan,
            _ => {}
        }
        let level = if send.enabled && send.level_db > SEND_SILENCE_DB {
            gain(send.level_db)
        } else {
            0.
        };
        let [a, b, c, d] = track_coeffs(TrackMix {
            gain_db: 0.,
            pan_percent: send.pan,
            ..TrackMix::default()
        });
        store(
            &self.sends[slot],
            [
                level,
                a,
                b,
                c,
                d,
                f32::from(u8::from(send.pre)),
                f32::from(u8::from(send.locked)),
            ],
        );
    }

    pub fn write_bus(&self, slot: usize, mut track: TrackMix, live: Option<(MixSlot, f32)>) {
        match live {
            Some((MixSlot::BusGain(i), db)) if i == slot => track.gain_db = db,
            Some((MixSlot::BusPan(i), pan)) if i == slot => track.pan_percent = pan,
            _ => {}
        }
        let [l, r, ..] = track_coeffs(track);
        store(&self.buses[slot], [l, r]);
        store(&self.bus_pre[slot], pre_coeffs(track));
    }
}

/// The pan of a channel at unity gain, then its gain and how much of it plays into its output.
fn pre_coeffs(mut track: TrackMix) -> [f32; 6] {
    let linear = if track.audible {
        gain(track.gain_db)
    } else {
        0.
    };
    track.gain_db = 0.;
    let [a, b, c, d] = track_coeffs(track);
    [a, b, c, d, linear, f32::from(u8::from(track.direct))]
}

/// Whether a built-in effect's controls differ. Both sides are the same device.
pub(super) fn effect_changed(old: &Insert, new: &Insert) -> bool {
    old.bypassed != new.bypassed || old.unit.own() != new.unit.own()
}

#[derive(Default)]
struct SendRamp {
    target: [f32; 7],
    ramp: Ramp<5>,
    pre: bool,
    locked: bool,
}

impl SendRamp {
    fn signal(
        &mut self,
        audible: bool,
        stereo: [f32; 2],
        mono: [f32; 2],
        post: [f32; 2],
        [a, b, c, d, fader]: [f32; 5],
    ) -> [f32; 2] {
        let [gain, l, r, x, y] = self.ramp.next();
        if !audible || gain == 0. {
            [0.; 2]
        } else if self.locked {
            scaled(
                if self.pre {
                    pan(stereo, mono, [a, b, c, d])
                } else {
                    post
                },
                gain,
            )
        } else {
            scaled(
                pan(stereo, mono, [l, r, x, y]),
                if self.pre { gain } else { gain * fader },
            )
        }
    }
}

struct PathRamp<const N: usize> {
    target: [f32; N],
    ramp: Ramp<N>,
}

impl<const N: usize> Default for PathRamp<N> {
    fn default() -> Self {
        Self {
            target: [0.; N],
            ramp: Ramp::default(),
        }
    }
}

pub(crate) struct RoutedMix {
    events: Vec<SourceEvent>,
    pub(super) graph: Box<Graph>,
    pre: Vec<PathRamp<6>>,
    sends: Vec<SendRamp>,
    buses: Vec<PathRamp<2>>,
    bus_pre: Vec<PathRamp<6>>,
    sequence: Option<u64>,
    /// Whether monitors hear this graph. Only the playback graph of a device feeds them, and
    /// not while it is primed ahead of playing.
    pub(super) monitored: bool,
}

impl RoutedMix {
    pub fn prepare(
        plan: &RoutingPlan,
        curves: &std::sync::Arc<CurveTable>,
        processing: Processing,
        cancel: &crate::plugin::Cancellation,
    ) -> Result<Option<Box<Self>>, String> {
        let Some(graph) = Graph::prepare(plan, curves, processing, cancel)? else {
            return Ok(None);
        };
        let events = if plan.instruments.is_empty() {
            Vec::new()
        } else {
            Vec::with_capacity(MAX_INSTRUMENT_EVENTS)
        };
        Ok(Some(Box::new(Self {
            events,
            graph,
            pre: (0..plan.sources.len())
                .map(|_| PathRamp::default())
                .collect(),
            sends: (0..plan.sends.len()).map(|_| SendRamp::default()).collect(),
            buses: (0..plan.buses.len()).map(|_| PathRamp::default()).collect(),
            bus_pre: (0..plan.buses.len()).map(|_| PathRamp::default()).collect(),
            sequence: None,
            monitored: processing.feeds_monitors(),
        })))
    }

    pub(super) fn has_instrument(&self, slot: usize) -> bool {
        self.graph
            .sources
            .get(slot)
            .and_then(|path| path.instrument.as_ref())
            .is_some_and(crate::routing::Chain::is_active)
    }

    pub fn latency(&self) -> u64 {
        self.graph.latency
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn pump(&mut self) -> bool {
        self.graph.pump()
    }

    pub fn faults(&self) -> impl Iterator<Item = std::sync::Arc<crate::routing::Fault>> + '_ {
        self.graph.faults()
    }

    pub fn reset(&mut self) {
        self.sequence = None;
        self.graph.reset();
    }

    fn sync(&mut self, controls: &ChannelCoefficients, ramp_frames: u32, expected: u64) -> bool {
        if self.sequence == Some(expected) {
            return true;
        }
        let frames = if self.sequence.is_some() {
            ramp_frames
        } else {
            0
        };
        let pre = self.pre.iter_mut().zip(&controls.routing.track);
        let bus_pre = self.bus_pre.iter_mut().zip(&controls.routing.bus_pre);
        for (path, coeffs) in pre.chain(bus_pre) {
            path.target = load(coeffs);
        }
        for (path, coeffs) in self.buses.iter_mut().zip(&controls.routing.buses) {
            path.target = load(coeffs);
        }
        for (path, coeffs) in self.sends.iter_mut().zip(&controls.routing.sends) {
            path.target = load(coeffs);
        }
        for effect in self.graph.built_ins_mut() {
            if let Some(coeffs) = controls.routing.effects.get(effect.slot) {
                effect.stage(&coeffs.values, coeffs.bypassed.load(SeqCst) != 0);
            }
        }
        if expected != controls.sequence.load(SeqCst) {
            return self.sequence.is_some();
        }
        for path in self.pre.iter_mut().chain(&mut self.bus_pre) {
            path.ramp.retarget(path.target, frames);
        }
        for path in &mut self.buses {
            path.ramp.retarget(path.target, frames);
        }
        for path in &mut self.sends {
            let [gain, a, b, c, d, pre, locked] = path.target;
            path.ramp.retarget([gain, a, b, c, d], frames);
            path.pre = pre != 0.;
            path.locked = locked != 0.;
        }
        for effect in self.graph.built_ins_mut() {
            effect.sync(frames);
        }
        self.sequence = Some(expected);
        true
    }

    pub(super) fn mix(
        &mut self,
        mixing: &mut Mixing,
        block: MixBlock<'_>,
        mixed: &mut [[f32; 2]],
        meters: &mut MeterFrame,
    ) -> Result<bool, RenderError> {
        self.mix_recovering(mixing, block, mixed, meters, false)
    }

    pub(super) fn mix_recovering(
        &mut self,
        mixing: &mut Mixing,
        block: MixBlock<'_>,
        mixed: &mut [[f32; 2]],
        meters: &mut MeterFrame,
        recover_score: bool,
    ) -> Result<bool, RenderError> {
        mixing.sync(block.controls);
        let Some(sequence) = mixing.sequence else {
            return Ok(false);
        };
        if !self.sync(&block.controls.channels, mixing.ramp_frames, sequence) {
            return Ok(false);
        }
        let timeline = block
            .page
            .map_or(block.position, |(page, offset)| page.position(offset));
        let first = self.graph.frame.unwrap_or(timeline);
        let clock = TransportClock {
            sample: first,
            timeline,
            rate_hz: self.graph.rate_hz,
            moving: block.page.is_some() || block.recording,
            recording: block.recording,
            cycle: block.page.and_then(|(page, _)| {
                page.transport_loop
                    .as_ref()
                    .map(|range| [range.start, range.end])
            }),
        };
        let len = mixed.len();
        let automation_clock = block.clock;
        let song_frame = |index: usize, latency: u64| automation_clock.frame_at(index, latency);
        let routing = &block.controls.channels.routing;
        let monitored = self.monitored;
        let monitor = |slot: usize| {
            routing
                .effects
                .get(slot)
                .filter(|_| monitored)
                .and_then(|effect| effect.monitor.get())
                .map(Arc::as_ref)
        };
        mixed.fill([0.; 2]);
        let Graph {
            order,
            sources,
            buses,
            sends,
            keys,
            stems,
            master,
            mastering,
            ..
        } = &mut *self.graph;
        for bus in &mut *buses {
            bus.samples[..len].fill([0.; 2]);
        }
        for &node in &*order {
            let slot = match node {
                Node::Source(slot) => slot,
                Node::Bus(slot) => {
                    let mut samples = [[0.; 2]; BLOCK_FRAMES];
                    let samples = &mut samples[..len];
                    let bus = &mut buses[slot];
                    samples.copy_from_slice(&bus.samples[..len]);
                    bus.chain
                        .process(clock, samples, None, &song_frame, &monitor, keys)?;
                    tap(keys, node, samples.iter().copied());
                    let (output, routes) = (bus.out.target, bus.sends.clone());
                    let pre = &mut self.bus_pre[slot].ramp;
                    let audible = pre.target[4] != 0.;
                    if routes.is_empty() {
                        pre.advance(len as u32);
                    }
                    let mut automation = FaderCursor::new(
                        &block,
                        block.controls.bus_automation.get(slot),
                        mixing.rate_hz,
                        buses[slot].latency_frames(),
                    );
                    for (frame, sample) in samples.iter_mut().enumerate() {
                        let [l, r] = self.buses[slot].ramp.next();
                        let ([l, r, ..], pan, gain) = automation.next(frame, [l, r, 0., 0.]);
                        let wide = *sample;
                        let post = [wide[0] * l, wide[1] * r];
                        *sample = post;
                        meters.buses[slot].sample(post, meters.serial);
                        let delayed = buses[slot].out.delay.tick(post);
                        // Only a channel with sends can be heard through nothing else.
                        if routes.is_empty() {
                            add(input_of(output, buses, mixed, frame), delayed);
                            continue;
                        }
                        let [a, b, _, _, fader, direct] = pre.next();
                        let delayed = scaled(delayed, direct);
                        add(input_of(output, buses, mixed, frame), delayed);
                        let pre = [a * pan[0], b * pan[1], 0., 0., fader * gain];
                        for index in routes.clone() {
                            let signal =
                                self.sends[index].signal(audible, wide, [0.; 2], post, pre);
                            let send = &mut sends[index];
                            add(
                                &mut buses[send.target].samples[frame],
                                send.delay.tick(signal),
                            );
                        }
                    }
                    keep(stems, Some(node), samples);
                    if monitored
                        && let Some(tap) = routing.bus_monitors.get(slot).and_then(OnceLock::get)
                    {
                        tap.write_output(samples);
                    }
                    continue;
                }
            };
            let path = &mut sources[slot];
            let track = &mut mixing.tracks[slot];
            let mut stereo = [[0.; 2]; BLOCK_FRAMES];
            let mut mono = [[0.; 2]; BLOCK_FRAMES];
            let audible = self.pre[slot].ramp.target[4] != 0.;
            // Another channel's effect can hear a source the listener does not.
            let fed = audible || path.keyed;
            if let Some(instrument) = &mut path.instrument {
                let score = block
                    .page
                    .filter(|_| fed && !MonitorMask::contains(block.suppressed, slot));
                let live = match block.midi {
                    Some((target, crate::midi::MidiOutput::Instrument(events)))
                        if fed && target == slot =>
                    {
                        Some(events)
                    }
                    _ => None,
                };
                let route = live.and(block.midi_route);
                let overdub = live.is_some() && block.recording;
                let events = &mut self.events;
                events.clear();
                for (source, release) in [
                    (EventLayer::Score, path.score_allowed && score.is_none()),
                    (
                        EventLayer::Live,
                        path.live_route.is_some() && path.live_route != route,
                    ),
                    (EventLayer::AllOverdubs, path.overdub_allowed && !overdub),
                ] {
                    if release {
                        events.push(SourceEvent {
                            offset: 0,
                            source,
                            event: EventKind::Release,
                        });
                    }
                }
                path.score_allowed = score.is_some();
                path.live_route = route;
                path.overdub_allowed = overdub;
                if collect_events(
                    events,
                    score,
                    slot,
                    len,
                    live.unwrap_or_default(),
                    recover_score,
                ) {
                    instrument.process_instrument(clock, &self.events, &mut stereo[..len])?;
                } else {
                    instrument.instrument_overflow(clock, len)?;
                }
            } else {
                clip_input(
                    track,
                    &block,
                    slot,
                    &mut stereo[..len],
                    &mut mono[..len],
                    mixing.ramp_frames,
                );
            }
            if let Some(audio) = block.live.as_ref().and_then(|live| live.track(slot)) {
                for frame in 0..len {
                    let (input, is_mono) = audio.input(frame);
                    add(
                        if is_mono {
                            &mut mono[frame]
                        } else {
                            &mut stereo[frame]
                        },
                        input,
                    );
                }
            }
            if let Some((_, crate::midi::MidiOutput::Piano(samples))) =
                block.midi.filter(|(index, _)| *index == slot)
            {
                for (mono, &sample) in mono.iter_mut().zip(samples) {
                    add(mono, [sample; 2]);
                }
            }
            // A source nobody hears cannot excite a plug-in; its existing tail still advances.
            let mut wet = [false; BLOCK_FRAMES];
            if path.chain.is_active() {
                for (stereo, mono) in stereo[..len].iter_mut().zip(&mut mono[..len]) {
                    if fed {
                        add(stereo, scaled(*mono, std::f32::consts::FRAC_1_SQRT_2));
                        *mono = path.mono_fallback.tick(*mono);
                    } else {
                        *stereo = [0.; 2];
                        *mono = path.mono_fallback.tick([0.; 2]);
                    }
                }
                path.chain.process(
                    clock,
                    &mut stereo[..len],
                    Some(&mut wet[..len]),
                    &song_frame,
                    &monitor,
                    keys,
                )?;
                for (stereo, (mono, &wet)) in
                    stereo[..len].iter_mut().zip(mono.iter_mut().zip(&wet))
                {
                    if wet {
                        *mono = [0.; 2];
                    } else {
                        add(stereo, scaled(*mono, -std::f32::consts::FRAC_1_SQRT_2));
                    }
                }
            }
            if path.keyed {
                let signal = stereo[..len].iter().zip(&mono).map(|(&wide, &narrow)| {
                    let narrow = scaled(narrow, std::f32::consts::FRAC_1_SQRT_2);
                    [wide[0] + narrow[0], wide[1] + narrow[1]]
                });
                tap(keys, node, signal);
            }
            let mut automation = FaderCursor::new(
                &block,
                block.controls.automation.get(slot),
                mixing.rate_hz,
                path.latency_frames(),
            );
            let pre = &mut self.pre[slot].ramp;
            if path.sends.is_empty() {
                pre.advance(len as u32);
            }
            for frame in 0..len {
                let wide = stereo[frame];
                let narrow = mono[frame];
                let (post, [l, r, x, y], gain) = automation.next(frame, track.fader.next());
                let post = pan(wide, narrow, post);
                // The input is consumed; the buffer now collects the post-fader signal.
                stereo[frame] = post;
                meters.readings[slot].sample(post, meters.serial);
                let delayed = path.out.delay.tick(post);
                let target = path.out.target;
                if path.sends.is_empty() {
                    add(input_of(target, buses, mixed, frame), delayed);
                    continue;
                }
                let [a, b, c, d, fader, direct] = pre.next();
                let delayed = scaled(delayed, direct);
                add(input_of(target, buses, mixed, frame), delayed);
                let pre = [a * l, b * r, c * x, d * y, fader * gain];
                for send_index in path.sends.clone() {
                    let signal = self.sends[send_index].signal(audible, wide, narrow, post, pre);
                    let send = &mut sends[send_index];
                    add(
                        &mut buses[send.target].samples[frame],
                        send.delay.tick(signal),
                    );
                }
            }
            keep(stems, Some(node), &stereo[..len]);
            if monitored && let Some(tap) = routing.track_monitors.get(slot).and_then(OnceLock::get)
            {
                tap.write_output(&stereo[..len]);
            }
        }
        master.process(clock, mixed, None, &song_frame, &monitor, keys)?;
        // The output carries the metronome, so a monitored Master collects its signal apart.
        let mut tap = routing
            .master_monitor
            .as_ref()
            .and_then(OnceLock::get)
            .filter(|monitor| monitored && monitor.enabled())
            .map(|monitor| (monitor, [[0.; 2]; BLOCK_FRAMES]));
        // The metronome follows the fader of Master but is not mastered.
        let mut clicks = [[0.; 2]; BLOCK_FRAMES];
        for (frame, (sample, beat)) in mixed.iter_mut().zip(&mut clicks).enumerate() {
            let [l, r] = mixing.master.next();
            *sample = [sample[0] * l, sample[1] * r];
            if let Some((_, buffer)) = &mut tap {
                buffer[frame] = *sample;
            }
            let click = block.click.map_or(0., |click| click[frame]);
            *beat = [click * l, click * r];
        }
        keep(stems, None, mixed);
        if let Some((monitor, buffer)) = tap {
            monitor.write_output(&buffer[..len]);
        }
        mastering.process(clock, mixed, None, &song_frame, &monitor, keys)?;
        // The Master meter reads what goes out.
        let master = &mut meters.readings[meters.track_count];
        for (sample, &click) in mixed.iter_mut().zip(&clicks) {
            master.sample(*sample, meters.serial);
            add(sample, click);
        }
        self.graph.frame = Some(first + len as u64);
        Ok(true)
    }
}

/// The frame an output plays into: that of a bus, or of Master.
fn input_of<'a>(
    target: Option<usize>,
    buses: &'a mut [BusPath],
    mixed: &'a mut [[f32; 2]],
    frame: usize,
) -> &'a mut [f32; 2] {
    match target {
        Some(slot) => &mut buses[slot].samples[frame],
        None => &mut mixed[frame],
    }
}

/// Gives the signal of a channel ahead of its fader to every effect it keys.
fn tap(keys: &mut [KeyPath], node: Node, signal: impl Iterator<Item = [f32; 2]> + Clone) {
    for key in keys.iter_mut().filter(|key| key.source == node) {
        for (out, sample) in key.samples.iter_mut().zip(signal.clone()) {
            *out = key.delay.tick(sample);
        }
    }
}

/// Adds the signal of a channel after its fader to its stem.
fn keep(stems: &mut [StemPath], node: Option<Node>, signal: &[[f32; 2]]) {
    for stem in stems.iter_mut().filter(|stem| stem.node == node) {
        if stem.silent {
            let len = stem.samples.len() + signal.len();
            stem.samples.resize(len, [0.; 2]);
            continue;
        }
        let delay = &mut stem.delay;
        stem.samples
            .extend(signal.iter().map(|&sample| delay.tick(sample)));
    }
}

fn collect_events(
    out: &mut Vec<SourceEvent>,
    score: Option<(&Page, usize)>,
    slot: usize,
    len: usize,
    live: &[SourceEvent],
    recover_score: bool,
) -> bool {
    let (score, base) = if let Some((page, offset)) = score {
        let Some(events) = page.instrument_events(slot) else {
            return false;
        };
        let mut skip_zero = false;
        if recover_score && offset == 0 {
            let Some(recovery) = page.instrument_recovery(slot) else {
                return false;
            };
            if recovery.len() > out.capacity() - out.len() {
                return false;
            }
            out.extend_from_slice(recovery);
            skip_zero = !recovery.is_empty();
        }
        let start = offset as u32;
        let first = events.partition_point(|e| e.offset < start + u32::from(skip_zero));
        let end = events.partition_point(|e| e.offset < start + len as u32);
        (&events[first..end], start)
    } else {
        (&[][..], 0)
    };
    merge_events(out, score, base, live)
}

fn merge_events(
    out: &mut Vec<SourceEvent>,
    score: &[SourceEvent],
    base: u32,
    mut live: &[SourceEvent],
) -> bool {
    if score.len() + live.len() > out.capacity() - out.len() {
        return false;
    }
    for event in score {
        let offset = event.offset - base;
        while let Some((first, tail)) = live.split_first()
            && first.offset < offset
        {
            out.push(*first);
            live = tail;
        }
        out.push(SourceEvent { offset, ..*event });
    }
    out.extend_from_slice(live);
    true
}

fn clip_input(
    track: &mut TrackRamps,
    block: &MixBlock<'_>,
    slot: usize,
    stereo: &mut [[f32; 2]],
    mono: &mut [[f32; 2]],
    ramp: u32,
) {
    let Some((page, offset)) = block
        .page
        .filter(|_| !MonitorMask::contains(block.suppressed, slot))
    else {
        track.clear_clips();
        return;
    };
    let end = offset + stereo.len();
    let spans = &page.spans[page.span_starts[slot]..page.span_starts[slot + 1]];
    let first = spans.partition_point(|span| span.end <= offset);
    let input = &page.samples[slot * PAGE_FRAMES..][..PAGE_FRAMES];
    let mut at = offset;
    for span in spans[first..].iter().take_while(|span| span.start < end) {
        let a = span.start.max(offset);
        let b = span.end.min(end);
        if at != a {
            track.clear_clips();
        }
        let (first_voice, count) = span.auxiliary;
        let auxiliary = &page.auxiliary[first_voice..][..count];
        track.retarget_clips(span.clip_slot, auxiliary, block.controls, ramp);
        for frame in a..b {
            let main = scaled(input[frame], track.clips[0].gain.next()[0]);
            add(
                if span.mono {
                    &mut mono[frame - offset]
                } else {
                    &mut stereo[frame - offset]
                },
                main,
            );
            for (voice, ramp) in auxiliary.iter().zip(&mut track.clips[1..]) {
                let input = page.auxiliary_samples[voice.offset + frame - span.start];
                let peer = scaled(input, ramp.gain.next()[0]);
                add(
                    if voice.mono {
                        &mut mono[frame - offset]
                    } else {
                        &mut stereo[frame - offset]
                    },
                    peer,
                );
            }
        }
        at = b;
    }
    if at != end {
        track.clear_clips();
    }
}

fn scaled(input: [f32; 2], gain: f32) -> [f32; 2] {
    [input[0] * gain, input[1] * gain]
}
fn add(to: &mut [f32; 2], input: [f32; 2]) {
    to[0] += input[0];
    to[1] += input[1];
}
fn pan(stereo: [f32; 2], mono: [f32; 2], [a, b, c, d]: TrackCoeffs) -> [f32; 2] {
    [stereo[0] * a + mono[0] * c, stereo[1] * b + mono[1] * d]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn au_instrument_render_merges_after_release_and_never_truncates_offs() {
        let event = |offset, source| SourceEvent {
            offset,
            source,
            event: EventKind::Release,
        };
        let mut out = Vec::with_capacity(6);
        out.push(event(0, EventLayer::Live));
        let score = [event(256, EventLayer::Score), event(270, EventLayer::Score)];
        let live = [
            event(0, EventLayer::Live),
            event(4, EventLayer::Overdub(1)),
            event(14, EventLayer::Live),
        ];
        assert!(merge_events(&mut out, &score, 256, &live));
        assert_eq!(
            out,
            [
                live[0],
                event(0, EventLayer::Score),
                live[0],
                live[1],
                event(14, EventLayer::Score),
                live[2]
            ]
        );
        assert!(!merge_events(&mut out, &score, 256, &live));
    }

    #[test]
    fn au_instrument_render_starvation_chases_an_already_queued_page_once() {
        use crate::{
            MediaKey, MidiMessage, SourceError, SourceOpener, SourceReader,
            project::SessionMix,
            streaming::{DiskPump, Prepared, ReadEnd, ReadRequest, pipes},
        };
        use foil_project::session::{
            Command, Session,
            midi::{CcInput, MidiClipInput, MidiEdit, NoteInput},
            routing::{AuKey, PluginKey, PluginState},
        };

        struct MidiOnly;
        impl SourceOpener for MidiOnly {
            fn validate(&self, _: MediaKey) -> Result<(), SourceError> {
                unreachable!("the song has no audio media")
            }

            fn open(&self, _: MediaKey, _: u32) -> Result<Box<dyn SourceReader>, SourceError> {
                unreachable!("the song has no audio media")
            }
        }

        let mut session = Session::empty();
        let unit = PluginState::new(
            PluginKey::AudioUnit {
                component: AuKey::new(u32::from_be_bytes(*b"aumu"), 1, 1),
                version: 1,
            },
            "Instrument",
            Arc::from([]),
        );
        let clip = MidiClipInput::new(
            "Through the dropout",
            0,
            500,
            vec![
                NoteInput::new(1, 60, 4, 80, 90),
                NoteInput::new(1, 60, 6, 108, 91),
                NoteInput::new(0, 61, 8, 4, 100),
                NoteInput::new(0, 62, 84, 30, 102),
            ],
            vec![
                CcInput::new(0, 64, 5, 127),
                CcInput::new(0, 74, 19, 37),
                CcInput::new(0, 1, 85, 94),
            ],
        );
        session
            .execute(Command::Midi(MidiEdit::new_plugin_track(
                &session, unit, clip,
            )))
            .unwrap();
        let (_, plan, _) = SessionMix::prepare(&session).unwrap();
        let plan = Arc::new(Prepared::new(
            &plan.tracks,
            48_000,
            Arc::new(Coefficients::new(&plan.mix, 48_000)),
        ));
        let signals = Arc::new(Signals::default());
        let mut disk = DiskPump::new(Arc::clone(&signals));
        let (pipe, mut render) = pipes();
        disk.set_pipe(Some(pipe));
        disk.set_request(Some(ReadRequest {
            epoch: 1,
            plan,
            opener: Arc::new(MidiOnly),
            at: 52,
            loop_range: None,
            repeat_short: false,
            end: ReadEnd::Song,
            routing: None,
        }));
        signals.request(1, Gate::Running);
        assert!(disk.pump().unwrap());
        assert!(disk.pump().unwrap());
        let _first = render.ready.pop().unwrap();
        let queued = render.ready.pop().unwrap();
        assert_eq!(queued.first, 2100); // Pulse 84 at 120 BPM and 48 kHz.
        assert!(signals.transition(1, Gate::Running, Gate::Starved));
        signals.open(1);

        let live = [SourceEvent {
            offset: 0,
            source: EventLayer::Live,
            event: EventKind::Message(MidiMessage::from_bytes(&[0x90, 67, 82]).unwrap()),
        }];
        let mut out = Vec::with_capacity(MAX_INSTRUMENT_EVENTS);
        let mut collect = |offset, len, recovered| {
            out.clear();
            assert!(collect_events(
                &mut out,
                Some((&queued, offset)),
                0,
                len,
                &live,
                recovered,
            ));
            out.iter()
                .map(|event| {
                    let message = match event.event {
                        EventKind::Message(message) => Some(message.bytes()),
                        EventKind::Release => None,
                    };
                    (event.offset, event.source, message)
                })
                .collect::<Vec<_>>()
        };
        use EventLayer::{Live, Score};
        assert_eq!(
            collect(0, 32, false),
            [
                (0, Score, Some([0x81, 60, 0])),
                (0, Score, Some([0x90, 62, 102])),
                (0, Live, Some([0x90, 67, 82])),
                (25, Score, Some([0xb0, 1, 94])),
            ]
        );
        assert_eq!(
            collect(0, 32, true),
            [
                (0, Score, None),
                (0, Score, Some([0xb0, 64, 127])),
                (0, Score, Some([0xb0, 74, 37])),
                (0, Score, Some([0x90, 61, 100])),
                (0, Score, Some([0x80, 61, 0])),
                (0, Score, Some([0x91, 60, 91])),
                (0, Score, Some([0x90, 62, 102])),
                (0, Live, Some([0x90, 67, 82])),
                (25, Score, Some([0xb0, 1, 94])),
            ]
        );
        assert_eq!(
            collect(1, 31, true),
            [
                (0, Live, Some([0x90, 67, 82])),
                (24, Score, Some([0xb0, 1, 94]))
            ]
        );
    }

    #[test]
    fn a_bus_can_play_into_another_bus_and_send() {
        use crate::routing::Bus;
        use foil_project::session::ChannelId;

        let bus = |id: u128, gain_db, output| Bus {
            id: ChannelId::Fx(format!("{id:032x}").parse().unwrap()),
            chain: Vec::new(),
            mix: TrackMix {
                gain_db,
                ..TrackMix::default()
            },
            output,
        };
        let half_db = 20. * 0.5_f32.log10();
        let mix = MixState {
            tracks: vec![TrackMix::default()],
            clip_gains_db: vec![0.],
            tempo: Some(foil_project::time::TempoMap::audio()),
            routing: RoutingPlan {
                tempo: Some(foil_project::time::TempoMap::audio()),
                sources: vec![vec![]],
                outputs: vec![Some(0)],
                buses: vec![bus(1, half_db, Some(1)), bus(2, 0., None), bus(3, 0., None)],
                sends: vec![Send {
                    source: Node::Bus(0),
                    target: 2,
                    enabled: true,
                    ..Send::default()
                }],
                ..RoutingPlan::default()
            },
            ..MixState::default()
        };
        assert!(mix.routing.valid(1));
        let mut page = Page::new();
        page.len = PAGE_FRAMES;
        page.samples.resize(PAGE_FRAMES, [0.5; 2]);
        page.spans.push(crate::streaming::Span {
            start: 0,
            end: PAGE_FRAMES,
            clip_slot: 0,
            mono: false,
            auxiliary: (0, 0),
        });
        page.span_starts[1..].fill(1);
        page.controls = Some(Arc::new(Coefficients::new(&mix, 48_000)));
        let mut offline = OfflineMix::new(48_000, &mix).unwrap();
        let mut out = [[0.; 2]; 256];
        assert!(offline.mix(&page, 0, &mut out).unwrap());
        for [l, r] in out {
            assert!((l - 0.5).abs() < 1e-6 && (r - 0.5).abs() < 1e-6, "{l} {r}");
        }
    }

    #[test]
    fn tempo_map_overlapping_voices_mix_with_their_own_gain_and_channels() {
        use crate::{
            routing::Bus,
            streaming::{Auxiliary, Span},
        };
        use foil_project::session::ChannelId;

        let gains_db = [-3.0_f32, -6.0, -9.0];
        // Clips 0 and 1 are stereo, clip 2 is mono; each holds a constant level.
        let level = [0.5_f32, 0.25, 0.125];
        let [left, _, mono, _] = super::super::track_coeffs(TrackMix::default());
        let heard = |slot: usize| {
            let pan = if slot == 2 { mono } else { left };
            level[slot] * 10.0_f32.powf(gains_db[slot] / 20.) * pan
        };

        let mut page = Page::new();
        page.len = 256;
        page.samples.resize(PAGE_FRAMES, [level[0]; 2]);
        page.samples[128..256].fill([level[2]; 2]);
        let mut voice = |clip_slot: usize| {
            let offset = page.auxiliary_samples.len();
            page.auxiliary_samples
                .resize(offset + 128, [level[clip_slot]; 2]);
            page.auxiliary.push(Auxiliary {
                offset,
                clip_slot,
                mono: clip_slot == 2,
            });
        };
        voice(1);
        voice(2);
        voice(0);
        // Clip 1 leaves and the other two trade places.
        page.spans.push(Span {
            start: 0,
            end: 128,
            clip_slot: 0,
            mono: false,
            auxiliary: (0, 2),
        });
        page.spans.push(Span {
            start: 128,
            end: 256,
            clip_slot: 2,
            mono: true,
            auxiliary: (2, 1),
        });
        page.span_starts[1..].fill(2);

        for buses in [0, 1] {
            let mix = MixState {
                tracks: vec![TrackMix::default()],
                clip_gains_db: gains_db.to_vec(),
                tempo: Some(foil_project::time::TempoMap::audio()),
                routing: RoutingPlan {
                    tempo: Some(foil_project::time::TempoMap::audio()),
                    sources: vec![vec![]],
                    outputs: vec![(buses != 0).then_some(0)],
                    buses: (0..buses)
                        .map(|_| Bus {
                            id: ChannelId::Fx(format!("{:032x}", 1).parse().unwrap()),
                            chain: Vec::new(),
                            mix: TrackMix::default(),
                            output: None,
                        })
                        .collect(),
                    ..RoutingPlan::default()
                },
                ..MixState::default()
            };
            page.controls = Some(Arc::new(Coefficients::new(&mix, 48_000)));
            let mut offline = OfflineMix::new(48_000, &mix).unwrap();
            let mut out = [[0.; 2]; 256];
            assert!(offline.mix(&page, 0, &mut out).unwrap());
            for (frame, [l, r]) in out.into_iter().enumerate() {
                let expected = heard(0) + heard(2) + if frame < 128 { heard(1) } else { 0. };
                assert!(
                    (l - expected).abs() < 1e-6 && (r - expected).abs() < 1e-6,
                    "{buses} buses, frame {frame}: {l} {r} != {expected}"
                );
            }
        }
    }

    #[test]
    fn automation_send_taps_use_only_the_selected_axes() {
        let stereo = [8., 16.];
        let mono = [4., 8.];
        // Pan has produced [5, 16] before the source's 1/8 gain.
        let pre = [0.5, 0.75, 0.25, 0.5, 0.125];
        let post = [0.625, 2.];
        // An unlocked send's own pan produces [2, 10]. Its first level step is 1/4.
        for (pre_fader, locked, expected) in [
            (true, true, [1.25, 4.]),
            (false, true, [0.15625, 0.5]),
            (true, false, [0.5, 2.5]),
            (false, false, [0.0625, 0.3125]),
        ] {
            let mut send = SendRamp {
                pre: pre_fader,
                locked,
                ..Default::default()
            };
            send.ramp.retarget([0., 0.125, 0.5, 0.25, 0.25], 0);
            send.ramp.retarget([0.5, 0.125, 0.5, 0.25, 0.25], 2);
            assert_eq!(send.signal(true, stereo, mono, post, pre), expected);
            assert_eq!(send.signal(false, stereo, mono, post, pre), [0.; 2]);
        }
    }
}
