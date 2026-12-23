//! One loaded plug-in: the half that stays on the main thread, and the half that renders.

use std::{
    collections::{BTreeMap, HashMap},
    ops::RangeInclusive,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{
            AtomicBool, AtomicI32, AtomicU32, AtomicU64,
            Ordering::{AcqRel, Acquire, Relaxed, Release},
        },
        mpsc::{Receiver, Sender, channel},
    },
    thread::ThreadId,
    time::Instant,
};

use super::{
    super::{
        Block, ChainConfig, InstrumentEvent, ParameterEvent, ParameterInfo, Transport, UnitInfo,
        library::FileUnit, protocol::MAX_PARAMETER_EVENTS,
    },
    Failure, Format, Input, MainThread, Render,
    window::{Capture, Editor, Edits, Panel},
};

/// Values set by hand that one block can take.
pub(in crate::plugin) const MAX_VALUES: usize = 256;

/// A parameter that the blocks move. Its own value waits in [`Unit::own`].
pub(in crate::plugin) struct Driven {
    address: u64,
    range: RangeInclusive<f64>,
}

impl Driven {
    fn find(driven: &[Self], address: u64) -> Option<&Self> {
        let index = driven.binary_search_by_key(&address, |parameter| parameter.address);
        Some(&driven[index.ok()?])
    }

    pub fn contains(driven: &[Self], address: u64) -> bool {
        Self::find(driven, address).is_some()
    }
}

/// A parameter value for the renderer, at a sample offset within the block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::plugin) struct Change {
    pub offset: u32,
    pub address: u64,
    pub value: f64,
}

impl Change {
    /// The most that one block or flush can bring.
    pub const MAX: usize = MAX_PARAMETER_EVENTS + MAX_VALUES;
}

/// What a plug-in reports from whichever thread it happens to be on.
pub(in crate::plugin) struct Signals {
    pub audio_thread: Arc<OnceLock<ThreadId>>,
    pub main_thread: ThreadId,
    pub callback: AtomicBool,
    pub restart: AtomicBool,
    restarting: AtomicBool,
    pub flush: AtomicBool,
    pub tail_changed: AtomicBool,
    pub tail_frames: AtomicU32,
    /// The chain compensates for another latency than the plug-in now has.
    pub(super) delay_changed: AtomicBool,
    /// A change under way will tell the app its new latency.
    reporting: AtomicBool,
    applied: AtomicU64,
    pub changes: AtomicU64,
    pub gestures: AtomicI32,
    /// Values set in the window that the host has to pass to the renderer, and how many of them
    /// arrived there. Until then the settings do not include them.
    edits_made: AtomicU64,
    edits_taken: AtomicU64,
    /// In address order. Replaced as a whole, so one block sees one set.
    driven: Mutex<Arc<[Driven]>>,
    panel: Mutex<Panel>,
    pub(super) edits: Arc<Edits>,
}

impl Signals {
    fn new(audio_thread: Arc<OnceLock<ThreadId>>, edits: Arc<Edits>) -> Self {
        Self {
            audio_thread,
            main_thread: std::thread::current().id(),
            callback: AtomicBool::new(false),
            restart: AtomicBool::new(false),
            restarting: AtomicBool::new(false),
            flush: AtomicBool::new(false),
            tail_changed: AtomicBool::new(false),
            tail_frames: AtomicU32::new(0),
            delay_changed: AtomicBool::new(false),
            reporting: AtomicBool::new(false),
            applied: AtomicU64::new(0),
            changes: AtomicU64::new(0),
            gestures: AtomicI32::new(0),
            edits_made: AtomicU64::new(0),
            edits_taken: AtomicU64::new(0),
            driven: Mutex::new(Arc::from([])),
            panel: Mutex::default(),
            edits,
        }
    }

    pub(super) fn panel(&self) -> MutexGuard<'_, Panel> {
        self.panel.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn driven(&self) -> MutexGuard<'_, Arc<[Driven]>> {
        self.driven.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_driven(&self, address: u64) -> bool {
        Driven::contains(&self.driven(), address)
    }

    /// Asks the audio thread to take a value that waits for it.
    pub fn edit_made(&self) {
        self.edits_made.fetch_add(1, Release);
        self.flush.store(true, Release);
    }

    pub fn edits_made(&self) -> u64 {
        self.edits_made.load(Acquire)
    }

    pub fn edits_taken(&self, count: u64) {
        self.edits_taken.store(count, Release);
    }

    pub(super) fn is_settled(&self) -> bool {
        self.edits_taken.load(Acquire) >= self.edits_made()
    }

    pub(super) fn value_applied(&self, ticket: u64) -> bool {
        self.applied.load(Acquire) >= ticket
    }

    pub(super) fn restarting(&self) -> bool {
        self.restart.load(Acquire) || self.restarting.load(Acquire)
    }

    /// Whether the app will hear about a latency change by other means than a failed block.
    pub(super) fn report_delay(&self, reporting: bool) {
        self.reporting.store(reporting, Release);
    }
}

pub(in crate::plugin) struct Unit<F: Format> {
    pub plugin: F,
    pub(super) index: usize,
    pub(super) signals: Arc<Signals>,
    pub(super) editor: Option<Editor<F::View>>,
    pub(super) capture: Option<Capture>,
    /// When the window has to close, at the latest.
    pub(super) closing: Option<Instant>,
    /// The settings a new instance starts with, which empty saved settings mean.
    factory: Vec<u8>,
    config: ChainConfig,
    pub(super) latency_frames: u32,
    /// What the driven parameters are without the values from the blocks.
    pub(super) own: BTreeMap<u64, f64>,
    missing: Vec<u64>,
    values: Sender<Option<(u64, f64)>>,
    sent: u64,
}

impl<F: Format> Unit<F> {
    /// Creates, restores and activates a plug-in. The renderer belongs on the audio thread.
    pub(super) fn new(
        spec: &FileUnit,
        state: &[u8],
        config: ChainConfig,
        index: usize,
        main: &MainThread<F>,
        audio_thread: Arc<OnceLock<ThreadId>>,
        edits: Arc<Edits>,
    ) -> Result<(Self, Renderer<F>), Failure> {
        let signals = Arc::new(Signals::new(audio_thread, edits));
        let plugin = F::load(spec, config, index, &signals, main)?;
        let (values, queued) = channel();
        let mut unit = Self {
            plugin,
            index,
            signals: Arc::clone(&signals),
            editor: None,
            capture: None,
            closing: None,
            factory: Vec::new(),
            config,
            latency_frames: 0,
            own: BTreeMap::new(),
            missing: Vec::new(),
            values,
            sent: 0,
        };
        unit.factory = unit.save()?;
        if !state.is_empty() {
            unit.load_state(state)?;
        }
        if !spec.settings.own.is_empty() {
            unit.plugin.set_inactive(&spec.settings.own);
        }
        let stopped = unit.activate()?;
        unit.missing = unit.drive(&spec.driven)?.0;
        let renderer = Renderer {
            index,
            signals,
            render: unit.plugin.renderer(stopped),
            values: queued,
            changes: Vec::with_capacity(Change::MAX),
        };
        Ok((unit, renderer))
    }

    fn failure(&self, detail: impl Into<String>) -> Failure {
        Failure::unit(self.index, detail)
    }

    fn activate(&mut self) -> Result<F::Stopped, Failure> {
        let stopped = self.plugin.activate().map_err(|e| self.failure(e))?;
        self.latency_frames = self.plugin.latency_frames();
        Ok(stopped)
    }

    /// Runs the deactivation a plug-in asked for. The caller stopped its processor.
    pub(super) fn restart(&mut self, stopped: F::Stopped) -> Result<F::Stopped, Failure> {
        self.plugin.deactivate(stopped);
        self.plugin.check_layout().map_err(|e| self.failure(e))?;
        let previous = self.latency_frames;
        let stopped = self.activate()?;
        if self.latency_frames != previous && !self.signals.reporting.load(Acquire) {
            if self.capture.is_some() {
                // Usually a change in the window caused this, and its edit carries the new latency.
                self.signals.changes.fetch_add(1, Relaxed);
            } else {
                self.signals.delay_changed.store(true, Release);
            }
        }
        Ok(stopped)
    }

    pub(super) fn timing(&self) -> UnitInfo {
        let rate = f64::from(self.config.rate_hz);
        UnitInfo {
            latency_seconds: f64::from(self.latency_frames) / rate,
            tail_seconds: f64::from(self.signals.tail_frames.load(Acquire)) / rate,
            version: Some(self.plugin.version().to_owned()),
            missing: self.missing.clone(),
            sidechain: self.plugin.has_sidechain(),
        }
    }

    pub(super) fn save(&mut self) -> Result<Vec<u8>, Failure> {
        self.plugin
            .save()
            .ok_or_else(|| self.failure("couldn’t save its settings"))
    }

    fn load_state(&mut self, bytes: &[u8]) -> Result<(), Failure> {
        self.plugin
            .restore(bytes)
            .ok_or_else(|| self.failure("couldn’t restore its saved settings"))
    }

    pub(super) fn is_driven(&self) -> bool {
        !self.own.is_empty()
    }

    /// Chooses which parameters the blocks move. A new one keeps its present value aside; one that
    /// is no longer driven takes its own back. Returns the parameters that cannot be driven and
    /// the ticket for [`Signals::value_applied`].
    pub(super) fn drive(&mut self, addresses: &[u64]) -> Result<(Vec<u64>, u64), Failure> {
        let mut driven = Vec::with_capacity(addresses.len());
        let mut missing = Vec::new();
        let mut own = BTreeMap::new();
        if !addresses.is_empty() {
            let known: HashMap<_, _> = self
                .plugin
                .parameters()
                .into_iter()
                .filter(|parameter| parameter.automatable)
                .map(|parameter| (parameter.address, parameter))
                .collect();
            for &address in addresses {
                let found = known.get(&address).and_then(|parameter| {
                    let own = self.own.get(&address).copied().or(parameter.value)?;
                    Some((parameter.minimum..=parameter.maximum, own))
                });
                if let Some((range, value)) = found {
                    own.insert(address, value);
                    driven.push(Driven { address, range });
                } else {
                    missing.push(address);
                }
            }
        }
        driven.sort_unstable_by_key(|parameter| parameter.address);
        // A value sent after this reaches the plug-in after the last one from a block.
        *self.signals.driven() = driven.into();
        let released = std::mem::replace(&mut self.own, own);
        for (address, value) in released {
            if !self.own.contains_key(&address) {
                self.send(Some((address, value)))?;
            }
        }
        Ok((missing, self.sent))
    }

    /// Stops driving until [`Self::resume`]. The ticket passes once no block still does.
    pub(super) fn pause(&mut self) -> Result<u64, Failure> {
        *self.signals.driven() = Arc::from([]);
        self.send(None)?;
        Ok(self.sent)
    }

    /// Restores settings after [`Self::pause`]. The ticket passes once the plug-in had the chance
    /// to show them in its parameters, which some do only from the audio thread.
    pub(super) fn restore(&mut self, bytes: &[u8]) -> Result<u64, Failure> {
        if let Err(error) = self.restore_state(bytes) {
            let driven: Vec<_> = self.own.keys().copied().collect();
            self.drive(&driven)?;
            return Err(error);
        }
        self.send(None)?;
        Ok(self.sent)
    }

    /// Goes on driving after [`Self::restore`], with the values that were kept beside the settings.
    pub(super) fn resume(&mut self, own: &[(u64, f64)]) -> Result<u64, Failure> {
        let driven: Vec<_> = self.own.keys().copied().collect();
        self.own.clear();
        for &(address, value) in own {
            if driven.contains(&address) {
                self.own.insert(address, value);
            } else {
                self.send(Some((address, value)))?;
            }
        }
        self.drive(&driven).map(|(_, ticket)| ticket)
    }

    fn restore_state(&mut self, bytes: &[u8]) -> Result<(), Failure> {
        if !bytes.is_empty() {
            return self.load_state(bytes);
        }
        if self.factory.is_empty() {
            return Ok(());
        }
        let factory = std::mem::take(&mut self.factory);
        let result = self.load_state(&factory);
        self.factory = factory;
        result
    }

    pub(super) fn parameters(&mut self) -> Vec<ParameterInfo> {
        self.plugin.parameters()
    }

    /// Queues a parameter value for the audio thread; `value_applied` tells when it arrived.
    pub(super) fn set_value(&mut self, address: u64, value: f64) -> Result<u64, Failure> {
        let accepted = self.parameters().into_iter().any(|parameter| {
            parameter.address == address
                && parameter.writable
                && (parameter.minimum..=parameter.maximum).contains(&value)
                && (parameter.step.is_none() || value.fract() == 0.)
        });
        if !accepted {
            return Err(self.failure("can’t set this parameter to that value"));
        }
        self.send(Some((address, value)))?;
        Ok(self.sent)
    }

    fn send(&mut self, value: Option<(u64, f64)>) -> Result<(), Failure> {
        self.values
            .send(value)
            .map_err(|_| self.failure("is not running"))?;
        self.sent += 1;
        Ok(())
    }

    /// Deactivates and destroys the plug-in once its processor has stopped.
    pub(super) fn retire(mut self, stopped: Option<F::Stopped>) {
        self.destroy_editor();
        if let Some(stopped) = stopped {
            self.plugin.deactivate(stopped);
        }
    }
}

/// The audio-thread half. It exists before the first block and never allocates while rendering.
pub(super) struct Renderer<F: Format> {
    pub index: usize,
    pub signals: Arc<Signals>,
    render: F::Render,
    values: Receiver<Option<(u64, f64)>>,
    changes: Vec<Change>,
}

impl<F: Format> Renderer<F> {
    fn failure(&self, detail: impl Into<String>) -> Failure {
        Failure::unit(self.index, detail)
    }

    pub fn start(&mut self) -> Result<(), Failure> {
        self.render.start().map_err(|error| self.failure(error))
    }

    pub fn stop(&mut self) -> Option<F::Stopped> {
        self.render.stop()
    }

    pub fn resume(&mut self, stopped: F::Stopped) -> Result<(), Failure> {
        self.render.resume(stopped);
        self.start()
    }

    pub fn wants_restart(&self) -> bool {
        self.signals.restart.load(Acquire)
    }

    /// Hands the processor over for a restart. `restarted` ends it, whatever the result.
    pub fn begin_restart(&mut self) -> Option<F::Stopped> {
        self.signals.restarting.store(true, Release);
        self.signals.restart.store(false, Release);
        self.stop()
    }

    pub fn restarted(&self) {
        self.signals.restarting.store(false, Release);
    }

    pub fn reset(&mut self) {
        self.render.reset();
    }

    fn queue_values(&mut self) -> u64 {
        self.changes.clear();
        let mut count = 0;
        while self.changes.len() < MAX_VALUES
            && let Ok(value) = self.values.try_recv()
        {
            self.changes.extend(value.map(|(address, value)| Change {
                offset: 0,
                address,
                value,
            }));
            count += 1;
        }
        count
    }

    /// Delivers parameter changes while no audio is being rendered.
    pub fn flush(&mut self) {
        let values = self.queue_values();
        if !self.signals.flush.swap(false, AcqRel) && values == 0 {
            return;
        }
        let driven = Arc::clone(&self.signals.driven());
        self.render.flush(&self.changes, &driven);
        self.signals.applied.fetch_add(values, Release);
    }

    /// Renders one block in place. An instrument ignores and replaces `signal`.
    pub fn process(
        &mut self,
        block: Block,
        transport: Option<Transport>,
        parameters: &[ParameterEvent],
        notes: &[InstrumentEvent],
        side: Option<&[Vec<f32>; 2]>,
        signal: &mut [Vec<f32>; 2],
    ) -> Result<(), Failure> {
        if self.signals.delay_changed.load(Acquire) {
            return Err(self.failure("changed its delay. Retry the device."));
        }
        self.signals.flush.store(false, Release);
        // Read after the queue: a value sent when driving ended must follow the last driven one.
        let values = self.queue_values();
        let driven = Arc::clone(&self.signals.driven());
        let index = self.index;
        let own = parameters.iter().filter(|event| event.unit == index);
        self.changes.extend(own.filter_map(|event| {
            let range = &Driven::find(&driven, event.address)?.range;
            Some(Change {
                offset: event.offset,
                address: event.address,
                value: event.value.clamp(*range.start(), *range.end()),
            })
        }));
        let input = Input {
            block,
            transport,
            changes: &self.changes,
            driven: &driven,
            notes,
            side,
        };
        let rendered = self.render.process(input, signal);
        self.signals.applied.fetch_add(values, Release);
        rendered.map_err(|error| self.failure(error))?;
        let finite = signal.iter().all(|samples| {
            samples[..block.frames as usize]
                .iter()
                .all(|sample| sample.is_finite())
        });
        if !finite {
            return Err(self.failure("returned invalid audio"));
        }
        Ok(())
    }
}
