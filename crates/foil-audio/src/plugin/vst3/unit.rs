//! One loaded VST3 plug-in.

use std::{
    cell::Cell,
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc, OnceLock,
        atomic::{
            AtomicBool, AtomicU64,
            Ordering::{AcqRel, Acquire, Relaxed, Release},
        },
    },
    time::{Duration, Instant},
};

use foil_project::session::{
    automation::MAX_DEVICE_CURVES,
    routing::{MAX_PLUGIN_STATE_BYTES, Vst3Class},
};
use foil_registry::plugins::PluginRecord;
use vst3::Steinberg::Vst::{
    Chord, Event,
    Event_::EventTypes_::{kNoteOffEvent, kNoteOnEvent},
    Event__type0, FrameRate, NoteOffEvent, NoteOnEvent,
    ParameterInfo_::ParameterFlags_::{kCanAutomate, kIsHidden, kIsReadOnly},
    ProcessContext,
    ProcessContext_::StatesAndFlags_::*,
};
use vst3::{ComPtr, Steinberg::IPlugView};

use super::{
    super::{
        Block, ChainConfig, InstrumentEvent, ParameterInfo, Transport,
        host::{
            Change, Driven, Failure, Format, Input, MAX_VALUES, MainThread, Render, Signals,
            feed_side,
        },
        library::FileUnit,
        protocol::MAX_MIDI_EVENTS,
    },
    com::{CHANNELS, CONTROLLERS, Capacity, Layout, Parameter, Plugin, Processor, number},
    module::Module,
    objects::{Handler, Point},
    view::{Frame, Vst3View},
};

const MAX_CHANNELS: u32 = 256;
const MAX_GROUP_DEPTH: usize = 8;
/// How often the controls follow what the blocks changed.
const FOLLOW: Duration = Duration::from_millis(33);
/// Marks settings that hold both halves of a plug-in, each after its length.
const STATE: &[u8; 4] = b"FV3\x01";
const RETRY: &str = "changed its audio connections. Retry the device.";

/// What a plug-in asked for, from whichever thread.
pub(super) struct Asked {
    pub signals: Arc<Signals>,
    /// It wants to be created again, which only preparing the device does.
    pub reload: AtomicBool,
    pub remap: AtomicBool,
    /// Its controls show other values than before, without saying which.
    pub reread: AtomicBool,
    /// Set once the plug-in is there to say what parameters it has.
    values: OnceLock<Arc<Values>>,
}

impl Asked {
    pub fn changed(&self) {
        self.signals.changes.fetch_add(1, Relaxed);
    }

    /// Passes on a value that the user set in the plug-in's window. The half that renders does not
    /// hear of it in any other way. Returns whether the parameter is known.
    pub fn edited(&self, id: u32, value: f64) -> bool {
        let Some(values) = self.values.get() else {
            return false;
        };
        let Some(slot) = values.get(id).filter(|_| value.is_finite()) else {
            return false;
        };
        if self.signals.is_driven(id.into()) {
            // The curve decides, so the control goes back to where the curve is.
            values.show_again(slot);
        } else if values.edit(slot, value.clamp(0., 1.)) {
            self.signals.edit_made();
            self.changed();
        }
        true
    }
}

/// The last value of a parameter that the audio thread knows of, from 0 to 1.
struct Slot {
    id: u32,
    steps: u32,
    /// A display, such as a meter, whose moves are not edits.
    is_display: bool,
    value: AtomicU64,
    /// The controls have not been told yet.
    moved: AtomicBool,
    /// The controls set the value, and the audio thread has not been told yet.
    edited: AtomicBool,
}

/// Values on their way between the audio thread and the controls, by ID. Writing one never waits,
/// and a value that was not read in time is replaced by the next.
struct Values {
    slots: Box<[Slot]>,
    moved: AtomicBool,
    edited: AtomicBool,
}

impl Values {
    fn new(plugin: &Plugin) -> Self {
        let mut slots: Vec<_> = plugin
            .parameters()
            .into_iter()
            .map(|parameter| Slot {
                id: parameter.id,
                steps: parameter.steps,
                is_display: parameter.flags & kIsReadOnly != 0,
                value: AtomicU64::new(plugin.value(parameter.id).unwrap_or_default().to_bits()),
                moved: AtomicBool::new(false),
                edited: AtomicBool::new(false),
            })
            .collect();
        slots.sort_unstable_by_key(|slot| slot.id);
        Self {
            slots: slots.into(),
            moved: AtomicBool::new(false),
            edited: AtomicBool::new(false),
        }
    }

    fn get(&self, id: u32) -> Option<&Slot> {
        let index = self.slots.binary_search_by_key(&id, |slot| slot.id).ok()?;
        Some(&self.slots[index])
    }

    /// Returns whether `value` is new.
    fn put(&self, slot: &Slot, value: f64) -> bool {
        if slot.value.swap(value.to_bits(), Relaxed) == value.to_bits() {
            return false;
        }
        self.show_again(slot);
        true
    }

    fn show_again(&self, slot: &Slot) {
        slot.moved.store(true, Release);
        self.moved.store(true, Release);
    }

    /// The other direction of [`Self::put`].
    fn edit(&self, slot: &Slot, value: f64) -> bool {
        if slot.value.swap(value.to_bits(), Relaxed) == value.to_bits() {
            return false;
        }
        slot.edited.store(true, Release);
        self.edited.store(true, Release);
        true
    }

    fn take_edits(&self, mut set: impl FnMut(u32, f64)) {
        if !self.edited.swap(false, AcqRel) {
            return;
        }
        for slot in &self.slots {
            if slot.edited.swap(false, AcqRel) {
                set(slot.id, f64::from_bits(slot.value.load(Relaxed)));
            }
        }
    }

    fn take(&self, mut show: impl FnMut(u32, f64)) {
        if !self.moved.swap(false, AcqRel) {
            return;
        }
        for slot in &self.slots {
            if slot.moved.swap(false, AcqRel) {
                show(slot.id, f64::from_bits(slot.value.load(Relaxed)));
            }
        }
    }

    fn reset(&self, plugin: &Plugin) {
        for slot in &self.slots {
            slot.value
                .store(plugin.value(slot.id).unwrap_or_default().to_bits(), Relaxed);
        }
    }
}

/// The parameter that each controller of each MIDI channel moves.
struct Mapping(Box<[AtomicU64]>);

impl Mapping {
    const NONE: u64 = u64::MAX;

    fn new() -> Self {
        Self(
            (0..CHANNELS * CONTROLLERS)
                .map(|_| AtomicU64::new(Self::NONE))
                .collect(),
        )
    }

    fn read(&self, plugin: &Plugin) {
        for (index, slot) in self.0.iter().enumerate() {
            let id = plugin.assigned(index / CONTROLLERS, index % CONTROLLERS);
            slot.store(id.map_or(Self::NONE, u64::from), Relaxed);
        }
    }

    fn get(&self, channel: u8, controller: u8) -> Option<u32> {
        let index = usize::from(channel) * CONTROLLERS + usize::from(controller);
        u32::try_from(self.0.get(index)?.load(Relaxed)).ok()
    }

    fn has(&self, id: u32) -> bool {
        self.0
            .iter()
            .any(|slot| slot.load(Relaxed) == u64::from(id))
    }
}

/// Foil counts the steps of a stepped parameter, and VST3 divides them over 0 to 1.
fn to_normalized(steps: u32, value: f64) -> f64 {
    let value = if steps == 0 {
        value
    } else {
        value / f64::from(steps)
    };
    value.clamp(0., 1.)
}

fn from_normalized(steps: u32, value: f64) -> f64 {
    if steps == 0 {
        value
    } else {
        let steps = f64::from(steps);
        (value * (steps + 1.)).floor().clamp(0., steps)
    }
}

pub(super) struct Vst3 {
    plugin: Plugin,
    name: String,
    version: String,
    asked: Arc<Asked>,
    index: usize,
    main: MainThread<Self>,
    config: ChainConfig,
    instrument: bool,
    layout: Layout,
    values: Arc<Values>,
    mapping: Arc<Mapping>,
    /// Values that wait for the first block, because only a block can bring them.
    initial: Vec<Change>,
    active: bool,
    next: Instant,
    /// The plug-in's code, which has to outlive all of the above.
    _module: Module,
}

fn layout(plugin: &Plugin, instrument: bool) -> Result<Layout, &'static str> {
    let layout = plugin
        .layout()
        .ok_or("doesn’t describe its audio connections")?;
    if layout.outputs.first() != Some(&2) || !instrument && layout.inputs.first() != Some(&2) {
        return Err(if instrument {
            "needs stereo output"
        } else {
            "needs stereo input and output"
        });
    }
    let total = |buses: &[u32]| {
        buses
            .iter()
            .fold(0_u32, |sum, &count| sum.saturating_add(count))
    };
    if total(&layout.inputs) > MAX_CHANNELS || total(&layout.outputs) > MAX_CHANNELS {
        return Err("has more than 256 audio channels");
    }
    if instrument && !layout.has_notes {
        return Err("can’t receive notes");
    }
    Ok(layout)
}

/// Puts both halves of the settings into one.
fn join(parts: [&[u8]; 2]) -> Option<Vec<u8>> {
    let length = STATE.len() + parts.iter().map(|part| 4 + part.len()).sum::<usize>();
    if length > MAX_PLUGIN_STATE_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(length);
    bytes.extend_from_slice(STATE);
    for part in parts {
        bytes.extend_from_slice(&u32::try_from(part.len()).ok()?.to_le_bytes());
        bytes.extend_from_slice(part);
    }
    Some(bytes)
}

fn split(settings: &[u8]) -> Option<[&[u8]; 2]> {
    let mut rest = settings.strip_prefix(STATE)?;
    let mut parts = [&[][..]; 2];
    for part in &mut parts {
        let (length, bytes) = rest.split_first_chunk()?;
        (*part, rest) = bytes.split_at_checked(u32::from_le_bytes(*length) as usize)?;
    }
    rest.is_empty().then_some(parts)
}

impl Vst3 {
    /// Shows in the controls what the blocks changed.
    fn follow(&self) {
        self.values
            .take(|id, value| self.plugin.show_value(id, value));
    }

    pub fn view(&self) -> Option<ComPtr<IPlugView>> {
        self.plugin.view()
    }

    pub fn frame(&self) -> Frame {
        Frame {
            index: self.index,
            main: self.main.clone(),
            main_thread: self.asked.signals.main_thread,
            resizing: Cell::new(false),
        }
    }

    fn steps(&self, id: u32) -> u32 {
        self.values.get(id).map_or(0, |slot| slot.steps)
    }

    fn info(&self, parameter: Parameter, groups: &BTreeMap<i32, (i32, String)>) -> ParameterInfo {
        let mut path = Vec::new();
        let mut group = parameter.group;
        while let Some((parent, name)) = groups.get(&group)
            && path.len() < MAX_GROUP_DEPTH
        {
            path.push(name.as_str());
            group = *parent;
        }
        path.reverse();
        let has = |flag| parameter.flags & flag != 0;
        ParameterInfo {
            address: parameter.id.into(),
            group: path.join("/"),
            name: parameter.name,
            // Values are not in the unit that the plug-in names.
            unit: String::new(),
            unit_id: 0,
            minimum: 0.,
            maximum: f64::from(parameter.steps.max(1)),
            step: (parameter.steps != 0).then_some(1.),
            writable: !has(kIsReadOnly),
            automatable: has(kCanAutomate) && !has(kIsReadOnly | kIsHidden),
            value: self
                .plugin
                .value(parameter.id)
                .map(|value| from_normalized(parameter.steps, value)),
        }
    }
}

impl Format for Vst3 {
    type Stopped = Player;
    type Render = Vst3Render;
    type View = Vst3View;

    fn scan(path: &Path) -> Result<Vec<PluginRecord>, Failure> {
        let module = Module::load(path).map_err(Failure::request)?;
        Ok(module.factory.plugins())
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
        let module = Module::load(Path::new(&spec.path)).map_err(|detail| fail(&detail))?;
        let class: Vst3Class = spec.id.parse().map_err(|_| missing())?;
        let record = module
            .factory
            .plugins()
            .into_iter()
            .find(|plugin| plugin.id == spec.id)
            .ok_or_else(missing)?;
        let asked = Arc::new(Asked {
            signals: Arc::clone(signals),
            reload: AtomicBool::new(false),
            remap: AtomicBool::new(true),
            reread: AtomicBool::new(false),
            values: OnceLock::new(),
        });
        let handler = Handler {
            asked: Arc::clone(&asked),
            main: main.clone(),
        };
        let plugin = Plugin::new(&module.factory, class, handler).map_err(fail)?;
        plugin.arrange(spec.instrument, spec.sidechain);
        let layout = layout(&plugin, spec.instrument).map_err(fail)?;
        let values = Arc::clone(asked.values.get_or_init(|| Arc::new(Values::new(&plugin))));
        Ok(Self {
            name: if record.name.is_empty() {
                record.id
            } else {
                record.name
            },
            version: record.version,
            asked,
            index,
            main: main.clone(),
            config,
            instrument: spec.instrument,
            layout,
            values,
            mapping: Arc::new(Mapping::new()),
            initial: Vec::new(),
            active: false,
            next: Instant::now(),
            plugin,
            _module: module,
        })
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn has_sidechain(&self) -> bool {
        !self.instrument && self.layout.side_channels().is_some()
    }

    fn activate(&mut self) -> Result<Player, String> {
        self.run_callback();
        self.follow();
        let ChainConfig {
            rate_hz,
            max_frames,
            offline,
        } = self.config;
        self.plugin.activate(rate_hz, max_frames, offline)?;
        self.active = true;
        // Whatever it asked for until now is read below, and asking again now would never end.
        self.asked.signals.restart.store(false, Release);
        self.check_layout()?;
        let capacity = Capacity {
            points: Change::MAX + MAX_MIDI_EVENTS + self.values.slots.len(),
            // The driven ones, those set by hand or by a controller, and all of them in the window.
            parameters: MAX_DEVICE_CURVES
                + MAX_VALUES
                + CHANNELS * CONTROLLERS
                + self.values.slots.len(),
            notes: MAX_MIDI_EVENTS + CHANNELS * KEYS,
        };
        let mut player = Player {
            processor: Processor::new(
                self.plugin.processor(),
                &self.layout,
                max_frames,
                offline,
                &capacity,
            ),
            asked: Arc::clone(&self.asked),
            values: Arc::clone(&self.values),
            mapping: Arc::clone(&self.mapping),
            points: Vec::with_capacity(capacity.points),
            edits: 0,
            held: [0; KEYS],
            release: false,
            instrument: self.instrument,
            side_channels: self.layout.side_channels().unwrap_or(0) as usize,
            rate_hz: rate_hz.into(),
        };
        // Some plug-ins tell their controls about restored settings only from a block.
        player.processor.set_processing(true);
        player.deliver(&std::mem::take(&mut self.initial));
        player.report(|_| {});
        player.processor.set_processing(false);
        self.follow();
        Ok(player)
    }

    fn deactivate(&mut self, player: Player) {
        drop(player);
        self.plugin.deactivate();
        self.active = false;
    }

    fn check_layout(&mut self) -> Result<(), String> {
        if self.asked.reload.load(Acquire) {
            return Err("has to be loaded again. Retry the device.".into());
        }
        if layout(&self.plugin, self.instrument)? != self.layout {
            return Err(RETRY.into());
        }
        Ok(())
    }

    fn renderer(&self, player: Player) -> Vst3Render {
        Vst3Render(Some(player))
    }

    fn latency_frames(&mut self) -> u32 {
        self.plugin.latency_frames()
    }

    fn save(&mut self) -> Option<Vec<u8>> {
        self.follow();
        join([
            &self.plugin.component_state()?,
            &self.plugin.controller_state()?,
        ])
    }

    fn restore(&mut self, settings: &[u8]) -> Option<()> {
        let [component, controller] = split(settings)?;
        self.follow();
        if !component.is_empty() {
            if !self.plugin.set_component_state(component.to_vec()) {
                return None;
            }
            self.plugin.show_component_state(component.to_vec());
        }
        if !controller.is_empty() {
            self.plugin.set_controller_state(controller.to_vec());
        }
        self.values.reset(&self.plugin);
        Some(())
    }

    fn set_inactive(&mut self, values: &[(u64, f64)]) {
        for &(address, value) in values {
            if let Ok(id) = u32::try_from(address) {
                self.plugin
                    .show_value(id, to_normalized(self.steps(id), value));
                self.initial.push(Change {
                    offset: 0,
                    address,
                    value,
                });
            }
        }
    }

    fn parameters(&mut self) -> Vec<ParameterInfo> {
        self.follow();
        let groups = self
            .plugin
            .groups()
            .into_iter()
            // The root holds everything, so its name says nothing.
            .filter(|group| group.id != 0)
            .map(|group| (group.id, (group.parent, group.name)))
            .collect();
        self.plugin
            .parameters()
            .into_iter()
            // Some plug-ins have one parameter for each controller of each channel.
            .filter(|parameter| {
                parameter.flags & kCanAutomate != 0 || !self.mapping.has(parameter.id)
            })
            .map(|parameter| self.info(parameter, &groups))
            .collect()
    }

    fn value(&mut self, address: u64) -> Option<f64> {
        self.follow();
        let id = u32::try_from(address).ok()?;
        Some(from_normalized(self.steps(id), self.plugin.value(id)?))
    }

    fn run_callback(&mut self) {
        if self.asked.remap.swap(false, AcqRel) {
            self.mapping.read(&self.plugin);
        }
        if self.asked.reread.swap(false, AcqRel) {
            self.values.reset(&self.plugin);
        }
    }

    fn run_timers(&mut self, now: Instant) -> Option<Instant> {
        if now >= self.next {
            self.follow();
            self.next = now + FOLLOW;
        }
        Some(self.next)
    }
}

impl Drop for Vst3 {
    fn drop(&mut self) {
        if self.active {
            self.plugin.deactivate();
        }
    }
}

const KEYS: usize = 128;

/// Everything about a plug-in that rendering needs, in one place while it does not render.
pub(super) struct Player {
    processor: Processor,
    asked: Arc<Asked>,
    values: Arc<Values>,
    mapping: Arc<Mapping>,
    points: Vec<Point>,
    /// The count of edits in the window that `points` includes.
    edits: u64,
    /// The channels on which each key sounds, one bit each.
    held: [u16; KEYS],
    /// The keys above must end before the next block, because nothing else will end them.
    release: bool,
    instrument: bool,
    /// The width of the second input bus, or 0 without one that a sidechain can feed.
    side_channels: usize,
    rate_hz: f64,
}

fn event(offset: u32, is_on: bool, channel: i16, pitch: i16, velocity: f32) -> Event {
    let (kind, note) = if is_on {
        let note = NoteOnEvent {
            channel,
            pitch,
            tuning: 0.,
            velocity,
            length: 0,
            noteId: -1,
        };
        (kNoteOnEvent, Event__type0 { noteOn: note })
    } else {
        let note = NoteOffEvent {
            channel,
            pitch,
            velocity,
            noteId: -1,
            tuning: 0.,
        };
        (kNoteOffEvent, Event__type0 { noteOff: note })
    };
    Event {
        busIndex: 0,
        sampleOffset: offset as i32,
        ppqPosition: 0.,
        flags: 0,
        r#type: number(kind),
        __field0: note,
    }
}

impl Player {
    fn queue(&mut self, changes: &[Change], notes: &[InstrumentEvent]) {
        self.points.clear();
        self.edits = self.asked.signals.edits_made();
        self.values.take_edits(|id, value| {
            self.points.push(Point {
                id,
                value,
                is_shown: true,
                ..Point::default()
            });
        });
        for change in changes {
            if let Ok(id) = u32::try_from(change.address) {
                let steps = self.values.get(id).map_or(0, |slot| slot.steps);
                self.points.push(Point {
                    id,
                    offset: change.offset as i32,
                    value: to_normalized(steps, change.value),
                    ..Point::default()
                });
            }
        }
        self.processor.notes.clear();
        if std::mem::take(&mut self.release) {
            for (pitch, channels) in self.held.iter_mut().enumerate() {
                let channels = std::mem::take(channels);
                for channel in (0..16).filter(|channel| channels & 1 << channel != 0) {
                    let note = event(0, false, channel, pitch as i16, 0.);
                    self.processor.notes.push(note);
                }
            }
        }
        if self.instrument {
            notes.iter().for_each(|note| self.play(note));
        }
        for (order, point) in self.points.iter_mut().enumerate() {
            point.order = order as u32;
        }
        self.points
            .sort_unstable_by_key(|point| (point.id, point.offset, point.order));
        self.processor.changes.fill(&self.points);
    }

    fn play(&mut self, note: &InstrumentEvent) {
        let message = note.message;
        let channel = message.status & 15;
        let (kind, data) = (message.status & 0xf0, f64::from(message.data2) / 127.);
        if kind == 0xb0 {
            // Without a parameter for it, VST3 has no way to pass a controller on.
            if let Some(id) = self.mapping.get(channel, message.data1) {
                self.points.push(Point {
                    id,
                    offset: note.offset as i32,
                    value: data,
                    ..Point::default()
                });
            }
            return;
        }
        let is_on = kind == 0x90 && message.data2 != 0;
        let Some(held) = self.held.get_mut(usize::from(message.data1)) else {
            return;
        };
        if is_on {
            *held |= 1 << channel;
        } else {
            *held &= !(1 << channel);
        }
        self.processor.notes.push(event(
            note.offset,
            is_on,
            channel.into(),
            message.data1.into(),
            data as f32,
        ));
    }
    fn run(&mut self, frames: usize, context: &mut ProcessContext) -> bool {
        let rendered = self.processor.process(frames, context);
        self.asked.signals.edits_taken(self.edits);
        rendered
    }

    /// Passes values on without rendering.
    fn deliver(&mut self, changes: &[Change]) {
        self.queue(changes, &[]);
        let mut context = context(self.rate_hz, 0);
        if !self.run(0, &mut context) {
            eprintln!("The plug-in did not take a value between two blocks");
        }
    }

    /// Tells the controls about every value of this block, and calls `moved` for each parameter
    /// that the plug-in moved by itself.
    fn report(&self, moved: impl Fn(&Slot)) {
        for point in self.points.iter().filter(|point| !point.is_shown) {
            if let Some(slot) = self.values.get(point.id) {
                self.values.put(slot, point.value);
            }
        }
        for (id, value) in self.processor.moved.iter() {
            if let Some(slot) = self.values.get(id)
                && self.values.put(slot, value)
            {
                moved(slot);
            }
        }
    }

    /// Counts what the plug-in changed by itself. A driven parameter only follows its curve.
    fn count_moves(&self, driven: &[Driven]) {
        self.report(|slot| {
            if !slot.is_display && !Driven::contains(driven, slot.id.into()) {
                self.asked.changed();
            }
        });
    }
}

pub(super) struct Vst3Render(Option<Player>);

impl Render for Vst3Render {
    type Stopped = Player;

    fn start(&mut self) -> Result<(), String> {
        let player = self.0.as_ref().ok_or("is not running")?;
        player.processor.set_processing(true);
        let tail = player.processor.tail_frames();
        player.asked.signals.tail_frames.store(tail, Release);
        Ok(())
    }

    fn stop(&mut self) -> Option<Player> {
        let player = self.0.take()?;
        player.processor.set_processing(false);
        Some(player)
    }

    fn resume(&mut self, player: Player) {
        self.0 = Some(player);
    }

    /// Turning the processing off and on is how VST3 clears what a plug-in still sounds.
    fn reset(&mut self) {
        if let Some(player) = &mut self.0 {
            player.processor.set_processing(false);
            player.processor.set_processing(true);
            player.release = true;
        }
    }

    fn flush(&mut self, changes: &[Change], driven: &[Driven]) {
        if let Some(player) = &mut self.0 {
            player.deliver(changes);
            player.count_moves(driven);
        }
    }

    fn process(
        &mut self,
        input: Input<'_>,
        signal: &mut [Vec<f32>; 2],
    ) -> Result<(), &'static str> {
        let player = self.0.as_mut().ok_or("is not running")?;
        let frames = input.block.frames as usize;
        player.queue(input.changes, input.notes);
        for (index, samples) in player.processor.inputs().iter_mut().enumerate() {
            let samples = &mut samples[..frames];
            // A plug-in may write to its inputs, so an unconnected one is silenced again.
            match (signal.get(index), input.side) {
                (Some(source), _) if !player.instrument => {
                    samples.copy_from_slice(&source[..frames]);
                }
                // The second bus follows the two channels of the main one.
                (_, Some(side))
                    if !player.instrument && (2..2 + player.side_channels).contains(&index) =>
                {
                    feed_side(samples, side, index - 2, player.side_channels);
                }
                _ => samples.fill(0.),
            }
        }
        let mut context = context(player.rate_hz, input.block.first_frame);
        if let Some(transport) = input.transport {
            locate(&mut context, transport, input.block);
        }
        if !player.run(frames, &mut context) {
            return Err("couldn’t process audio");
        }
        for (target, samples) in signal.iter_mut().zip(player.processor.outputs()) {
            target[..frames].copy_from_slice(&samples[..frames]);
        }
        player.count_moves(input.driven);
        Ok(())
    }
}

/// What a plug-in is told when no song is known.
fn context(rate_hz: f64, frame: u64) -> ProcessContext {
    ProcessContext {
        state: number(kContTimeValid),
        sampleRate: rate_hz,
        projectTimeSamples: frame as i64,
        systemTime: 0,
        continousTimeSamples: frame as i64,
        projectTimeMusic: 0.,
        barPositionMusic: 0.,
        cycleStartMusic: 0.,
        cycleEndMusic: 0.,
        tempo: 120.,
        timeSigNumerator: 4,
        timeSigDenominator: 4,
        chord: Chord {
            keyNote: 0,
            rootNote: 0,
            chordMask: 0,
        },
        smpteOffsetSubframes: 0,
        frameRate: FrameRate {
            framesPerSecond: 0,
            flags: 0,
        },
        samplesToNextClock: 0,
    }
}

/// Adds the musical position at the first frame of `block`.
fn locate(context: &mut ProcessContext, transport: Transport, block: Block) {
    let Some((beat, bar)) = transport.position(block, context.sampleRate) else {
        return;
    };
    let mut state =
        kContTimeValid | kTempoValid | kProjectTimeMusicValid | kBarPositionValid | kTimeSigValid;
    if transport.moving {
        state |= kPlaying;
    }
    if transport.recording {
        state |= kRecording;
    }
    if let Some((start, end)) = transport.cycle {
        state |= kCycleActive | kCycleValid;
        context.cycleStartMusic = start;
        context.cycleEndMusic = end;
    }
    context.state = number(state);
    context.projectTimeSamples =
        (beat * 60. / transport.tempo_bpm * context.sampleRate).round() as i64;
    context.projectTimeMusic = beat;
    context.barPositionMusic = bar;
    context.tempo = transport.tempo_bpm;
    context.timeSigNumerator = transport.numerator as i32;
    context.timeSigDenominator = transport.denominator as i32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_halves_of_the_settings_survive() {
        for parts in [
            [&b"sound"[..], b"window"],
            [b"", b"window"],
            [b"sound", b""],
        ] {
            assert_eq!(split(&join(parts).unwrap()), Some(parts));
        }
        let bytes = join([b"sound", b"window"]).unwrap();
        assert_eq!(split(&bytes[..bytes.len() - 1]), None);
        assert_eq!(split(&[&bytes[..], b"x"].concat()), None);
        assert_eq!(split(b"sound"), None);
        assert_eq!(
            split(&[&STATE[..], &u32::MAX.to_le_bytes(), b"x"].concat()),
            None
        );
        assert_eq!(join([&vec![0; MAX_PLUGIN_STATE_BYTES], b""]), None);
    }

    #[test]
    fn each_step_of_a_parameter_has_its_own_value() {
        for steps in [1, 3, 127] {
            for step in 0..=steps {
                let value = to_normalized(steps, step.into());
                assert_eq!(from_normalized(steps, value), f64::from(step));
            }
        }
        assert_eq!(from_normalized(3, 0.49), 1.);
        assert_eq!(from_normalized(0, 0.49), 0.49);
        assert_eq!(to_normalized(0, 1.5), 1.);
    }
}
