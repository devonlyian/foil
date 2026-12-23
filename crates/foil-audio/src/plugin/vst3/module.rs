//! Loading a VST3 file into this process.

use std::{ffi::c_void, path::Path};

use super::com::Factory;

type GetFactory = unsafe extern "system" fn() -> *mut c_void;

/// A loaded file. Everything made from its factory must be gone before it is dropped.
pub(super) struct Module {
    /// Released before the code that made it is unloaded.
    pub factory: Factory,
    _library: Library,
}

impl Module {
    /// Runs the file's own code, which nothing can vouch for. The host process exists to contain it.
    pub fn load(path: &Path) -> Result<Self, String> {
        let library = Library::load(path)?;
        let get = library
            .function(c"GetPluginFactory")
            .ok_or("contains no VST3 plug-ins")?;
        // SAFETY: The VST3 specification gives this exported name this signature.
        let factory = unsafe {
            let get = std::mem::transmute::<*mut c_void, GetFactory>(get);
            Factory::from_raw(get())
        };
        Ok(Self {
            factory: factory.ok_or("contains no VST3 plug-ins")?,
            _library: library,
        })
    }
}

#[cfg(target_os = "macos")]
use macos::Library;
#[cfg(target_os = "macos")]
mod macos {
    use std::{
        ffi::{CStr, c_void},
        path::Path,
    };

    use objc2_core_foundation::{
        CFBundle, CFNumber, CFRetained, CFString, CFURL, kCFBundleExecutableArchitectureARM64,
        kCFBundleExecutableArchitectureX86_64,
    };

    pub struct Library(CFRetained<CFBundle>);

    impl Library {
        pub fn load(path: &Path) -> Result<Self, String> {
            let bundle = CFURL::from_directory_path(path)
                .and_then(|url| CFBundle::new(None, Some(&url)))
                .ok_or("isn’t a plug-in bundle")?;
            if let Some(reason) = wrong_processor(&bundle) {
                return Err(reason.into());
            }
            // SAFETY: See `Module::load`.
            if !unsafe { bundle.load_executable() } {
                return Err("couldn’t be loaded by macOS".into());
            }
            let enter = function(&bundle, c"bundleEntry").ok_or("doesn’t say how to start it")?;
            // SAFETY: The VST3 specification gives this exported name this signature.
            let entered = unsafe {
                let enter = std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*const CFBundle) -> bool,
                >(enter);
                enter(&raw const *bundle)
            };
            if !entered {
                return Err("couldn’t start".into());
            }
            Ok(Self(bundle))
        }

        pub fn function(&self, name: &CStr) -> Option<*mut c_void> {
            function(&self.0, name)
        }
    }

    impl Drop for Library {
        fn drop(&mut self) {
            if let Some(leave) = self.function(c"bundleExit") {
                // SAFETY: The VST3 specification gives this exported name this signature.
                unsafe {
                    std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> bool>(leave)();
                }
            }
        }
    }

    fn function(bundle: &CFBundle, name: &CStr) -> Option<*mut c_void> {
        let name = CFString::from_str(&name.to_string_lossy());
        let function = bundle.function_pointer_for_name(Some(&name));
        (!function.is_null()).then_some(function)
    }

    /// Why this Mac cannot run the bundle in this process, if its file says so.
    fn wrong_processor(bundle: &CFBundle) -> Option<&'static str> {
        let list = bundle.executable_architectures()?;
        // SAFETY: Core Foundation documents this array to hold numbers.
        let list = unsafe { list.cast_unchecked::<CFNumber>() };
        let has = |architecture: i64| list.iter().any(|item| item.as_i64() == Some(architecture));
        let (arm, intel) = (
            has(kCFBundleExecutableArchitectureARM64.into()),
            has(kCFBundleExecutableArchitectureX86_64.into()),
        );
        if cfg!(target_arch = "aarch64") && !arm && intel {
            Some("is made for Intel Macs only")
        } else if cfg!(target_arch = "x86_64") && !intel && arm {
            Some("is made for Macs with Apple silicon only")
        } else {
            None
        }
    }
}

#[cfg(windows)]
use windows::Library;
#[cfg(windows)]
mod windows {
    use std::{
        ffi::{CStr, c_void},
        path::{Path, PathBuf},
    };

    use libloading::os::windows::{LOAD_WITH_ALTERED_SEARCH_PATH, Library as Dll};

    pub struct Library(Dll);

    /// A plug-in is a DLL, or a folder that holds one for each processor.
    fn dll(path: &Path) -> Result<PathBuf, &'static str> {
        if !path.is_dir() {
            return Ok(path.to_owned());
        }
        let folder = if cfg!(target_arch = "aarch64") {
            "arm64-win"
        } else {
            "x86_64-win"
        };
        let name = path.file_name().ok_or("isn’t a plug-in bundle")?;
        let file = path.join("Contents").join(folder).join(name);
        if file.is_file() {
            Ok(file)
        } else {
            Err("isn’t made for this computer’s processor")
        }
    }

    impl Library {
        pub fn load(path: &Path) -> Result<Self, String> {
            let path = dll(path)?;
            // SAFETY: See `Module::load`. The flag lets the DLL find others beside it.
            let library = unsafe { Dll::load_with_flags(&path, LOAD_WITH_ALTERED_SEARCH_PATH) }
                .map_err(|error| error.to_string())?;
            if let Some(enter) = function(&library, c"InitDll")
                // SAFETY: The VST3 specification gives this exported name this signature.
                && !unsafe {
                    std::mem::transmute::<*mut c_void, unsafe extern "system" fn() -> bool>(enter)()
                }
            {
                return Err("couldn’t start".into());
            }
            Ok(Self(library))
        }

        pub fn function(&self, name: &CStr) -> Option<*mut c_void> {
            function(&self.0, name)
        }
    }

    fn function(library: &Dll, name: &CStr) -> Option<*mut c_void> {
        // SAFETY: Any exported function can be read as an address.
        unsafe { library.get::<unsafe extern "system" fn()>(name.to_bytes_with_nul()) }
            .ok()
            .map(|function| *function as *mut c_void)
    }

    impl Drop for Library {
        fn drop(&mut self) {
            if let Some(leave) = self.function(c"ExitDll") {
                // SAFETY: The VST3 specification gives this exported name this signature.
                unsafe {
                    std::mem::transmute::<*mut c_void, unsafe extern "system" fn() -> bool>(leave)(
                    );
                }
            }
        }
    }
}
