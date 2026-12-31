use std::{
    sync::{
        Arc, Mutex,
        atomic::{
            AtomicBool, AtomicU8, AtomicU64,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
    thread,
    time::{Duration, Instant},
};

use rtrb::{Consumer, Producer, PushError, RingBuffer};

use crate::{
    instrument::{INSTRUMENT_OVERFLOW, InstrumentEvents, MAX_INSTRUMENT_EVENTS, SourceEvent},
    plugin::{ChainWorker, ParameterEvent, UnitInfo},
};

use foil_project::session::DeviceId;

use super::{
    BlockCurves, ChainCurves, ChainRole, Delay, EditorControl, EffectFailureKind, EffectSlotState,
    EffectSlotStatus, HostClock, HostTurnaround, TransportClock, editor::EditorWorker, take_events,
};

const SLOTS: usize = 4;
const MISSES_BEFORE_DISABLE: u8 = 8;

const RUNNING: u8 = 0;
const DEADLINE: u8 = 1;
const OVERFLOW: u8 = 2;
const WORKER_ERROR: u8 = 3;

const PITCH_VALUES: usize = 33;

/// The complete mapped pitch settings of an external effect, in the order they are sent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PitchBatch {
    /// Changes with every change of the values and every reactivation.
    pub revision: u64,
    pub len: usize,
    /// Parameter addresses and values; only the first `len` count.
    pub values: [(u64, f64); PITCH_VALUES],
}

impl Default for PitchBatch {
    fn default() -> Self {
        Self {
            revision: 0,
            len: 0,
            values: [(0, 0.); PITCH_VALUES],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainStatus {
    pub units: Arc<str>,
    pub dropouts: u64,
    pub error: Option<Arc<str>>,
    /// This instrument is excluded from Native Direct and uses the primary graph.
    pub standard_monitoring: bool,
}

pub(crate) struct Fault {
    name: Arc<str>,
    dropouts: AtomicU64,
    /// Host turnaround in nanoseconds, written by the callback. A budget of 0 is unmeasured and
    /// a reading of 0 is none.
    budget_ns: AtomicU64,
    recent_ns: AtomicU64,
    peak_ns: AtomicU64,
    stop_code: AtomicU8,
    error: Mutex<Option<(EffectFailureKind, Arc<str>)>>,
    devices: Arc<[DeviceId]>,
    /// The version each device loaded, where its format allows another than the saved one.
    installed: Vec<Option<Arc<str>>>,
    missing: Mutex<Vec<Arc<[u64]>>>,
    /// Whether each device has a sidechain input.
    sidechain: Vec<bool>,
    role: ChainRole,
    standard_monitoring: bool,
    pub editor: Option<Arc<EditorControl>>,
    pub primary: bool,
}

impl Fault {
    pub fn new(
        name: Arc<str>,
        devices: Arc<[DeviceId]>,
        role: ChainRole,
        editor: Option<bool>,
    ) -> Self {
        Self {
            name,
            dropouts: AtomicU64::new(0),
            budget_ns: AtomicU64::new(0),
            recent_ns: AtomicU64::new(0),
            peak_ns: AtomicU64::new(0),
            stop_code: AtomicU8::new(RUNNING),
            error: Mutex::default(),
            editor: editor.map(|_| Arc::new(EditorControl::new(Arc::clone(&devices)))),
            primary: editor == Some(true),
            devices,
            installed: Vec::new(),
            missing: Mutex::default(),
            sidechain: Vec::new(),
            role,
            standard_monitoring: false,
        }
    }

    pub fn loaded(mut self, units: &[UnitInfo]) -> Self {
        self.installed = units
            .iter()
            .map(|unit| unit.version.as_deref().map(Arc::from))
            .collect();
        self.sidechain = units.iter().map(|unit| unit.sidechain).collect();
        self.missing = Mutex::new(units.iter().map(|unit| Arc::from(&*unit.missing)).collect());
        self
    }

    pub(super) fn set_missing(&self, unit: usize, missing: Arc<[u64]>) {
        let mut units = self
            .missing
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(slot) = units.get_mut(unit) {
            *slot = missing;
        }
    }

    pub(super) fn preparation_failed(
        name: Arc<str>,
        devices: Arc<[DeviceId]>,
        role: ChainRole,
        direct: bool,
        kind: EffectFailureKind,
        error: String,
    ) -> Self {
        let mut fault = Self::new(name, devices, role, None);
        fault.standard_monitoring = direct && role == ChainRole::Instrument;
        fault.fail(kind, error);
        fault
    }

    pub(crate) fn is_instrument_mirror(&self) -> bool {
        self.role == ChainRole::Instrument && !self.primary && self.editor.is_some()
    }

    pub fn fail(&self, kind: EffectFailureKind, error: String) {
        {
            let mut stored = self.error.lock().unwrap_or_else(|error| error.into_inner());
            if self.is_stopped() {
                return;
            }
            *stored = Some((kind, error.into()));
            self.stop(WORKER_ERROR);
        }
        if let Some(editor) = &self.editor {
            editor.stop();
        }
    }

    fn stop(&self, code: u8) {
        let _ = self
            .stop_code
            .compare_exchange(RUNNING, code, Release, Relaxed);
    }

    pub(super) fn instrument_overflow(&self) {
        self.stop(OVERFLOW);
    }

    pub fn is_stopped(&self) -> bool {
        self.stop_code.load(Acquire) != RUNNING
    }

    fn failure(&self) -> Option<(EffectFailureKind, Arc<str>)> {
        match self.stop_code.load(Acquire) {
            RUNNING => None,
            DEADLINE => Some((
                EffectFailureKind::Deadline,
                Arc::from(if self.role == ChainRole::Instrument {
                    "Plug-in instrument missed consecutive render deadlines. Retry the instrument."
                } else {
                    "Plug-in missed consecutive render deadlines. Retry the effects chain."
                }),
            )),
            OVERFLOW => Some((
                EffectFailureKind::InstrumentOverflow,
                Arc::from(INSTRUMENT_OVERFLOW),
            )),
            WORKER_ERROR => self
                .error
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone(),
            _ => unreachable!("unknown plug-in stop code"),
        }
    }

    fn turnaround(&self) -> Option<HostTurnaround> {
        let read = |cell: &AtomicU64| Some(cell.load(Relaxed)).filter(|&ns| ns != 0);
        Some(HostTurnaround {
            budget: Duration::from_nanos(read(&self.budget_ns)?),
            recent: read(&self.recent_ns).map(Duration::from_nanos),
            peak: read(&self.peak_ns).map(Duration::from_nanos),
        })
    }

    pub fn slot(&self, device: DeviceId) -> Option<EffectSlotStatus> {
        let index = self.devices.iter().position(|id| *id == device)?;
        let failure = self.failure();
        let state = if failure.is_some() {
            if self.role.silent_on_failure() {
                EffectSlotState::Failed
            } else {
                EffectSlotState::AutoBypassed
            }
        } else {
            EffectSlotState::Prepared
        };
        let error =
            failure.or_else(|| self.editor.as_ref().and_then(|editor| editor.error(device)));
        Some(EffectSlotStatus {
            device,
            state,
            editor_open: self
                .editor
                .as_ref()
                .is_some_and(|editor| editor.is_open(device)),
            failure: error.as_ref().map(|(kind, _)| *kind),
            reason: error.map(|(_, reason)| reason),
            dropouts: self.dropouts.load(Relaxed),
            installed_version: self.installed.get(index).cloned().flatten(),
            missing_parameters: self
                .missing
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(index)
                .cloned()
                .unwrap_or_default(),
            sidechain: self.sidechain.get(index).copied().unwrap_or_default(),
            turnaround: self.turnaround(),
        })
    }

    pub fn status(&self) -> ChainStatus {
        ChainStatus {
            units: Arc::clone(&self.name),
            dropouts: self.dropouts.load(Relaxed),
            error: self.failure().map(|(_, error)| error),
            standard_monitoring: self.standard_monitoring,
        }
    }
}

struct Packet {
    samples: Box<[[f32; 2]]>,
    /// The sidechain of the same frames. Empty unless the first plug-in hears one.
    side: Box<[[f32; 2]]>,
    events: Vec<SourceEvent>,
    generation: u64,
    sequence: u64,
    first: u64,
    clock: Option<TransportClock>,
    /// When the callback handed the block over, in a chain that measures its host.
    submitted: Option<Instant>,
    /// How long after `submitted` the reply was ready.
    turnaround: Duration,
    /// The latest pitch settings when the block began. `None` unless the chain maps pitch.
    pitch: Option<Box<Option<PitchBatch>>>,
    /// Frames the host had rendered with these settings before this block.
    pitch_age: u64,
}

/// What the worker has told its host about pitch in the current generation.
#[derive(Default)]
struct PitchSent {
    /// Frames the host has rendered.
    frames: u64,
    /// The revision it has, and the frame it took effect at.
    sent: Option<(u64, u64)>,
}

impl PitchSent {
    /// Records that the host renders `packet` next. Returns the settings it needs first.
    fn stamp(&mut self, packet: &mut Packet) -> Option<PitchBatch> {
        let start = self.frames;
        self.frames += packet.samples.len() as u64;
        let batch = (**packet.pitch.as_ref()?)?;
        let (due, since) = match self.sent {
            Some((revision, since)) if revision == batch.revision => (None, since),
            _ => (Some(batch), start),
        };
        self.sent = Some((batch.revision, since));
        packet.pitch_age = start - since;
        due
    }
}

/// The callback's side of a mapped pitch effect.
struct Pitch {
    /// The delay the plug-in itself reports, in frames.
    reported: usize,
    batch: Option<PitchBatch>,
    /// Whether the output has carried the latest revision.
    ready: bool,
    /// Where it first did in the most recent `process` block.
    at: Option<usize>,
}

/// The longest host reply in the current and the previous second of audio.
struct Replies {
    /// Blocks in one second.
    window: u32,
    blocks: u32,
    current: Duration,
    previous: Duration,
}

impl Replies {
    fn record(&mut self, turnaround: Duration, fault: &Fault) {
        let turnaround = turnaround.max(Duration::from_nanos(1));
        self.current = self.current.max(turnaround);
        fault
            .peak_ns
            .fetch_max(turnaround.as_nanos() as u64, Relaxed);
    }

    /// Counts a block of audio and publishes the recent reading.
    fn advance(&mut self, fault: &Fault) {
        let recent = self.current.max(self.previous);
        fault.recent_ns.store(recent.as_nanos() as u64, Relaxed);
        self.blocks += 1;
        if self.blocks == self.window {
            self.previous = std::mem::take(&mut self.current);
            self.blocks = 0;
        }
    }
}

struct Worker {
    host: ChainWorker,
    input: Consumer<Packet>,
    output: Producer<Packet>,
    scratch: Box<[[f32; 2]]>,
    instrument: Option<InstrumentEvents>,
    curves: BlockCurves,
    generation: Option<u64>,
    clock: HostClock,
    pitch: PitchSent,
    /// Counts the blocks sent to the host, which may be several for each packet.
    sequence: u64,
    status: Arc<Fault>,
}

impl Worker {
    fn pump(&mut self) -> bool {
        if self.status.is_stopped() {
            return false;
        }
        let Ok(mut packet) = self.input.pop() else {
            return false;
        };
        let rendered = (|| {
            if self
                .generation
                .is_some_and(|current| current != packet.generation)
            {
                self.host.reset(packet.generation)?;
                if let Some(instrument) = &mut self.instrument {
                    instrument.reset();
                }
                self.curves.reset();
                self.clock.last = None;
                self.pitch = PitchSent::default();
            }
            self.generation = Some(packet.generation);
            let clock = packet.clock.expect("a submitted packet has a clock");
            let len = packet.samples.len();
            let mut pitch = self.pitch.stamp(&mut packet);
            let mut events = packet.events.as_mut_slice();
            let mut at = 0;
            while at < len {
                let (_, end) =
                    self.clock
                        .slice(&mut self.host, &mut self.curves, clock, at, len)?;
                // Only a Live effect maps pitch, and its curve table is empty, so this
                // replaces no automation.
                if let Some(batch) = pitch.take() {
                    self.host.schedule(
                        batch.values[..batch.len]
                            .iter()
                            .map(|&(address, value)| ParameterEvent::new(0, 0, address, value)),
                    );
                }
                let first = packet.first + at as u64;
                if let Some(instrument) = &mut self.instrument {
                    let Ok(events) = instrument.translate(take_events(&mut events, at, end)) else {
                        self.status.instrument_overflow();
                        return Ok(());
                    };
                    self.host.process_instrument(
                        packet.generation,
                        self.sequence,
                        first,
                        events,
                        packet.samples[at..end].as_flattened_mut(),
                    )?;
                } else {
                    let out = &mut self.scratch[..end - at];
                    self.host.process(
                        packet.generation,
                        self.sequence,
                        first,
                        packet.samples[at..end].as_flattened(),
                        (!packet.side.is_empty()).then(|| packet.side[at..end].as_flattened()),
                        out.as_flattened_mut(),
                    )?;
                    packet.samples[at..end].copy_from_slice(out);
                }
                self.sequence += 1;
                at = end;
            }
            Ok::<_, crate::plugin::Error>(())
        })();
        if let Err(error) = rendered {
            self.status.fail((&error).into(), error.to_string());
            return false;
        }
        if self.status.is_stopped() {
            return false;
        }
        if let Some(submitted) = packet.submitted {
            packet.turnaround = submitted.elapsed();
        }
        if self.output.push(packet).is_err() {
            self.status.fail(
                EffectFailureKind::Render,
                "Plug-in response queue lost a reusable block.".into(),
            );
            return false;
        }
        true
    }
}

pub(super) struct LiveChain {
    request: Producer<Packet>,
    response: Consumer<Packet>,
    free: [Option<Packet>; SLOTS],
    writing: Option<Packet>,
    reading: Option<Packet>,
    position: usize,
    quantum: usize,
    generation: u64,
    sequence: u64,
    origin: u64,
    missed: u8,
    /// Only a Live vocal chain measures its host.
    replies: Option<Replies>,
    /// Only a chain with mapped pitch parameters has one.
    pitch: Option<Pitch>,
    fault: Arc<Fault>,
    shutdown: Arc<AtomicBool>,
    cancel: crate::plugin::Cancellation,
    thread: Option<thread::JoinHandle<()>>,
    editor: Option<thread::JoinHandle<()>>,
    manual: Option<Worker>,
}

impl LiveChain {
    pub fn new(
        mut host: ChainWorker,
        curves: ChainCurves,
        quantum: usize,
        fault: Arc<Fault>,
        cancel: crate::plugin::Cancellation,
        manual: bool,
    ) -> Result<Self, String> {
        let (mut chain, input, output) = Self::packets(quantum, host.keyed(), fault, cancel);
        if chain.fault.role == ChainRole::LiveVocal {
            chain.measure(curves.rate_hz);
        }
        let fault = &chain.fault;
        let instrument = fault.role == ChainRole::Instrument;
        let ChainCurves {
            grid,
            table,
            driven,
            upstream,
            rate_hz,
        } = curves;
        let accepted = Arc::new(AtomicU64::new(0));
        let curves = BlockCurves::new(
            Arc::clone(&table),
            Arc::clone(&accepted),
            &fault.devices,
            host.units(),
            upstream,
            rate_hz,
        );
        // Even manual PCM pumping must never wait for plug-in UI or document state.
        let editor = if let Some(control) = &fault.editor {
            let connection = host
                .take_editor()
                .ok_or("Missing plug-in editor connection.")?;
            let mut editor = EditorWorker::new(
                Arc::clone(control),
                connection,
                host.units(),
                table,
                driven,
                accepted,
            );
            let stop = Arc::clone(&chain.shutdown);
            let status = Arc::clone(fault);
            let control = Arc::clone(control);
            Some(
                thread::Builder::new()
                    .name("foil-plugin-editor".into())
                    .spawn(move || {
                        while !stop.load(Acquire) && !status.is_stopped() {
                            if !editor.pump(&status) {
                                thread::park_timeout(Duration::from_millis(20));
                            }
                        }
                        control.stop();
                    })
                    .map_err(|error| error.to_string())?,
            )
        } else {
            None
        };
        let mut worker = Worker {
            host,
            input,
            output,
            scratch: if instrument {
                Box::default()
            } else {
                vec![[0.; 2]; quantum].into_boxed_slice()
            },
            instrument: instrument.then(InstrumentEvents::new),
            curves,
            generation: None,
            clock: HostClock::new(grid),
            pitch: PitchSent::default(),
            sequence: 0,
            status: Arc::clone(fault),
        };
        let (thread, manual) = if manual {
            (None, Some(worker))
        } else {
            let stop = Arc::clone(&chain.shutdown);
            let thread = thread::Builder::new()
                .name("foil-plugin-chain".into())
                .spawn(move || {
                    while !stop.load(Acquire) && !worker.status.is_stopped() {
                        if !worker.pump() {
                            thread::park_timeout(Duration::from_micros(100));
                        }
                    }
                });
            match thread {
                Ok(thread) => (Some(thread), None),
                Err(error) => {
                    chain.shutdown.store(true, Release);
                    chain.cancel.cancel();
                    if let Some(editor) = editor {
                        editor.thread().unpark();
                        if editor.join().is_err() {
                            return Err(format!(
                                "Could not start plug-in render worker: {error}; editor worker panicked."
                            ));
                        }
                    }
                    return Err(error.to_string());
                }
            }
        };
        chain.thread = thread;
        chain.editor = editor;
        chain.manual = manual;
        Ok(chain)
    }

    fn packets(
        quantum: usize,
        keyed: bool,
        fault: Arc<Fault>,
        cancel: crate::plugin::Cancellation,
    ) -> (Self, Consumer<Packet>, Producer<Packet>) {
        let (request, input) = RingBuffer::<Packet>::new(SLOTS);
        let (output, response) = RingBuffer::new(SLOTS);
        let event_capacity = if fault.role == ChainRole::Instrument {
            MAX_INSTRUMENT_EVENTS
        } else {
            0
        };
        let free = std::array::from_fn(|_| {
            Some(Packet {
                samples: vec![[0.; 2]; quantum].into_boxed_slice(),
                side: vec![[0.; 2]; if keyed { quantum } else { 0 }].into_boxed_slice(),
                events: Vec::with_capacity(event_capacity),
                generation: 0,
                sequence: 0,
                first: 0,
                clock: None,
                submitted: None,
                turnaround: Duration::ZERO,
                pitch: None,
                pitch_age: 0,
            })
        });
        (
            Self {
                request,
                response,
                free,
                writing: None,
                reading: None,
                position: 0,
                quantum,
                generation: 0,
                sequence: 0,
                origin: 0,
                missed: 0,
                replies: None,
                pitch: None,
                fault,
                shutdown: Arc::new(AtomicBool::new(false)),
                cancel,
                thread: None,
                editor: None,
                manual: None,
            },
            input,
            output,
        )
    }

    /// Starts publishing how long the host takes to answer each block.
    fn measure(&mut self, rate_hz: u32) {
        let frames = self.quantum as u64;
        let budget = Duration::from_nanos(2 * frames * 1_000_000_000 / u64::from(rate_hz));
        self.fault
            .budget_ns
            .store(budget.as_nanos() as u64, Relaxed);
        self.replies = Some(Replies {
            window: u64::from(rate_hz).div_ceil(frames) as u32,
            blocks: 0,
            current: Duration::ZERO,
            previous: Duration::ZERO,
        });
    }

    /// Makes a freshly created chain carry pitch settings to a plug-in that reports
    /// `reported` frames of delay.
    pub(super) fn enable_pitch(&mut self, reported: usize) {
        for packet in self.free.iter_mut().flatten() {
            packet.pitch = Some(Box::new(None));
        }
        self.pitch = Some(Pitch {
            reported,
            batch: None,
            ready: false,
            at: None,
        });
    }

    /// Sends `batch` from the next quantum on.
    pub(super) fn set_pitch_batch(&mut self, batch: PitchBatch) {
        let Some(pitch) = &mut self.pitch else {
            return;
        };
        if pitch
            .batch
            .is_none_or(|current| current.revision != batch.revision)
        {
            pitch.ready = false;
            pitch.at = None;
        }
        pitch.batch = Some(batch);
    }

    /// The first frame of the most recent `process` block whose output has the latest revision
    /// behind the plug-in's own delay. 0 if an earlier block already had it.
    pub(super) fn pitch_ready(&self) -> Option<usize> {
        self.pitch.as_ref()?.at
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn pump(&mut self) -> bool {
        let Some(worker) = &mut self.manual else {
            return false;
        };
        let mut work = false;
        while worker.pump() {
            work = true;
        }
        work
    }

    pub(super) fn frames_until_submit(&self) -> Option<usize> {
        (!self.fault.is_stopped()).then_some(self.quantum - self.position)
    }

    // Only the disk-side owner of a fresh graph may wait. Leave the responses
    // queued: begin_quantum still consumes each one at its normal two-block delay.
    pub(super) fn finish_prime(&mut self, deadline: Instant, wanted: &impl Fn() -> bool) -> bool {
        if self.position != 0 || self.sequence == 0 || self.fault.is_stopped() {
            return true;
        }
        #[cfg(any(test, feature = "test-support"))]
        self.pump();
        let expected = self.sequence.min(2) as usize;
        if self.response.slots() < expected
            && let Some(worker) = &self.thread
        {
            worker.thread().unpark();
        }
        while self.response.slots() < expected && !self.fault.is_stopped() {
            if !wanted() {
                return false;
            }
            if Instant::now() >= deadline {
                self.fault.fail(
                    EffectFailureKind::Timeout,
                    "Plug-in timed out preparing playback. Retry the device.".into(),
                );
                break;
            }
            thread::park_timeout(Duration::from_micros(100));
        }
        true
    }

    fn recycle(&mut self, packet: Packet) {
        // Four owned packets move between these slots and the two SPSC queues.
        // Removing one from any queue guarantees an empty entry in this array.
        if let Some(slot) = self.free.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(packet);
        } else {
            unreachable!("AU packet ownership exceeded pool capacity");
        }
    }

    pub fn reset(&mut self) {
        if let Some(packet) = self.writing.take() {
            self.recycle(packet);
        }
        if let Some(packet) = self.reading.take() {
            self.recycle(packet);
        }
        self.generation = self.generation.wrapping_add(1);
        self.position = 0;
        self.sequence = 0;
        self.missed = 0;
        if let Some(pitch) = &mut self.pitch {
            pitch.ready = false;
            pitch.at = None;
        }
    }

    fn begin_quantum(&mut self, clock: TransportClock) {
        let first = clock.sample;
        if let Some(packet) = self.reading.take() {
            self.recycle(packet);
        }
        if self.sequence == 0 {
            self.origin = first;
        }
        let due = self.sequence.checked_sub(2);
        while let Ok(packet) = self.response.peek() {
            if packet.generation == self.generation && due.is_none_or(|due| packet.sequence > due) {
                break;
            }
            let Ok(packet) = self.response.pop() else {
                break;
            };
            // Late and discarded replies count too: they show an overloaded host.
            if let Some(replies) = &mut self.replies {
                replies.record(packet.turnaround, &self.fault);
            }
            if packet.generation == self.generation
                && Some(packet.sequence) == due
                && packet.first == self.origin + packet.sequence * self.quantum as u64
                && packet.samples.len() == self.quantum
                && !self.fault.is_stopped()
            {
                self.reading = Some(packet);
                break;
            }
            self.recycle(packet);
        }
        if let Some(replies) = &mut self.replies {
            replies.advance(&self.fault);
        }
        if self.fault.is_stopped() {
            return;
        }
        if due.is_some() && self.reading.is_none() {
            self.fault.dropouts.fetch_add(1, Relaxed);
            self.missed += 1;
            if self.missed >= MISSES_BEFORE_DISABLE {
                self.fault.stop(DEADLINE);
                return;
            }
        } else {
            self.missed = 0;
        }
        self.writing = self.free.iter_mut().find_map(Option::take);
        if let Some(packet) = &mut self.writing {
            packet.sequence = self.sequence;
            packet.generation = self.generation;
            packet.first = first;
            packet.clock = Some(clock);
            packet.events.clear();
            if let (Some(pitch), Some(slot)) = (&self.pitch, &mut packet.pitch) {
                **slot = pitch.batch;
            }
        } else if self.fault.role == ChainRole::Instrument {
            // Dropping any request could lose an Off even when this chunk is empty.
            self.fault.instrument_overflow();
        }
    }

    fn finish_chunk(&mut self, len: usize) {
        self.position += len;
        if self.position == self.quantum {
            if let Some(mut packet) = self.writing.take() {
                packet.submitted = self.replies.is_some().then(Instant::now);
                if let Err(PushError::Full(packet)) = self.request.push(packet) {
                    self.recycle(packet);
                    if self.fault.role == ChainRole::Instrument {
                        self.fault.instrument_overflow();
                    }
                }
            }
            self.sequence += 1;
            self.position = 0;
        }
    }

    pub fn process(
        &mut self,
        clock: TransportClock,
        samples: &mut [[f32; 2]],
        side: Option<&[[f32; 2]]>,
        dry: &mut Delay,
        mut wet: Option<&mut [bool]>,
    ) {
        let silent = self.fault.role.silent_on_failure();
        if let Some(pitch) = &mut self.pitch {
            pitch.at = pitch.ready.then_some(0);
        }
        for (index, sample) in samples.iter_mut().enumerate() {
            if self.position == 0 {
                self.begin_quantum(clock.advance(index as u64));
            }
            if let (Some(pitch), Some(packet)) = (&mut self.pitch, &self.reading)
                && !pitch.ready
                && let Some(batch) = packet.pitch.as_deref().and_then(Option::as_ref)
                && pitch
                    .batch
                    .is_some_and(|latest| latest.revision == batch.revision)
                && packet.pitch_age + self.position as u64 >= pitch.reported as u64
            {
                pitch.ready = true;
                pitch.at = Some(index);
            }
            if let Some(packet) = &mut self.writing {
                packet.samples[self.position] = *sample;
                if let Some(slot) = packet.side.get_mut(self.position) {
                    *slot = side.map_or([0.; 2], |side| side[index]);
                }
            }
            let fallback = if silent { [0.; 2] } else { dry.tick(*sample) };
            if let Some(wet) = wet.as_deref_mut() {
                wet[index] |= self.reading.is_some();
            }
            *sample = self
                .reading
                .as_ref()
                .map_or(fallback, |packet| packet.samples[self.position]);
            self.finish_chunk(1);
        }
    }

    pub fn process_instrument(
        &mut self,
        clock: TransportClock,
        mut events: &[SourceEvent],
        samples: &mut [[f32; 2]],
    ) {
        let mut start = 0;
        while start < samples.len() && !self.fault.is_stopped() {
            if self.position == 0 {
                self.begin_quantum(clock.advance(start as u64));
            }
            let Some(packet) = &mut self.writing else {
                break;
            };
            let len = (self.quantum - self.position).min(samples.len() - start);
            let end = start + len;
            let count = events.partition_point(|event| (event.offset as usize) < end);
            let (chunk, rest) = events.split_at(count);
            events = rest;
            if chunk.len() > MAX_INSTRUMENT_EVENTS - packet.events.len() {
                self.fault.instrument_overflow();
                break;
            }
            packet.events.extend(chunk.iter().map(|event| SourceEvent {
                offset: (self.position + event.offset as usize - start) as u32,
                ..*event
            }));
            let out = &mut samples[start..end];
            if let Some(packet) = &self.reading {
                out.copy_from_slice(&packet.samples[self.position..self.position + len]);
            } else {
                out.fill([0.; 2]);
            }
            self.finish_chunk(len);
            start = end;
        }
        if self.fault.is_stopped() {
            // A fault later in the callback also invalidates any earlier output.
            samples.fill([0.; 2]);
        }
    }
}

impl Drop for LiveChain {
    fn drop(&mut self) {
        self.shutdown.store(true, Release);
        if let Some(editor) = &self.fault.editor {
            editor.stop();
        }
        self.cancel.cancel();
        // A manual worker has the same connection ownership as a threaded worker.
        drop(self.manual.take());
        for thread in [self.thread.take(), self.editor.take()]
            .into_iter()
            .flatten()
        {
            thread.thread().unpark();
            if thread.join().is_err() {
                self.fault
                    .fail(EffectFailureKind::Crash, "Plug-in worker panicked.".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instrument::{EventKind, EventLayer};

    const QUANTUM: usize = 4;

    fn instrument() -> (DeviceId, LiveChain, Consumer<Packet>, Producer<Packet>) {
        let device = DeviceId::Plugin("00000000-0000-4000-8000-000000000001".parse().unwrap());
        let fault = Arc::new(Fault::new(
            "Test Instrument".into(),
            Arc::from([device]),
            ChainRole::Instrument,
            None,
        ));
        let (chain, input, output) = LiveChain::packets(QUANTUM, false, fault, Default::default());
        (device, chain, input, output)
    }

    fn clock(sample: u64) -> TransportClock {
        TransportClock {
            sample,
            timeline: 2 + sample % 8,
            rate_hz: 48_000,
            moving: true,
            recording: false,
            cycle: Some([2, 10]),
        }
    }

    fn release(offset: u32) -> SourceEvent {
        SourceEvent {
            offset,
            source: EventLayer::Score,
            event: EventKind::Release,
        }
    }

    #[test]
    fn a_slow_live_host_is_near_its_deadline_before_it_misses_a_block() {
        let device = DeviceId::Plugin("00000000-0000-4000-8000-000000000001".parse().unwrap());
        let fault = Arc::new(Fault::new(
            "Loaded effect".into(),
            Arc::from([device]),
            ChainRole::LiveVocal,
            None,
        ));
        let (mut chain, mut input, mut output) =
            LiveChain::packets(QUANTUM, false, fault, Default::default());
        // Blocks of 4 frames at 4 kHz give a host 2 ms, and a second is 1000 of them.
        chain.measure(4_000);
        let reading = |chain: &LiveChain| {
            let slot = chain.fault.slot(device).unwrap();
            (slot.turnaround.unwrap(), slot.dropouts)
        };
        let budget = Duration::from_millis(2);
        let mut block = 0;
        let mut run = |chain: &mut LiveChain| {
            let mut samples = [[0.; 2]; QUANTUM];
            let clock = clock(block * QUANTUM as u64);
            chain.process(clock, &mut samples, None, &mut Delay::default(), None);
            block += 1;
            let packet = input.pop().unwrap();
            assert!(packet.submitted.is_some());
            packet
        };
        // The host answers a block in artificial time.
        let mut answer = |mut packet: Packet, micros| {
            packet.turnaround = Duration::from_micros(micros);
            assert!(output.push(packet).is_ok());
        };

        answer(run(&mut chain), 400);
        assert_eq!(
            reading(&chain).0,
            HostTurnaround {
                recent: None,
                peak: None,
                budget,
            }
        );
        answer(run(&mut chain), 400);
        answer(run(&mut chain), 1_600);
        assert!(!reading(&chain).0.near_deadline());
        answer(run(&mut chain), 400);
        answer(run(&mut chain), 400);
        let (slow, dropouts) = reading(&chain);
        assert_eq!(slow.recent, Some(Duration::from_micros(1_600)));
        assert!(slow.near_deadline());
        assert_eq!(dropouts, 0);

        // The slow reply leaves the recent reading within two seconds, but stays the peak.
        for _ in 0..2_000 {
            answer(run(&mut chain), 400);
        }
        let (settled, _) = reading(&chain);
        assert_eq!(settled.recent, Some(Duration::from_micros(400)));
        assert_eq!(settled.peak, Some(Duration::from_micros(1_600)));
        assert!(!settled.near_deadline());

        // A reply too late to be played is still measured.
        let late = [run(&mut chain), run(&mut chain), run(&mut chain)];
        assert_eq!(reading(&chain).1, 1);
        for (packet, micros) in late.into_iter().zip([3_000, 400, 400]) {
            answer(packet, micros);
        }
        run(&mut chain);
        let (overloaded, dropouts) = reading(&chain);
        assert_eq!(overloaded.recent, Some(Duration::from_micros(3_000)));
        assert_eq!(dropouts, 1);
    }

    #[test]
    fn only_a_live_vocal_chain_measures_its_host() {
        let (device, mut chain, mut input, _output) = instrument();
        chain.process_instrument(clock(0), &[], &mut [[0.; 2]; QUANTUM]);
        assert!(input.pop().unwrap().submitted.is_none());
        assert_eq!(chain.fault.slot(device).unwrap().turnaround, None);
    }

    #[test]
    fn mapped_pitch_is_ready_where_the_reported_delay_of_the_latest_values_ends() {
        let device = DeviceId::Plugin("00000000-0000-4000-8000-000000000001".parse().unwrap());
        let fault = Arc::new(Fault::new(
            "Pitch effect".into(),
            Arc::from([device]),
            ChainRole::LiveVocal,
            None,
        ));
        let (mut chain, mut input, mut output) =
            LiveChain::packets(QUANTUM, false, fault, Default::default());
        chain.enable_pitch(QUANTUM + 2);
        let batch = |revision| PitchBatch {
            revision,
            ..PitchBatch::default()
        };
        chain.set_pitch_batch(batch(1));
        let mut host = PitchSent::default();
        let mut sample = 0;
        // Runs one callback and lets the host answer it. Returns where the values became
        // audible and which revisions the host was told.
        let mut run = |chain: &mut LiveChain, frames: usize| {
            let mut samples = [[0.; 2]; 3 * QUANTUM];
            chain.process(
                clock(sample),
                &mut samples[..frames],
                None,
                &mut Delay::default(),
                None,
            );
            sample += frames as u64;
            let mut told = Vec::new();
            while let Ok(mut packet) = input.pop() {
                told.extend(host.stamp(&mut packet).map(|batch| batch.revision));
                assert!(output.push(packet).is_ok());
            }
            (chain.pitch_ready(), told)
        };

        assert_eq!(run(&mut chain, QUANTUM), (None, vec![1]));
        assert_eq!(run(&mut chain, QUANTUM), (None, vec![]));
        // Its first reply is read in the third quantum, the delay ends 2 frames into the fourth.
        assert_eq!(run(&mut chain, QUANTUM), (None, vec![]));
        assert_eq!(run(&mut chain, 3 * QUANTUM).0, Some(2));
        assert_eq!(run(&mut chain, 1).0, Some(0));

        // A change inside a quantum goes with the next one.
        chain.set_pitch_batch(batch(2));
        assert_eq!(chain.pitch_ready(), None);
        assert_eq!(run(&mut chain, 3), (None, vec![]));
        assert_eq!(run(&mut chain, QUANTUM), (None, vec![2]));
        assert_eq!(run(&mut chain, QUANTUM), (None, vec![]));
        assert_eq!(run(&mut chain, QUANTUM), (None, vec![]));
        assert_eq!(run(&mut chain, QUANTUM).0, Some(2));
    }

    #[test]
    fn au_instrument_prime_keeps_two_responses_across_more_than_four_quanta() {
        let (_, mut chain, mut input, mut output) = instrument();
        let deadline = Instant::now() + Duration::from_secs(2);
        thread::scope(|scope| {
            let (send, receive) = std::sync::mpsc::channel();
            scope.spawn(move || {
                while receive.recv().is_ok() {
                    let mut packet = input.pop().unwrap();
                    packet.samples.fill([(packet.sequence + 1) as f32; 2]);
                    assert!(output.push(packet).is_ok());
                }
            });
            for seq in 0..8 {
                let first = seq * QUANTUM as u64;
                let mut samples = [[0.; 2]; QUANTUM];
                chain.process_instrument(clock(first), &[], &mut samples[..1]);
                assert_eq!(chain.frames_until_submit(), Some(QUANTUM - 1));
                assert!(chain.finish_prime(deadline, &|| false));
                chain.process_instrument(clock(first + 1), &[], &mut samples[1..]);
                // The reply arrives only after the disk side detects an outstanding request.
                let notified = std::cell::Cell::new(false);
                assert!(chain.finish_prime(deadline, &|| {
                    if !notified.replace(true) {
                        send.send(()).unwrap();
                    }
                    true
                }));
                assert!(notified.get());
                assert_eq!(samples, [[seq.saturating_sub(1) as f32; 2]; QUANTUM]);
                assert_eq!(chain.fault.status().dropouts, 0);
                assert!(!chain.fault.is_stopped());
            }
            drop(send);
        });
        let mut first_live = [[0.; 2]; QUANTUM];
        chain.process_instrument(clock(8 * QUANTUM as u64), &[], &mut first_live);
        assert_eq!(first_live, [[7.; 2]; QUANTUM]);
    }

    #[test]
    fn au_instrument_prime_cancellation_and_timeout_are_not_midi_overflow() {
        let (device, mut chain, _input, _output) = instrument();
        chain.process_instrument(clock(0), &[], &mut [[0.; 2]; QUANTUM]);
        assert!(!chain.finish_prime(Instant::now(), &|| false));
        assert!(!chain.fault.is_stopped());
        assert!(chain.finish_prime(Instant::now(), &|| true));
        let slot = chain.fault.slot(device).unwrap();
        assert_eq!(slot.failure, Some(EffectFailureKind::Timeout));
        assert_eq!(slot.state, EffectSlotState::Failed);
        assert_eq!(slot.dropouts, 0);
    }

    #[test]
    fn au_instrument_render_packets_split_events_at_quantum_boundaries() {
        let (_, mut chain, mut input, mut output) = instrument();
        let mut initial = [[-1.; 2]; 3];
        chain.process_instrument(clock(0), &[release(2)], &mut initial);
        assert_eq!(initial, [[0.; 2]; 3]);

        let mut crossing = [[-1.; 2]; 6];
        chain.process_instrument(
            clock(3),
            &[release(0), release(1), release(4), release(5)],
            &mut crossing,
        );
        assert_eq!(crossing, [[0.; 2]; 6]);

        let mut first = input.pop().unwrap();
        let second = input.pop().unwrap();
        let offsets = |packet: &Packet| {
            packet
                .events
                .iter()
                .map(|event| event.offset)
                .collect::<Vec<_>>()
        };
        assert_eq!(offsets(&first), [2, 3]);
        assert_eq!(offsets(&second), [0, 3]);
        assert_eq!(first.first, 0);
        assert_eq!(second.first, 4);

        // Sequence 0 was already due when the callback entered its third quantum.
        first.samples.fill([9.; 2]);
        assert!(output.push(first).is_ok());
        let mut remainder = [[-1.; 2]; 3];
        chain.process_instrument(clock(9), &[], &mut remainder);
        assert_eq!(remainder, [[0.; 2]; 3]);

        let third = input.pop().unwrap();
        assert_eq!(third.first, 8);
        assert_eq!(third.clock.unwrap().timeline, 2);
        assert_eq!(offsets(&third), [0]);
        let mut second = second;
        second
            .samples
            .copy_from_slice(&[[1., 2.], [3., 4.], [5., 6.], [7., 8.]]);
        assert!(output.push(second).is_ok());
        let mut rendered = [[-1.; 2]; QUANTUM];
        chain.process_instrument(clock(12), &[], &mut rendered);
        assert_eq!(rendered, [[1., 2.], [3., 4.], [5., 6.], [7., 8.]]);
        assert_eq!(chain.fault.status().dropouts, 1);
    }

    #[test]
    fn au_instrument_render_packets_discard_prior_generation_on_reset() {
        let (_, mut chain, mut input, mut output) = instrument();
        let mut block = [[0.; 2]; QUANTUM];
        chain.process_instrument(clock(0), &[release(0)], &mut block);
        let mut stale = input.pop().unwrap();
        stale.samples.fill([5.; 2]);

        chain.reset();
        chain.process_instrument(clock(40), &[], &mut block);
        let mut fresh = input.pop().unwrap();
        assert_ne!(fresh.generation, stale.generation);
        assert_eq!(fresh.first, 40);
        assert!(fresh.events.is_empty());
        fresh.samples.fill([7.; 2]);
        assert!(output.push(stale).is_ok());
        assert!(output.push(fresh).is_ok());

        chain.process_instrument(clock(44), &[], &mut block);
        assert_eq!(block, [[0.; 2]; QUANTUM]);
        chain.process_instrument(clock(48), &[], &mut block);
        assert_eq!(block, [[7.; 2]; QUANTUM]);
    }

    #[test]
    fn au_instrument_render_overflow_invalidates_earlier_output_in_callback() {
        let (device, mut chain, mut input, mut output) = instrument();
        let mut initial = [[0.; 2]; 2 * QUANTUM];
        chain.process_instrument(clock(0), &[], &mut initial);
        let mut first = input.pop().unwrap();
        first.samples.fill([1.; 2]);
        assert!(output.push(first).is_ok());

        let accepted = vec![release(0); MAX_INSTRUMENT_EVENTS];
        let mut prefix = [[0.; 2]; 3];
        chain.process_instrument(clock(8), &accepted, &mut prefix);
        assert_eq!(prefix, [[1.; 2]; 3]);

        let events = vec![release(1); MAX_INSTRUMENT_EVENTS + 1];
        let mut crossing = [[-1.; 2]; 2];
        chain.process_instrument(clock(11), &events, &mut crossing);
        assert_eq!(crossing, [[0.; 2]; 2]);

        let status = chain.fault.slot(device).unwrap();
        assert_eq!(status.state, EffectSlotState::Failed);
        assert_eq!(status.failure, Some(EffectFailureKind::InstrumentOverflow));
        assert_eq!(status.reason.as_deref(), Some(INSTRUMENT_OVERFLOW));
        chain.reset();
        crossing.fill([-1.; 2]);
        chain.process_instrument(clock(20), &[], &mut crossing);
        assert_eq!(crossing, [[0.; 2]; 2]);
    }

    #[test]
    fn au_instrument_render_request_saturation_reports_overflow() {
        let (device, mut chain, _input, _output) = instrument();
        let mut blocks = [[-1.; 2]; SLOTS * QUANTUM];
        chain.process_instrument(clock(0), &[], &mut blocks);
        assert_eq!(blocks, [[0.; 2]; SLOTS * QUANTUM]);
        assert!(!chain.fault.is_stopped());

        let mut next = [[-1.; 2]; 1];
        chain.process_instrument(clock((SLOTS * QUANTUM) as u64), &[release(0)], &mut next);
        assert_eq!(next, [[0.; 2]; 1]);
        assert_eq!(
            chain.fault.slot(device).unwrap().failure,
            Some(EffectFailureKind::InstrumentOverflow)
        );
    }
}
