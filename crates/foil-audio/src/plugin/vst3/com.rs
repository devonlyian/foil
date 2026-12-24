//! Every call into a plug-in, behind functions that are safe to use.
//!
//! The `unsafe` blocks all rest on one assumption: the plug-in implements the interfaces it says
//! it does. Pointers that Foil passes along live until the call returns, or, for the objects a
//! plug-in keeps, are reference-counted.

use std::ffi::{c_char, c_void};

use foil_project::session::routing::Vst3Class;
use foil_registry::plugins::PluginRecord;
use vst3::{
    ComPtr, ComWrapper, Interface,
    Steinberg::{
        FUnknown, IPlugView, IPluginBase, IPluginBaseTrait, IPluginFactory, IPluginFactory2,
        IPluginFactory2Trait, IPluginFactory3, IPluginFactory3Trait, IPluginFactoryTrait,
        PClassInfo, PClassInfo2, PClassInfoW, TUID,
        Vst::{
            AudioBusBuffers, AudioBusBuffers__type0, BusDirections,
            BusDirections_::{kInput, kOutput},
            BusInfo, IAudioProcessor, IAudioProcessorTrait, IComponent, IComponentHandler,
            IComponentTrait, IConnectionPoint, IConnectionPointTrait, IEditController,
            IEditControllerTrait, IHostApplication, IMidiMapping, IMidiMappingTrait, IUnitInfo,
            IUnitInfoTrait, MediaTypes,
            MediaTypes_::{kAudio, kEvent},
            ParameterInfo, ProcessContext, ProcessData,
            ProcessModes_::{kOffline, kRealtime},
            ProcessSetup, SpeakerArr, SpeakerArrangement,
            SymbolicSampleSizes_::kSample32,
            UnitInfo, kInfiniteTail,
        },
        kNotImplemented, kResultOk, tresult,
    },
};

use super::objects::{Application, Events, Handler, InputChanges, Memory, OutputChanges, pointer};

const MAX_CLASSES: i32 = 1024;
const MAX_PARAMETERS: i32 = 65_536;
const MAX_UNITS: i32 = 4096;
const MAX_BUSES: i32 = 256;
/// Parameters that a plug-in can move by itself in one block.
const MAX_MOVED: usize = 1024;
pub(super) const CHANNELS: usize = 16;
pub(super) const CONTROLLERS: usize = 128;

/// Windows stores the first three parts of an ID in the byte order of the processor.
fn reordered(bytes: [u8; 16], is_windows: bool) -> [u8; 16] {
    const ORDER: [usize; 16] = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
    if is_windows {
        ORDER.map(|index| bytes[index])
    } else {
        bytes
    }
}

fn class_of(id: &TUID) -> Vst3Class {
    Vst3Class::new(reordered(id.map(|byte| byte as u8), cfg!(windows)))
}

fn id_of(class: Vst3Class) -> TUID {
    reordered(class.bytes(), cfg!(windows)).map(|byte| byte as c_char)
}

fn narrow(text: &[c_char]) -> String {
    let bytes: Vec<u8> = text
        .iter()
        .map(|&byte| byte as u8)
        .take_while(|&byte| byte != 0)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn wide(text: &[u16]) -> String {
    let end = text.iter().position(|&unit| unit == 0);
    String::from_utf16_lossy(&text[..end.unwrap_or(text.len())])
}

/// The constants of an enumeration have another sign on Windows than elsewhere.
pub(super) fn number<T: Default>(constant: impl TryInto<T>) -> T {
    constant.try_into().unwrap_or_default()
}

/// Many plug-ins answer an optional call they ignore in this way.
fn accepted(result: tresult) -> bool {
    result == kResultOk || result == kNotImplemented
}

fn made<I: Interface>(
    create: impl FnOnce(*const c_char, *mut *mut c_void) -> tresult,
) -> Option<ComPtr<I>> {
    let mut object = std::ptr::null_mut();
    let result = create(I::IID.as_ptr().cast(), &raw mut object);
    if result != kResultOk {
        return None;
    }
    // SAFETY: See the module. The caller owns a new object.
    unsafe { ComPtr::from_raw(object.cast()) }
}

fn context(host: &ComWrapper<Application>) -> *mut FUnknown {
    pointer::<_, IHostApplication>(host).cast()
}

pub(super) struct Factory {
    factory: ComPtr<IPluginFactory>,
    /// Kept for plug-ins that hold on to it without saying so.
    host: ComWrapper<Application>,
}

impl Factory {
    /// # Safety
    ///
    /// `factory` is null or the caller's own reference to a plug-in factory.
    pub unsafe fn from_raw(factory: *mut c_void) -> Option<Self> {
        // SAFETY: The caller vouches for it.
        let factory = unsafe { ComPtr::from_raw(factory.cast::<IPluginFactory>())? };
        let host = ComWrapper::new(Application);
        if let Some(factory) = factory.cast::<IPluginFactory3>() {
            // SAFETY: See the module.
            unsafe { factory.setHostContext(context(&host)) };
        }
        Some(Self { factory, host })
    }

    /// The plug-ins that the file offers. Their separate controllers are left out.
    pub fn plugins(&self) -> Vec<PluginRecord> {
        let unicode = self.factory.cast::<IPluginFactory3>();
        let second = self.factory.cast::<IPluginFactory2>();
        // SAFETY: See the module.
        let count = unsafe { self.factory.countClasses() }.min(MAX_CLASSES);
        (0..count)
            .filter_map(|index| {
                let record =
                    |id: &TUID, name, vendor, version, categories: &[c_char]| PluginRecord {
                        id: class_of(id).to_string(),
                        name,
                        vendor,
                        version,
                        features: narrow(categories)
                            .split('|')
                            .filter(|category| !category.is_empty())
                            .map(Into::into)
                            .collect(),
                    };
                let is_plugin = |category: &[c_char]| narrow(category) == "Audio Module Class";
                // SAFETY: See the module. These are plain data, for which zeros are valid.
                unsafe {
                    let mut info: PClassInfoW = std::mem::zeroed();
                    if let Some(factory) = &unicode
                        && factory.getClassInfoUnicode(index, &raw mut info) == kResultOk
                    {
                        return is_plugin(&info.category).then(|| {
                            record(
                                &info.cid,
                                wide(&info.name),
                                wide(&info.vendor),
                                wide(&info.version),
                                &info.subCategories,
                            )
                        });
                    }
                    let mut info: PClassInfo2 = std::mem::zeroed();
                    if let Some(factory) = &second
                        && factory.getClassInfo2(index, &raw mut info) == kResultOk
                    {
                        return is_plugin(&info.category).then(|| {
                            record(
                                &info.cid,
                                narrow(&info.name),
                                narrow(&info.vendor),
                                narrow(&info.version),
                                &info.subCategories,
                            )
                        });
                    }
                    let mut info: PClassInfo = std::mem::zeroed();
                    (self.factory.getClassInfo(index, &raw mut info) == kResultOk
                        && is_plugin(&info.category))
                    .then(|| {
                        let name = narrow(&info.name);
                        record(&info.cid, name, String::new(), String::new(), &[])
                    })
                }
            })
            .collect()
    }

    fn create<I: Interface>(&self, id: &TUID) -> Option<ComPtr<I>> {
        // SAFETY: See the module.
        made(|interface, object| unsafe {
            self.factory.createInstance(id.as_ptr(), interface, object)
        })
    }
}

/// An object that was told to start and must be told to end before it is released.
struct Started(ComPtr<IPluginBase>);

impl Started {
    fn new(object: ComPtr<IPluginBase>, factory: &Factory) -> Option<Self> {
        // SAFETY: See the module.
        let result = unsafe { object.initialize(context(&factory.host)) };
        (result == kResultOk).then_some(Self(object))
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        // SAFETY: See the module.
        unsafe { self.0.terminate() };
    }
}

pub(super) struct Parameter {
    pub id: u32,
    pub name: String,
    pub flags: i32,
    /// Zero for a continuous parameter.
    pub steps: u32,
    pub group: i32,
}

pub(super) struct Group {
    pub id: i32,
    pub parent: i32,
    pub name: String,
}

/// The number of channels of each bus.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Layout {
    pub inputs: Vec<u32>,
    pub outputs: Vec<u32>,
    pub has_notes: bool,
}

impl Layout {
    /// The width of the second input bus, if a sidechain can feed it.
    pub fn side_channels(&self) -> Option<u32> {
        self.inputs
            .get(1)
            .copied()
            .filter(|channels| matches!(channels, 1 | 2))
    }
}

/// The two halves of a plug-in, which may be one object. It belongs on the main thread.
pub(super) struct Plugin {
    connection: Option<[ComPtr<IConnectionPoint>; 2]>,
    mapping: Option<ComPtr<IMidiMapping>>,
    units: Option<ComPtr<IUnitInfo>>,
    controller: Option<ComPtr<IEditController>>,
    processor: ComPtr<IAudioProcessor>,
    component: ComPtr<IComponent>,
    /// The controller's own start, if it is a separate object.
    separate: Option<Started>,
    _started: Started,
    /// Kept for plug-ins that hold on to it without saying so.
    _handler: ComWrapper<Handler>,
}

impl Plugin {
    pub fn new(
        factory: &Factory,
        class: Vst3Class,
        handler: Handler,
    ) -> Result<Self, &'static str> {
        let component = factory
            .create::<IComponent>(&id_of(class))
            .ok_or("couldn’t be created")?;
        let started = Started::new(component.clone().upcast(), factory).ok_or("couldn’t start")?;
        let processor = component
            .cast::<IAudioProcessor>()
            .ok_or("doesn’t process audio")?;
        let mut controller = component.cast::<IEditController>();
        let mut separate = None;
        if controller.is_none() {
            let mut id: TUID = [0; 16];
            // SAFETY: See the module.
            let named = unsafe { component.getControllerClassId(&raw mut id) } == kResultOk;
            controller = named
                .then(|| factory.create::<IEditController>(&id))
                .flatten();
            if let Some(controller) = &controller {
                let started = Started::new(controller.clone().upcast(), factory);
                separate = Some(started.ok_or("couldn’t start its controls")?);
            }
        }
        let handler = ComWrapper::new(handler);
        if let Some(controller) = &controller {
            // SAFETY: See the module.
            unsafe { controller.setComponentHandler(pointer::<_, IComponentHandler>(&handler)) };
        }
        let connection = separate
            .as_ref()
            .and_then(|_| Some([component.cast()?, controller.as_ref()?.cast()?]));
        if let Some([component, controller]) = &connection {
            // SAFETY: See the module. `drop` ends the connection.
            unsafe {
                component.connect(controller.as_ptr());
                controller.connect(component.as_ptr());
            }
        }
        let plugin = Self {
            connection,
            mapping: controller.as_ref().and_then(ComPtr::cast),
            units: controller.as_ref().and_then(ComPtr::cast),
            controller,
            processor,
            component,
            separate,
            _started: started,
            _handler: handler,
        };
        if let Some(settings) = plugin.component_state() {
            plugin.show_component_state(settings);
        }
        Ok(plugin)
    }

    fn buses(&self, kind: MediaTypes, direction: BusDirections) -> i32 {
        // SAFETY: See the module.
        let count = unsafe { self.component.getBusCount(number(kind), number(direction)) };
        count.clamp(0, MAX_BUSES)
    }

    /// Asks for stereo on the main buses, and turns on only what Foil connects.
    pub fn arrange(&self, is_instrument: bool, sidechain: bool) {
        let current = |direction| -> Vec<SpeakerArrangement> {
            (0..self.buses(kAudio, direction))
                .map(|index| {
                    let mut speakers = SpeakerArr::kStereo;
                    if index != 0 {
                        // SAFETY: See the module.
                        unsafe {
                            self.processor.getBusArrangement(
                                number(direction),
                                index,
                                &raw mut speakers,
                            )
                        };
                    }
                    speakers
                })
                .collect()
        };
        let (mut inputs, mut outputs) = (current(kInput), current(kOutput));
        // SAFETY: See the module. A plug-in may refuse, which `layout` then shows.
        unsafe {
            self.processor.setBusArrangements(
                inputs.as_mut_ptr(),
                inputs.len() as i32,
                outputs.as_mut_ptr(),
                outputs.len() as i32,
            );
        }
        let sidechain = sidechain
            && !is_instrument
            && self
                .layout()
                .is_some_and(|layout| layout.side_channels().is_some());
        for (kind, direction, main, side) in [
            (kAudio, kInput, !is_instrument, sidechain),
            (kAudio, kOutput, true, false),
            (kEvent, kInput, is_instrument, false),
            (kEvent, kOutput, false, false),
        ] {
            for index in 0..self.buses(kind, direction) {
                let state = (index == 0 && main || index == 1 && side).into();
                // SAFETY: See the module.
                unsafe {
                    self.component
                        .activateBus(number(kind), number(direction), index, state)
                };
            }
        }
    }

    pub fn layout(&self) -> Option<Layout> {
        let channels = |direction| -> Option<Vec<u32>> {
            (0..self.buses(kAudio, direction))
                .map(|index| {
                    // SAFETY: See the module. This is plain data, for which zeros are valid.
                    let (result, info) = unsafe {
                        let mut info: BusInfo = std::mem::zeroed();
                        let result = self.component.getBusInfo(
                            number(kAudio),
                            number(direction),
                            index,
                            &raw mut info,
                        );
                        (result, info)
                    };
                    (result == kResultOk).then_some(u32::try_from(info.channelCount).ok()?)
                })
                .collect()
        };
        Some(Layout {
            inputs: channels(kInput)?,
            outputs: channels(kOutput)?,
            has_notes: self.buses(kEvent, kInput) != 0,
        })
    }

    /// Turns the plug-in on, after which only [`Processor`] may render.
    pub fn activate(&self, rate_hz: u32, frames: u32, offline: bool) -> Result<(), &'static str> {
        let mut setup = ProcessSetup {
            processMode: mode(offline),
            symbolicSampleSize: number(kSample32),
            maxSamplesPerBlock: frames as i32,
            sampleRate: rate_hz.into(),
        };
        // SAFETY: See the module.
        let ready = unsafe { self.processor.setupProcessing(&raw mut setup) };
        if !accepted(ready) {
            return Err("doesn’t support this sample rate or block size");
        }
        // SAFETY: See the module.
        if accepted(unsafe { self.component.setActive(1) }) {
            Ok(())
        } else {
            Err("couldn’t be activated")
        }
    }

    pub fn deactivate(&self) {
        // SAFETY: See the module.
        unsafe { self.component.setActive(0) };
    }

    pub fn latency_frames(&self) -> u32 {
        // SAFETY: See the module.
        unsafe { self.processor.getLatencySamples() }
    }

    pub fn processor(&self) -> ComPtr<IAudioProcessor> {
        self.processor.clone()
    }

    /// The settings of the half that renders. A plug-in without any returns no bytes.
    pub fn component_state(&self) -> Option<Vec<u8>> {
        let memory = Memory::new(Vec::new());
        // SAFETY: See the module.
        let result = unsafe { self.component.getState(pointer(&memory)) };
        let has_none = result == kNotImplemented && self.parameter_count() == 0;
        (result == kResultOk || has_none).then(|| memory.take())
    }

    pub fn set_component_state(&self, settings: Vec<u8>) -> bool {
        // SAFETY: See the module.
        unsafe { self.component.setState(pointer(&Memory::new(settings))) == kResultOk }
    }

    /// Tells a separate controller what the other half holds.
    pub fn show_component_state(&self, settings: Vec<u8>) {
        if let (Some(controller), Some(_)) = (&self.controller, &self.separate) {
            // SAFETY: See the module.
            let result = unsafe { controller.setComponentState(pointer(&Memory::new(settings))) };
            if !accepted(result) {
                eprintln!("The plug-in’s controls could not read its settings");
            }
        }
    }

    /// The settings that only a separate controller knows, such as the layout of its window.
    pub fn controller_state(&self) -> Option<Vec<u8>> {
        let (Some(controller), Some(_)) = (&self.controller, &self.separate) else {
            return Some(Vec::new());
        };
        let memory = Memory::new(Vec::new());
        // SAFETY: See the module.
        let result = unsafe { controller.getState(pointer(&memory)) };
        accepted(result).then(|| memory.take())
    }

    pub fn set_controller_state(&self, settings: Vec<u8>) {
        if let (Some(controller), Some(_)) = (&self.controller, &self.separate) {
            // SAFETY: See the module.
            let result = unsafe { controller.setState(pointer(&Memory::new(settings))) };
            if !accepted(result) {
                eprintln!("The plug-in’s controls could not restore their own settings");
            }
        }
    }

    fn parameter_count(&self) -> i32 {
        self.controller.as_ref().map_or(0, |controller| {
            // SAFETY: See the module.
            unsafe { controller.getParameterCount() }.min(MAX_PARAMETERS)
        })
    }

    pub fn parameters(&self) -> Vec<Parameter> {
        let Some(controller) = &self.controller else {
            return Vec::new();
        };
        (0..self.parameter_count())
            .filter_map(|index| {
                // SAFETY: See the module. This is plain data, for which zeros are valid.
                let (result, info) = unsafe {
                    let mut info: ParameterInfo = std::mem::zeroed();
                    (controller.getParameterInfo(index, &raw mut info), info)
                };
                (result == kResultOk).then(|| Parameter {
                    id: info.id,
                    name: wide(&info.title),
                    flags: info.flags,
                    steps: info.stepCount.max(0).cast_unsigned(),
                    group: info.unitId,
                })
            })
            .collect()
    }

    pub fn groups(&self) -> Vec<Group> {
        let Some(units) = &self.units else {
            return Vec::new();
        };
        // SAFETY: See the module.
        let count = unsafe { units.getUnitCount() }.min(MAX_UNITS);
        (0..count)
            .filter_map(|index| {
                // SAFETY: See the module. This is plain data, for which zeros are valid.
                let (result, info) = unsafe {
                    let mut info: UnitInfo = std::mem::zeroed();
                    (units.getUnitInfo(index, &raw mut info), info)
                };
                (result == kResultOk).then(|| Group {
                    id: info.id,
                    parent: info.parentUnitId,
                    name: wide(&info.name),
                })
            })
            .collect()
    }

    /// A value between 0 and 1.
    pub fn value(&self, id: u32) -> Option<f64> {
        // SAFETY: See the module.
        let value = unsafe { self.controller.as_ref()?.getParamNormalized(id) };
        value.is_finite().then_some(value)
    }

    /// Moves a control. The half that renders has to be told separately.
    pub fn show_value(&self, id: u32, value: f64) {
        if let Some(controller) = &self.controller {
            // SAFETY: See the module. A plug-in may ignore a value it does not show.
            unsafe { controller.setParamNormalized(id, value) };
        }
    }

    pub fn view(&self) -> Option<ComPtr<IPlugView>> {
        // SAFETY: See the module. The caller owns a new view.
        unsafe { ComPtr::from_raw(self.controller.as_ref()?.createView(c"editor".as_ptr())) }
    }

    /// The parameter that a MIDI controller moves.
    pub fn assigned(&self, channel: usize, controller: usize) -> Option<u32> {
        let mut id = 0;
        // SAFETY: See the module.
        let result = unsafe {
            self.mapping.as_ref()?.getMidiControllerAssignment(
                0,
                channel as i16,
                controller as i16,
                &raw mut id,
            )
        };
        (result == kResultOk).then_some(id)
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        // SAFETY: See the module.
        unsafe {
            if let Some([component, controller]) = &self.connection {
                component.disconnect(controller.as_ptr());
                controller.disconnect(component.as_ptr());
            }
            if let Some(controller) = &self.controller {
                controller.setComponentHandler(std::ptr::null_mut());
            }
        }
    }
}

fn mode(offline: bool) -> i32 {
    if offline {
        number(kOffline)
    } else {
        number(kRealtime)
    }
}

/// The audio of every bus on one side, and the pointers that describe it to the plug-in.
struct Buses {
    samples: Vec<Vec<f32>>,
    channels: Vec<*mut f32>,
    buses: Vec<AudioBusBuffers>,
}

impl Buses {
    fn new(layout: &[u32], frames: usize) -> Self {
        let channels = layout.iter().sum::<u32>() as usize;
        Self {
            samples: vec![vec![0.; frames]; channels],
            channels: vec![std::ptr::null_mut(); channels],
            buses: layout
                .iter()
                .map(|&count| AudioBusBuffers {
                    numChannels: count as i32,
                    silenceFlags: 0,
                    __field0: AudioBusBuffers__type0 {
                        channelBuffers32: std::ptr::null_mut(),
                    },
                })
                .collect(),
        }
    }

    /// The pointers are valid until `self` is used in another way.
    fn describe(&mut self) -> (*mut AudioBusBuffers, i32) {
        for (pointer, samples) in self.channels.iter_mut().zip(&mut self.samples) {
            *pointer = samples.as_mut_ptr();
        }
        let mut channels = self.channels.as_mut_slice();
        for bus in &mut self.buses {
            let count = bus.numChannels as usize;
            let (own, rest) = std::mem::take(&mut channels).split_at_mut(count);
            channels = rest;
            bus.silenceFlags = 0;
            bus.__field0.channelBuffers32 = own.as_mut_ptr();
        }
        (self.buses.as_mut_ptr(), self.buses.len() as i32)
    }
}

/// The right to render, with everything a block needs. It is made once and allocates nothing after.
pub(super) struct Processor {
    processor: ComPtr<IAudioProcessor>,
    offline: bool,
    frames: usize,
    inputs: Buses,
    outputs: Buses,
    pub changes: ComWrapper<InputChanges>,
    pub moved: ComWrapper<OutputChanges>,
    pub notes: ComWrapper<Events>,
    ignored: ComWrapper<Events>,
}

// SAFETY: The interface says that rendering happens on another thread than everything else. The
// objects and pointers besides it are reachable only through this value, so one thread at a time.
unsafe impl Send for Processor {}

/// How many values, parameters and notes one block can bring.
pub(super) struct Capacity {
    pub points: usize,
    pub parameters: usize,
    pub notes: usize,
}

impl Processor {
    pub fn new(
        processor: ComPtr<IAudioProcessor>,
        layout: &Layout,
        frames: u32,
        offline: bool,
        capacity: &Capacity,
    ) -> Self {
        let frames = frames as usize;
        Self {
            processor,
            offline,
            frames,
            inputs: Buses::new(&layout.inputs, frames),
            outputs: Buses::new(&layout.outputs, frames),
            changes: InputChanges::new(capacity.points, capacity.parameters),
            moved: OutputChanges::new(MAX_MOVED),
            notes: Events::new(capacity.notes),
            ignored: Events::new(0),
        }
    }

    pub fn set_processing(&self, on: bool) {
        // SAFETY: See the module. Many plug-ins do not implement this.
        unsafe { self.processor.setProcessing(on.into()) };
    }

    /// An endless tail counts as none.
    pub fn tail_frames(&self) -> u32 {
        // SAFETY: See the module.
        let frames = unsafe { self.processor.getTailSamples() };
        if frames == kInfiniteTail { 0 } else { frames }
    }

    /// One buffer for each input channel, starting with the main bus.
    pub fn inputs(&mut self) -> &mut [Vec<f32>] {
        &mut self.inputs.samples
    }

    pub fn outputs(&self) -> &[Vec<f32>] {
        &self.outputs.samples
    }

    /// Renders `frames`, or only delivers the changes if there are none.
    pub fn process(&mut self, frames: usize, context: &mut ProcessContext) -> bool {
        let frames = frames.min(self.frames);
        let ((inputs, input_count), (outputs, output_count)) = if frames == 0 {
            Default::default()
        } else {
            (self.inputs.describe(), self.outputs.describe())
        };
        self.moved.clear();
        let mut data = ProcessData {
            processMode: mode(self.offline),
            symbolicSampleSize: number(kSample32),
            numSamples: frames as i32,
            numInputs: input_count,
            numOutputs: output_count,
            inputs,
            outputs,
            inputParameterChanges: pointer(&self.changes),
            outputParameterChanges: pointer(&self.moved),
            inputEvents: pointer(&self.notes),
            outputEvents: pointer(&self.ignored),
            processContext: context,
        };
        // SAFETY: See the module. Every buffer holds at least `frames` samples.
        unsafe { self.processor.process(&raw mut data) == kResultOk }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_class_has_one_text_whatever_the_byte_order_of_the_system() {
        let class = Vst3Class::new([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54,
            0x32, 0x10,
        ]);
        let id = vst3::uid(0x0123_4567, 0x89ab_cdef, 0xfedc_ba98, 0x7654_3210);
        assert_eq!(id_of(class), id);
        assert_eq!(class_of(&id), class);
        assert_eq!(class.to_string(), "0123456789ABCDEFFEDCBA9876543210");
        // How a Windows plug-in stores the same ID in memory.
        let windows = [
            0x67, 0x45, 0x23, 0x01, 0xab, 0x89, 0xef, 0xcd, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54,
            0x32, 0x10,
        ];
        assert_eq!(reordered(windows, true), class.bytes());
        assert_eq!(reordered(class.bytes(), true), windows);
    }
}
