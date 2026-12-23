//! VST3 plug-ins, and the host process that loads them.

use std::path::PathBuf;

use foil_project::session::routing::PluginKey;
use foil_registry::plugins::PluginRecord;

use super::{
    PluginInfo,
    library::{self, PluginKind},
};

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

pub(super) fn folders() -> Vec<PathBuf> {
    library::installed("VST3")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugin_is_listed_for_everything_it_says_it_is() {
        let listed = |features: &[&str]| {
            let record = PluginRecord {
                id: "84E8DE5F92554F5396FAE4133C935A18".into(),
                name: "Both".into(),
                vendor: String::new(),
                version: "1".into(),
                features: features.iter().map(|&name| name.into()).collect(),
            };
            [PluginKind::Effect, PluginKind::Instrument].map(|kind| {
                let info = info(&record, kind)?;
                Some((info.key.is_instrument(), info.stereo))
            })
        };
        assert_eq!(listed(&["Fx", "Reverb"]), [Some((false, false)), None]);
        assert_eq!(
            listed(&["Instrument", "Stereo"]),
            [None, Some((true, true))]
        );
        let both = [Some((false, false)), Some((true, false))];
        assert_eq!(listed(&["Fx", "Instrument"]), both);
        // Many older files say nothing. Most of them are effects.
        assert_eq!(listed(&[]), [Some((false, false)), None]);
    }
}
