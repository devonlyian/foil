//! MIDI device lifetime, monotonic timestamps, and bounded live performance.

use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    num::NonZeroU32,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::*},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use foil_dsp::piano::{Piano, VoiceBank};
use foil_project::session::{ChannelId, midi::MidiRecordMode};
use midir::{MidiInput, MidiInputConnection};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::{
    AudioError,
    instrument::{EventKind, EventLayer, SourceEvent},
    recording::StopCause,
    render::{BLOCK_FRAMES, Signals},
};

pub(crate) const MIDI_QUEUE_CAPACITY: usize = 4096;
pub(crate) const MIDI_BLOCK_EVENTS: usize = 256;
const NO_TRACK: u64 = u64::MAX;
const CLOCK_SLOP_NS: i64 = 2_000_000_000;
const PORT_REFRESH: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MidiPort {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MidiInputSource {
    ComputerKeyboard,
    Port(MidiPort),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MidiInputRoute {
    pub track: ChannelId,
    pub source: MidiInputSource,
    /// Zero-based MIDI channel, or `None` to accept all channels.
    pub channel: Option<u8>,
    pub monitor: bool,
    pub mode: MidiRecordMode,
}

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct MidiMessage {
    pub status: u8,
    pub data1: u8,
    pub data2: u8,
}

impl MidiMessage {
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let &[status, data1, data2] = bytes else {
            return None;
        };
        (matches!(status & 0xf0, 0x80 | 0x90 | 0xb0) && data1 < 128 && data2 < 128).then_some(
            Self {
                status,
                data1,
                data2,
            },
        )
    }

    const fn channel(self) -> u8 {
        self.status & 15
    }

    pub(crate) const fn bytes(self) -> [u8; 3] {
        [self.status, self.data1, self.data2]
    }
}

#[derive(Clone, Copy)]
pub(crate) struct MidiTapEvent {
    pub frame: u64,
    pub message: MidiMessage,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct MidiPlaybackEvent {
    pub frame: u64,
    pub period_frames: u64,
    pub layer: u64,
    pub message: MidiMessage,
}

#[derive(Clone, Copy)]
pub(crate) struct MidiPacket {
    generation: u64,
    ns: i64,
    message: MidiMessage,
}

pub(crate) struct MidiSignals {
    pub(crate) origin: Instant,
    pub(crate) manual: AtomicBool,
    pub(crate) manual_ns: AtomicI64,
    pub(crate) generation: AtomicU64,
    pub(crate) dropped: AtomicU64,
    pub(crate) estimated: AtomicBool,
    overflow: AtomicU64,
    timing_fault: AtomicU64,
    connection_fault: AtomicU64,
    route_sequence: AtomicU64,
    desired_route: AtomicU64,
    applied_route: AtomicU64,
    track: AtomicU64,
    monitor: AtomicBool,
}

impl Default for MidiSignals {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
            manual: AtomicBool::default(),
            manual_ns: AtomicI64::default(),
            generation: AtomicU64::new(1),
            dropped: AtomicU64::default(),
            estimated: AtomicBool::default(),
            overflow: AtomicU64::default(),
            timing_fault: AtomicU64::default(),
            connection_fault: AtomicU64::default(),
            route_sequence: AtomicU64::default(),
            desired_route: AtomicU64::default(),
            applied_route: AtomicU64::default(),
            track: AtomicU64::new(NO_TRACK),
            monitor: AtomicBool::default(),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RenderRoute {
    pub(crate) sequence: u64,
    pub(crate) track: u64,
    pub(crate) monitor: bool,
}

impl MidiSignals {
    pub(crate) fn clear(&self) {
        self.generation.fetch_add(1, SeqCst);
    }

    pub(crate) fn request_route(&self, serial: u64) {
        self.desired_route.store(serial, SeqCst);
        self.clear();
    }

    fn route_pending(&self) -> bool {
        self.applied_route.load(SeqCst) != self.desired_route.load(SeqCst)
    }

    pub(crate) fn now_ns(&self) -> i64 {
        if self.manual.load(Relaxed) {
            self.manual_ns.load(Relaxed)
        } else {
            self.origin.elapsed().as_nanos().min(i64::MAX as u128) as i64
        }
    }

    pub(crate) fn clock_offset_ns(&self, origin: Instant) -> i64 {
        if self.manual.load(Relaxed) {
            return 0;
        }
        if origin >= self.origin {
            origin
                .duration_since(self.origin)
                .as_nanos()
                .min(i64::MAX as u128) as i64
        } else {
            -(self
                .origin
                .duration_since(origin)
                .as_nanos()
                .min(i64::MAX as u128) as i64)
        }
    }

    fn publish_route(&self, route: Option<&MidiInputRoute>) {
        let track = route
            .and_then(|route| match route.track {
                ChannelId::Track(id) => Some(id),
                _ => None,
            })
            .unwrap_or(NO_TRACK);
        let monitor = route.is_some_and(|route| route.monitor);
        if self.track.load(Relaxed) == track && self.monitor.load(Relaxed) == monitor {
            return;
        }
        self.route_sequence.fetch_add(1, SeqCst);
        self.track.store(track, SeqCst);
        self.monitor.store(monitor, SeqCst);
        self.route_sequence.fetch_add(1, SeqCst);
    }

    pub(crate) fn route(&self) -> Option<RenderRoute> {
        if !self.has_route() {
            return None;
        }
        let sequence = self.route_sequence.load(SeqCst);
        let track = self.track.load(SeqCst);
        let monitor = self.monitor.load(SeqCst);
        (track != NO_TRACK
            && sequence.is_multiple_of(2)
            && self.route_sequence.load(SeqCst) == sequence
            && !self.route_pending())
        .then_some(RenderRoute {
            sequence,
            track,
            monitor,
        })
    }

    pub(crate) fn has_route(&self) -> bool {
        self.track.load(Relaxed) != NO_TRACK
    }

    pub(crate) fn report_timing_fault(&self) {
        self.timing_fault
            .fetch_max(self.generation.load(Acquire), SeqCst);
    }

    pub(crate) fn overflow(&self, generation: u64, dropped: usize) {
        self.dropped.fetch_add(dropped as u64, Relaxed);
        self.overflow.fetch_max(generation, SeqCst);
    }

    pub(crate) fn overflow_since(&self, generation: u64) -> bool {
        self.overflow.load(Acquire) >= generation
    }

    pub(crate) fn fault_since(&self, generation: u64) -> Option<StopCause> {
        if self.overflow_since(generation) {
            Some(StopCause::MidiOverflow)
        } else if self.connection_fault.load(Acquire) >= generation {
            Some(StopCause::MidiDisconnected)
        } else if self.timing_fault.load(Acquire) >= generation {
            Some(StopCause::MidiTiming)
        } else {
            None
        }
    }
}

pub(crate) fn enqueue_keyboard(
    queue: &mut Producer<MidiPacket>,
    signals: &MidiSignals,
    route: &MidiInputRoute,
    message: MidiMessage,
    at_ns: i64,
) -> Result<(), AudioError> {
    if MidiMessage::from_bytes(&message.bytes()).is_none() {
        return Err(AudioError::Plan(
            "MIDI input requires a complete note or controller message.",
        ));
    }
    if route
        .channel
        .is_some_and(|channel| channel != message.channel())
    {
        return Ok(());
    }
    let generation = signals.generation.load(Acquire);
    if signals.fault_since(generation).is_some() {
        return Err(AudioError::Plan(
            "MIDI input stopped. Clear the notes or reselect the input.",
        ));
    }
    let packet = MidiPacket {
        generation,
        ns: at_ns,
        message,
    };
    queue.push(packet).map_err(|_| {
        signals.overflow(generation, 1);
        AudioError::Plan("The MIDI input queue is full. Clear the notes or reselect the input.")
    })
}

#[derive(Default)]
struct PortClock {
    origin: Option<(u64, i64)>,
    previous_us: u64,
}

impl PortClock {
    fn timestamp(&mut self, us: u64, arrival_ns: i64) -> Option<i64> {
        let (first_us, first_ns) = *self.origin.get_or_insert((us, arrival_ns));
        if us < self.previous_us {
            return None;
        }
        let mapped = first_ns.checked_add(
            i64::try_from(us.checked_sub(first_us)?)
                .ok()?
                .checked_mul(1000)?,
        )?;
        if mapped.abs_diff(arrival_ns) > CLOCK_SLOP_NS as u64 {
            return None;
        }
        self.previous_us = us;
        Some(mapped)
    }
}

struct PortInput {
    queue: Producer<MidiPacket>,
    signals: Arc<Signals>,
    clock: PortClock,
}

impl PortInput {
    fn receive(&mut self, us: u64, arrival_ns: i64, bytes: &[u8]) {
        let Some(message) = MidiMessage::from_bytes(bytes) else {
            return;
        };
        let signals = &self.signals.midi;
        let generation = signals.generation.load(Acquire);
        if self.signals.panic.load(Acquire) || signals.fault_since(generation).is_some() {
            return;
        }
        let Some(ns) = self.clock.timestamp(us, arrival_ns) else {
            signals.dropped.fetch_add(1, Relaxed);
            signals.timing_fault.fetch_max(generation, SeqCst);
            return;
        };
        signals.estimated.store(true, Relaxed);
        if self
            .queue
            .push(MidiPacket {
                generation,
                ns,
                message,
            })
            .is_err()
        {
            signals.overflow(generation, 1);
        }
    }
}

enum PortCommand {
    Refresh,
    Select(Option<(u64, MidiPort, PortInput)>),
}

enum PortNotice {
    Listed(Arc<[MidiPort]>),
    Selected(u64),
    Error(Option<u64>, Arc<str>),
    Lost(u64),
}

struct PortWorker {
    commands: Option<mpsc::Sender<PortCommand>>,
    notices: mpsc::Receiver<PortNotice>,
    thread: Option<JoinHandle<()>>,
}

impl PortWorker {
    fn spawn() -> std::io::Result<Self> {
        let (command, commands) = mpsc::channel();
        let (notices, notice) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("foil-midi-control".into())
            .spawn(move || port_main(&commands, &notices))?;
        Ok(Self {
            commands: Some(command),
            notices: notice,
            thread: Some(thread),
        })
    }

    fn send(&self, command: PortCommand) -> Result<(), Arc<str>> {
        self.commands
            .as_ref()
            .expect("running MIDI worker")
            .send(command)
            .map_err(|_| Arc::from("The MIDI control worker stopped. Reselect the input to retry."))
    }
}

impl Drop for PortWorker {
    fn drop(&mut self) {
        self.commands.take();
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            eprintln!("The MIDI control worker stopped unexpectedly.");
        }
    }
}

fn list_ports(input: &MidiInput) -> Arc<[MidiPort]> {
    input
        .ports()
        .iter()
        .filter_map(|port| {
            Some(MidiPort {
                id: port.id(),
                name: input.port_name(port).ok()?,
            })
        })
        .collect()
}

fn port_main(commands: &mpsc::Receiver<PortCommand>, notices: &mpsc::Sender<PortNotice>) {
    let mut active: Option<(u64, MidiPort, MidiInputConnection<PortInput>)> = None;
    let mut next_refresh = Instant::now();
    let mut listed: Arc<[MidiPort]> = Arc::default();
    loop {
        let command = if active.is_some() {
            match commands.recv_timeout(next_refresh.saturating_duration_since(Instant::now())) {
                Ok(command) => Some(command),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            let Ok(command) = commands.recv() else { break };
            Some(command)
        };
        let refresh = matches!(&command, Some(PortCommand::Refresh));
        let select = match command {
            Some(PortCommand::Select(port)) => {
                active = None;
                if port.is_none() {
                    continue;
                }
                port
            }
            Some(PortCommand::Refresh) | None => None,
        };
        next_refresh = Instant::now() + PORT_REFRESH;
        let input = match MidiInput::new("Foil") {
            Ok(input) => input,
            Err(error) => {
                if let Some((id, _, _)) = active.take()
                    && notices.send(PortNotice::Lost(id)).is_err()
                {
                    break;
                }
                let id = select.as_ref().map(|(id, _, _)| *id);
                if notices
                    .send(PortNotice::Error(
                        id,
                        format!("Could not list MIDI inputs: {error}").into(),
                    ))
                    .is_err()
                {
                    break;
                }
                continue;
            }
        };
        let ports = list_ports(&input);
        if listed != ports || refresh {
            listed = Arc::clone(&ports);
            if notices.send(PortNotice::Listed(ports)).is_err() {
                break;
            }
        }
        let matches = |port: &MidiPort| {
            input.find_port_by_id(&port.id).filter(|candidate| {
                input
                    .port_name(candidate)
                    .is_ok_and(|name| name == port.name)
            })
        };
        if let Some((id, port, _)) = &active
            && matches(port).is_none()
        {
            if notices.send(PortNotice::Lost(*id)).is_err() {
                break;
            }
            active = None;
        }
        if let Some((id, port, state)) = select {
            let notice = if let Some(target) = matches(&port) {
                match input.connect(
                    &target,
                    "Foil input",
                    |ts, bytes, state| {
                        state.receive(ts, state.signals.midi.now_ns(), bytes);
                    },
                    state,
                ) {
                    Ok(connection) => {
                        active = Some((id, port, connection));
                        PortNotice::Selected(id)
                    }
                    Err(error) => PortNotice::Error(
                        Some(id),
                        format!("Could not open the MIDI input: {error}. Reselect the input.")
                            .into(),
                    ),
                }
            } else {
                PortNotice::Error(
                    Some(id),
                    "The selected MIDI port is unavailable. Refresh and reselect it.".into(),
                )
            };
            if notices.send(notice).is_err() {
                break;
            }
        }
    }
}

pub(crate) struct MidiControl {
    keyboard: Consumer<MidiPacket>,
    output: Option<Producer<MidiPacket>>,
    external: Option<Consumer<MidiPacket>>,
    worker: Option<PortWorker>,
    route: Option<MidiInputRoute>,
    route_serial: u64,
    port_serial: u64,
    refresh: u64,
    enumerating: bool,
    generation: u64,
    selection_generation: u64,
    held: Vec<MidiMessage>,
    controllers: [[Option<u8>; 3]; 16],
    pub(crate) ports: Arc<[MidiPort]>,
    pub(crate) error: Option<Arc<str>>,
    connected: bool,
    #[cfg(any(test, feature = "test-support"))]
    manual_input: Option<PortInput>,
}

impl MidiControl {
    pub(crate) fn new(keyboard: Consumer<MidiPacket>) -> Self {
        Self {
            keyboard,
            output: None,
            external: None,
            worker: None,
            route: None,
            route_serial: 0,
            port_serial: 0,
            refresh: 0,
            enumerating: false,
            generation: 1,
            selection_generation: 1,
            held: Vec::with_capacity(MIDI_QUEUE_CAPACITY),
            controllers: [[None; 3]; 16],
            ports: Arc::default(),
            error: None,
            connected: false,
            #[cfg(any(test, feature = "test-support"))]
            manual_input: None,
        }
    }

    fn command(&mut self, command: PortCommand) -> Result<(), Arc<str>> {
        if self.worker.is_none() {
            self.worker =
                Some(PortWorker::spawn().map_err(|error| {
                    Arc::from(format!("Could not start MIDI control: {error}"))
                })?);
        }
        self.worker
            .as_ref()
            .expect("MIDI control worker initialized")
            .send(command)
    }

    pub(crate) fn update(
        &mut self,
        signals: &Arc<Signals>,
        route: Option<&MidiInputRoute>,
        serial: u64,
        refresh: u64,
    ) {
        self.observe_port(signals);
        if signals.midi.desired_route.load(SeqCst) != serial {
            return;
        }
        let explicit = self.route_serial != serial;
        let new_selection = explicit || self.route.as_ref() != route;
        if new_selection {
            let previous = self.route.as_ref().map(|route| &route.source);
            let source = route.map(|route| &route.source);
            let reopen = previous != source
                || explicit
                    && (!self.connected
                        || self.fault(&signals.midi) == Some(StopCause::MidiTiming));
            self.error = None;
            if reopen {
                self.select_source(signals, source);
            }
            self.selection_generation = signals.midi.generation.load(Acquire);
            self.route = route.cloned();
            self.route_serial = serial;
            if !self.connected
                && matches!(source, Some(MidiInputSource::Port(_)))
                && self.external.is_none()
            {
                let error = self.error.take().unwrap_or_else(|| {
                    "The selected MIDI port is unavailable. Refresh and reselect it.".into()
                });
                self.lose(signals, error);
            }
        }
        if self.refresh != refresh {
            self.refresh = refresh;
            if !signals.midi.manual.load(Relaxed) {
                match self.command(PortCommand::Refresh) {
                    Ok(()) => self.enumerating = true,
                    Err(error) => self.error = Some(error),
                }
            }
        }
        self.sync_generation(&signals.midi);
        signals.midi.publish_route(self.active_route());
        signals.midi.applied_route.store(serial, SeqCst);
    }

    fn select_source(&mut self, signals: &Arc<Signals>, source: Option<&MidiInputSource>) {
        self.external = None;
        self.port_serial += 1;
        #[cfg(any(test, feature = "test-support"))]
        {
            self.manual_input = None;
        }
        self.connected = matches!(source, Some(MidiInputSource::ComputerKeyboard));
        if let Some(MidiInputSource::Port(port)) = source {
            let (queue, external) = RingBuffer::new(MIDI_QUEUE_CAPACITY);
            let input = PortInput {
                queue,
                signals: Arc::clone(signals),
                clock: PortClock::default(),
            };
            #[cfg(any(test, feature = "test-support"))]
            if signals.midi.manual.load(Relaxed) {
                self.connected = self.ports.contains(port);
                if self.connected {
                    self.manual_input = Some(input);
                    self.external = Some(external);
                }
                return;
            }
            match self.command(PortCommand::Select(Some((
                self.port_serial,
                port.clone(),
                input,
            )))) {
                Ok(()) => self.external = Some(external),
                Err(error) => self.error = Some(error),
            }
        } else if self.worker.is_some()
            && let Err(error) = self.command(PortCommand::Select(None))
        {
            self.error = Some(error);
        }
    }

    fn observe_port(&mut self, signals: &Signals) {
        while let Some(notice) = self
            .worker
            .as_ref()
            .and_then(|worker| worker.notices.try_recv().ok())
        {
            match notice {
                PortNotice::Listed(ports) => {
                    self.ports = ports;
                    self.enumerating = false;
                }
                PortNotice::Selected(id) if id == self.port_serial => {
                    self.connected = self.external.is_some();
                    self.error = None;
                }
                PortNotice::Error(Some(id), error) if id == self.port_serial => {
                    self.lose(signals, error)
                }
                PortNotice::Error(None, error) => {
                    self.error = Some(error);
                    self.enumerating = false;
                }
                PortNotice::Lost(id) if id == self.port_serial => self.lose(
                    signals,
                    "The MIDI port disconnected. Refresh and reselect it.".into(),
                ),
                _ => {}
            }
        }
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.thread.as_ref().is_some_and(JoinHandle::is_finished))
        {
            self.worker = None;
            self.enumerating = false;
            let error: Arc<str> =
                "The MIDI control worker stopped. Reselect the input to retry.".into();
            if self.external.is_some() {
                self.lose(signals, error);
            } else {
                self.error = Some(error);
            }
        }
    }

    fn lose(&mut self, signals: &Signals, error: Arc<str>) {
        if self
            .route
            .as_ref()
            .is_some_and(|route| matches!(route.source, MidiInputSource::Port(_)))
        {
            self.connected = false;
            self.external = None;
            self.error = Some(error);
            signals
                .midi
                .connection_fault
                .fetch_max(signals.midi.generation.load(Acquire), SeqCst);
            signals.midi.publish_route(None);
        }
    }

    pub(crate) fn active_route(&self) -> Option<&MidiInputRoute> {
        self.route.as_ref().filter(|_| self.connected)
    }

    pub(crate) fn needs_poll(&self) -> bool {
        self.external.is_some()
            || self.enumerating
            || self.active_route().is_some_and(|route| route.monitor)
    }

    pub(crate) fn fault(&self, signals: &MidiSignals) -> Option<StopCause> {
        signals.fault_since(self.selection_generation)
    }

    pub(crate) fn close_output(&mut self) {
        self.output = None;
    }

    pub(crate) fn open_output(&mut self, signals: &MidiSignals) -> Consumer<MidiPacket> {
        let (mut producer, consumer) = RingBuffer::new(MIDI_QUEUE_CAPACITY);
        self.sync_generation(signals);
        if signals.fault_since(self.generation).is_none() {
            let held_cc = self
                .controllers
                .iter()
                .enumerate()
                .flat_map(|(channel, cc)| {
                    [7, 11, 64]
                        .into_iter()
                        .zip(cc)
                        .filter_map(move |(data1, &value)| {
                            Some(MidiMessage {
                                status: 0xb0 | channel as u8,
                                data1,
                                data2: value?,
                            })
                        })
                });
            for message in held_cc.chain(self.held.iter().copied()) {
                // A restarted stream has no voices. Re-open keys from the previous stream
                // at the first frame, also seeding the recorder before its gate opens.
                let event = MidiPacket {
                    generation: self.generation,
                    ns: i64::MIN,
                    message,
                };
                if producer.push(event).is_err() {
                    signals.overflow(self.generation, 1);
                    break;
                }
            }
        }
        self.output = Some(producer);
        consumer
    }

    fn sync_generation(&mut self, signals: &MidiSignals) {
        let generation = signals.generation.load(Acquire);
        if self.generation != generation || signals.fault_since(generation).is_some() {
            self.generation = generation;
            self.held.clear();
            self.controllers = [[None; 3]; 16];
        }
    }

    pub(crate) fn forward(&mut self, signals: &Signals) {
        self.sync_generation(&signals.midi);
        if signals.midi.route_pending() {
            return;
        }
        let (use_keys, channel) = self.active_route().map_or((false, None), |route| {
            (
                matches!(route.source, MidiInputSource::ComputerKeyboard),
                route.channel,
            )
        });
        for _ in 0..MIDI_QUEUE_CAPACITY {
            let packet = match (use_keys, self.external.as_mut()) {
                (false, Some(external)) => external.pop(),
                _ => self.keyboard.pop(),
            };
            let Ok(packet) = packet else { break };
            if !self.connected
                || packet.generation != self.generation
                || signals.panic.load(Relaxed)
                || channel.is_some_and(|channel| packet.message.channel() != channel)
            {
                continue;
            }
            if signals.midi.fault_since(self.generation).is_some() {
                signals.midi.dropped.fetch_add(1, Relaxed);
                continue;
            }
            if !self.remember(packet.message)
                || self
                    .output
                    .as_mut()
                    .is_some_and(|output| output.push(packet).is_err())
            {
                signals.midi.overflow(self.generation, 1);
                break;
            }
        }
    }

    fn remember(&mut self, message: MidiMessage) -> bool {
        let channel = message.channel();
        match message.status & 0xf0 {
            0x90 if message.data2 != 0 => {
                if self.held.len() == MIDI_QUEUE_CAPACITY {
                    return false;
                }
                self.held.push(message);
            }
            0x80 | 0x90 => {
                if let Some(index) = self
                    .held
                    .iter()
                    .position(|held| held.channel() == channel && held.data1 == message.data1)
                {
                    self.held.remove(index);
                }
            }
            0xb0 => match message.data1 {
                7 | 11 | 64 => {
                    self.controllers[usize::from(channel)][match message.data1 {
                        7 => 0,
                        11 => 1,
                        _ => 2,
                    }] = Some(message.data2)
                }
                120 | 123 => self.held.retain(|held| held.channel() != channel),
                _ => {}
            },
            _ => {}
        }
        true
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_manual_ports(&mut self, signals: &Signals, ports: Vec<MidiPort>) {
        self.ports = ports.into();
        if self.active_route().is_some_and(|route| matches!(&route.source, MidiInputSource::Port(port) if !self.ports.contains(port))) {
            self.manual_input = None;
            self.lose(signals, "The MIDI port disconnected. Refresh and reselect it.".into());
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn manual_port_event(&mut self, us: u64, arrival_ns: i64, bytes: &[u8]) {
        if let Some(input) = &mut self.manual_input {
            input.receive(us, arrival_ns, bytes);
        }
    }
}

#[derive(Clone, Copy)]
enum EventSource {
    Live(u64),
    Overdub(u64),
}

#[derive(Clone, Copy)]
struct RenderEvent {
    offset: usize,
    order: usize,
    source: EventSource,
    message: MidiMessage,
}

impl RenderEvent {
    const EMPTY: Self = Self {
        offset: 0,
        order: 0,
        source: EventSource::Live(0),
        message: MidiMessage {
            status: 0,
            data1: 0,
            data2: 0,
        },
    };
}

pub(crate) struct MidiRenderer {
    input: Consumer<MidiPacket>,
    generation: u64,
    route: Option<RenderRoute>,
    committed: usize,
    events: [RenderEvent; MIDI_BLOCK_EVENTS],
    instrument_events: [SourceEvent; MIDI_BLOCK_EVENTS],
    overdubs: BinaryHeap<Reverse<(u64, u64, MidiPlaybackEvent)>>,
    next_order: u64,
    clock_offset_ns: i64,
    instrument: bool,
    piano: Piano,
    voices: VoiceBank,
    samples: [f32; BLOCK_FRAMES],
}

pub(crate) struct MidiBlock {
    pub playback_ns: i64,
    pub stream_frame: u64,
    pub voice_frame: u64,
    pub rate_hz: u32,
    pub len: usize,
    pub monitor: bool,
    pub instrument: bool,
    pub generation: u64,
}

#[derive(Clone, Copy)]
pub(crate) enum MidiOutput<'a> {
    Piano(&'a [f32]),
    Instrument(&'a [SourceEvent]),
}

impl MidiRenderer {
    pub(crate) fn new(
        input: Consumer<MidiPacket>,
        rate_hz: u32,
        clock_offset_ns: i64,
        overdub: bool,
    ) -> Self {
        Self {
            input,
            generation: 0,
            route: None,
            committed: 0,
            events: [RenderEvent::EMPTY; MIDI_BLOCK_EVENTS],
            instrument_events: [SourceEvent {
                offset: 0,
                source: EventLayer::Live,
                event: EventKind::Release,
            }; MIDI_BLOCK_EVENTS],
            overdubs: BinaryHeap::with_capacity(if overdub { MIDI_QUEUE_CAPACITY } else { 0 }),
            next_order: 0,
            clock_offset_ns,
            instrument: false,
            piano: Piano::new(NonZeroU32::new(rate_hz).expect("valid output rate")),
            voices: VoiceBank::default(),
            samples: [0.; BLOCK_FRAMES],
        }
    }

    pub(crate) fn clear(&mut self) {
        if self.route.take().is_some() {
            self.voices.clear();
            self.overdubs.clear();
            self.committed = 0;
        }
    }

    pub(crate) fn render(
        &mut self,
        route: RenderRoute,
        signals: &MidiSignals,
        block: MidiBlock,
        budget: &mut usize,
        overdub: Option<&mut Consumer<MidiPlaybackEvent>>,
    ) -> Option<MidiOutput<'_>> {
        let generation = block.generation;
        if signals.fault_since(generation).is_some() {
            let dropped = self.discard_input(generation);
            signals.dropped.fetch_add(dropped as u64, Relaxed);
            self.clear();
            return None;
        }
        if self.route.is_none_or(|old| old.sequence != route.sequence) {
            self.clear();
        } else if self.instrument != block.instrument {
            self.voices.clear();
        } else if self.generation != generation {
            self.voices.clear_live();
        }
        self.generation = generation;
        self.route = Some(route);
        self.instrument = block.instrument;
        self.committed = 0;
        let limit = *budget;
        let mut len = 0;
        let end = block.stream_frame + block.len as u64;
        let has_overdub = overdub.is_some();
        if let Some(queue) = overdub {
            for _ in 0..MIDI_BLOCK_EVENTS {
                let Ok(event) = queue.pop() else { break };
                if self.overdubs.len() == self.overdubs.capacity() {
                    signals.overflow(generation, 1);
                    self.clear();
                    return None;
                }
                self.overdubs
                    .push(Reverse((event.frame, self.next_order, event)));
                self.next_order += 1;
            }
        }
        let ns = block.playback_ns.saturating_add(self.clock_offset_ns);
        let available = self.input.slots();
        for _ in 0..available {
            let Ok(&event) = self.input.peek() else { break };
            if event.generation != generation {
                // A reset after the block's snapshot may already have new input queued.
                if event.generation > generation {
                    break;
                }
                let _stale = self.input.pop();
                continue;
            }
            let diff = (i128::from(event.ns) - i128::from(ns)) * i128::from(block.rate_hz);
            // Calculate on the original timestamp, not on the clamped synth onset.
            let signed = (diff + 500_000_000).div_euclid(1_000_000_000);
            if signed >= block.len as i128 {
                break;
            }
            let _consumed = self.input.pop();
            if len == limit {
                self.drop_block(signals, len + 1);
                return None;
            }
            self.events[len] = RenderEvent {
                offset: signed.max(0) as usize,
                order: len,
                source: EventSource::Live((i128::from(block.stream_frame) + signed).max(0) as u64),
                message: event.message,
            };
            len += 1;
        }
        while let Some(&Reverse((frame, order, event))) =
            self.overdubs.peek().filter(|entry| entry.0.0 < end)
        {
            if len == limit {
                self.drop_block(signals, len + 1);
                return None;
            }
            self.overdubs.pop();
            if let Some(past_repeats) = block
                .stream_frame
                .saturating_sub(frame)
                .checked_div(event.period_frames)
            {
                let repeats = past_repeats + 1;
                self.overdubs.push(Reverse((
                    frame.saturating_add(repeats.saturating_mul(event.period_frames)),
                    order,
                    event,
                )));
            }
            self.events[len] = RenderEvent {
                offset: frame.saturating_sub(block.stream_frame) as usize,
                order: len,
                source: EventSource::Overdub(event.layer),
                message: event.message,
            };
            len += 1;
        }
        self.committed = len;
        *budget -= len;
        if !block.monitor && !has_overdub {
            return None;
        }
        let events = &mut self.events[..len];
        // Keep producer order for coincident Note On/Off and controller changes.
        events.sort_unstable_by_key(|event| (event.offset, event.order));
        if block.instrument {
            let mut output = 0;
            for event in events {
                let source = match event.source {
                    EventSource::Live(_) if block.monitor => EventLayer::Live,
                    EventSource::Live(_) => continue,
                    EventSource::Overdub(layer) => EventLayer::Overdub(layer),
                };
                self.instrument_events[output] = SourceEvent {
                    offset: event.offset as u32,
                    source,
                    event: EventKind::Message(event.message),
                };
                output += 1;
            }
            return Some(MidiOutput::Instrument(&self.instrument_events[..output]));
        }
        let samples = &mut self.samples[..block.len];
        samples.fill(0.);
        let mut at = 0;
        for event in events {
            if at != event.offset {
                self.voices.render_add(
                    &self.piano,
                    block.voice_frame + at as u64,
                    &mut samples[at..event.offset],
                );
                at = event.offset;
            }
            let frame = block.voice_frame + at as u64;
            let message = event.message;
            if let EventSource::Overdub(layer) = event.source {
                self.voices
                    .overdub(&self.piano, frame, layer, message.bytes());
            } else if block.monitor {
                let channel = message.channel();
                match message.status & 0xf0 {
                    0x80 => self.voices.note_off(frame, channel, message.data1),
                    0x90 => {
                        self.voices.note_on(
                            &self.piano,
                            frame,
                            channel,
                            message.data1,
                            message.data2,
                        );
                    }
                    0xb0 => {
                        self.voices
                            .control_change(frame, channel, message.data1, message.data2);
                    }
                    _ => unreachable!("validated MIDI event"),
                }
            }
        }
        self.voices.render_add(
            &self.piano,
            block.voice_frame + at as u64,
            &mut samples[at..],
        );
        Some(MidiOutput::Piano(samples))
    }

    fn discard_input(&mut self, generation: u64) -> usize {
        let mut dropped = 0;
        for _ in 0..self.input.slots() {
            let Ok(event) = self.input.peek() else { break };
            if event.generation > generation {
                break;
            }
            let _discarded = self.input.pop();
            dropped += 1;
        }
        dropped
    }

    fn drop_block(&mut self, signals: &MidiSignals, count: usize) {
        let queued = self.discard_input(self.generation);
        signals.overflow(self.generation, count + queued);
        self.clear();
    }

    pub(crate) fn tap(&self, playback_delay: u64) -> impl Iterator<Item = MidiTapEvent> + '_ {
        self.events[..self.committed]
            .iter()
            .filter_map(move |event| match event.source {
                EventSource::Live(frame) => Some(MidiTapEvent {
                    frame: frame.saturating_sub(playback_delay),
                    message: event.message,
                }),
                EventSource::Overdub(_) => None,
            })
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn still_current(&self, signals: &MidiSignals) -> bool {
        self.route
            .is_some_and(|route| route.sequence == signals.route_sequence.load(SeqCst))
            && self.generation == signals.generation.load(Acquire)
            && signals.fault_since(self.generation).is_none()
            && !signals.route_pending()
    }
}

#[cfg(test)]
mod tests;
