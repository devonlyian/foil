use std::{
    sync::{
        Arc, Mutex,
        atomic::{
            AtomicBool, AtomicU64,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
    thread,
    time::Duration,
};

use rtrb::{Consumer, Producer, PushError, RingBuffer};

use crate::au::ChainWorker;

use foil_project::session::DeviceId;

use super::{
    Delay, EditorControl, EffectFailureKind, EffectSlotState, EffectSlotStatus, TransportClock,
    editor::EditorWorker,
};

const SLOTS: usize = 4;
const MISSES_BEFORE_DISABLE: u8 = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainStatus {
    pub units: Arc<str>,
    pub dropouts: u64,
    pub error: Option<Arc<str>>,
}

pub(crate) struct Fault {
    name: Arc<str>,
    dropouts: AtomicU64,
    stopped: AtomicBool,
    error: Mutex<Option<(EffectFailureKind, Arc<str>)>>,
    devices: Arc<[DeviceId]>,
    bus: bool,
    pub editor: Option<Arc<EditorControl>>,
    pub primary: bool,
}

impl Fault {
    pub fn new(name: Arc<str>, devices: Arc<[DeviceId]>, bus: bool, editor: Option<bool>) -> Self {
        Self {
            name,
            dropouts: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
            error: Mutex::default(),
            editor: editor.map(|_| Arc::new(EditorControl::new(Arc::clone(&devices)))),
            primary: editor == Some(true),
            devices,
            bus,
        }
    }

    pub fn fail(&self, kind: EffectFailureKind, error: String) {
        *self.error.lock().unwrap_or_else(|error| error.into_inner()) = Some((kind, error.into()));
        self.stopped.store(true, Release);
        if let Some(editor) = &self.editor {
            editor.stop();
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Acquire)
    }

    fn failure(&self) -> Option<(EffectFailureKind, Arc<str>)> {
        self.error.lock().unwrap_or_else(|error| error.into_inner()).clone().or_else(|| {
            self.is_stopped().then(|| (EffectFailureKind::Deadline, Arc::from("Audio Unit missed consecutive render deadlines. Retry the effects chain.")))
        })
    }

    pub fn slot(&self, device: DeviceId) -> Option<EffectSlotStatus> {
        if !self.devices.contains(&device) {
            return None;
        }
        let failure = self.failure();
        let state = if failure.is_some() {
            if self.bus {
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
        })
    }

    pub fn status(&self) -> ChainStatus {
        ChainStatus {
            units: Arc::clone(&self.name),
            dropouts: self.dropouts.load(Relaxed),
            error: self.failure().map(|(_, error)| error),
        }
    }
}

struct Packet {
    samples: Box<[[f32; 2]]>,
    generation: u64,
    sequence: u64,
    first: u64,
    clock: Option<TransportClock>,
}

struct Worker {
    host: ChainWorker,
    input: Consumer<Packet>,
    output: Producer<Packet>,
    scratch: Box<[[f32; 2]]>,
    generation: Option<u64>,
    clock: Option<TransportClock>,
    status: Arc<Fault>,
}

impl Worker {
    fn pump(&mut self) -> bool {
        if self.status.stopped.load(Acquire) {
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
                self.clock = None;
            }
            self.generation = Some(packet.generation);
            if let Some(clock) = packet.clock {
                if let Some(transport) = clock.update(self.clock) {
                    self.host.set_transport(Some(transport))?;
                }
                self.clock = Some(clock);
            }
            self.host.process(
                packet.generation,
                packet.sequence,
                packet.first,
                packet.samples.as_flattened(),
                self.scratch.as_flattened_mut(),
            )
        })();
        if let Err(error) = rendered {
            self.status.fail((&error).into(), error.to_string());
            return false;
        }
        packet.samples.copy_from_slice(&self.scratch);
        if self.output.push(packet).is_err() {
            self.status.fail(
                EffectFailureKind::Render,
                "Audio Unit response queue lost a reusable block.".into(),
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
    fault: Arc<Fault>,
    shutdown: Arc<AtomicBool>,
    cancel: crate::au::Cancellation,
    thread: Option<thread::JoinHandle<()>>,
    editor: Option<thread::JoinHandle<()>>,
    manual: Option<Worker>,
}

impl LiveChain {
    pub fn new(
        mut host: ChainWorker,
        quantum: usize,
        fault: Arc<Fault>,
        cancel: crate::au::Cancellation,
        manual: bool,
    ) -> Result<Self, String> {
        let (request, input) = RingBuffer::<Packet>::new(SLOTS);
        let (output, response) = RingBuffer::new(SLOTS);
        let free = std::array::from_fn(|_| {
            Some(Packet {
                samples: vec![[0.; 2]; quantum].into_boxed_slice(),
                generation: 0,
                sequence: 0,
                first: 0,
                clock: None,
            })
        });
        let shutdown = Arc::new(AtomicBool::new(false));
        // Even manual PCM pumping must never wait for plug-in UI or document state.
        let editor = if let Some(control) = &fault.editor {
            let connection = host
                .take_editor()
                .ok_or("Missing Audio Unit editor connection.")?;
            let mut editor = EditorWorker::new(Arc::clone(control), connection, host.units());
            let stop = Arc::clone(&shutdown);
            let status = Arc::clone(&fault);
            let control = Arc::clone(control);
            Some(
                thread::Builder::new()
                    .name("foil-au-editor".into())
                    .spawn(move || {
                        while !stop.load(Acquire) && !status.is_stopped() {
                            if !editor.pump() {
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
            scratch: vec![[0.; 2]; quantum].into_boxed_slice(),
            generation: None,
            clock: None,
            status: Arc::clone(&fault),
        };
        let (thread, manual) = if manual {
            (None, Some(worker))
        } else {
            let stop = Arc::clone(&shutdown);
            let thread = thread::Builder::new()
                .name("foil-au-chain".into())
                .spawn(move || {
                    while !stop.load(Acquire) && !worker.status.stopped.load(Acquire) {
                        if !worker.pump() {
                            thread::park_timeout(Duration::from_micros(100));
                        }
                    }
                });
            match thread {
                Ok(thread) => (Some(thread), None),
                Err(error) => {
                    shutdown.store(true, Release);
                    cancel.cancel();
                    if let Some(editor) = editor {
                        editor.thread().unpark();
                        if editor.join().is_err() {
                            return Err(format!(
                                "Could not start Audio Unit render worker: {error}; editor worker panicked."
                            ));
                        }
                    }
                    return Err(error.to_string());
                }
            }
        };
        Ok(Self {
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
            fault,
            shutdown,
            cancel,
            thread,
            editor,
            manual,
        })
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
            if packet.generation == self.generation
                && Some(packet.sequence) == due
                && packet.first == self.origin + packet.sequence * self.quantum as u64
                && packet.samples.len() == self.quantum
                && !self.fault.stopped.load(Acquire)
            {
                self.reading = Some(packet);
                break;
            }
            self.recycle(packet);
        }
        if self.fault.stopped.load(Acquire) {
            return;
        }
        if due.is_some() && self.reading.is_none() {
            self.fault.dropouts.fetch_add(1, Relaxed);
            self.missed += 1;
            if self.missed >= MISSES_BEFORE_DISABLE {
                self.fault.stopped.store(true, Release);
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
        }
    }

    pub fn process(
        &mut self,
        clock: TransportClock,
        samples: &mut [[f32; 2]],
        dry: &mut Delay,
        bus: bool,
        mut wet: Option<&mut [bool]>,
    ) {
        for (index, sample) in samples.iter_mut().enumerate() {
            if self.position == 0 {
                self.begin_quantum(clock.advance(index as u64));
            }
            if let Some(packet) = &mut self.writing {
                packet.samples[self.position] = *sample;
            }
            let fallback = if bus { [0.; 2] } else { dry.tick(*sample) };
            if let Some(wet) = wet.as_deref_mut() {
                wet[index] = self.reading.is_some();
            }
            *sample = self
                .reading
                .as_ref()
                .map_or(fallback, |packet| packet.samples[self.position]);
            self.position += 1;
            if self.position == self.quantum {
                if let Some(packet) = self.writing.take()
                    && let Err(PushError::Full(packet)) = self.request.push(packet)
                {
                    self.recycle(packet);
                }
                self.sequence += 1;
                self.position = 0;
            }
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
                self.fault.fail(
                    EffectFailureKind::Crash,
                    "Audio Unit worker panicked.".into(),
                );
            }
        }
    }
}
