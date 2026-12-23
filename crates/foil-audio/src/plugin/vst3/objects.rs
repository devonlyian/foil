//! The objects that Foil lends to a plug-in.
//!
//! VST3 calls them through raw pointers, so each method is an `unsafe fn` by definition. Every
//! pointer a plug-in passes in is checked for null, and is otherwise trusted to be what the
//! interface says it is: nothing here can check more, and the host process contains the rest.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ffi::{CStr, CString, c_void},
    ptr::{self, null_mut},
    rc::Rc,
    slice,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::Ordering::{Relaxed, Release},
    },
};

use foil_project::session::routing::MAX_PLUGIN_STATE_BYTES;
use vst3::{
    Class, ComWrapper, Interface,
    Steinberg::{
        FIDString, IBStream,
        IBStream_::{IStreamSeekMode, IStreamSeekMode_::*},
        IBStreamTrait, TBool, TUID,
        Vst::{
            Event, IAttributeList, IAttributeList_::AttrID, IAttributeListTrait, IComponentHandler,
            IComponentHandler2, IComponentHandler2Trait, IComponentHandlerTrait, IEventList,
            IEventListTrait, IHostApplication, IHostApplicationTrait, IMessage, IMessageTrait,
            IParamValueQueue, IParamValueQueueTrait, IParameterChanges, IParameterChangesTrait,
            ParamID, ParamValue, RestartFlags_::*, String128, TChar,
        },
        kInvalidArgument, kNoInterface, kNotImplemented, kResultFalse, kResultOk, tresult,
    },
};

use super::{
    super::host::MainThread,
    unit::{Asked, Vst3},
};

/// Writes a result to where a plug-in wants it.
///
/// # Safety
///
/// `target` is null or can be written to.
unsafe fn give<T>(target: *mut T, value: T) -> tresult {
    if target.is_null() {
        return kInvalidArgument;
    }
    // SAFETY: The caller vouches for `target`.
    unsafe { target.write_unaligned(value) };
    kResultOk
}

/// Writes two results that belong together.
///
/// # Safety
///
/// Like [`give`], for both.
unsafe fn give_pair<A, B>(first: (*mut A, A), second: (*mut B, B)) -> tresult {
    // SAFETY: The caller vouches for both.
    let given = unsafe { give(first.0, first.1) };
    if given != kResultOk {
        return given;
    }
    // SAFETY: As above.
    unsafe { give(second.0, second.1) }
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A pointer to one of an object's interfaces, which lives as long as the object does.
pub(super) fn pointer<C: Class, I: Interface>(object: &ComWrapper<C>) -> *mut I {
    object
        .as_com_ref::<I>()
        .map_or(null_mut(), |object| object.as_ptr())
}

pub(super) struct Application;

impl Class for Application {
    type Interfaces = (IHostApplication,);
}

impl IHostApplicationTrait for Application {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        let mut text = [0; 128];
        for (to, from) in text.iter_mut().zip("Foil".encode_utf16()) {
            *to = from;
        }
        // SAFETY: See the module.
        unsafe { give(name, text) }
    }

    unsafe fn createInstance(
        &self,
        class: *mut TUID,
        interface: *mut TUID,
        object: *mut *mut c_void,
    ) -> tresult {
        if class.is_null() || interface.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: See the module.
        let ids = unsafe { [class.read_unaligned(), interface.read_unaligned()] };
        let is = |guid: [u8; 16]| ids.iter().all(|id| id.map(|byte| byte as u8) == guid);
        let made = if is(IMessage::IID) {
            ComWrapper::new(Message::default())
                .to_com_ptr::<IMessage>()
                .map(|message| message.into_raw().cast())
        } else if is(IAttributeList::IID) {
            ComWrapper::new(Attributes::default())
                .to_com_ptr::<IAttributeList>()
                .map(|list| list.into_raw().cast())
        } else {
            None
        };
        // SAFETY: See the module.
        let given = unsafe { give(object, made.unwrap_or(null_mut())) };
        if given == kResultOk && made.is_none() {
            kNoInterface
        } else {
            given
        }
    }
}

struct Message {
    id: Mutex<CString>,
    attributes: ComWrapper<Attributes>,
}

impl Default for Message {
    fn default() -> Self {
        Self {
            id: Mutex::default(),
            attributes: ComWrapper::new(Attributes::default()),
        }
    }
}

impl Class for Message {
    type Interfaces = (IMessage,);
}

impl IMessageTrait for Message {
    unsafe fn getMessageID(&self) -> FIDString {
        lock(&self.id).as_ptr()
    }

    unsafe fn setMessageID(&self, id: FIDString) {
        if !id.is_null() {
            // SAFETY: See the module.
            *lock(&self.id) = unsafe { CStr::from_ptr(id) }.to_owned();
        }
    }

    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        pointer(&self.attributes)
    }
}

enum Attribute {
    Int(i64),
    Float(f64),
    Text(Vec<TChar>),
    Bytes(Box<[u8]>),
}

/// What the two halves of a plug-in tell each other.
#[derive(Default)]
struct Attributes(Mutex<BTreeMap<CString, Attribute>>);

impl Class for Attributes {
    type Interfaces = (IAttributeList,);
}

impl Attributes {
    /// # Safety
    ///
    /// `id` is null or a C string.
    unsafe fn set(&self, id: AttrID, value: Attribute) -> tresult {
        if id.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: The caller vouches for `id`.
        let id = unsafe { CStr::from_ptr(id) };
        lock(&self.0).insert(id.to_owned(), value);
        kResultOk
    }

    /// Runs `give` with the value of `id` while nothing can replace it.
    ///
    /// # Safety
    ///
    /// `id` is null or a C string.
    unsafe fn get(&self, id: AttrID, give: impl FnOnce(&Attribute) -> tresult) -> tresult {
        if id.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: The caller vouches for `id`.
        let id = unsafe { CStr::from_ptr(id) };
        lock(&self.0).get(id).map_or(kResultFalse, give)
    }
}

impl IAttributeListTrait for Attributes {
    unsafe fn setInt(&self, id: AttrID, value: i64) -> tresult {
        // SAFETY: See the module.
        unsafe { self.set(id, Attribute::Int(value)) }
    }

    unsafe fn getInt(&self, id: AttrID, value: *mut i64) -> tresult {
        // SAFETY: See the module.
        unsafe {
            self.get(id, |found| match found {
                Attribute::Int(found) => give(value, *found),
                _ => kResultFalse,
            })
        }
    }

    unsafe fn setFloat(&self, id: AttrID, value: f64) -> tresult {
        // SAFETY: See the module.
        unsafe { self.set(id, Attribute::Float(value)) }
    }

    unsafe fn getFloat(&self, id: AttrID, value: *mut f64) -> tresult {
        // SAFETY: See the module.
        unsafe {
            self.get(id, |found| match found {
                Attribute::Float(found) => give(value, *found),
                _ => kResultFalse,
            })
        }
    }

    unsafe fn setString(&self, id: AttrID, string: *const TChar) -> tresult {
        if string.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: See the module. The string ends with a zero.
        unsafe {
            let length = (0..).take_while(|&index| *string.add(index) != 0).count();
            let text = slice::from_raw_parts(string, length).to_vec();
            self.set(id, Attribute::Text(text))
        }
    }

    unsafe fn getString(&self, id: AttrID, string: *mut TChar, bytes: u32) -> tresult {
        let room = bytes as usize / size_of::<TChar>();
        if string.is_null() || room == 0 {
            return kInvalidArgument;
        }
        // SAFETY: See the module. A text that is too long is cut to leave room for its end.
        unsafe {
            self.get(id, |found| {
                let Attribute::Text(text) = found else {
                    return kResultFalse;
                };
                let length = text.len().min(room - 1);
                ptr::copy_nonoverlapping(text.as_ptr(), string, length);
                give(string.add(length), 0)
            })
        }
    }

    unsafe fn setBinary(&self, id: AttrID, data: *const c_void, bytes: u32) -> tresult {
        if data.is_null() && bytes != 0 {
            return kInvalidArgument;
        }
        let data = if data.is_null() {
            Box::default()
        } else {
            // SAFETY: See the module.
            unsafe { slice::from_raw_parts(data.cast(), bytes as usize) }.into()
        };
        // SAFETY: See the module.
        unsafe { self.set(id, Attribute::Bytes(data)) }
    }

    /// The bytes stay where they are until the plug-in replaces them or releases the list.
    unsafe fn getBinary(&self, id: AttrID, data: *mut *const c_void, bytes: *mut u32) -> tresult {
        // SAFETY: See the module.
        unsafe {
            self.get(id, |found| {
                let Attribute::Bytes(found) = found else {
                    return kResultFalse;
                };
                give_pair((data, found.as_ptr().cast()), (bytes, found.len() as u32))
            })
        }
    }
}

/// Settings on their way in or out, within the limit for saved settings.
pub(super) struct Memory {
    bytes: RefCell<Vec<u8>>,
    position: Cell<usize>,
}

impl Memory {
    pub fn new(bytes: Vec<u8>) -> ComWrapper<Self> {
        ComWrapper::new(Self {
            bytes: RefCell::new(bytes),
            position: Cell::new(0),
        })
    }

    pub fn take(&self) -> Vec<u8> {
        self.bytes.take()
    }
}

impl Class for Memory {
    type Interfaces = (IBStream,);
}

impl IBStreamTrait for Memory {
    unsafe fn read(&self, buffer: *mut c_void, count: i32, done: *mut i32) -> tresult {
        let Ok(count) = usize::try_from(count) else {
            return kInvalidArgument;
        };
        let bytes = self.bytes.borrow();
        let rest = bytes.get(self.position.get()..).unwrap_or_default();
        let count = count.min(rest.len());
        if count != 0 {
            if buffer.is_null() {
                return kInvalidArgument;
            }
            // SAFETY: See the module.
            unsafe { ptr::copy_nonoverlapping(rest.as_ptr(), buffer.cast(), count) };
            self.position.set(self.position.get() + count);
        }
        if !done.is_null() {
            // SAFETY: See the module.
            return unsafe { give(done, count as i32) };
        }
        kResultOk
    }

    unsafe fn write(&self, buffer: *mut c_void, count: i32, done: *mut i32) -> tresult {
        let start = self.position.get();
        let end = usize::try_from(count).ok().map(|count| start + count);
        let Some(end) = end.filter(|&end| end <= MAX_PLUGIN_STATE_BYTES) else {
            return kResultFalse;
        };
        if end != start {
            if buffer.is_null() {
                return kInvalidArgument;
            }
            // SAFETY: See the module.
            let new = unsafe { slice::from_raw_parts(buffer.cast::<u8>(), end - start) };
            let mut bytes = self.bytes.borrow_mut();
            if bytes.len() < end {
                bytes.resize(end, 0);
            }
            bytes[start..end].copy_from_slice(new);
            self.position.set(end);
        }
        if !done.is_null() {
            // SAFETY: See the module.
            return unsafe { give(done, count) };
        }
        kResultOk
    }

    unsafe fn seek(&self, offset: i64, mode: i32, result: *mut i64) -> tresult {
        let from = match mode as IStreamSeekMode {
            mode if mode == kIBSeekSet => 0,
            mode if mode == kIBSeekCur => self.position.get(),
            mode if mode == kIBSeekEnd => self.bytes.borrow().len(),
            _ => return kInvalidArgument,
        };
        let position = (from as i64)
            .checked_add(offset)
            .and_then(|position| usize::try_from(position).ok())
            .filter(|&position| position <= MAX_PLUGIN_STATE_BYTES);
        let Some(position) = position else {
            return kInvalidArgument;
        };
        self.position.set(position);
        if !result.is_null() {
            // SAFETY: See the module.
            return unsafe { give(result, position as i64) };
        }
        kResultOk
    }

    unsafe fn tell(&self, position: *mut i64) -> tresult {
        // SAFETY: See the module.
        unsafe { give(position, self.position.get() as i64) }
    }
}

/// Hears what a plug-in changed by itself. Plug-ins do not always keep to the main thread.
pub(super) struct Handler {
    pub asked: Arc<Asked>,
    pub main: MainThread<Vst3>,
}

impl Class for Handler {
    type Interfaces = (IComponentHandler, IComponentHandler2);
}

impl IComponentHandlerTrait for Handler {
    unsafe fn beginEdit(&self, _: ParamID) -> tresult {
        self.asked.signals.gestures.fetch_add(1, Relaxed);
        kResultOk
    }

    unsafe fn performEdit(&self, id: ParamID, value: ParamValue) -> tresult {
        if self.asked.edited(id, value) {
            kResultOk
        } else {
            kInvalidArgument
        }
    }

    unsafe fn endEdit(&self, _: ParamID) -> tresult {
        // A plug-in may end more edits than it began.
        let ended = self
            .asked
            .signals
            .gestures
            .try_update(Relaxed, Relaxed, |count| (count > 0).then(|| count - 1));
        if ended.is_ok() {
            kResultOk
        } else {
            kResultFalse
        }
    }

    unsafe fn restartComponent(&self, flags: i32) -> tresult {
        let has = |wanted: i32| flags & wanted != 0;
        if has(kReloadComponent) {
            self.asked.reload.store(true, Release);
        }
        if has(kReloadComponent | kIoChanged | kLatencyChanged) {
            self.asked.signals.restart.store(true, Release);
        }
        if has(kParamValuesChanged) {
            self.asked.reread.store(true, Release);
            self.asked.changed();
        }
        if has(kMidiCCAssignmentChanged) {
            self.asked.remap.store(true, Release);
        }
        if has(kParamValuesChanged | kMidiCCAssignmentChanged) {
            self.main.wake();
        }
        kResultOk
    }
}

impl IComponentHandler2Trait for Handler {
    unsafe fn setDirty(&self, dirty: TBool) -> tresult {
        if dirty != 0 {
            self.asked.changed();
        }
        kResultOk
    }

    unsafe fn requestOpenEditor(&self, _: FIDString) -> tresult {
        kNotImplemented
    }

    unsafe fn startGroupEdit(&self) -> tresult {
        kResultOk
    }

    unsafe fn finishGroupEdit(&self) -> tresult {
        kResultOk
    }
}

/// A normalized value for one parameter, at a sample offset within the block.
#[derive(Clone, Copy, Default)]
pub(super) struct Point {
    pub id: ParamID,
    pub offset: i32,
    /// Its place among the points at the same time.
    pub order: u32,
    pub value: ParamValue,
    /// It came from the controls, so they know it.
    pub is_shown: bool,
}

struct InputQueue {
    points: Rc<[Cell<Point>]>,
    first: Cell<usize>,
    count: Cell<usize>,
}

impl Class for InputQueue {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for InputQueue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.points[self.first.get()].get().id
    }

    unsafe fn getPointCount(&self) -> i32 {
        self.count.get() as i32
    }

    unsafe fn getPoint(&self, index: i32, offset: *mut i32, value: *mut ParamValue) -> tresult {
        let index = usize::try_from(index).ok();
        let Some(index) = index.filter(|&index| index < self.count.get()) else {
            return kInvalidArgument;
        };
        let point = self.points[self.first.get() + index].get();
        // SAFETY: See the module.
        unsafe { give_pair((offset, point.offset), (value, point.value)) }
    }

    unsafe fn addPoint(&self, _: i32, _: ParamValue, _: *mut i32) -> tresult {
        kResultFalse
    }
}

/// The values a block brings, made once and filled again for each block.
pub(super) struct InputChanges {
    points: Rc<[Cell<Point>]>,
    queues: Box<[ComWrapper<InputQueue>]>,
    count: Cell<usize>,
}

impl InputChanges {
    pub fn new(points: usize, parameters: usize) -> ComWrapper<Self> {
        let points: Rc<[_]> = vec![Cell::new(Point::default()); points].into();
        let queue = |_| {
            ComWrapper::new(InputQueue {
                points: Rc::clone(&points),
                first: Cell::new(0),
                count: Cell::new(0),
            })
        };
        ComWrapper::new(Self {
            queues: (0..parameters).map(queue).collect(),
            points,
            count: Cell::new(0),
        })
    }

    /// Takes points in the order of their parameters, and of their time within each. Of several
    /// at the same time, the last counts. Whatever exceeds the capacity is left out.
    pub fn fill(&self, points: &[Point]) {
        let mut used = 0;
        let mut queues = self.queues.iter();
        let mut current: Option<&ComWrapper<InputQueue>> = None;
        self.count.set(0);
        let mut previous = None;
        for &point in points {
            let same = previous == Some(point.id);
            if same && used != 0 && self.points[used - 1].get().offset == point.offset {
                self.points[used - 1].set(point);
                continue;
            }
            let Some(slot) = self.points.get(used) else {
                return;
            };
            if !same {
                let Some(queue) = queues.next() else {
                    return;
                };
                queue.first.set(used);
                queue.count.set(0);
                self.count.set(self.count.get() + 1);
                current = Some(queue);
                previous = Some(point.id);
            }
            slot.set(point);
            used += 1;
            if let Some(queue) = current {
                queue.count.set(queue.count.get() + 1);
            }
        }
    }
}

impl Class for InputChanges {
    type Interfaces = (IParameterChanges,);
}

impl IParameterChangesTrait for InputChanges {
    unsafe fn getParameterCount(&self) -> i32 {
        self.count.get() as i32
    }

    unsafe fn getParameterData(&self, index: i32) -> *mut IParamValueQueue {
        usize::try_from(index)
            .ok()
            .filter(|&index| index < self.count.get())
            .map_or(null_mut(), |index| pointer(&self.queues[index]))
    }

    unsafe fn addParameterData(&self, _: *const ParamID, _: *mut i32) -> *mut IParamValueQueue {
        null_mut()
    }
}

/// Keeps only the last value of a parameter that the plug-in moved itself.
#[derive(Default)]
struct OutputQueue {
    id: Cell<ParamID>,
    last: Cell<Option<(i32, ParamValue)>>,
}

impl Class for OutputQueue {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for OutputQueue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id.get()
    }

    unsafe fn getPointCount(&self) -> i32 {
        self.last.get().is_some().into()
    }

    unsafe fn getPoint(&self, index: i32, offset: *mut i32, value: *mut ParamValue) -> tresult {
        let Some((at, last)) = self.last.get().filter(|_| index == 0) else {
            return kInvalidArgument;
        };
        // SAFETY: See the module.
        unsafe { give_pair((offset, at), (value, last)) }
    }

    unsafe fn addPoint(&self, offset: i32, value: ParamValue, index: *mut i32) -> tresult {
        self.last.set(Some((offset, value)));
        if !index.is_null() {
            // SAFETY: See the module.
            return unsafe { give(index, 0) };
        }
        kResultOk
    }
}

/// Where a plug-in reports the parameters it moved itself.
pub(super) struct OutputChanges {
    queues: Box<[ComWrapper<OutputQueue>]>,
    count: Cell<usize>,
}

impl OutputChanges {
    pub fn new(parameters: usize) -> ComWrapper<Self> {
        ComWrapper::new(Self {
            queues: (0..parameters)
                .map(|_| ComWrapper::new(OutputQueue::default()))
                .collect(),
            count: Cell::new(0),
        })
    }

    pub fn clear(&self) {
        self.count.set(0);
    }

    pub fn iter(&self) -> impl Iterator<Item = (ParamID, ParamValue)> {
        self.queues[..self.count.get()]
            .iter()
            .filter_map(|queue| Some((queue.id.get(), queue.last.get()?.1)))
    }
}

impl Class for OutputChanges {
    type Interfaces = (IParameterChanges,);
}

impl IParameterChangesTrait for OutputChanges {
    unsafe fn getParameterCount(&self) -> i32 {
        self.count.get() as i32
    }

    unsafe fn getParameterData(&self, index: i32) -> *mut IParamValueQueue {
        usize::try_from(index)
            .ok()
            .filter(|&index| index < self.count.get())
            .map_or(null_mut(), |index| pointer(&self.queues[index]))
    }

    unsafe fn addParameterData(
        &self,
        id: *const ParamID,
        index: *mut i32,
    ) -> *mut IParamValueQueue {
        if id.is_null() {
            return null_mut();
        }
        // SAFETY: See the module.
        let id = unsafe { id.read_unaligned() };
        let count = self.count.get();
        let known = self.queues[..count]
            .iter()
            .position(|queue| queue.id.get() == id);
        let at = known.unwrap_or(count);
        let Some(queue) = self.queues.get(at) else {
            return null_mut();
        };
        if known.is_none() {
            queue.id.set(id);
            queue.last.set(None);
            self.count.set(count + 1);
        }
        if !index.is_null() {
            // SAFETY: See the module.
            unsafe { give(index, at as i32) };
        }
        pointer(queue)
    }
}

/// The notes of a block, filled again for each block. A plug-in cannot add any.
pub(super) struct Events(RefCell<Vec<Event>>);

impl Events {
    pub fn new(capacity: usize) -> ComWrapper<Self> {
        ComWrapper::new(Self(RefCell::new(Vec::with_capacity(capacity))))
    }

    pub fn clear(&self) {
        self.0.borrow_mut().clear();
    }

    /// Leaves out what exceeds the capacity rather than allocate.
    pub fn push(&self, event: Event) {
        let mut events = self.0.borrow_mut();
        if events.len() < events.capacity() {
            events.push(event);
        }
    }
}

impl Class for Events {
    type Interfaces = (IEventList,);
}

impl IEventListTrait for Events {
    unsafe fn getEventCount(&self) -> i32 {
        self.0.borrow().len() as i32
    }

    unsafe fn getEvent(&self, index: i32, event: *mut Event) -> tresult {
        let found = usize::try_from(index)
            .ok()
            .and_then(|index| self.0.borrow().get(index).copied());
        match found {
            // SAFETY: See the module.
            Some(found) => unsafe { give(event, found) },
            None => kInvalidArgument,
        }
    }

    unsafe fn addEvent(&self, _: *mut Event) -> tresult {
        kResultFalse
    }
}
