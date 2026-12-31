//! The VST3 plug-ins that `vst3_host.rs` loads: an effect whose controls are a separate object, an
//! instrument that is one object, a plug-in that crashes when it is created, two effects that
//! add their second input, stereo or mono, to the first, and a clock that plays back the process
//! context it is told.
//!
//! Values run from 0 to 1, and one half stands for a gain of 1. The mode parameter makes the
//! effect misbehave; see `Mode`.

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    ffi::{c_char, c_void},
    ptr::null_mut,
    slice,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

use vst3::{
    Class, ComPtr, ComRef, ComWrapper, Interface,
    Steinberg::{
        FIDString, FUnknown, IBStream, IBStreamTrait, IPlugFrame, IPlugFrameTrait, IPlugView,
        IPlugViewTrait, IPluginBaseTrait, IPluginFactory, IPluginFactory2Trait, IPluginFactory3,
        IPluginFactory3Trait, IPluginFactoryTrait, PClassInfo, PClassInfo2, PClassInfoW,
        PFactoryInfo, TBool, TUID, ViewRect,
        Vst::{
            BusDirection,
            BusDirections_::kInput,
            BusInfo, CtrlNumber, Event,
            Event_::EventTypes_::{kNoteOffEvent, kNoteOnEvent},
            IAttributeListTrait, IAudioProcessor, IAudioProcessorTrait, IComponent,
            IComponentHandler, IComponentHandlerTrait, IComponentTrait, IConnectionPoint,
            IConnectionPointTrait, IEditController, IEditControllerTrait, IEventListTrait,
            IHostApplication, IHostApplicationTrait, IMessage, IMessageTrait, IMidiMapping,
            IMidiMappingTrait, IParamValueQueueTrait, IParameterChangesTrait, IUnitInfo,
            IUnitInfoTrait, IoMode, MediaType,
            MediaTypes_::kEvent,
            ParamID, ParamValue, ParameterInfo,
            ParameterInfo_::ParameterFlags_::{kCanAutomate, kIsReadOnly},
            ProcessContext,
            ProcessContext_::StatesAndFlags_::{kCycleActive, kPlaying, kRecording},
            ProcessData, ProcessSetup, ProgramListID, ProgramListInfo,
            RestartFlags_::{kIoChanged, kLatencyChanged, kReloadComponent},
            RoutingInfo, SpeakerArr, SpeakerArrangement, String128, TChar, UnitID, UnitInfo,
        },
        kInvalidArgument, kNotImplemented, kResultFalse, kResultOk, tresult,
    },
    com_scrape_types::Wrapper,
    uid,
};

const GAIN: TUID = uid(0x464F_494C, 0x4649_5854, 0x5552_4500, 0x0000_0001);
const GAIN_CONTROLS: TUID = uid(0x464F_494C, 0x4649_5854, 0x5552_4500, 0x0000_0002);
const TONE: TUID = uid(0x464F_494C, 0x4649_5854, 0x5552_4500, 0x0000_0003);
const CRASH: TUID = uid(0x464F_494C, 0x4649_5854, 0x5552_4500, 0x0000_0004);
const KEY: TUID = uid(0x464F_494C, 0x4649_5854, 0x5552_4500, 0x0000_0005);
const MONO_KEY: TUID = uid(0x464F_494C, 0x4649_5854, 0x5552_4500, 0x0000_0006);
const CLOCK: TUID = uid(0x464F_494C, 0x4649_5854, 0x5552_4500, 0x0000_0007);
const CLASSES: [(TUID, &str, &str, &str); 7] = [
    (
        GAIN,
        "Audio Module Class",
        "Fixture Gain",
        "Fx|Dynamics|Stereo",
    ),
    (
        GAIN_CONTROLS,
        "Component Controller Class",
        "Fixture Gain",
        "",
    ),
    (
        TONE,
        "Audio Module Class",
        "Fixture Tone",
        "Instrument|Synth",
    ),
    (CRASH, "Audio Module Class", "Fixture Crash", "Fx"),
    (
        KEY,
        "Audio Module Class",
        "Fixture Key",
        "Fx|Dynamics|Stereo",
    ),
    (
        MONO_KEY,
        "Audio Module Class",
        "Fixture Mono Key",
        "Fx|Dynamics|Stereo",
    ),
    (
        CLOCK,
        "Audio Module Class",
        "Fixture Clock",
        "Fx|Dynamics|Stereo",
    ),
];

const MAX_LATENCY: i32 = 4096;
const TAIL: u32 = 480;
const OUTPUT_GROUP: UnitID = 1;
const LEVEL_GROUP: UnitID = 2;

/// What the mode parameter stands for, in steps.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    InvalidAudio = 1,
    Refuse,
    Crash,
    Reload,
    SameConnections,
    Hang,
    /// Crashes only on a block that is louder than half of full scale, so that a host started
    /// again with the same settings works until the input is that loud again.
    CrashOnLoud,
    /// Hangs on such a block.
    HangOnLoud,
    /// Adds a tenth of full scale before its gain, so that the order of inserts shows in the
    /// output.
    Bias,
}
const MODES: i32 = Mode::Bias as i32;

struct Control {
    name: &'static str,
    steps: i32,
    group: UnitID,
    flags: i32,
    default: f64,
}

const fn control(name: &'static str, steps: i32, flags: i32, default: f64) -> Control {
    Control {
        name,
        steps,
        group: 0,
        flags,
        default,
    }
}

/// The ID of a parameter is its place in the list plus one.
const GAIN_LIST: [Control; 8] = [
    control("gain", 0, kCanAutomate, 0.5),
    control("latency", MAX_LATENCY, 0, 0.),
    Control {
        group: LEVEL_GROUP,
        ..control("trim", 0, kCanAutomate, 0.5)
    },
    control("mode", MODES, 0, 0.),
    // Only the controls know this one.
    control("theme", 0, 0, 0.),
    // The effect reports the input's peak here.
    control("peak", 0, kIsReadOnly, 0.),
    // Turns to 1 when the controls hear from the effect.
    control("linked", 1, kIsReadOnly, 0.),
    // Changes nothing that is heard; a stepped parameter that may be automated.
    control("select", 4, kCanAutomate, 0.),
];
const VALUE: u32 = 1;
const LATENCY: u32 = 2;
const TRIM: u32 = 3;
const MODE: u32 = 4;
const THEME: u32 = 5;
const PEAK: u32 = 6;
const LINKED: u32 = 7;
const SELECT: u32 = 8;
/// What the effect saves. The controls save the theme.
const SAVED: [u32; 5] = [VALUE, LATENCY, TRIM, MODE, SELECT];

const TONE_LIST: [Control; 2] = [
    control("volume", 0, kCanAutomate, 1.),
    control("MIDI CC 1", 0, 0, 0.),
];
const VOLUME: u32 = 1;
const WHEEL: u32 = 2;

struct Values {
    list: &'static [Control],
    values: Vec<AtomicU64>,
}

impl Values {
    fn new(list: &'static [Control]) -> Self {
        Self {
            list,
            values: list
                .iter()
                .map(|control| AtomicU64::new(control.default.to_bits()))
                .collect(),
        }
    }

    fn slot(&self, id: ParamID) -> Option<&AtomicU64> {
        self.values.get(id.checked_sub(1)? as usize)
    }

    fn get(&self, id: ParamID) -> f64 {
        self.slot(id)
            .map_or(0., |value| f64::from_bits(value.load(Relaxed)))
    }

    fn set(&self, id: ParamID, value: f64) -> bool {
        self.slot(id)
            .map(|slot| slot.store(value.to_bits(), Relaxed))
            .is_some()
    }

    fn is(&self, mode: Mode) -> bool {
        (self.get(MODE) * f64::from(MODES)).round() == f64::from(mode as i32)
    }

    fn save(&self, ids: &[ParamID], stream: *mut IBStream) -> tresult {
        // SAFETY: The host lends a valid stream.
        let Some(stream) = (unsafe { ComRef::from_raw(stream) }) else {
            return kInvalidArgument;
        };
        for &id in ids {
            let mut bytes = self.get(id).to_le_bytes();
            let mut count = 0;
            // SAFETY: As above.
            unsafe { stream.write(bytes.as_mut_ptr().cast(), 8, &raw mut count) };
            if count != 8 {
                return kResultFalse;
            }
        }
        kResultOk
    }

    fn load(&self, ids: &[ParamID], stream: *mut IBStream) -> tresult {
        // SAFETY: The host lends a valid stream.
        let Some(stream) = (unsafe { ComRef::from_raw(stream) }) else {
            return kInvalidArgument;
        };
        for &id in ids {
            let mut bytes = [0; 8];
            let mut count = 0;
            // SAFETY: As above.
            unsafe { stream.read(bytes.as_mut_ptr().cast(), 8, &raw mut count) };
            if count != 8 {
                return kResultFalse;
            }
            self.set(id, f64::from_le_bytes(bytes));
        }
        kResultOk
    }

    /// Applies what arrives at `frame`, or everything if there is no audio.
    fn receive(&self, data: &ProcessData, frame: Option<usize>) {
        // SAFETY: The host lends valid lists for the length of the call.
        unsafe {
            let Some(changes) = ComRef::from_raw(data.inputParameterChanges) else {
                return;
            };
            for index in 0..changes.getParameterCount() {
                let Some(queue) = ComRef::from_raw(changes.getParameterData(index)) else {
                    continue;
                };
                for point in 0..queue.getPointCount() {
                    let (mut offset, mut value) = (0, 0.);
                    if queue.getPoint(point, &raw mut offset, &raw mut value) == kResultOk
                        && frame.is_none_or(|frame| frame == offset as usize)
                    {
                        self.set(queue.getParameterId(), value);
                    }
                }
            }
        }
    }
}

fn copy_wide(text: &str, target: &mut [TChar]) {
    target.fill(0);
    for (to, from) in target.iter_mut().zip(text.encode_utf16()) {
        *to = from;
    }
}

fn copy_narrow(text: &str, target: &mut [c_char]) {
    target.fill(0);
    for (to, from) in target.iter_mut().zip(text.bytes()) {
        *to = from as c_char;
    }
}

/// The first two channels of the main bus.
///
/// # Safety
///
/// The host gave `data`, and the bus is a stereo bus of `frames` samples.
unsafe fn stereo<'a>(channels: *mut *mut f32, frames: usize) -> [&'a mut [f32]; 2] {
    // SAFETY: The caller vouches for it.
    unsafe { [0, 1].map(|channel| slice::from_raw_parts_mut(*channels.add(channel), frames)) }
}

fn report(data: &ProcessData, id: ParamID, value: f64) {
    // SAFETY: The host lends a valid list for the length of the call.
    unsafe {
        if let Some(changes) = ComRef::from_raw(data.outputParameterChanges) {
            let mut index = 0;
            let queue = changes.addParameterData(&raw const id, &raw mut index);
            if let Some(queue) = ComRef::from_raw(queue) {
                queue.addPoint(0, value, &raw mut index);
            }
        }
    }
}

macro_rules! component {
    ($name:ty, notes: $notes:expr, saved: $saved:expr) => {
        impl IComponentTrait for $name {
            unsafe fn getControllerClassId(&self, class: *mut TUID) -> tresult {
                // SAFETY: The host lends room for the answer.
                unsafe { *class = GAIN_CONTROLS };
                kResultOk
            }

            unsafe fn setIoMode(&self, _: IoMode) -> tresult {
                kNotImplemented
            }

            unsafe fn getBusCount(&self, kind: MediaType, direction: BusDirection) -> i32 {
                let is_input = direction == kInput as i32;
                if kind == kEvent as i32 {
                    i32::from(is_input) * $notes
                } else if is_input {
                    self.buses().len() as i32
                } else {
                    1
                }
            }

            unsafe fn getBusInfo(
                &self,
                kind: MediaType,
                direction: BusDirection,
                index: i32,
                info: *mut BusInfo,
            ) -> tresult {
                // SAFETY: The host lends room for the answer.
                let info = unsafe { &mut *info };
                info.mediaType = kind;
                info.direction = direction;
                let is_input = kind != kEvent as i32 && direction == kInput as i32;
                info.channelCount = match self.buses().get(index as usize) {
                    Some(&width) if is_input => width,
                    _ => 2,
                };
                let is_side = index == 1;
                copy_wide(if is_side { "Side" } else { "Main" }, &mut info.name);
                info.busType = is_side.into();
                info.flags = (!is_side).into();
                kResultOk
            }

            unsafe fn getRoutingInfo(&self, _: *mut RoutingInfo, _: *mut RoutingInfo) -> tresult {
                kNotImplemented
            }

            unsafe fn activateBus(
                &self,
                kind: MediaType,
                direction: BusDirection,
                index: i32,
                state: TBool,
            ) -> tresult {
                let audio_input = kind != kEvent as i32 && direction == kInput as i32;
                self.activate_bus(audio_input, index, state != 0);
                kResultOk
            }

            unsafe fn setActive(&self, active: TBool) -> tresult {
                self.activate(active != 0);
                kResultOk
            }

            unsafe fn setState(&self, stream: *mut IBStream) -> tresult {
                self.values.load($saved, stream)
            }

            unsafe fn getState(&self, stream: *mut IBStream) -> tresult {
                self.values.save($saved, stream)
            }
        }

        impl IAudioProcessorTrait for $name {
            unsafe fn setBusArrangements(
                &self,
                _: *mut SpeakerArrangement,
                inputs: i32,
                outputs: *mut SpeakerArrangement,
                _: i32,
            ) -> tresult {
                // SAFETY: The host lends one arrangement for each bus.
                let is_stereo = unsafe { *outputs == SpeakerArr::kStereo };
                if inputs == self.buses().len() as i32 && is_stereo {
                    kResultOk
                } else {
                    kResultFalse
                }
            }

            unsafe fn getBusArrangement(
                &self,
                direction: BusDirection,
                index: i32,
                speakers: *mut SpeakerArrangement,
            ) -> tresult {
                let is_mono =
                    direction == kInput as i32 && self.buses().get(index as usize) == Some(&1);
                let arrangement = if is_mono {
                    SpeakerArr::kMono
                } else {
                    SpeakerArr::kStereo
                };
                // SAFETY: The host lends room for the answer.
                unsafe { *speakers = arrangement };
                kResultOk
            }

            unsafe fn canProcessSampleSize(&self, _: i32) -> tresult {
                kResultOk
            }

            unsafe fn getLatencySamples(&self) -> u32 {
                self.latency.get()
            }

            unsafe fn setupProcessing(&self, setup: *mut ProcessSetup) -> tresult {
                // SAFETY: The host lends a valid setup.
                self.rate_hz.set(unsafe { (*setup).sampleRate });
                kResultOk
            }

            unsafe fn setProcessing(&self, processing: TBool) -> tresult {
                if processing == 0 {
                    self.silence();
                }
                kResultOk
            }

            unsafe fn process(&self, data: *mut ProcessData) -> tresult {
                // SAFETY: The host lends valid data for the length of the call.
                let data = unsafe { &*data };
                self.show(data);
                if data.numSamples == 0 {
                    self.values.receive(data, None);
                    return kResultOk;
                }
                self.render(data)
            }

            unsafe fn getTailSamples(&self) -> u32 {
                TAIL
            }
        }
    };
}

/// Components that have nothing to start or end.
macro_rules! plain_base {
    ($($name:ty),+) => {
        $(
            impl IPluginBaseTrait for $name {
                unsafe fn initialize(&self, _: *mut FUnknown) -> tresult {
                    kResultOk
                }

                unsafe fn terminate(&self) -> tresult {
                    kResultOk
                }
            }
        )+
    };
}

macro_rules! controller {
    ($name:ty, saved: $saved:expr) => {
        impl IEditControllerTrait for $name {
            unsafe fn setComponentState(&self, stream: *mut IBStream) -> tresult {
                // Like some plug-ins, it learns the trim only from a block.
                let trim = self.values.get(TRIM);
                let result = self.values.load(&SAVED, stream);
                self.values.set(TRIM, trim);
                self.moved(LATENCY);
                result
            }

            unsafe fn setState(&self, stream: *mut IBStream) -> tresult {
                self.values.load($saved, stream)
            }

            unsafe fn getState(&self, stream: *mut IBStream) -> tresult {
                self.values.save($saved, stream)
            }

            unsafe fn getParameterCount(&self) -> i32 {
                self.values.list.len() as i32
            }

            unsafe fn getParameterInfo(&self, index: i32, info: *mut ParameterInfo) -> tresult {
                let Some(control) = self.values.list.get(index as usize) else {
                    return kInvalidArgument;
                };
                // SAFETY: The host lends room for the answer.
                let info = unsafe { &mut *info };
                info.id = index as u32 + 1;
                copy_wide(control.name, &mut info.title);
                copy_wide("", &mut info.shortTitle);
                copy_wide("dB", &mut info.units);
                info.stepCount = control.steps;
                info.defaultNormalizedValue = control.default;
                info.unitId = control.group;
                info.flags = control.flags;
                kResultOk
            }

            unsafe fn getParamStringByValue(
                &self,
                _: ParamID,
                _: ParamValue,
                _: *mut String128,
            ) -> tresult {
                kNotImplemented
            }

            unsafe fn getParamValueByString(
                &self,
                _: ParamID,
                _: *mut TChar,
                _: *mut ParamValue,
            ) -> tresult {
                kNotImplemented
            }

            unsafe fn normalizedParamToPlain(&self, _: ParamID, value: ParamValue) -> ParamValue {
                value
            }

            unsafe fn plainParamToNormalized(&self, _: ParamID, value: ParamValue) -> ParamValue {
                value
            }

            unsafe fn getParamNormalized(&self, id: ParamID) -> ParamValue {
                self.values.get(id)
            }

            unsafe fn setParamNormalized(&self, id: ParamID, value: ParamValue) -> tresult {
                if !self.values.set(id, value) {
                    return kInvalidArgument;
                }
                self.moved(id);
                kResultOk
            }

            unsafe fn setComponentHandler(&self, handler: *mut IComponentHandler) -> tresult {
                // SAFETY: The host lends a valid object or none.
                let handler = unsafe { ComRef::from_raw(handler) };
                self.handler
                    .replace(handler.map(|handler| handler.to_com_ptr()));
                kResultOk
            }

            unsafe fn createView(&self, _: FIDString) -> *mut IPlugView {
                self.view()
            }
        }
    };
}

struct Gain {
    values: Values,
    host: RefCell<Option<ComPtr<IHostApplication>>>,
    rate_hz: Cell<f64>,
    latency: Cell<u32>,
    delay: RefCell<VecDeque<[f32; 2]>>,
}

impl Class for Gain {
    type Interfaces = (IComponent, IAudioProcessor, IConnectionPoint);
}

impl Gain {
    fn new() -> Self {
        Self {
            values: Values::new(&GAIN_LIST),
            host: RefCell::default(),
            rate_hz: Cell::new(0.),
            latency: Cell::new(0),
            delay: RefCell::default(),
        }
    }

    fn activate(&self, active: bool) {
        if active {
            let latency = (self.values.get(LATENCY) * f64::from(MAX_LATENCY)).round();
            self.latency.set(latency as u32);
            *self.delay.borrow_mut() = vec![[0.; 2]; latency as usize].into();
        }
    }

    fn buses(&self) -> &[i32] {
        &[2]
    }

    fn activate_bus(&self, _: bool, _: i32, _: bool) {}

    fn show(&self, data: &ProcessData) {
        report(data, TRIM, self.values.get(TRIM));
    }

    fn silence(&self) {
        self.delay
            .borrow_mut()
            .iter_mut()
            .for_each(|frame| *frame = [0.; 2]);
    }

    fn render(&self, data: &ProcessData) -> tresult {
        let frames = data.numSamples as usize;
        // SAFETY: The host lends stereo buffers of this length.
        let ([in_left, in_right], [left, right]) = unsafe {
            (
                stereo((*data.inputs).__field0.channelBuffers32, frames),
                stereo((*data.outputs).__field0.channelBuffers32, frames),
            )
        };
        let mut delay = self.delay.borrow_mut();
        let mut peak = 0_f32;
        for frame in 0..frames {
            self.values.receive(data, Some(frame));
            let gain = (4. * self.values.get(VALUE) * self.values.get(TRIM)) as f32;
            peak = peak.max(in_left[frame].abs());
            delay.push_back([in_left[frame], in_right[frame]]);
            let [a, b] = delay.pop_front().unwrap_or_default();
            let bias = if self.values.is(Mode::Bias) { 0.1 } else { 0. };
            [left[frame], right[frame]] = [(a + bias) * gain, (b + bias) * gain];
        }
        let loud = peak > 0.5;
        if self.values.is(Mode::Crash) || loud && self.values.is(Mode::CrashOnLoud) {
            std::process::abort();
        }
        if self.values.is(Mode::Hang) || loud && self.values.is(Mode::HangOnLoud) {
            // Longer than the host waits. The app kills the process.
            let start = std::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_secs(60) {
                std::thread::park_timeout(std::time::Duration::from_secs(1));
            }
        }
        if self.values.is(Mode::InvalidAudio) {
            left[frames - 1] = f32::NAN;
        }
        report(data, PEAK, peak.into());
        if self.values.is(Mode::Refuse) {
            kResultFalse
        } else {
            kResultOk
        }
    }
}

component!(Gain, notes: 0, saved: &SAVED);

impl IPluginBaseTrait for Gain {
    /// Refuses a host without a name.
    unsafe fn initialize(&self, context: *mut FUnknown) -> tresult {
        // SAFETY: The host lends a valid object.
        let host = unsafe { ComRef::from_raw(context) };
        let Some(host) = host.and_then(|host| host.cast::<IHostApplication>()) else {
            return kResultFalse;
        };
        let mut name = [0; 128];
        // SAFETY: As above.
        if unsafe { host.getName(&raw mut name) } != kResultOk
            || !String::from_utf16_lossy(&name).starts_with("Foil\0")
        {
            return kResultFalse;
        }
        self.host.replace(Some(host));
        kResultOk
    }

    unsafe fn terminate(&self) -> tresult {
        self.host.take();
        kResultOk
    }
}

impl IConnectionPointTrait for Gain {
    /// Greets the controls with one value of each type.
    unsafe fn connect(&self, other: *mut IConnectionPoint) -> tresult {
        let host = self.host.borrow();
        let Some(host) = host.as_ref() else {
            return kResultFalse;
        };
        let mut id = IMessage::IID.map(|byte| byte as c_char);
        let mut message = null_mut::<c_void>();
        // SAFETY: The host made both objects and lends the other half.
        unsafe {
            host.createInstance(&raw mut id, &raw mut id, &raw mut message);
            let Some(message) = ComPtr::from_raw(message.cast::<IMessage>()) else {
                return kResultFalse;
            };
            message.setMessageID(c"hello".as_ptr());
            let Some(list) = ComRef::from_raw(message.getAttributes()) else {
                return kResultFalse;
            };
            let bytes = [1_u8, 2, 3];
            let text: Vec<TChar> = "hé\0".encode_utf16().collect();
            list.setInt(c"int".as_ptr(), -5);
            list.setFloat(c"float".as_ptr(), 0.5);
            list.setString(c"text".as_ptr(), text.as_ptr());
            list.setBinary(c"bytes".as_ptr(), bytes.as_ptr().cast(), 3);
            ComRef::from_raw(other).map_or(kResultFalse, |other| other.notify(message.as_ptr()))
        }
    }

    unsafe fn disconnect(&self, _: *mut IConnectionPoint) -> tresult {
        kResultOk
    }

    unsafe fn notify(&self, _: *mut IMessage) -> tresult {
        kResultFalse
    }
}

struct GainControls {
    values: Arc<Values>,
    handler: RefCell<Option<ComPtr<IComponentHandler>>>,
}

impl Class for GainControls {
    type Interfaces = (IEditController, IConnectionPoint, IUnitInfo);
}

impl GainControls {
    fn restart(&self, flags: i32) {
        // The host may call back, so nothing stays borrowed.
        let handler = self.handler.borrow().clone();
        if let Some(handler) = handler {
            // SAFETY: The host gave this object.
            unsafe { handler.restartComponent(flags) };
        }
    }

    fn view(&self) -> *mut IPlugView {
        let view = GainView {
            values: Arc::clone(&self.values),
            handler: self.handler.borrow().clone(),
            frame: RefCell::default(),
            is_attached: Cell::new(false),
        };
        ComWrapper::new(view)
            .to_com_ptr::<IPlugView>()
            .map_or(null_mut(), ComPtr::into_raw)
    }

    fn moved(&self, id: ParamID) {
        if id == LATENCY {
            self.restart(kLatencyChanged);
        } else if id == MODE && self.values.is(Mode::Reload) {
            self.restart(kReloadComponent);
        } else if id == MODE && self.values.is(Mode::SameConnections) {
            self.restart(kIoChanged);
        }
    }
}

controller!(GainControls, saved: &[THEME]);
plain_base!(GainControls, Tone, Key);

impl IConnectionPointTrait for GainControls {
    unsafe fn connect(&self, _: *mut IConnectionPoint) -> tresult {
        kResultOk
    }

    unsafe fn disconnect(&self, _: *mut IConnectionPoint) -> tresult {
        kResultOk
    }

    unsafe fn notify(&self, message: *mut IMessage) -> tresult {
        // SAFETY: The effect sends a valid message, whose bytes live as long as it does.
        let heard = unsafe {
            let Some(message) = ComRef::from_raw(message) else {
                return kInvalidArgument;
            };
            let id = std::ffi::CStr::from_ptr(message.getMessageID());
            let Some(list) = ComRef::from_raw(message.getAttributes()) else {
                return kResultFalse;
            };
            let (mut int, mut float, mut text) = (0, 0., [0; 3]);
            let (mut bytes, mut length) = (std::ptr::null(), 0);
            list.getInt(c"int".as_ptr(), &raw mut int);
            list.getFloat(c"float".as_ptr(), &raw mut float);
            list.getString(c"text".as_ptr(), text.as_mut_ptr(), 6);
            list.getBinary(c"bytes".as_ptr(), &raw mut bytes, &raw mut length);
            let missing = list.getInt(c"float".as_ptr(), &raw mut int);
            id == c"hello"
                && (int, float, missing) == (-5, 0.5, kResultFalse)
                && String::from_utf16_lossy(&text) == "hé\0"
                && length == 3
                && slice::from_raw_parts(bytes.cast::<u8>(), 3) == [1, 2, 3]
        };
        self.values.set(LINKED, heard.into());
        kResultOk
    }
}

impl IUnitInfoTrait for GainControls {
    unsafe fn getUnitCount(&self) -> i32 {
        3
    }

    unsafe fn getUnitInfo(&self, index: i32, info: *mut UnitInfo) -> tresult {
        // SAFETY: The host lends room for the answer.
        let info = unsafe { &mut *info };
        (info.id, info.parentUnitId) = (index, index - 1);
        let name = match index {
            OUTPUT_GROUP => "Output",
            LEVEL_GROUP => "Level",
            _ => "Root",
        };
        copy_wide(name, &mut info.name);
        info.programListId = -1;
        kResultOk
    }

    unsafe fn getProgramListCount(&self) -> i32 {
        0
    }

    unsafe fn getProgramListInfo(&self, _: i32, _: *mut ProgramListInfo) -> tresult {
        kNotImplemented
    }

    unsafe fn getProgramName(&self, _: ProgramListID, _: i32, _: *mut String128) -> tresult {
        kNotImplemented
    }

    unsafe fn getProgramInfo(
        &self,
        _: ProgramListID,
        _: i32,
        _: *const c_char,
        _: *mut String128,
    ) -> tresult {
        kNotImplemented
    }

    unsafe fn hasProgramPitchNames(&self, _: ProgramListID, _: i32) -> tresult {
        kNotImplemented
    }

    unsafe fn getProgramPitchName(
        &self,
        _: ProgramListID,
        _: i32,
        _: i16,
        _: *mut String128,
    ) -> tresult {
        kNotImplemented
    }

    unsafe fn getSelectedUnit(&self) -> UnitID {
        0
    }

    unsafe fn selectUnit(&self, _: UnitID) -> tresult {
        kNotImplemented
    }

    unsafe fn getUnitByBus(
        &self,
        _: MediaType,
        _: BusDirection,
        _: i32,
        _: i32,
        _: *mut UnitID,
    ) -> tresult {
        kNotImplemented
    }

    unsafe fn setUnitProgramData(&self, _: i32, _: i32, _: *mut IBStream) -> tresult {
        kNotImplemented
    }
}

/// Turns the gain to 0.25 as soon as it is shown. If the gain is 0.125 it changes the delay
/// instead, and if it is 0.375, the trim. Then it asks for a larger window. The theme becomes the
/// width it was given, in units of 1024.
struct GainView {
    values: Arc<Values>,
    handler: Option<ComPtr<IComponentHandler>>,
    frame: RefCell<Option<ComPtr<IPlugFrame>>>,
    is_attached: Cell<bool>,
}

impl Class for GainView {
    type Interfaces = (IPlugView,);
}

impl GainView {
    fn turn(&self, id: ParamID, value: f64) {
        self.values.set(id, value);
        if let Some(handler) = &self.handler {
            // SAFETY: The host gave this object.
            unsafe {
                handler.beginEdit(id);
                handler.performEdit(id, value);
                handler.endEdit(id);
                if id == LATENCY {
                    handler.restartComponent(kLatencyChanged);
                }
            }
        }
    }
}

impl IPlugViewTrait for GainView {
    unsafe fn isPlatformTypeSupported(&self, _: FIDString) -> tresult {
        kResultOk
    }

    unsafe fn attached(&self, parent: *mut c_void, _: FIDString) -> tresult {
        let frame = self.frame.borrow().clone();
        let Some(frame) = frame.filter(|_| !parent.is_null()) else {
            return kResultFalse;
        };
        self.is_attached.set(true);
        let gain = self.values.get(VALUE);
        if gain == 0.125 {
            self.turn(LATENCY, 480. / f64::from(MAX_LATENCY));
        } else if gain == 0.375 {
            self.turn(TRIM, 0.25);
        } else {
            self.turn(VALUE, 0.25);
        }
        let mut size = ViewRect {
            left: 0,
            top: 0,
            right: 512,
            bottom: 200,
        };
        // SAFETY: The host gave the frame, and this object is alive.
        unsafe {
            let view = ComWrapper::<Self>::header_from_data((&raw const *self).cast_mut());
            frame.resizeView(view.cast(), &raw mut size)
        }
    }

    unsafe fn removed(&self) -> tresult {
        // A host must take the view out of a window that is still there, and only once.
        if self.is_attached.replace(false) {
            kResultOk
        } else {
            std::process::abort()
        }
    }

    unsafe fn onWheel(&self, _: f32) -> tresult {
        kResultFalse
    }

    unsafe fn onKeyDown(&self, _: u16, _: i16, _: i16) -> tresult {
        kResultFalse
    }

    unsafe fn onKeyUp(&self, _: u16, _: i16, _: i16) -> tresult {
        kResultFalse
    }

    unsafe fn getSize(&self, size: *mut ViewRect) -> tresult {
        let rect = ViewRect {
            left: 0,
            top: 0,
            right: 320,
            bottom: 160,
        };
        // SAFETY: The host lends room for the answer.
        unsafe { *size = rect };
        kResultOk
    }

    unsafe fn onSize(&self, size: *mut ViewRect) -> tresult {
        // SAFETY: The host lends a valid size.
        let size = unsafe { *size };
        self.values
            .set(THEME, f64::from(size.right - size.left) / 1024.);
        kResultOk
    }

    unsafe fn onFocus(&self, _: TBool) -> tresult {
        kResultOk
    }

    unsafe fn setFrame(&self, frame: *mut IPlugFrame) -> tresult {
        // SAFETY: The host lends a valid object or none.
        let frame = unsafe { ComRef::from_raw(frame) };
        self.frame.replace(frame.map(|frame| frame.to_com_ptr()));
        kResultOk
    }

    unsafe fn canResize(&self) -> tresult {
        kResultFalse
    }

    unsafe fn checkSizeConstraint(&self, _: *mut ViewRect) -> tresult {
        kResultFalse
    }
}

struct Tone {
    values: Values,
    handler: RefCell<Option<ComPtr<IComponentHandler>>>,
    rate_hz: Cell<f64>,
    latency: Cell<u32>,
    /// Frames since each sounding note began.
    notes: RefCell<[Option<u32>; 128]>,
}

impl Class for Tone {
    type Interfaces = (IComponent, IAudioProcessor, IEditController, IMidiMapping);
}

impl Tone {
    fn new() -> Self {
        Self {
            values: Values::new(&TONE_LIST),
            handler: RefCell::default(),
            rate_hz: Cell::new(0.),
            latency: Cell::new(0),
            notes: RefCell::new([None; 128]),
        }
    }

    fn moved(&self, _: ParamID) {}

    fn view(&self) -> *mut IPlugView {
        null_mut()
    }

    fn activate(&self, _: bool) {}

    fn buses(&self) -> &[i32] {
        &[]
    }

    fn activate_bus(&self, _: bool, _: i32, _: bool) {}

    fn show(&self, _: &ProcessData) {}

    /// Leaves notes sounding, as some instruments do. The host has to end them.
    fn silence(&self) {}

    fn play(&self, event: &Event) {
        let mut notes = self.notes.borrow_mut();
        // SAFETY: The type says which part of the event is there.
        unsafe {
            if event.r#type == kNoteOnEvent as u16 {
                notes[event.__field0.noteOn.pitch as usize] = Some(0);
            } else if event.r#type == kNoteOffEvent as u16 {
                notes[event.__field0.noteOff.pitch as usize] = None;
            }
        }
    }

    fn render(&self, data: &ProcessData) -> tresult {
        let frames = data.numSamples as usize;
        // SAFETY: The host lends a stereo buffer of this length and a valid list.
        let ([left, right], events) = unsafe {
            let output = stereo((*data.outputs).__field0.channelBuffers32, frames);
            (output, ComRef::from_raw(data.inputEvents))
        };
        for frame in 0..frames {
            self.values.receive(data, Some(frame));
            // SAFETY: As above.
            unsafe {
                if let Some(events) = &events {
                    for index in 0..events.getEventCount() {
                        let mut event: Event = std::mem::zeroed();
                        events.getEvent(index, &raw mut event);
                        if event.sampleOffset as usize == frame {
                            self.play(&event);
                        }
                    }
                }
            }
            // A cosine, so that a note is audible from its very first frame.
            let mut sum = 0.;
            for (key, age) in self.notes.borrow_mut().iter_mut().enumerate() {
                let Some(age) = age else {
                    continue;
                };
                let frequency = 440. * 2_f64.powf((key as f64 - 69.) / 12.);
                let phase = std::f64::consts::TAU * frequency * f64::from(*age);
                sum += 0.25 * (phase / self.rate_hz.get()).cos();
                *age += 1;
            }
            let sample = (sum * self.values.get(VOLUME)) as f32;
            [left[frame], right[frame]] = [sample; 2];
        }
        kResultOk
    }
}

component!(Tone, notes: 1, saved: &[VOLUME]);
controller!(Tone, saved: &[VOLUME]);

impl IMidiMappingTrait for Tone {
    unsafe fn getMidiControllerAssignment(
        &self,
        _: i32,
        _: i16,
        controller: CtrlNumber,
        id: *mut ParamID,
    ) -> tresult {
        let found = match controller {
            7 => VOLUME,
            1 => WHEEL,
            _ => return kResultFalse,
        };
        // SAFETY: The host lends room for the answer.
        unsafe { *id = found };
        kResultOk
    }
}

/// Passes its main input on and adds the second one, once the host turns that on. As a clock it
/// puts out what it was told about the block instead.
struct Key {
    clock: bool,
    values: Values,
    handler: RefCell<Option<ComPtr<IComponentHandler>>>,
    rate_hz: Cell<f64>,
    latency: Cell<u32>,
    /// The width of each input.
    inputs: [i32; 2],
    side_active: Cell<bool>,
}

impl Class for Key {
    type Interfaces = (IComponent, IAudioProcessor, IEditController);
}

impl Key {
    fn new(side_channels: i32, clock: bool) -> Self {
        Self {
            clock,
            values: Values::new(&GAIN_LIST),
            handler: RefCell::default(),
            rate_hz: Cell::new(0.),
            latency: Cell::new(0),
            inputs: [2, side_channels],
            side_active: Cell::new(false),
        }
    }

    fn moved(&self, _: ParamID) {}

    fn view(&self) -> *mut IPlugView {
        null_mut()
    }

    fn activate(&self, _: bool) {}

    fn buses(&self) -> &[i32] {
        &self.inputs
    }

    fn activate_bus(&self, audio_input: bool, index: i32, on: bool) {
        if audio_input && index == 1 {
            self.side_active.set(on);
        }
    }

    fn show(&self, _: &ProcessData) {}

    fn silence(&self) {}

    fn render(&self, data: &ProcessData) -> tresult {
        let frames = data.numSamples as usize;
        // SAFETY: The host lends stereo main buffers of this length, and on the second bus as
        // many channels as it says.
        unsafe {
            let main = stereo((*data.inputs).__field0.channelBuffers32, frames);
            let mut output = stereo((*data.outputs).__field0.channelBuffers32, frames);
            for (output, main) in output.iter_mut().zip(&main) {
                output.copy_from_slice(main);
            }
            if self.clock {
                let heard = data.processContext.as_ref().map(observed);
                for output in &mut output {
                    output.fill(0.);
                    for (sample, value) in output.iter_mut().zip(heard.iter().flatten()) {
                        *sample = *value as f32;
                    }
                }
                return kResultOk;
            }
            if self.side_active.get() && data.numInputs > 1 {
                let bus = &*data.inputs.add(1);
                if bus.numChannels != self.inputs[1] {
                    return kResultFalse;
                }
                for (channel, output) in output.iter_mut().enumerate() {
                    let from = channel.min(bus.numChannels as usize - 1);
                    let side = *bus.__field0.channelBuffers32.add(from);
                    let side = slice::from_raw_parts(side, frames);
                    output
                        .iter_mut()
                        .zip(side)
                        .for_each(|(out, side)| *out += side);
                }
            }
        }
        kResultOk
    }
}

/// What a clock was told about its block, one value per frame: the sample position, beat, bar
/// start, tempo, meter, loop beats and flags.
fn observed(context: &ProcessContext) -> [f64; 9] {
    let flags = [kPlaying, kRecording, kCycleActive]
        .iter()
        .enumerate()
        .filter(|&(_, &flag)| context.state & flag != 0)
        .map(|(bit, _)| f64::from(1_u8 << bit))
        .sum();
    [
        context.projectTimeSamples as f64,
        context.projectTimeMusic,
        context.barPositionMusic,
        context.tempo,
        context.timeSigNumerator.into(),
        context.timeSigDenominator.into(),
        context.cycleStartMusic,
        context.cycleEndMusic,
        flags,
    ]
}

component!(Key, notes: 0, saved: &SAVED);
controller!(Key, saved: &SAVED);

struct Factory;

impl Class for Factory {
    type Interfaces = (IPluginFactory3,);
}

impl IPluginFactoryTrait for Factory {
    unsafe fn getFactoryInfo(&self, _: *mut PFactoryInfo) -> tresult {
        kNotImplemented
    }

    unsafe fn countClasses(&self) -> i32 {
        CLASSES.len() as i32
    }

    unsafe fn getClassInfo(&self, _: i32, _: *mut PClassInfo) -> tresult {
        kNotImplemented
    }

    unsafe fn createInstance(
        &self,
        class: FIDString,
        interface: FIDString,
        object: *mut *mut c_void,
    ) -> tresult {
        // SAFETY: The host lends valid IDs and room for the answer.
        unsafe {
            let made = match *class.cast::<TUID>() {
                GAIN => ComWrapper::new(Gain::new()).to_com_ptr::<FUnknown>(),
                GAIN_CONTROLS => ComWrapper::new(GainControls {
                    values: Arc::new(Values::new(&GAIN_LIST)),
                    handler: RefCell::default(),
                })
                .to_com_ptr::<FUnknown>(),
                TONE => ComWrapper::new(Tone::new()).to_com_ptr::<FUnknown>(),
                CRASH => std::process::abort(),
                KEY => ComWrapper::new(Key::new(2, false)).to_com_ptr::<FUnknown>(),
                MONO_KEY => ComWrapper::new(Key::new(1, false)).to_com_ptr::<FUnknown>(),
                CLOCK => ComWrapper::new(Key::new(2, true)).to_com_ptr::<FUnknown>(),
                _ => None,
            };
            made.map_or(kInvalidArgument, |made| {
                let made = made.as_ptr();
                ((*(*made).vtbl).queryInterface)(made, interface.cast(), object)
            })
        }
    }
}

impl IPluginFactory2Trait for Factory {
    unsafe fn getClassInfo2(&self, _: i32, _: *mut PClassInfo2) -> tresult {
        kNotImplemented
    }
}

impl IPluginFactory3Trait for Factory {
    unsafe fn getClassInfoUnicode(&self, index: i32, info: *mut PClassInfoW) -> tresult {
        let Some((id, category, name, kinds)) = CLASSES.get(index as usize) else {
            return kInvalidArgument;
        };
        // SAFETY: The host lends room for the answer.
        let info = unsafe { &mut *info };
        info.cid = *id;
        info.cardinality = i32::MAX;
        copy_narrow(category, &mut info.category);
        copy_wide(name, &mut info.name);
        info.classFlags = 0;
        copy_narrow(kinds, &mut info.subCategories);
        copy_wide("Foil Fixtures", &mut info.vendor);
        copy_wide("1.2.3", &mut info.version);
        copy_wide("", &mut info.sdkVersion);
        kResultOk
    }

    unsafe fn setHostContext(&self, _: *mut FUnknown) -> tresult {
        kResultOk
    }
}

#[cfg(target_os = "macos")]
#[unsafe(export_name = "bundleEntry")]
extern "C" fn bundle_entry(_: *mut c_void) -> bool {
    true
}

#[cfg(target_os = "macos")]
#[unsafe(export_name = "bundleExit")]
extern "C" fn bundle_exit() -> bool {
    true
}

#[unsafe(export_name = "GetPluginFactory")]
extern "system" fn get_plugin_factory() -> *mut IPluginFactory {
    ComWrapper::new(Factory)
        .to_com_ptr::<IPluginFactory>()
        .map_or(null_mut(), ComPtr::into_raw)
}
