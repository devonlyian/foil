//! What CLAP and VST3 plug-in files offer, remembered between launches.
//!
//! This is only a cache. Any problem with it means searching the files again.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

const MAX_BYTES: u64 = 4 * 1024 * 1024;
const VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRecord {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    pub features: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BundleScan {
    Plugins(Vec<PluginRecord>),
    /// Reading the file crashed. It stays untouched until it changes or the user asks again.
    Crashed,
}

/// One file and the date and size it had when it was read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bundle {
    pub path: String,
    pub modified_ms: u64,
    pub bytes: u64,
    pub scan: BundleScan,
}

#[derive(Serialize, Deserialize)]
struct Contents<B> {
    version: u32,
    bundles: B,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginCache(PathBuf);

impl PluginCache {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    /// Everything remembered, or nothing if the file is missing, damaged or too large.
    pub fn read(&self) -> Vec<Bundle> {
        let mut bytes = Vec::new();
        let read =
            File::open(&self.0).and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes));
        if read.is_err() || bytes.len() as u64 > MAX_BYTES {
            return Vec::new();
        }
        serde_json::from_slice::<Contents<Vec<Bundle>>>(&bytes)
            .ok()
            .filter(|contents| contents.version == VERSION)
            .map_or_else(Vec::new, |contents| contents.bundles)
    }

    pub fn write(&self, bundles: &[Bundle]) -> io::Result<()> {
        let folder = self.0.parent().ok_or(io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(folder)?;
        let mut file = NamedTempFile::new_in(folder)?;
        serde_json::to_writer(
            &mut file,
            &Contents {
                version: VERSION,
                bundles,
            },
        )?;
        file.flush()?;
        file.as_file().sync_all()?;
        file.persist(&self.0).map_err(|error| error.error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle(path: &str, scan: BundleScan) -> Bundle {
        Bundle {
            path: path.into(),
            modified_ms: 7,
            bytes: 9,
            scan,
        }
    }

    #[test]
    fn plugins_are_remembered_and_a_damaged_cache_is_empty() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("Foil").join("plugins.json");
        let cache = PluginCache::new(path.clone());
        assert_eq!(cache.read(), []);

        let plugin = PluginRecord {
            id: "org.foil.synth".into(),
            name: "Synth".into(),
            vendor: "Foil".into(),
            version: "1.0".into(),
            features: vec!["instrument".into()],
        };
        let bundles = [
            bundle("/a.clap", BundleScan::Plugins(vec![plugin])),
            bundle("/b.clap", BundleScan::Crashed),
        ];
        cache.write(&bundles[..1]).unwrap();
        cache.write(&bundles).unwrap();
        assert_eq!(cache.read(), bundles);
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);

        let saved = fs::read_to_string(&path).unwrap();
        for damaged in [
            saved[..saved.len() - 2].to_owned(),
            saved.replace("\"version\":1,", "\"version\":2,"),
            format!("{saved}{}", " ".repeat(MAX_BYTES as usize)),
        ] {
            fs::write(&path, damaged).unwrap();
            assert_eq!(cache.read(), []);
        }
    }
}
