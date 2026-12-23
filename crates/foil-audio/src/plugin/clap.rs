//! CLAP plug-ins, and the host process that loads them.

use std::path::PathBuf;

use foil_project::session::routing::PluginKey;
use foil_registry::plugins::PluginRecord;

use super::{PluginInfo, library::PluginKind};

#[cfg(any(target_os = "macos", windows))]
mod host;
#[cfg(any(target_os = "macos", windows))]
mod unit;
#[cfg(any(target_os = "macos", windows))]
mod window;

/// Runs only in the re-executed `foil-app`, on its main thread, before desktop startup.
#[cfg(any(target_os = "macos", windows))]
pub fn run_clap_host() -> Result<(), String> {
    host::run()
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn run_clap_host() -> Result<(), String> {
    Err("CLAP plug-ins are unavailable on this platform".into())
}

pub(super) fn folders() -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = std::env::var_os("CLAP_PATH")
        .map(|paths| std::env::split_paths(&paths).collect())
        .unwrap_or_default();
    #[cfg(target_os = "macos")]
    {
        const FOLDER: &str = "Library/Audio/Plug-Ins/CLAP";
        paths.extend(std::env::home_dir().map(|home| home.join(FOLDER)));
        paths.push(std::path::Path::new("/").join(FOLDER));
    }
    #[cfg(windows)]
    {
        let folder = |variable: &str, rest: &[&str]| {
            let mut path = PathBuf::from(std::env::var_os(variable)?);
            path.extend(rest);
            Some(path)
        };
        paths.extend(folder("LOCALAPPDATA", &["Programs", "Common", "CLAP"]));
        paths.extend(folder("COMMONPROGRAMFILES", &["CLAP"]));
    }
    paths
}

/// A plug-in that is of neither kind, such as a note effect, is not listed.
pub(super) fn info(plugin: &PluginRecord, kind: PluginKind) -> Option<PluginInfo> {
    let has = |feature: &str| plugin.features.iter().any(|name| name == feature);
    let instrument = has("instrument");
    let listed = match kind {
        PluginKind::Instrument => instrument,
        PluginKind::Effect => !instrument && (has("audio-effect") || has("analyzer")),
    };
    listed.then(|| PluginInfo {
        key: PluginKey::Clap {
            id: plugin.id.as_str().into(),
            version: plugin.version.as_str().into(),
            instrument,
        },
        name: plugin.name.clone(),
        maker: plugin.vendor.clone(),
        stereo: has("stereo"),
    })
}
