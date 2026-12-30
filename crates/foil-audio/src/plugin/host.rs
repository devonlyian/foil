//! The re-executed `foil-app` that loads plug-ins of one file format.
//!
//! The main thread owns the plug-ins and runs their timers. One thread serves the PCM stream and
//! is the only one that renders; another serves the editor stream. Both hand work to the main
//! thread and wait for it. The main thread never waits for them.

use std::{
    io,
    path::Path,
    sync::{Arc, Mutex, OnceLock, mpsc::sync_channel},
    thread::{self, ThreadId},
    time::{Duration, Instant},
};

use foil_registry::plugins::PluginRecord;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    window::WindowId,
};

use super::{
    Block, ChainConfig, InstrumentEvent, ParameterEvent, ParameterInfo, SettingsWire, Transport,
    UnitInfo, decode_state, encode_state,
    library::{FileUnit, HostScan},
    loopback,
    process::PROTOCOL_VERSION,
    protocol::{
        MAX_MIDI_EVENTS,
        server::{self, Kind},
    },
    stream::Stream,
};

mod unit;
mod window;

use unit::Renderer;
pub(super) use unit::{Change, Driven, MAX_VALUES, Signals, Unit};
use window::Edits;
pub(super) use window::{Extent, View};

/// How long the audio thread may leave a plug-in's request waiting while no audio is rendered.
const IDLE: Duration = Duration::from_millis(20);
const SETTLE: Duration = Duration::from_secs(1);
const EXIT_GRACE: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Serialize)]
pub(super) struct Failure {
    pub code: &'static str,
    pub unit: Option<usize>,
    pub detail: String,
}

impl Failure {
    pub fn unit(unit: usize, detail: impl Into<String>) -> Self {
        Self {
            code: "unit",
            unit: Some(unit),
            detail: detail.into(),
        }
    }

    pub fn missing(unit: usize, id: &str) -> Self {
        Self {
            code: "missing",
            ..Self::unit(unit, id)
        }
    }

    pub fn request(detail: impl Into<String>) -> Self {
        Self {
            code: "request",
            unit: None,
            detail: detail.into(),
        }
    }
}

/// What a plug-in format does on the main thread, for one plug-in.
pub(super) trait Format: Sized + 'static {
    /// The plug-in's right to render, while it does not.
    type Stopped: Send + 'static;
    type Render: Render<Stopped = Self::Stopped>;
    type View: View<Plugin = Self>;

    /// Reads what a file offers without creating any of its plug-ins.
    fn scan(path: &Path) -> Result<Vec<PluginRecord>, Failure>;

    /// Creates a plug-in with its default settings. It is activated later.
    fn load(
        spec: &FileUnit,
        config: ChainConfig,
        index: usize,
        signals: &Arc<Signals>,
        main: &MainThread<Self>,
    ) -> Result<Self, Failure>;

    fn name(&self) -> &str;
    fn version(&self) -> &str;
    /// Whether a sidechain can feed one of its inputs.
    fn has_sidechain(&self) -> bool;

    fn activate(&mut self) -> Result<Self::Stopped, String>;
    fn deactivate(&mut self, stopped: Self::Stopped);
    /// Fails if the plug-in's audio connections are not those that its renderer was made for.
    fn check_layout(&mut self) -> Result<(), String>;
    fn renderer(&self, stopped: Self::Stopped) -> Self::Render;
    /// Of the active plug-in.
    fn latency_frames(&mut self) -> u32;

    fn save(&mut self) -> Option<Vec<u8>>;
    fn restore(&mut self, settings: &[u8]) -> Option<()>;
    /// Sets values before the plug-in is activated.
    fn set_inactive(&mut self, values: &[(u64, f64)]);
    fn parameters(&mut self) -> Vec<ParameterInfo>;
    fn value(&mut self, address: u64) -> Option<f64>;

    /// Does what the plug-in asked for from another thread.
    fn run_callback(&mut self);
    /// Fires due timers and returns when the next one is due.
    fn run_timers(&mut self, now: Instant) -> Option<Instant>;
}

/// The half of a plug-in that lives on the audio thread. It never allocates while rendering.
pub(super) trait Render: Send + 'static {
    type Stopped;

    fn start(&mut self) -> Result<(), String>;
    fn stop(&mut self) -> Option<Self::Stopped>;
    fn resume(&mut self, stopped: Self::Stopped);
    fn reset(&mut self);
    /// Delivers changes while no audio is rendered.
    fn flush(&mut self, changes: &[Change], driven: &[Driven]);
    /// Renders one block in place. An instrument ignores and replaces `signal`.
    fn process(&mut self, input: Input<'_>, signal: &mut [Vec<f32>; 2])
    -> Result<(), &'static str>;
}

/// Everything one block brings, apart from its audio.
pub(super) struct Input<'a> {
    pub block: Block,
    pub transport: Option<Transport>,
    /// In time order. At the same time, a change comes before a note.
    pub changes: &'a [Change],
    pub driven: &'a [Driven],
    pub notes: &'a [InstrumentEvent],
    pub side: Option<&'a [Vec<f32>; 2]>,
}

/// Fills one channel of a side bus from the stereo sidechain. `channels` is the bus width, 1 or 2.
pub(super) fn feed_side(target: &mut [f32], side: &[Vec<f32>; 2], channel: usize, channels: usize) {
    if channels == 1 {
        for ((sample, left), right) in target.iter_mut().zip(&side[0]).zip(&side[1]) {
            *sample = (left + right) * 0.5;
        }
    } else {
        target.copy_from_slice(&side[channel][..target.len()]);
    }
}

type Task<F> = Box<dyn FnOnce(&mut Host<F>, &ActiveEventLoop) + Send>;

/// Sends work to the thread that owns the plug-ins.
pub(super) struct MainThread<F: Format>(Arc<Mutex<EventLoopProxy<Task<F>>>>);

impl<F: Format> Clone for MainThread<F> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<F: Format> MainThread<F> {
    fn post(&self, task: impl FnOnce(&mut Host<F>, &ActiveEventLoop) + Send + 'static) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .send_event(Box::new(task))
            .is_ok()
    }

    fn call<T: Send + 'static>(
        &self,
        task: impl FnOnce(&mut Host<F>, &ActiveEventLoop) -> T + Send + 'static,
    ) -> Result<T, Failure> {
        let (reply, result) = sync_channel(1);
        self.post(move |host, events| {
            if reply.send(task(host, events)).is_err() {
                eprintln!("A plug-in request ended before its result");
            }
        });
        // The task, and with it the sender, is dropped if the event loop has ended.
        result
            .recv()
            .map_err(|_| Failure::request("the plug-in host is closing"))
    }

    pub fn wake(&self) {
        self.post(|host, _| {
            host.units
                .iter_mut()
                .for_each(|unit| unit.plugin.run_callback())
        });
    }

    /// Runs `task` on a plug-in that is ready by then; one still being created is left out.
    pub fn post_to(&self, index: usize, task: impl FnOnce(&mut Unit<F>) + Send + 'static) -> bool {
        self.post(move |host, _| {
            if let Some(unit) = host.units.get_mut(index) {
                task(unit);
            }
        })
    }
}

struct Host<F: Format> {
    units: Vec<Unit<F>>,
}

impl<F: Format> Host<F> {
    fn unit(&mut self, index: usize) -> Result<&mut Unit<F>, Failure> {
        self.units
            .get_mut(index)
            .ok_or_else(|| Failure::request("unknown unit"))
    }

    fn retire(&mut self, stopped: Vec<Option<F::Stopped>>) {
        let mut stopped = stopped.into_iter();
        for unit in self.units.drain(..) {
            unit.retire(stopped.next().flatten());
        }
    }

    fn capture(&mut self) -> Result<(), Failure> {
        self.units.iter_mut().try_for_each(Unit::capture)
    }

    fn close_editor(&mut self, index: usize, events: &ActiveEventLoop) -> Result<(), Failure> {
        let unit = self.unit(index)?;
        let was_open = unit.has_editor();
        unit.close_editor()?;
        if was_open && !self.units.iter().any(Unit::has_editor) {
            leave(events);
        }
        Ok(())
    }
}

/// Hands the keyboard back to Foil once the last plug-in window is gone.
fn leave(_events: &ActiveEventLoop) {
    #[cfg(target_os = "macos")]
    winit::platform::macos::ActiveEventLoopExtMacOS::hide_application(_events);
}

impl<F: Format> ApplicationHandler<Task<F>> for Host<F> {
    fn resumed(&mut self, _: &ActiveEventLoop) {}

    fn user_event(&mut self, events: &ActiveEventLoop, task: Task<F>) {
        task(self, events);
    }

    fn window_event(&mut self, _: &ActiveEventLoop, window: WindowId, event: WindowEvent) {
        let Some(index) = self.units.iter().position(|unit| unit.owns(window)) else {
            return;
        };
        match event {
            WindowEvent::CloseRequested => self.units[index].request_close(),
            WindowEvent::Resized(size) => self.units[index].editor_resized(size),
            WindowEvent::ScaleFactorChanged {
                scale_factor,
                inner_size_writer,
            } => self.units[index].editor_rescaled(scale_factor, inner_size_writer),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        for index in 0..self.units.len() {
            if self.units[index].is_closing()
                && let Err(error) = self.close_editor(index, events)
            {
                eprintln!("A plug-in window stays open: {}", error.detail);
            }
        }
        let now = Instant::now();
        let next = self
            .units
            .iter_mut()
            .filter_map(|unit| unit.tick(now))
            .min();
        events.set_control_flow(next.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
}

/// Runs until the app closes the connection.
pub(super) fn run<F: Format>() -> Result<(), String> {
    let refused = |error: io::Error| format!("The plug-in host was not started by Foil: {error}");
    let [pcm, editor] = loopback::connect(&mut io::stdin().lock())
        .map_err(refused)?
        .map(Stream::Tcp);
    greet(&pcm).map_err(refused)?;
    // The app tells a crash from a normal end by how this process exits.
    std::panic::set_hook(Box::new(|_| std::process::abort()));
    let mut builder = EventLoop::<Task<F>>::with_user_event();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder
            .with_activation_policy(ActivationPolicy::Accessory)
            .with_activate_ignoring_other_apps(false)
            .with_default_menu(false);
    }
    let events = builder.build().map_err(|error| error.to_string())?;
    let main = MainThread(Arc::new(Mutex::new(events.create_proxy())));
    thread::Builder::new()
        .name("foil-plugin-audio".into())
        .spawn(move || serve(pcm, editor, &main))
        .map_err(|error| error.to_string())?;
    events
        .run_app(&mut Host::<F> { units: Vec::new() })
        .map_err(|error| error.to_string())
}

fn greet(pcm: &Stream) -> io::Result<()> {
    let request = server::request(pcm, server::header(pcm, None, || {})?.1)?;
    if request.op != "hello" || request.request_id != 1 || request.args != json!(PROTOCOL_VERSION) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    server::reply(pcm, "hello", 1, Ok::<_, Failure>(PROTOCOL_VERSION))
}

#[derive(Deserialize)]
struct Preparation {
    config: ChainConfig,
    units: Vec<FileUnit>,
}

struct Chain<F: Format> {
    renderers: Vec<Renderer<F>>,
    config: ChainConfig,
    instrument: bool,
    transport: Option<Transport>,
    generation: Option<u64>,
    sequence: Option<u64>,
    bytes: Vec<u8>,
    parameters: Vec<ParameterEvent>,
    notes: Vec<InstrumentEvent>,
    signal: [Vec<f32>; 2],
    /// The sidechain of the first unit, if the chain is keyed.
    side: Option<[Vec<f32>; 2]>,
    failed: Option<Failure>,
}

impl<F: Format> Chain<F> {
    fn prepare(
        args: Value,
        main: &MainThread<F>,
        audio_thread: &Arc<OnceLock<ThreadId>>,
    ) -> Result<(Self, Vec<UnitInfo>), Failure> {
        let Preparation { config, units } = serde_json::from_value(args)
            .ok()
            .filter(|preparation: &Preparation| {
                let units = &preparation.units;
                preparation.config.validate().is_ok()
                    && !units.is_empty()
                    && (units.len() == 1 || !units.iter().any(|unit| unit.instrument))
                    && !units.iter().skip(1).any(|unit| unit.sidechain)
                    && !units.iter().any(|unit| unit.instrument && unit.sidechain)
            })
            .ok_or_else(|| Failure::request("invalid render configuration"))?;
        let instrument = units[0].instrument;
        let keyed = units[0].sidechain;
        let mut renderers = Vec::with_capacity(units.len());
        let edits = Arc::<Edits>::default();
        let prepared = (|| {
            for (index, spec) in units.into_iter().enumerate() {
                let state = decode_state(&spec.settings.state)
                    .map_err(|_| Failure::unit(index, "couldn’t restore its saved settings"))?;
                let (owner, audio_thread) = (main.clone(), Arc::clone(audio_thread));
                let edits = Arc::clone(&edits);
                renderers.push(main.call(move |host, _| {
                    let (unit, renderer) =
                        Unit::new(&spec, &state, config, index, &owner, audio_thread, edits)?;
                    host.units.push(unit);
                    Ok(renderer)
                })??);
                renderers[index].start()?;
            }
            main.call(|host, _| host.units.iter().map(Unit::timing).collect())
        })();
        let infos = match prepared {
            Ok(infos) => infos,
            Err(error) => {
                release(renderers, main)?;
                return Err(error);
            }
        };
        let frames = config.max_frames as usize;
        let capacity = server::block_capacity(config.max_frames, instrument, keyed)
            .max(server::parameter_capacity(renderers.len()));
        let chain = Self {
            renderers,
            config,
            instrument,
            transport: None,
            generation: None,
            sequence: None,
            bytes: vec![0; capacity],
            parameters: Vec::new(),
            notes: Vec::with_capacity(MAX_MIDI_EVENTS),
            signal: std::array::from_fn(|_| vec![0.; frames]),
            side: keyed.then(|| std::array::from_fn(|_| vec![0.; frames])),
            failed: None,
        };
        Ok((chain, infos))
    }

    /// Handles what the plug-ins asked for between two messages.
    fn restart(&mut self, main: &MainThread<F>) {
        for renderer in &mut self.renderers {
            if !renderer.wants_restart() {
                continue;
            }
            let index = renderer.index;
            // The restart may be about a value that is still on its way.
            renderer.flush();
            let restarted = renderer
                .begin_restart()
                .ok_or_else(|| Failure::unit(index, "is not running"))
                .and_then(|stopped| main.call(move |host, _| host.unit(index)?.restart(stopped))?)
                .and_then(|stopped| renderer.resume(stopped));
            renderer.restarted();
            if let Err(error) = restarted {
                self.failed.get_or_insert(error);
            }
        }
    }

    fn idle(&mut self, main: &MainThread<F>) {
        self.restart(main);
        self.renderers.iter_mut().for_each(Renderer::flush);
    }

    /// Answers one block, or returns an error if the stream cannot be trusted any more.
    fn render(
        &mut self,
        pcm: &Stream,
        mut kind: Kind,
        mut length: usize,
        main: &MainThread<F>,
    ) -> io::Result<()> {
        let invalid = || io::Error::from(io::ErrorKind::InvalidData);
        let mut announced = None;
        self.parameters.clear();
        if kind == Kind::Parameters {
            let bytes = self.bytes.get_mut(..length).ok_or_else(invalid)?;
            server::read(pcm, bytes)?;
            let block = server::block(bytes).ok_or_else(invalid)?;
            if !server::parameters(bytes, block, self.renderers.len(), &mut self.parameters) {
                return Err(invalid());
            }
            announced = Some(block);
            (kind, length) = server::header(pcm, None, || {})?;
        }
        let bytes = self.bytes.get_mut(..length).ok_or_else(invalid)?;
        server::read(pcm, bytes)?;
        let block = server::block(bytes).ok_or_else(invalid)?;
        if announced.is_some_and(|announced| announced != block) {
            return Err(invalid());
        }
        let in_order = block.frames != 0
            && block.frames <= self.config.max_frames
            && self
                .generation
                .is_none_or(|current| current == block.generation)
            && self
                .sequence
                .is_none_or(|previous| previous < block.sequence);
        let read = match kind {
            Kind::Midi if self.instrument => server::notes(bytes, block, &mut self.notes),
            Kind::Pcm if !self.instrument => {
                server::samples(bytes, block, &mut self.signal, self.side.as_mut())
            }
            _ => false,
        };
        if !in_order || !read {
            return Err(invalid());
        }
        self.generation = Some(block.generation);
        self.sequence = Some(block.sequence);
        self.restart(main);
        match self.process(block) {
            Ok(()) => {
                let length = server::write_samples(&mut self.bytes, block, &self.signal);
                server::send(pcm, Kind::Output, &self.bytes[..length])
            }
            Err(error) => server::reply::<()>(pcm, "pcm", 0, Err(error)),
        }
    }

    fn process(&mut self, block: Block) -> Result<(), Failure> {
        if let Some(error) = self.failed.take() {
            return Err(error);
        }
        self.renderers
            .iter_mut()
            .enumerate()
            .try_for_each(|(index, renderer)| {
                renderer.process(
                    block,
                    self.transport,
                    &self.parameters,
                    &self.notes,
                    self.side.as_ref().filter(|_| index == 0),
                    &mut self.signal,
                )
            })
    }
}

fn release<F: Format>(renderers: Vec<Renderer<F>>, main: &MainThread<F>) -> Result<(), Failure> {
    let stopped = renderers.into_iter().map(|mut unit| unit.stop()).collect();
    main.call(move |host, _| host.retire(stopped))
}

fn serve<F: Format>(pcm: Stream, editor: Stream, main: &MainThread<F>) {
    let audio_thread = Arc::new(OnceLock::from(thread::current().id()));
    let mut chain = None;
    if let Err(error) = serve_pcm(&pcm, editor, main, &audio_thread, &mut chain) {
        eprintln!("The plug-in host lost its connection: {error}");
    }
    let stopped = chain
        .map_or_else(Vec::new, |chain: Chain<F>| chain.renderers)
        .into_iter()
        .map(|mut unit| unit.stop())
        .collect();
    main.post(move |host, events| {
        host.retire(stopped);
        events.exit();
    });
    // The main thread ends this process. A plug-in that hangs in its cleanup must not keep it.
    thread::sleep(EXIT_GRACE);
    std::process::exit(1);
}

fn serve_pcm<F: Format>(
    pcm: &Stream,
    editor: Stream,
    main: &MainThread<F>,
    audio_thread: &Arc<OnceLock<ThreadId>>,
    chain: &mut Option<Chain<F>>,
) -> io::Result<()> {
    let mut editor = Some(editor);
    let mut used = false;
    let mut previous = 1;
    loop {
        let (kind, length) = server::header(pcm, Some(IDLE), || {
            if let Some(chain) = chain {
                chain.idle(main);
            }
        })?;
        if kind != Kind::Control {
            let chain = chain.as_mut().ok_or(io::ErrorKind::InvalidData)?;
            chain.render(pcm, kind, length, main)?;
            continue;
        }
        let request = server::request(pcm, length)?;
        if request.request_id <= previous {
            return Err(io::ErrorKind::InvalidData.into());
        }
        previous = request.request_id;
        let op = request.op.as_str();
        let result = match (op, chain.as_mut()) {
            ("close", _) => {
                server::reply(pcm, op, previous, Ok::<_, Failure>(()))?;
                return Ok(());
            }
            ("scan", None) if !used => {
                used = true;
                serde_json::from_value::<HostScan>(request.args)
                    .map_err(|_| Failure::request("invalid scan"))
                    .and_then(|scan| main.call(move |_, _| F::scan(scan.path.as_ref()))?)
                    .map(|plugins| json!(plugins))
            }
            ("probe" | "prepare", None) if !used => {
                used = true;
                Chain::prepare(request.args, main, audio_thread).and_then(|(prepared, infos)| {
                    if op == "probe" {
                        release(prepared.renderers, main)?;
                        return Ok(json!(infos[0]));
                    }
                    let units = prepared
                        .renderers
                        .iter()
                        .map(|renderer| Arc::clone(&renderer.signals))
                        .collect::<Vec<_>>();
                    *chain = Some(prepared);
                    let (editor, main) = (editor.take(), main.clone());
                    if let Some(editor) = editor {
                        thread::Builder::new()
                            .name("foil-plugin-editor".into())
                            .spawn(move || serve_editor(&editor, &units, &main))
                            .map_err(|error| Failure::request(error.to_string()))?;
                    }
                    Ok(json!(infos))
                })
            }
            ("reset", Some(chain)) => match request.args["generation"].as_u64() {
                Some(generation) => {
                    chain.renderers.iter_mut().for_each(Renderer::reset);
                    chain.generation = Some(generation);
                    chain.sequence = None;
                    Ok(Value::Null)
                }
                None => Err(Failure::request("invalid generation")),
            },
            ("transport", Some(chain)) => serde_json::from_value::<Option<Transport>>(request.args)
                .ok()
                .filter(|transport| transport.is_none_or(|context| context.is_valid()))
                .map(|transport| {
                    chain.transport = transport;
                    Value::Null
                })
                .ok_or_else(|| Failure::request("invalid musical context")),
            _ => Err(Failure::request("unexpected plug-in host operation")),
        };
        server::reply(pcm, op, previous, result)?;
    }
}

#[derive(Deserialize)]
struct EditorArgs {
    #[serde(default)]
    unit: usize,
    action: Option<String>,
    state: Option<String>,
    #[serde(default)]
    own: Vec<(u64, f64)>,
    address: Option<u64>,
    value: Option<f64>,
    #[serde(default)]
    addresses: Vec<u64>,
}

fn serve_editor<F: Format>(editor: &Stream, units: &[Arc<Signals>], main: &MainThread<F>) {
    let mut previous = 0;
    let served = (|| loop {
        let (kind, length) = server::header(editor, None, || {})?;
        if kind != Kind::Control {
            return Err::<(), _>(io::Error::from(io::ErrorKind::InvalidData));
        }
        let request = server::request(editor, length)?;
        if request.request_id <= previous {
            return Err(io::ErrorKind::InvalidData.into());
        }
        previous = request.request_id;
        let result = serde_json::from_value(request.args)
            .map_err(|_| Failure::request("invalid editor request"))
            .and_then(|args| edit(&request.op, args, units, main));
        server::reply(editor, &request.op, previous, result)?;
    })();
    if let Err(error) = served
        && error.kind() != io::ErrorKind::UnexpectedEof
    {
        eprintln!("The plug-in host lost its editor connection: {error}");
    }
}

fn edit<F: Format>(
    op: &str,
    args: EditorArgs,
    units: &[Arc<Signals>],
    main: &MainThread<F>,
) -> Result<Value, Failure> {
    let index = args.unit;
    let signals = units
        .get(index)
        .ok_or_else(|| Failure::request("unknown unit"))?;
    if !matches!(args.action.as_deref(), Some("open" | "status" | "next")) {
        // What follows reads the settings, or ends something that does.
        if !wait_until(|| units.iter().all(|unit| unit.is_settled())) {
            eprintln!("A change in a plug-in window has not arrived yet");
        }
    }
    match (op, args.action.as_deref()) {
        ("parameter", None) => match (args.address, args.value) {
            (None, None) => main
                .call(move |host, _| Ok(host.unit(index)?.parameters()))?
                .map(|list| json!(list)),
            (Some(address), Some(value)) => {
                let ticket = main.call(move |host, _| {
                    let unit = host.unit(index)?;
                    unit.capture()?;
                    unit.set_value(address, value)
                })??;
                applied(signals, index, ticket)?;
                settle(signals);
                main.call(move |host, _| {
                    let unit = host.unit(index)?;
                    unit.observed()?;
                    unit.plugin
                        .value(address)
                        .map(|value| json!(value))
                        .ok_or_else(|| Failure::unit(index, "returned an invalid value"))
                })?
            }
            _ => Err(Failure::request("invalid parameter request")),
        },
        ("state", None) => match args.state {
            None => {
                let state = main.call(move |host, _| host.unit(index)?.save())??;
                encode_state(&state)
                    .map(Value::String)
                    .map_err(|_| Failure::unit(index, "couldn’t save its settings"))
            }
            Some(state) => {
                let state = decode_state(&state)
                    .map_err(|_| Failure::unit(index, "couldn’t restore its saved settings"))?;
                let own = args.own;
                let paused = main.call(move |host, _| {
                    let unit = host.unit(index)?;
                    unit.capture()?;
                    if unit.has_edits() {
                        return Err(Failure::unit(
                            index,
                            "has changes the project must apply before restoring its settings",
                        ));
                    }
                    unit.is_driven().then(|| unit.pause()).transpose()
                })??;
                if let Some(ticket) = paused {
                    applied(signals, index, ticket)?;
                }
                signals.report_delay(true);
                let restored = main
                    .call(move |host, _| host.unit(index)?.restore(&state))
                    .flatten()
                    .and_then(|ticket| {
                        let shown = applied(signals, index, ticket);
                        let resumed = main.call(move |host, _| host.unit(index)?.resume(&own))?;
                        applied(signals, index, resumed?).and(shown)
                    });
                settle(signals);
                signals.report_delay(false);
                restored?;
                main.call(move |host, _| {
                    let unit = host.unit(index)?;
                    unit.observed()?;
                    Ok(json!(unit.timing()))
                })?
            }
        },
        ("automation", None) => {
            let (missing, ticket) = main.call(move |host, _| {
                let unit = host.unit(index)?;
                unit.capture()?;
                unit.drive(&args.addresses)
            })??;
            applied(signals, index, ticket)?;
            settle(signals);
            main.call(move |host, _| host.unit(index)?.observed())??;
            Ok(json!(missing))
        }
        ("editor", Some("open")) => {
            let ticket = signals.panel().begin();
            if let Some(ticket) = ticket {
                main.post(move |host, events| {
                    if let Ok(unit) = host.unit(index) {
                        unit.open_editor(ticket, events);
                    }
                });
            }
            Ok(Value::Null)
        }
        ("editor", Some("status")) => signals.panel().status(index).map(|status| json!(status)),
        ("editor", Some("close")) => main
            .call(move |host, events| host.close_editor(index, events))?
            .map(|()| Value::Null),
        ("editor", Some("flush")) => main.call(|host, _| host.capture())?.map(|()| Value::Null),
        ("editor", Some("finish")) => {
            main.call(|host, events| {
                host.capture()?;
                (0..host.units.len()).try_for_each(|index| host.close_editor(index, events))
            })??;
            if signals.edits.is_empty() {
                Ok(Value::Null)
            } else {
                Err(Failure::request(
                    "the project must apply the plug-in changes before closing",
                ))
            }
        }
        ("editor", Some("next")) => {
            let Some(edit) = signals.edits.pop() else {
                let errors = units
                    .iter()
                    .find_map(|unit| unit.panel().capture_error.clone());
                return errors.map_or(Ok(Value::Null), Err);
            };
            let state = encode_state(&edit.state)
                .map_err(|_| Failure::unit(edit.unit, "couldn’t save its settings"))?;
            let settings = SettingsWire {
                state,
                own: edit.own,
            };
            Ok(json!(StateEventReply {
                unit: edit.unit,
                settings,
                timing: edit.timing,
            }))
        }
        _ => Err(Failure::request("unexpected editor operation")),
    }
}

#[derive(Serialize)]
struct StateEventReply {
    unit: usize,
    #[serde(flatten)]
    settings: SettingsWire,
    timing: UnitInfo,
}

fn applied(signals: &Signals, index: usize, ticket: u64) -> Result<(), Failure> {
    wait_until(|| signals.value_applied(ticket))
        .then_some(())
        .ok_or_else(|| Failure::unit(index, "didn’t apply the value in time"))
}

/// Lets the audio thread finish a restart that a change caused, so that its latency is current.
fn settle(signals: &Signals) {
    if !wait_until(|| !signals.restarting()) {
        eprintln!("A plug-in restart is still pending");
    }
}

fn wait_until(done: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + SETTLE;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(1));
    }
    true
}
