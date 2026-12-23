//! One loaded CLAP plug-in: the half that stays on the main thread, and the half that renders.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    ffi::CString,
    io::{self, Write},
    ops::RangeInclusive,
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{
            AtomicBool, AtomicI32, AtomicU32, AtomicU64,
            Ordering::{AcqRel, Acquire, Relaxed, Release},
        },
        mpsc::{Receiver, Sender, channel},
    },
    thread::ThreadId,
    time::{Duration, Instant},
};

use clack_extensions::{
    audio_ports::{
        AudioPortInfoBuffer, AudioPortRescanFlags, HostAudioPorts, HostAudioPortsImpl,
        PluginAudioPorts,
    },
    gui::{GuiSize, HostGui, HostGuiImpl, PluginGui},
    latency::{HostLatency, HostLatencyImpl, PluginLatency},
    log::{HostLog, HostLogImpl, LogSeverity},
    note_ports::{
        HostNotePorts, HostNotePortsImpl, NoteDialect, NoteDialects, NotePortInfoBuffer,
        NotePortRescanFlags, PluginNotePorts,
    },
    params::{
        HostParams, HostParamsImplMainThread, HostParamsImplShared, ParamClearFlags,
        ParamInfoBuffer, ParamInfoFlags, ParamRescanFlags, PluginParams,
    },
    render::{PluginRender, RenderMode},
    state::{HostState, HostStateImpl, PluginState},
    tail::{HostTail, HostTailImpl, PluginTail, TailLength},
    thread_check::{HostThreadCheck, HostThreadCheckImpl},
    timer::{HostTimer, HostTimerImpl, PluginTimer, TimerId},
};
use clack_host::{
    events::Match,
    events::{
        UnknownEvent,
        event_types::{
            MidiEvent, NoteOffEvent, NoteOnEvent, ParamValueEvent, TransportEvent, TransportFlags,
        },
        io::{InputEventBuffer, OutputEventBuffer, TryPushError},
        spaces::CoreEventSpace,
    },
    prelude::*,
    utils::{BeatTime, SecondsTime},
};
use foil_project::session::routing::MAX_PLUGIN_STATE_BYTES;
use foil_registry::plugins::PluginRecord;

use super::{
    super::{
        Block, ChainConfig, InstrumentEvent, ParameterEvent, ParameterInfo, Transport, UnitInfo,
        library::FileUnit,
        protocol::{MAX_MIDI_EVENTS, MAX_PARAMETER_EVENTS},
    },
    host::{Failure, MainThread},
    window::{Capture, Editor, Edits, Panel},
};

const MAX_CHANNELS: u32 = 64;
const MAX_DESCRIPTORS: usize = 1024;
const MIN_TIMER: Duration = Duration::from_millis(10);
/// Values set by hand that one block can take.
const MAX_VALUES: usize = 256;

/// A parameter that the blocks move. Its own value waits in [`Unit::own`].
struct Driven {
    address: u64,
    id: ClapId,
    range: RangeInclusive<f64>,
}

/// What a plug-in reports from whichever thread it happens to be on.
pub(super) struct Signals {
    audio_thread: Arc<OnceLock<ThreadId>>,
    main_thread: ThreadId,
    callback: AtomicBool,
    restart: AtomicBool,
    restarting: AtomicBool,
    flush: AtomicBool,
    tail_changed: AtomicBool,
    tail_frames: AtomicU32,
    /// The chain compensates for another latency than the plug-in now has.
    pub delay_changed: AtomicBool,
    /// A change under way will tell the app its new latency.
    reporting: AtomicBool,
    applied: AtomicU64,
    pub changes: AtomicU64,
    pub gestures: AtomicI32,
    /// In address order. Replaced as a whole, so one block sees one set.
    driven: Mutex<Arc<[Driven]>>,
    panel: Mutex<Panel>,
    pub edits: Arc<Edits>,
}

impl Signals {
    pub fn panel(&self) -> MutexGuard<'_, Panel> {
        self.panel.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn driven(&self) -> MutexGuard<'_, Arc<[Driven]>> {
        self.driven.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(super) struct Shared {
    index: usize,
    signals: Arc<Signals>,
    main: MainThread,
}

impl SharedHandler<'_> for Shared {
    fn request_restart(&self) {
        self.signals.restart.store(true, Release);
    }

    fn request_process(&self) {}

    fn request_callback(&self) {
        if !self.signals.callback.swap(true, AcqRel) {
            self.main.wake();
        }
    }
}

impl HostLogImpl for Shared {
    fn log(&self, severity: LogSeverity, message: &str) {
        if severity >= LogSeverity::Warning {
            eprintln!("{severity}: {message}");
        }
    }
}

impl HostThreadCheckImpl for Shared {
    fn is_main_thread(&self) -> bool {
        std::thread::current().id() == self.signals.main_thread
    }

    fn is_audio_thread(&self) -> bool {
        self.signals.audio_thread.get() == Some(&std::thread::current().id())
    }
}

impl HostParamsImplShared for Shared {
    fn request_flush(&self) {
        self.signals.flush.store(true, Release);
    }
}

// A plug-in may ask from any thread, and even while its window is still being made.
impl HostGuiImpl for Shared {
    fn resize_hints_changed(&self) {}

    fn request_resize(&self, size: GuiSize) -> Result<(), HostError> {
        self.main
            .post_to(self.index, move |unit| unit.editor_requested(size))
            .then_some(())
            .ok_or(HostError::Message("the host is closing"))
    }

    fn request_show(&self) -> Result<(), HostError> {
        Err(HostError::Message("only the user opens windows"))
    }

    fn request_hide(&self) -> Result<(), HostError> {
        Err(HostError::Message("only the user closes windows"))
    }

    fn closed(&self, _: bool) {
        self.main.post_to(self.index, Unit::editor_closed);
    }
}

#[derive(Default)]
struct Timers {
    last: u32,
    next: BTreeMap<u32, (Duration, Instant)>,
}

pub(super) struct MainHandler {
    signals: Arc<Signals>,
    timers: RefCell<Timers>,
}

impl MainThreadHandler<'_> for MainHandler {}

impl HostStateImpl for MainHandler {
    fn mark_dirty(&self) {
        self.signals.changes.fetch_add(1, Relaxed);
    }
}

impl HostLatencyImpl for MainHandler {
    // Only valid while activating, after which the host reads the latency anyway.
    fn changed(&self) {}
}

impl HostParamsImplMainThread for MainHandler {
    fn rescan(&self, flags: ParamRescanFlags) {
        if flags.intersects(ParamRescanFlags::VALUES | ParamRescanFlags::ALL) {
            self.signals.changes.fetch_add(1, Relaxed);
        }
    }

    fn clear(&self, _: ClapId, _: ParamClearFlags) {}
}

impl HostAudioPortsImpl for MainHandler {
    fn is_rescan_flag_supported(&self, _: AudioPortRescanFlags) -> bool {
        false
    }

    fn rescan(&self, _: AudioPortRescanFlags) {}
}

impl HostNotePortsImpl for MainHandler {
    fn supported_dialects(&self) -> NoteDialects {
        NoteDialects::CLAP | NoteDialects::MIDI
    }

    fn rescan(&self, _: NotePortRescanFlags) {}
}

impl HostTimerImpl for MainHandler {
    fn register_timer(&self, period_ms: u32) -> Result<TimerId, HostError> {
        let mut timers = self.timers.borrow_mut();
        timers.last = timers
            .last
            .checked_add(1)
            .ok_or(HostError::Message("too many timers"))?;
        let id = timers.last;
        let period = Duration::from_millis(period_ms.into()).max(MIN_TIMER);
        timers.next.insert(id, (period, Instant::now() + period));
        Ok(TimerId(id))
    }

    fn unregister_timer(&self, timer: TimerId) -> Result<(), HostError> {
        self.timers
            .borrow_mut()
            .next
            .remove(&timer.0)
            .map(|_| ())
            .ok_or(HostError::Message("unknown timer"))
    }
}

pub(super) struct AudioHandler {
    signals: Arc<Signals>,
}

impl AudioProcessorHandler<'_> for AudioHandler {}

impl HostTailImpl for AudioHandler {
    fn changed(&mut self) {
        self.signals.tail_changed.store(true, Release);
    }
}

pub(super) struct Handlers;

impl HostHandlers for Handlers {
    type Shared<'a> = Shared;
    type MainThread<'a> = MainHandler;
    type AudioProcessor<'a> = AudioHandler;

    fn declare_extensions(builder: &mut HostExtensions<Self>, _: &Self::Shared<'_>) {
        builder
            .register::<HostLog>()
            .register::<HostThreadCheck>()
            .register::<HostParams>()
            .register::<HostState>()
            .register::<HostLatency>()
            .register::<HostTail>()
            .register::<HostAudioPorts>()
            .register::<HostNotePorts>()
            .register::<HostTimer>()
            .register::<HostGui>();
    }
}

pub(super) type Stopped = StoppedPluginAudioProcessor<Handlers>;

fn load(path: &Path) -> Result<PluginEntry, String> {
    // SAFETY: Loading runs the plug-in's own code, whose soundness nothing can establish. This
    // process exists to contain it: it holds no project data and the app survives its crash.
    unsafe { PluginEntry::load(path) }.map_err(|error| error.to_string())
}

/// Reads what a file offers without creating any of its plug-ins.
pub(super) fn scan(path: &Path) -> Result<Vec<PluginRecord>, Failure> {
    let entry = load(path).map_err(Failure::request)?;
    let factory = entry
        .get_plugin_factory()
        .ok_or_else(|| Failure::request("contains no CLAP plug-ins"))?;
    let text = |value: Option<&std::ffi::CStr>| {
        value.map_or_else(String::new, |value| value.to_string_lossy().into_owned())
    };
    Ok(factory
        .plugin_descriptors()
        .take(MAX_DESCRIPTORS)
        .map(|plugin| PluginRecord {
            id: text(plugin.id()),
            name: text(plugin.name()),
            vendor: text(plugin.vendor()),
            version: text(plugin.version()),
            features: plugin.features().map(|name| text(Some(name))).collect(),
        })
        .collect())
}

/// Everything about a plug-in that render buffers depend on.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Layout {
    inputs: Vec<u32>,
    outputs: Vec<u32>,
    notes: Option<Dialect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dialect {
    Midi,
    Clap,
}

struct LimitedState(Vec<u8>);

impl Write for LimitedState {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_PLUGIN_STATE_BYTES - self.0.len() {
            return Err(io::Error::other("oversized plug-in settings"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) struct Unit {
    pub instance: PluginInstance<Handlers>,
    pub index: usize,
    instrument: bool,
    pub name: String,
    version: String,
    pub signals: Arc<Signals>,
    params: Option<PluginParams>,
    state: Option<PluginState>,
    latency: Option<PluginLatency>,
    timer: Option<PluginTimer>,
    pub gui: Option<PluginGui>,
    pub editor: Option<Editor>,
    pub capture: Option<Capture>,
    /// The settings a new instance starts with, which empty saved settings mean.
    factory: Vec<u8>,
    config: PluginAudioConfiguration,
    layout: Layout,
    pub latency_frames: u32,
    /// What the driven parameters are without the values from the blocks.
    pub own: BTreeMap<u64, f64>,
    missing: Vec<u64>,
    values: Sender<Option<(ClapId, f64)>>,
    sent: u64,
}

impl Unit {
    /// Creates, restores and activates a plug-in. The renderer belongs on the audio thread.
    pub fn new(
        spec: &FileUnit,
        state: &[u8],
        config: ChainConfig,
        index: usize,
        main: MainThread,
        audio_thread: Arc<OnceLock<ThreadId>>,
        edits: Arc<Edits>,
    ) -> Result<(Self, Renderer), Failure> {
        let fail = |detail: &str| Failure::unit(index, detail);
        let missing = || Failure {
            code: "missing",
            unit: Some(index),
            detail: spec.id.clone(),
        };
        let entry = load(Path::new(&spec.path)).map_err(|detail| fail(&detail))?;
        let id = CString::new(spec.id.as_str()).map_err(|_| missing())?;
        let text = |value: Option<&std::ffi::CStr>| {
            value.map_or_else(String::new, |value| value.to_string_lossy().into_owned())
        };
        let (name, version) = entry
            .get_plugin_factory()
            .and_then(|factory| {
                factory
                    .plugin_descriptors()
                    .find(|plugin| plugin.id() == Some(id.as_c_str()))
            })
            .map(|plugin| (text(plugin.name()), text(plugin.version())))
            .ok_or_else(missing)?;
        let signals = Arc::new(Signals {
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
            driven: Mutex::new(Arc::from([])),
            panel: Mutex::default(),
            edits,
        });
        let info = HostInfo::new("Foil", "Foil", "", env!("CARGO_PKG_VERSION"))
            .map_err(|error| fail(&error.to_string()))?;
        let mut instance = PluginInstance::<Handlers>::new(
            |()| Shared {
                index,
                signals: Arc::clone(&signals),
                main,
            },
            |shared| MainHandler {
                signals: Arc::clone(&shared.signals),
                timers: RefCell::default(),
            },
            &entry,
            &id,
            &info,
        )
        .map_err(|error| match error {
            PluginInstanceError::PluginNotFound => missing(),
            error => fail(&error.to_string()),
        })?;
        let handle = instance.plugin_handle();
        let params = handle.get_extension::<PluginParams>();
        let settings = handle.get_extension::<PluginState>();
        let latency = handle.get_extension::<PluginLatency>();
        let timer = handle.get_extension::<PluginTimer>();
        let gui = handle.get_extension::<PluginGui>();
        if settings.is_none()
            && params
                .as_ref()
                .is_some_and(|params| params.count(&handle) != 0)
        {
            return Err(fail("can’t save its settings"));
        }
        if let Some(render) = handle.get_extension::<PluginRender>() {
            let mode = if config.offline {
                RenderMode::Offline
            } else {
                RenderMode::Realtime
            };
            // Plug-ins without a separate offline mode refuse it and still render correctly.
            if render.set(&handle, mode).is_err() && config.offline {
                eprintln!("The plug-in has no offline render mode");
            }
        }
        let layout = layout(&handle, spec.instrument).map_err(fail)?;
        let (values, queued) = channel();
        let mut unit = Self {
            instance,
            index,
            instrument: spec.instrument,
            name: if name.is_empty() {
                spec.id.clone()
            } else {
                name
            },
            version,
            signals: Arc::clone(&signals),
            params,
            state: settings,
            latency,
            timer,
            gui,
            editor: None,
            capture: None,
            factory: Vec::new(),
            config: PluginAudioConfiguration {
                sample_rate: config.rate_hz.into(),
                min_frames_count: 1,
                max_frames_count: config.max_frames,
            },
            layout,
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
        unit.set_inactive(&spec.settings.own);
        unit.missing = unit.drive(&spec.driven)?.0;
        let stopped = unit.activate()?;
        let renderer = Renderer::new(&unit, stopped, queued);
        Ok((unit, renderer))
    }

    fn failure(&self, detail: impl Into<String>) -> Failure {
        Failure::unit(self.index, detail)
    }

    fn activate(&mut self) -> Result<Stopped, Failure> {
        let signals = Arc::clone(&self.signals);
        let stopped = self
            .instance
            .activate(move |_, _| AudioHandler { signals }, self.config)
            .map_err(|error| self.failure(error.to_string()))?;
        self.latency_frames = self
            .latency
            .map_or(0, |latency| latency.get(&self.instance.plugin_handle()));
        Ok(stopped)
    }

    /// Runs the deactivation a plug-in asked for. The caller stopped its processor.
    pub fn restart(&mut self, stopped: Stopped) -> Result<Stopped, Failure> {
        self.instance.deactivate(stopped);
        let layout =
            layout(&self.instance.plugin_handle(), self.instrument).map_err(|e| self.failure(e))?;
        if layout != self.layout {
            return Err(self.failure("changed its audio connections. Retry the device."));
        }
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

    pub fn timing(&self) -> UnitInfo {
        let rate = self.config.sample_rate;
        UnitInfo {
            latency_seconds: f64::from(self.latency_frames) / rate,
            tail_seconds: f64::from(self.signals.tail_frames.load(Acquire)) / rate,
            version: Some(self.version.clone()),
            missing: self.missing.clone(),
        }
    }

    pub fn save(&mut self) -> Result<Vec<u8>, Failure> {
        let mut bytes = LimitedState(Vec::new());
        let handle = self.instance.plugin_handle();
        match self.state.map(|state| state.save(&handle, &mut bytes)) {
            Some(Err(_)) => Err(self.failure("couldn’t save its settings")),
            Some(Ok(())) | None => Ok(bytes.0),
        }
    }

    fn load_state(&mut self, bytes: &[u8]) -> Result<(), Failure> {
        let handle = self.instance.plugin_handle();
        self.state
            .and_then(|state| state.load(&handle, &mut &*bytes).ok())
            .ok_or_else(|| self.failure("couldn’t restore its saved settings"))
    }

    /// Sets values before the plug-in is activated.
    fn set_inactive(&mut self, values: &[(u64, f64)]) {
        let events: Vec<_> = values
            .iter()
            .filter_map(|&(address, value)| {
                let event = ParamValueEvent::new(0, clap_id(address)?, Pckn::match_all(), value);
                Some(HostEvent::Value(event))
            })
            .collect();
        if events.is_empty() {
            return;
        }
        if let (Some(params), Some(mut handle)) =
            (self.params, self.instance.inactive_plugin_handle())
        {
            params.flush(
                &mut handle,
                &InputEvents::from_buffer(&Events(events)),
                &mut OutputEvents::void(),
            );
        }
    }

    /// Chooses which parameters the blocks move. A new one keeps its present value aside; one that
    /// is no longer driven takes its own back. Returns the parameters that cannot be driven and
    /// the ticket for [`Signals::value_applied`].
    pub fn drive(&mut self, addresses: &[u64]) -> Result<(Vec<u64>, u64), Failure> {
        let mut driven = Vec::with_capacity(addresses.len());
        let mut missing = Vec::new();
        let mut own = BTreeMap::new();
        if !addresses.is_empty() {
            let known: HashMap<_, _> = self
                .parameters()
                .into_iter()
                .filter(|parameter| parameter.automatable)
                .map(|parameter| (parameter.address, parameter))
                .collect();
            for &address in addresses {
                let present = known.get(&address);
                let found = clap_id(address).zip(present).and_then(|(id, parameter)| {
                    let own = self.own.get(&address).copied().or(parameter.value)?;
                    Some((id, parameter.minimum..=parameter.maximum, own))
                });
                if let Some((id, range, value)) = found {
                    own.insert(address, value);
                    driven.push(Driven { address, id, range });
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
            if !self.own.contains_key(&address)
                && let Some(id) = clap_id(address)
            {
                self.send(Some((id, value)))?;
            }
        }
        Ok((missing, self.sent))
    }

    /// Stops driving until [`Self::restore`]. The ticket passes once no block still does.
    pub fn pause(&mut self) -> Result<u64, Failure> {
        *self.signals.driven() = Arc::from([]);
        self.send(None)?;
        Ok(self.sent)
    }

    /// Restores settings, then the values kept beside them, after [`Self::pause`].
    pub fn restore(&mut self, bytes: &[u8], own: &[(u64, f64)]) -> Result<u64, Failure> {
        let driven: Vec<_> = self.own.keys().copied().collect();
        if let Err(error) = self.restore_state(bytes) {
            self.drive(&driven)?;
            return Err(error);
        }
        self.own.clear();
        for &(address, value) in own {
            if driven.contains(&address) {
                self.own.insert(address, value);
            } else if let Some(id) = clap_id(address) {
                self.send(Some((id, value)))?;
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

    pub fn parameters(&mut self) -> Vec<ParameterInfo> {
        let handle = self.instance.plugin_handle();
        let Some(params) = self.params else {
            return Vec::new();
        };
        let mut buffer = ParamInfoBuffer::new();
        let mut list = Vec::new();
        for index in 0..params.count(&handle) {
            let Some(info) = params.get_info(&handle, index, &mut buffer) else {
                continue;
            };
            if !info.min_value.is_finite() || !info.max_value.is_finite() {
                continue;
            }
            list.push(ParameterInfo {
                address: info.id.get().into(),
                name: String::from_utf8_lossy(info.name).into_owned(),
                group: String::from_utf8_lossy(info.module).into_owned(),
                unit: String::new(),
                unit_id: 0,
                minimum: info.min_value,
                maximum: info.max_value,
                step: info
                    .flags
                    .contains(ParamInfoFlags::IS_STEPPED)
                    .then_some(1.),
                writable: !info.flags.contains(ParamInfoFlags::IS_READONLY),
                automatable: info.flags.contains(ParamInfoFlags::IS_AUTOMATABLE)
                    && !info
                        .flags
                        .intersects(ParamInfoFlags::IS_READONLY | ParamInfoFlags::IS_HIDDEN),
                value: params
                    .get_value(&handle, info.id)
                    .filter(|value| value.is_finite()),
            });
        }
        list
    }

    /// Queues a parameter value for the audio thread; `value_applied` tells when it arrived.
    pub fn set_value(&mut self, address: u64, value: f64) -> Result<u64, Failure> {
        let accepted = self.parameters().into_iter().find(|parameter| {
            parameter.address == address
                && parameter.writable
                && (parameter.minimum..=parameter.maximum).contains(&value)
                && (parameter.step.is_none() || value.fract() == 0.)
        });
        let id = accepted
            .and_then(|_| clap_id(address))
            .ok_or_else(|| self.failure("can’t set this parameter to that value"))?;
        self.send(Some((id, value)))?;
        Ok(self.sent)
    }

    fn send(&mut self, value: Option<(ClapId, f64)>) -> Result<(), Failure> {
        self.values
            .send(value)
            .map_err(|_| self.failure("is not running"))?;
        self.sent += 1;
        Ok(())
    }

    pub fn value(&mut self, address: u64) -> Option<f64> {
        let id = clap_id(address)?;
        self.params?
            .get_value(&self.instance.plugin_handle(), id)
            .filter(|value| value.is_finite())
    }

    pub fn run_callback(&mut self) {
        if self.signals.callback.swap(false, AcqRel) {
            self.instance.call_on_main_thread_callback();
        }
    }

    /// Fires due timers and returns when the next one is due.
    pub fn run_timers(&mut self, now: Instant) -> Option<Instant> {
        let due: Vec<u32> = self.instance.access_handler(|handler| {
            let mut timers = handler.timers.borrow_mut();
            timers
                .next
                .iter_mut()
                .filter(|(_, (_, next))| *next <= now)
                .map(|(&id, (period, next))| {
                    *next = now + *period;
                    id
                })
                .collect()
        });
        if let Some(timer) = self.timer {
            for id in due {
                timer.on_timer(&self.instance.plugin_handle(), TimerId(id));
            }
        }
        self.instance.access_handler(|handler| {
            let timers = handler.timers.borrow();
            timers.next.values().map(|(_, next)| *next).min()
        })
    }

    /// Deactivates and destroys the plug-in once its processor has stopped.
    pub fn retire(mut self, stopped: Option<Stopped>) {
        self.destroy_editor();
        if let Some(stopped) = stopped {
            self.instance.deactivate(stopped);
        }
    }
}

fn clap_id(address: u64) -> Option<ClapId> {
    ClapId::from_raw(u32::try_from(address).ok()?)
}

fn layout(handle: &PluginMainThreadHandle, instrument: bool) -> Result<Layout, &'static str> {
    let ports = handle.get_extension::<PluginAudioPorts>();
    let channels = |is_input| -> Option<Vec<u32>> {
        let Some(ports) = ports else {
            return Some(Vec::new());
        };
        let mut buffer = AudioPortInfoBuffer::new();
        (0..ports.count(handle, is_input).min(MAX_CHANNELS + 1))
            .map(|index| {
                Some(
                    ports
                        .get(handle, index, is_input, &mut buffer)?
                        .channel_count,
                )
            })
            .collect()
    };
    let (Some(inputs), Some(outputs)) = (channels(true), channels(false)) else {
        return Err("doesn’t describe its audio connections");
    };
    if outputs.first() != Some(&2) || !instrument && inputs.first() != Some(&2) {
        return Err(if instrument {
            "needs stereo output"
        } else {
            "needs stereo input and output"
        });
    }
    let total = |ports: &[u32]| {
        ports
            .iter()
            .try_fold(0_u32, |sum, &count| sum.checked_add(count))
            .is_some_and(|sum| ports.len() <= MAX_CHANNELS as usize && sum <= MAX_CHANNELS)
    };
    if !total(&inputs) || !total(&outputs) {
        return Err("has more than 64 audio channels");
    }
    let notes = instrument
        .then(|| {
            let ports = handle.get_extension::<PluginNotePorts>()?;
            let mut buffer = NotePortInfoBuffer::new();
            let port = ports.get(handle, 0, true, &mut buffer)?;
            let dialects = port.supported_dialects;
            if dialects.supports(NoteDialect::Midi) || dialects.supports(NoteDialect::MidiMpe) {
                Some(Dialect::Midi)
            } else if dialects.supports(NoteDialect::Clap) {
                Some(Dialect::Clap)
            } else {
                None
            }
        })
        .flatten();
    if instrument && notes.is_none() {
        return Err("can’t receive notes");
    }
    Ok(Layout {
        inputs,
        outputs,
        notes,
    })
}

enum HostEvent {
    Midi(MidiEvent),
    On(NoteOnEvent),
    Off(NoteOffEvent),
    Value(ParamValueEvent),
}

fn note_event(dialect: Dialect, note: InstrumentEvent) -> Option<HostEvent> {
    let message = note.message;
    if dialect == Dialect::Midi {
        let bytes = [message.status, message.data1, message.data2];
        return Some(HostEvent::Midi(MidiEvent::new(note.offset, 0, bytes)));
    }
    let key = Pckn::new(0_u16, message.status & 15, message.data1, Match::All);
    let velocity = f64::from(message.data2) / 127.;
    match message.status & 0xf0 {
        0x90 if message.data2 != 0 => {
            Some(HostEvent::On(NoteOnEvent::new(note.offset, key, velocity)))
        }
        0x80 | 0x90 => Some(HostEvent::Off(NoteOffEvent::new(
            note.offset,
            key,
            velocity,
        ))),
        // CLAP notes carry no controllers.
        _ => None,
    }
}

struct Events(Vec<HostEvent>);

impl InputEventBuffer for Events {
    fn len(&self) -> u32 {
        self.0.len() as u32
    }

    fn get(&self, index: u32) -> Option<&UnknownEvent> {
        Some(match self.0.get(index as usize)? {
            HostEvent::Midi(event) => event.as_ref(),
            HostEvent::On(event) => event.as_ref(),
            HostEvent::Off(event) => event.as_ref(),
            HostEvent::Value(event) => event.as_ref(),
        })
    }
}

/// Counts what changed without keeping it: the saved settings are the record of an edit. A driven
/// parameter only follows its curve.
struct Changes<'a> {
    signals: &'a Signals,
    driven: &'a [Driven],
}

impl Changes<'_> {
    fn drives(&self, id: Option<ClapId>) -> bool {
        id.is_some_and(|id| self.driven.iter().any(|parameter| parameter.id == id))
    }
}

impl OutputEventBuffer for Changes<'_> {
    fn try_push(&mut self, event: &UnknownEvent) -> Result<(), TryPushError> {
        match event.as_core_event() {
            Some(CoreEventSpace::ParamValue(event)) if !self.drives(event.param_id()) => {
                self.signals.changes.fetch_add(1, Relaxed);
            }
            Some(CoreEventSpace::ParamGestureBegin(event)) if !self.drives(event.param_id()) => {
                self.signals.gestures.fetch_add(1, Relaxed);
            }
            Some(CoreEventSpace::ParamGestureEnd(event)) => {
                // Driving may have begun or ended during the gesture.
                let ended = self
                    .signals
                    .gestures
                    .try_update(Relaxed, Relaxed, |count| (count > 0).then(|| count - 1));
                if ended.is_ok() && !self.drives(event.param_id()) {
                    self.signals.changes.fetch_add(1, Relaxed);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

type Port = Vec<Vec<f32>>;

/// The audio-thread half. It exists before the first block and never allocates while rendering.
pub(super) struct Renderer {
    pub index: usize,
    processor: Option<PluginAudioProcessor<Handlers>>,
    pub signals: Arc<Signals>,
    params: Option<PluginParams>,
    tail: Option<PluginTail>,
    values: Receiver<Option<(ClapId, f64)>>,
    notes: Option<Dialect>,
    inputs: Vec<Port>,
    outputs: Vec<Port>,
    input_list: AudioPorts,
    output_list: AudioPorts,
    events: Events,
    rate_hz: f64,
}

impl Renderer {
    fn new(unit: &Unit, stopped: Stopped, values: Receiver<Option<(ClapId, f64)>>) -> Self {
        let frames = unit.config.max_frames_count as usize;
        let ports = |channels: &[u32]| {
            channels
                .iter()
                .map(|&count| vec![vec![0.; frames]; count as usize])
                .collect::<Vec<Port>>()
        };
        let list = |channels: &[u32]| {
            AudioPorts::with_capacity(channels.iter().sum::<u32>() as usize, channels.len())
        };
        let Layout {
            inputs,
            outputs,
            notes,
        } = &unit.layout;
        Self {
            index: unit.index,
            processor: Some(stopped.into()),
            signals: Arc::clone(&unit.signals),
            params: unit.params,
            tail: unit
                .instance
                .plugin_shared_handle()
                .get_extension::<PluginTail>(),
            values,
            notes: *notes,
            input_list: list(inputs),
            output_list: list(outputs),
            inputs: ports(inputs),
            outputs: ports(outputs),
            events: Events(Vec::with_capacity(
                MAX_MIDI_EVENTS + MAX_PARAMETER_EVENTS + MAX_VALUES,
            )),
            rate_hz: unit.config.sample_rate,
        }
    }

    fn failure(&self, detail: impl Into<String>) -> Failure {
        Failure::unit(self.index, detail)
    }

    /// Starts rendering and reads the tail, both of which belong on this thread.
    pub fn start(&mut self) -> Result<(), Failure> {
        let started = match &mut self.processor {
            Some(processor) => processor.ensure_processing_started().map(|_| ()),
            None => Err(PluginInstanceError::DeactivatedPlugin),
        };
        started.map_err(|error| self.failure(error.to_string()))?;
        self.read_tail();
        Ok(())
    }

    fn read_tail(&mut self) {
        if let (Some(tail), Some(processor)) = (self.tail, &mut self.processor) {
            let frames = match tail.get(&processor.plugin_handle()) {
                TailLength::Finite(frames) => frames,
                TailLength::Infinite => 0,
            };
            self.signals.tail_frames.store(frames, Release);
        }
    }

    pub fn stop(&mut self) -> Option<Stopped> {
        self.processor
            .take()
            .map(PluginAudioProcessor::into_stopped)
    }

    pub fn resume(&mut self, stopped: Stopped) -> Result<(), Failure> {
        self.processor = Some(stopped.into());
        self.start()
    }

    pub fn wants_restart(&self) -> bool {
        self.signals.restart.load(Acquire)
    }

    /// Hands the processor over for a restart. `restarted` ends it, whatever the result.
    pub fn begin_restart(&mut self) -> Option<Stopped> {
        self.signals.restarting.store(true, Release);
        self.signals.restart.store(false, Release);
        self.stop()
    }

    pub fn restarted(&self) {
        self.signals.restarting.store(false, Release);
    }

    pub fn reset(&mut self) {
        if let Some(processor) = &mut self.processor {
            processor.reset();
        }
    }

    fn queue_values(&mut self) -> u64 {
        let mut count = 0;
        while self.events.0.len() < MAX_VALUES
            && let Ok(value) = self.values.try_recv()
        {
            if let Some((id, value)) = value {
                let event = ParamValueEvent::new(0, id, Pckn::match_all(), value);
                self.events.0.push(HostEvent::Value(event));
            }
            count += 1;
        }
        count
    }

    /// Delivers parameter changes while no audio is being rendered.
    pub fn flush(&mut self) {
        self.events.0.clear();
        let values = self.queue_values();
        if !self.signals.flush.swap(false, AcqRel) && values == 0 {
            return;
        }
        if let (Some(params), Some(processor)) = (self.params, &mut self.processor) {
            let driven = Arc::clone(&self.signals.driven());
            let mut changes = Changes {
                signals: &self.signals,
                driven: &driven,
            };
            params.flush_active(
                &mut processor.plugin_handle(),
                &InputEvents::from_buffer(&self.events),
                &mut OutputEvents::from_buffer(&mut changes),
            );
        }
        self.signals.applied.fetch_add(values, Release);
    }

    /// Merges the block's values and notes in time order. At the same time, the value comes first.
    fn queue_block(
        &mut self,
        parameters: &[ParameterEvent],
        driven: &[Driven],
        notes: &[InstrumentEvent],
    ) {
        let mut values = parameters
            .iter()
            .filter(|event| event.unit == self.index)
            .filter_map(|event| {
                let ix = driven
                    .binary_search_by_key(&event.address, |parameter| parameter.address)
                    .ok()?;
                let Driven { id, range, .. } = &driven[ix];
                let value = event.value.clamp(*range.start(), *range.end());
                Some(ParamValueEvent::new(
                    event.offset,
                    *id,
                    Pckn::match_all(),
                    value,
                ))
            })
            .peekable();
        let notes = notes.iter().filter(|_| self.notes.is_some());
        for note in notes {
            while let Some(value) = values.next_if(|value| value.header().time() <= note.offset) {
                self.events.0.push(HostEvent::Value(value));
            }
            self.events
                .0
                .extend(self.notes.and_then(|dialect| note_event(dialect, *note)));
        }
        self.events.0.extend(values.map(HostEvent::Value));
    }

    /// Renders one block in place. An instrument ignores and replaces `signal`.
    pub fn process(
        &mut self,
        block: Block,
        transport: Option<Transport>,
        parameters: &[ParameterEvent],
        notes: &[InstrumentEvent],
        signal: &mut [Vec<f32>; 2],
    ) -> Result<(), Failure> {
        if self.signals.delay_changed.load(Acquire) {
            return Err(self.failure("changed its delay. Retry the device."));
        }
        let frames = block.frames as usize;
        self.events.0.clear();
        self.signals.flush.store(false, Release);
        // Read after the queue: a value sent when driving ended must follow the last driven one.
        let values = self.queue_values();
        let driven = Arc::clone(&self.signals.driven());
        self.queue_block(parameters, &driven, notes);
        for (index, port) in self.inputs.iter_mut().enumerate() {
            for (channel, samples) in port.iter_mut().enumerate() {
                let samples = &mut samples[..frames];
                // A plug-in may write to its inputs, so an unconnected one is silenced again.
                match signal.get(channel) {
                    Some(source) if index == 0 && self.notes.is_none() => {
                        samples.copy_from_slice(&source[..frames]);
                    }
                    _ => samples.fill(0.),
                }
            }
        }
        let inputs = self
            .input_list
            .with_input_buffers(self.inputs.iter_mut().map(|port| AudioPortBuffer {
                latency: 0,
                channels: AudioPortBufferType::f32_input_only(port.iter_mut().map(|samples| {
                    InputChannel {
                        buffer: &mut samples[..frames],
                        is_constant: false,
                    }
                })),
            }));
        let mut outputs = self
            .output_list
            .with_output_buffers(self.outputs.iter_mut().map(|port| AudioPortBuffer {
                latency: 0,
                channels: AudioPortBufferType::f32_output_only(
                    port.iter_mut().map(|samples| &mut samples[..frames]),
                ),
            }));
        let transport = transport.and_then(|value| transport_at(value, block, self.rate_hz));
        let mut changes = Changes {
            signals: &self.signals,
            driven: &driven,
        };
        let rendered = match &mut self.processor {
            Some(PluginAudioProcessor::Started(processor)) => processor.process(
                &inputs,
                &mut outputs,
                &InputEvents::from_buffer(&self.events),
                &mut OutputEvents::from_buffer(&mut changes),
                Some(block.first_frame),
                transport.as_ref(),
            ),
            _ => Err(PluginInstanceError::ProcessingStopped),
        };
        self.signals.applied.fetch_add(values, Release);
        rendered.map_err(|_| self.failure("couldn’t process audio"))?;
        for (target, samples) in signal.iter_mut().zip(&self.outputs[0]) {
            let samples = &samples[..frames];
            if !samples.iter().all(|sample| sample.is_finite()) {
                return Err(self.failure("returned invalid audio"));
            }
            target[..frames].copy_from_slice(samples);
        }
        if self.signals.tail_changed.swap(false, AcqRel) {
            self.read_tail();
        }
        Ok(())
    }
}

/// The musical position at the first frame of `block`.
fn transport_at(value: Transport, block: Block, rate_hz: f64) -> Option<TransportEvent> {
    let frames_per_beat = rate_hz * 60. / value.tempo_bpm;
    let moved = if value.moving {
        (block.first_frame as f64 - value.anchor_frame as f64) / frames_per_beat
    } else {
        0.
    };
    let beat = value.beat + moved;
    if !beat.is_finite() || !frames_per_beat.is_finite() || frames_per_beat <= 0. {
        return None;
    }
    let bar_beats = f64::from(value.numerator) * 4. / f64::from(value.denominator);
    let bar =
        value.bar_start_beat + ((beat - value.bar_start_beat) / bar_beats).floor() * bar_beats;
    let seconds = |beat: f64| SecondsTime::from_float(beat * 60. / value.tempo_bpm);
    let (loop_start, loop_end) = value.cycle.unwrap_or_default();
    let mut flags = TransportFlags::HAS_TEMPO
        | TransportFlags::HAS_BEATS_TIMELINE
        | TransportFlags::HAS_SECONDS_TIMELINE
        | TransportFlags::HAS_TIME_SIGNATURE;
    flags.set(TransportFlags::IS_PLAYING, value.moving);
    flags.set(TransportFlags::IS_RECORDING, value.recording);
    flags.set(TransportFlags::IS_LOOP_ACTIVE, value.cycle.is_some());
    Some(TransportEvent {
        header: EventHeader::default(),
        flags,
        song_pos_beats: BeatTime::from_float(beat),
        song_pos_seconds: seconds(beat),
        tempo: value.tempo_bpm,
        tempo_inc: 0.,
        loop_start_beats: BeatTime::from_float(loop_start),
        loop_end_beats: BeatTime::from_float(loop_end),
        loop_start_seconds: seconds(loop_start),
        loop_end_seconds: seconds(loop_end),
        bar_start: BeatTime::from_float(bar),
        bar_number: (bar / bar_beats).round() as i32,
        time_signature_numerator: value.numerator as u16,
        time_signature_denominator: value.denominator as u16,
    })
}

impl Signals {
    pub fn value_applied(&self, ticket: u64) -> bool {
        self.applied.load(Acquire) >= ticket
    }

    pub fn restarting(&self) -> bool {
        self.restart.load(Acquire) || self.restarting.load(Acquire)
    }

    /// Whether the app will hear about a latency change by other means than a failed block.
    pub fn report_delay(&self, reporting: bool) {
        self.reporting.store(reporting, Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MidiMessage;

    #[test]
    fn clap_only_instruments_receive_notes_without_controllers() {
        let event = |bytes: [u8; 3]| {
            let message = MidiMessage::from_bytes(&bytes).unwrap();
            note_event(Dialect::Clap, InstrumentEvent::new(9, message))
        };
        let Some(HostEvent::On(on)) = event([0x93, 60, 127]) else {
            panic!("a note on")
        };
        assert_eq!((on.header().time(), on.velocity()), (9, 1.));
        assert_eq!(on.channel(), Match::Specific(3));
        assert_eq!(on.key(), Match::Specific(60));
        // A silent note on is how MIDI often ends a note.
        for bytes in [[0x83, 60, 64], [0x93, 60, 0]] {
            let Some(HostEvent::Off(off)) = event(bytes) else {
                panic!("a note off")
            };
            assert_eq!(off.key(), Match::Specific(60));
        }
        assert!(event([0xb3, 64, 127]).is_none());
    }

    #[test]
    fn a_block_starts_at_its_own_beat_and_bar() {
        let transport = Transport {
            anchor_frame: 1000,
            tempo_bpm: 120.,
            beat: 6.,
            bar_start_beat: 4.,
            numerator: 4,
            denominator: 4,
            moving: true,
            recording: false,
            cycle: Some((4., 12.)),
            changed: true,
        };
        let block = Block {
            generation: 0,
            sequence: 0,
            // Three beats after the anchor at 48 kHz.
            first_frame: 73_000,
            frames: 64,
        };
        let event = transport_at(transport, block, 48_000.).unwrap();
        assert_eq!(event.song_pos_beats.to_float(), 9.);
        assert_eq!(event.song_pos_seconds.to_float(), 4.5);
        assert_eq!((event.bar_start.to_float(), event.bar_number), (8., 2));
        assert_eq!(event.loop_end_seconds.to_float(), 6.);
        assert!(event.flags.contains(TransportFlags::IS_PLAYING));
        assert!(event.flags.contains(TransportFlags::IS_LOOP_ACTIVE));

        let stopped = Transport {
            moving: false,
            cycle: None,
            ..transport
        };
        let event = transport_at(stopped, block, 48_000.).unwrap();
        assert_eq!((event.song_pos_beats.to_float(), event.bar_number), (6., 1));
        assert!(
            !event
                .flags
                .intersects(TransportFlags::IS_PLAYING | TransportFlags::IS_LOOP_ACTIVE)
        );
    }
}
