//! The view of a VST3 plug-in.
//!
//! As in `com`, every `unsafe` block rests on the plug-in implementing the interfaces it says it
//! does.

use std::{cell::Cell, ffi::c_void, ptr::null_mut, thread::ThreadId};

use vst3::{
    Class, ComPtr, ComWrapper,
    Steinberg::{
        FIDString, IPlugFrame, IPlugFrameTrait, IPlugView, IPlugViewContentScaleSupport,
        IPlugViewContentScaleSupportTrait, IPlugViewTrait, ViewRect, kInvalidArgument,
        kPlatformTypeHWND, kPlatformTypeNSView, kResultFalse, kResultOk, tresult,
    },
};
use winit::{
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::Window,
};

use super::{
    super::host::{Extent, MainThread, View},
    objects::pointer,
    unit::Vst3,
};

const PLATFORM: FIDString = if cfg!(windows) {
    kPlatformTypeHWND
} else {
    kPlatformTypeNSView
};

fn extent(rect: &ViewRect) -> Option<Extent> {
    Some(Extent {
        width: u32::try_from(rect.right.checked_sub(rect.left)?).ok()?,
        height: u32::try_from(rect.bottom.checked_sub(rect.top)?).ok()?,
    })
}

fn rect(size: Extent) -> ViewRect {
    let length = |length| i32::try_from(length).unwrap_or(i32::MAX);
    ViewRect {
        left: 0,
        top: 0,
        right: length(size.width),
        bottom: length(size.height),
    }
}

/// Hears how large a plug-in wants its window to be.
pub(super) struct Frame {
    pub index: usize,
    pub main: MainThread<Vst3>,
    pub main_thread: ThreadId,
    /// A plug-in may ask again while it is being told its new size.
    pub resizing: Cell<bool>,
}

impl Class for Frame {
    type Interfaces = (IPlugFrame,);
}

impl IPlugFrameTrait for Frame {
    unsafe fn resizeView(&self, view: *mut IPlugView, size: *mut ViewRect) -> tresult {
        if view.is_null() || size.is_null() {
            return kInvalidArgument;
        }
        if std::thread::current().id() != self.main_thread {
            return kResultFalse;
        }
        if self.resizing.replace(true) {
            return kResultOk;
        }
        // SAFETY: See the module.
        let (size, view) = unsafe { (*size, vst3::ComRef::from_raw(view)) };
        let taken = extent(&size).zip(view).is_some_and(|(wanted, view)| {
            let posted = self
                .main
                .post_to(self.index, move |unit| unit.editor_requested(wanted));
            let mut size = rect(wanted);
            // SAFETY: See the module. The plug-in waits for this before it draws in the new size.
            posted && unsafe { view.onSize(&raw mut size) } == kResultOk
        });
        self.resizing.set(false);
        if taken { kResultOk } else { kResultFalse }
    }
}

pub(super) struct Vst3View {
    view: ComPtr<IPlugView>,
    attached: bool,
    /// The plug-in calls it until the view is closed.
    _frame: ComWrapper<Frame>,
}

fn parent(window: &Window) -> Option<*mut c_void> {
    match window.window_handle().ok()?.as_raw() {
        #[cfg(target_os = "macos")]
        RawWindowHandle::AppKit(handle) => Some(handle.ns_view.as_ptr()),
        #[cfg(windows)]
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as *mut c_void),
        _ => None,
    }
}

impl View for Vst3View {
    type Plugin = Vst3;

    fn create(plugin: &mut Vst3) -> Option<Self> {
        let view = plugin.view()?;
        let frame = ComWrapper::new(plugin.frame());
        // SAFETY: See the module.
        let is_supported = unsafe {
            view.isPlatformTypeSupported(PLATFORM) == kResultOk
                && view.setFrame(pointer(&frame)) == kResultOk
        };
        is_supported.then_some(Self {
            view,
            attached: false,
            _frame: frame,
        })
    }

    fn attach(&mut self, _: &mut Vst3, window: &Window) -> bool {
        self.attached = parent(window).is_some_and(|parent| {
            // SAFETY: See the module. The host closes the view before the window it was put into.
            unsafe { self.view.attached(parent, PLATFORM) == kResultOk }
        });
        self.attached
    }

    fn size(&self, _: &mut Vst3) -> Option<Extent> {
        let mut size = rect(Extent {
            width: 0,
            height: 0,
        });
        // SAFETY: See the module.
        let known = unsafe { self.view.getSize(&raw mut size) } == kResultOk;
        extent(&size).filter(|size| known && size.width != 0 && size.height != 0)
    }

    fn is_resizable(&self, _: &mut Vst3) -> bool {
        // SAFETY: See the module.
        unsafe { self.view.canResize() == kResultOk }
    }

    fn resize(&mut self, _: &mut Vst3, size: Extent) -> Option<Extent> {
        let mut size = rect(size);
        // SAFETY: See the module. A plug-in without limits leaves the size as it is.
        unsafe {
            self.view.checkSizeConstraint(&raw mut size);
            if self.view.onSize(&raw mut size) != kResultOk {
                return None;
            }
        }
        extent(&size)
    }

    fn set_scale(&mut self, _: &mut Vst3, scale: f64) {
        if let Some(view) = self.view.cast::<IPlugViewContentScaleSupport>() {
            // SAFETY: See the module. A plug-in that refuses scales its own window.
            unsafe { view.setContentScaleFactor(scale as f32) };
        }
    }

    fn close(self, _: &mut Vst3) {
        // SAFETY: See the module.
        unsafe {
            if self.attached {
                self.view.removed();
            }
            self.view.setFrame(null_mut());
        }
    }
}
