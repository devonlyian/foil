//! VST3 plug-ins, and the host process that loads them.

use foil_project::session::routing::PluginKey;
use foil_registry::plugins::PluginRecord;

use super::{PluginInfo, library::PluginKind};

#[cfg(any(target_os = "macos", windows))]
mod com;
#[cfg(any(target_os = "macos", windows))]
mod module;
#[cfg(any(target_os = "macos", windows))]
mod objects;
#[cfg(any(target_os = "macos", windows))]
mod unit;
#[cfg(any(target_os = "macos", windows))]
mod view;

/// Runs only in the re-executed `foil-app`, on its main thread, before desktop startup.
#[cfg(any(target_os = "macos", windows))]
pub fn run_vst3_host() -> Result<(), String> {
    super::host::run::<unit::Vst3>()
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn run_vst3_host() -> Result<(), String> {
    Err("VST3 plug-ins are unavailable on this platform".into())
}

/// A plug-in may be both an effect and an instrument, and is then in both lists.
pub(super) fn info(plugin: &PluginRecord, kind: PluginKind) -> Option<PluginInfo> {
    let has = |category: &str| plugin.features.iter().any(|name| name == category);
    let listed = match kind {
        PluginKind::Instrument => has("Instrument"),
        PluginKind::Effect => has("Fx") || !has("Instrument"),
    };
    if !listed {
        return None;
    }
    Some(PluginInfo {
        key: PluginKey::Vst3 {
            class: plugin.id.parse().ok()?,
            version: plugin.version.as_str().into(),
            instrument: kind == PluginKind::Instrument,
        },
        name: plugin.name.clone(),
        maker: plugin.vendor.clone(),
        stereo: has("Stereo"),
    })
}
