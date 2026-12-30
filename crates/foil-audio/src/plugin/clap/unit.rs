//! One loaded CLAP plug-in.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    ffi::CString,
    io::{self, Write},
    path::Path,
    sync::{
        Arc,
        atomic::Ordering::{AcqRel, Relaxed, Release},
    },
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
        Block, ChainConfig, InstrumentEvent, ParameterInfo, Transport,
        host::{
            Change, Driven, Extent, Failure, Format, Input, MainThread, Render, Signals, Unit,
            feed_side,
        },
        library::FileUnit,
        protocol::MAX_MIDI_EVENTS,
    },
    view::ClapView,
};

const MAX_CHANNELS: u32 = 64;
const MAX_DESCRIPTORS: usize = 1024;
const MIN_TIMER: Duration = Duration::from_millis(10);
pub(super) struct Shared {
    index: usize,
    signals: Arc<Signals>,
    main: MainThread<Clap>,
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
        let GuiSize { width, height } = size;
        self.main
            .post_to(self.index, move |unit| {
                unit.editor_requested(Extent { width, height });
            })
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

fn load(path: &Path) -> Result<PluginEntry, String> {
    // SAFETY: Loading runs the plug-in's own code, whose soundness nothing can establish. This
    // process exists to contain it: it holds no project data and the app survives its crash.
    unsafe { PluginEntry::load(path) }.map_err(|error| error.to_string())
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

pub(super) struct Clap {
    pub instance: PluginInstance<Handlers>,
    instrument: bool,
    name: String,
    version: String,
    signals: Arc<Signals>,
    params: Option<PluginParams>,
    state: Option<PluginState>,
    latency: Option<PluginLatency>,
    timer: Option<PluginTimer>,
    pub gui: Option<PluginGui>,
    config: PluginAudioConfiguration,
    layout: Layout,
}

fn text(value: Option<&std::ffi::CStr>) -> String {
    value.map_or_else(String::new, |value| value.to_string_lossy().into_owned())
}

impl Format for Clap {
    type Stopped = StoppedPluginAudioProcessor<Handlers>;
    type Render = ClapRender;
    type View = ClapView;

    fn scan(path: &Path) -> Result<Vec<PluginRecord>, Failure> {
        let entry = load(path).map_err(Failure::request)?;
        let factory = entry
            .get_plugin_factory()
            .ok_or_else(|| Failure::request("contains no CLAP plug-ins"))?;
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

    fn load(
        spec: &FileUnit,
        config: ChainConfig,
        index: usize,
        signals: &Arc<Signals>,
        main: &MainThread<Self>,
    ) -> Result<Self, Failure> {
        let fail = |detail: &str| Failure::unit(index, detail);
        let missing = || Failure::missing(index, &spec.id);
        let entry = load(Path::new(&spec.path)).map_err(|detail| fail(&detail))?;
        let id = CString::new(spec.id.as_str()).map_err(|_| missing())?;
        let (name, version) = entry
            .get_plugin_factory()
            .and_then(|factory| {
                factory
                    .plugin_descriptors()
                    .find(|plugin| plugin.id() == Some(id.as_c_str()))
            })
            .map(|plugin| (text(plugin.name()), text(plugin.version())))
            .ok_or_else(missing)?;
        let info = HostInfo::new("Foil", "Foil", "", env!("CARGO_PKG_VERSION"))
            .map_err(|error| fail(&error.to_string()))?;
        let mut instance = PluginInstance::<Handlers>::new(
            |()| Shared {
                index,
                signals: Arc::clone(signals),
                main: main.clone(),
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
        Ok(Self {
            instance,
            instrument: spec.instrument,
            name: if name.is_empty() {
                spec.id.clone()
            } else {
                name
            },
            version,
            signals: Arc::clone(signals),
            params,
            state: settings,
            latency,
            timer,
            gui,
            config: PluginAudioConfiguration {
                sample_rate: config.rate_hz.into(),
                min_frames_count: 1,
                max_frames_count: config.max_frames,
            },
            layout,
        })
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn has_sidechain(&self) -> bool {
        !self.instrument && matches!(self.layout.inputs.get(1), Some(1 | 2))
    }

    fn activate(&mut self) -> Result<Self::Stopped, String> {
        let signals = Arc::clone(&self.signals);
        self.instance
            .activate(move |_, _| AudioHandler { signals }, self.config)
            .map_err(|error| error.to_string())
    }

    fn deactivate(&mut self, stopped: Self::Stopped) {
        self.instance.deactivate(stopped);
    }

    fn check_layout(&mut self) -> Result<(), String> {
        if layout(&self.instance.plugin_handle(), self.instrument)? != self.layout {
            return Err("changed its audio connections. Retry the device.".into());
        }
        Ok(())
    }

    fn renderer(&self, stopped: Self::Stopped) -> ClapRender {
        ClapRender::new(self, stopped)
    }

    fn latency_frames(&mut self) -> u32 {
        self.latency
            .map_or(0, |latency| latency.get(&self.instance.plugin_handle()))
    }

    fn save(&mut self) -> Option<Vec<u8>> {
        let mut bytes = LimitedState(Vec::new());
        if let Some(state) = self.state {
            state
                .save(&self.instance.plugin_handle(), &mut bytes)
                .ok()?;
        }
        Some(bytes.0)
    }

    fn restore(&mut self, settings: &[u8]) -> Option<()> {
        self.state?
            .load(&self.instance.plugin_handle(), &mut &*settings)
            .ok()
    }

    fn set_inactive(&mut self, values: &[(u64, f64)]) {
        let events = values
            .iter()
            .filter_map(|&(address, value)| value_event(0, address, value))
            .collect();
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

    fn parameters(&mut self) -> Vec<ParameterInfo> {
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

    fn value(&mut self, address: u64) -> Option<f64> {
        let id = clap_id(address)?;
        self.params?
            .get_value(&self.instance.plugin_handle(), id)
            .filter(|value| value.is_finite())
    }

    fn run_callback(&mut self) {
        if self.signals.callback.swap(false, AcqRel) {
            self.instance.call_on_main_thread_callback();
        }
    }

    fn run_timers(&mut self, now: Instant) -> Option<Instant> {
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
}

fn clap_id(address: u64) -> Option<ClapId> {
    ClapId::from_raw(u32::try_from(address).ok()?)
}

fn value_event(offset: u32, address: u64, value: f64) -> Option<HostEvent> {
    let id = clap_id(address)?;
    Some(HostEvent::Value(ParamValueEvent::new(
        offset,
        id,
        Pckn::match_all(),
        value,
    )))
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
        id.is_some_and(|id| Driven::contains(self.driven, id.get().into()))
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

pub(super) struct ClapRender {
    processor: Option<PluginAudioProcessor<Handlers>>,
    signals: Arc<Signals>,
    params: Option<PluginParams>,
    tail: Option<PluginTail>,
    notes: Option<Dialect>,
    inputs: Vec<Port>,
    outputs: Vec<Port>,
    input_list: AudioPorts,
    output_list: AudioPorts,
    events: Events,
    rate_hz: f64,
}

impl ClapRender {
    fn new(plugin: &Clap, stopped: StoppedPluginAudioProcessor<Handlers>) -> Self {
        let frames = plugin.config.max_frames_count as usize;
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
        } = &plugin.layout;
        Self {
            processor: Some(stopped.into()),
            signals: Arc::clone(&plugin.signals),
            params: plugin.params,
            tail: plugin
                .instance
                .plugin_shared_handle()
                .get_extension::<PluginTail>(),
            notes: *notes,
            input_list: list(inputs),
            output_list: list(outputs),
            inputs: ports(inputs),
            outputs: ports(outputs),
            events: Events(Vec::with_capacity(MAX_MIDI_EVENTS + Change::MAX)),
            rate_hz: plugin.config.sample_rate,
        }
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

    /// Merges values and notes in time order.
    fn queue(&mut self, changes: &[Change], notes: &[InstrumentEvent]) {
        self.events.0.clear();
        let mut changes = changes.iter().peekable();
        let event = |change: &Change| value_event(change.offset, change.address, change.value);
        let notes = notes.iter().filter(|_| self.notes.is_some());
        for note in notes {
            while let Some(change) = changes.next_if(|change| change.offset <= note.offset) {
                self.events.0.extend(event(change));
            }
            self.events
                .0
                .extend(self.notes.and_then(|dialect| note_event(dialect, *note)));
        }
        self.events.0.extend(changes.filter_map(event));
    }
}

impl Render for ClapRender {
    type Stopped = StoppedPluginAudioProcessor<Handlers>;

    /// Starts rendering and reads the tail, both of which belong on this thread.
    fn start(&mut self) -> Result<(), String> {
        let started = match &mut self.processor {
            Some(processor) => processor.ensure_processing_started().map(|_| ()),
            None => Err(PluginInstanceError::DeactivatedPlugin),
        };
        started.map_err(|error| error.to_string())?;
        self.read_tail();
        Ok(())
    }

    fn stop(&mut self) -> Option<Self::Stopped> {
        self.processor
            .take()
            .map(PluginAudioProcessor::into_stopped)
    }

    fn resume(&mut self, stopped: Self::Stopped) {
        self.processor = Some(stopped.into());
    }

    fn reset(&mut self) {
        if let Some(processor) = &mut self.processor {
            processor.reset();
        }
    }

    fn flush(&mut self, changes: &[Change], driven: &[Driven]) {
        self.queue(changes, &[]);
        if let (Some(params), Some(processor)) = (self.params, &mut self.processor) {
            let mut changes = Changes {
                signals: &self.signals,
                driven,
            };
            params.flush_active(
                &mut processor.plugin_handle(),
                &InputEvents::from_buffer(&self.events),
                &mut OutputEvents::from_buffer(&mut changes),
            );
        }
    }

    fn process(
        &mut self,
        input: Input<'_>,
        signal: &mut [Vec<f32>; 2],
    ) -> Result<(), &'static str> {
        let block = input.block;
        let frames = block.frames as usize;
        self.queue(input.changes, input.notes);
        for (index, port) in self.inputs.iter_mut().enumerate() {
            let channels = port.len();
            for (channel, samples) in port.iter_mut().enumerate() {
                let samples = &mut samples[..frames];
                // A plug-in may write to its inputs, so an unconnected one is silenced again.
                match (signal.get(channel), input.side) {
                    (Some(source), _) if index == 0 && self.notes.is_none() => {
                        samples.copy_from_slice(&source[..frames]);
                    }
                    (_, Some(side)) if index == 1 && channels <= 2 => {
                        feed_side(samples, side, channel, channels);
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
        let transport = input
            .transport
            .and_then(|value| transport_at(value, block, self.rate_hz));
        let mut changes = Changes {
            signals: &self.signals,
            driven: input.driven,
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
        rendered.map_err(|_| "couldn’t process audio")?;
        for (target, samples) in signal.iter_mut().zip(&self.outputs[0]) {
            target[..frames].copy_from_slice(&samples[..frames]);
        }
        if self.signals.tail_changed.swap(false, AcqRel) {
            self.read_tail();
        }
        Ok(())
    }
}

/// The musical position at the first frame of `block`.
fn transport_at(value: Transport, block: Block, rate_hz: f64) -> Option<TransportEvent> {
    let position = value.position(block, rate_hz)?;
    let seconds = |frame: u64| SecondsTime::from_float(frame as f64 / rate_hz);
    let (loop_start, loop_end) = value.cycle.unwrap_or_default();
    let (first_frame, end_frame) = value.cycle_frames.unwrap_or_default();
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
        song_pos_beats: BeatTime::from_float(position.beat),
        song_pos_seconds: seconds(position.frame),
        tempo: value.tempo_bpm,
        tempo_inc: 0.,
        loop_start_beats: BeatTime::from_float(loop_start),
        loop_end_beats: BeatTime::from_float(loop_end),
        loop_start_seconds: seconds(first_frame),
        loop_end_seconds: seconds(end_frame),
        bar_start: BeatTime::from_float(position.bar_start_beat),
        bar_number: i32::try_from(position.bar_number).unwrap_or(i32::MAX),
        time_signature_numerator: value.numerator as u16,
        time_signature_denominator: value.denominator as u16,
    })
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
            // Four seconds in: the song was slower before the anchor.
            timeline_frame: 192_000,
            tempo_bpm: 120.,
            beat: 6.,
            bar_start_beat: 4.,
            bar_number: 1,
            next_beat_frames: 0,
            numerator: 4,
            denominator: 4,
            moving: true,
            recording: false,
            cycle: Some((4., 12.)),
            cycle_frames: Some((96_000, 384_000)),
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
        assert_eq!(event.song_pos_seconds.to_float(), 5.5);
        assert_eq!((event.bar_start.to_float(), event.bar_number), (8., 2));
        assert_eq!(event.loop_end_seconds.to_float(), 8.);
        assert!(event.flags.contains(TransportFlags::IS_PLAYING));
        assert!(event.flags.contains(TransportFlags::IS_LOOP_ACTIVE));

        let stopped = Transport {
            moving: false,
            cycle: None,
            cycle_frames: None,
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
