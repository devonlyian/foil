use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use foil_registry::packs::tools::{Package, PackageError, ToolId, ToolPackage, unique_map};
use serde::{Deserialize, Serialize};

use crate::Revision;

pub(super) const MAX_RECORD_BYTES: usize = 6 * 1024 * 1024;
const MAX_ARCHIVE_BYTES: usize = 4 * 1024 * 1024;
const MAX_SOURCE_NAME_BYTES: usize = 255;
const VERSION: u32 = 1;
const CHORD_PREFIX: &str = "mod-shift-";

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RecordError {
    #[error("The installed extension record is damaged.")]
    Damaged,
    #[error("The extension is larger than 4 MiB.")]
    TooLarge,
    #[error("Foil holds at most 64 extensions.")]
    TooMany,
    #[error("This file is a language or theme pack, not an extension.")]
    NotTool,
    #[error(transparent)]
    Package(#[from] PackageError),
    #[error("A shortcut is invalid, repeated or names a missing command.")]
    Shortcut,
}

/// A user-assigned shortcut: `mod-shift-` and a letter other than the reserved `p`, `q`, `s`
/// and `z`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Chord(String);

impl Chord {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Chord {
    type Error = RecordError;

    fn try_from(chord: String) -> Result<Self, Self::Error> {
        match chord.strip_prefix(CHORD_PREFIX).map(str::as_bytes) {
            Some(&[letter @ b'a'..=b'z']) if !b"pqsz".contains(&letter) => Ok(Self(chord)),
            _ => Err(RecordError::Shortcut),
        }
    }
}

impl From<Chord> for String {
    fn from(chord: Chord) -> Self {
        chord.0
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The stored JSON.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct RecordFile {
    version: u32,
    id: ToolId,
    source_name: String,
    pub(super) digest: Revision,
    pub(super) enabled: bool,
    archive: String,
    #[serde(deserialize_with = "unique_map")]
    shortcuts: BTreeMap<String, Chord>,
}

impl RecordFile {
    /// Checks the shape and that the record belongs under `id`, not the package.
    pub(super) fn parse(id: &ToolId, bytes: &[u8]) -> Result<Self, RecordError> {
        if bytes.len() > MAX_RECORD_BYTES {
            return Err(RecordError::Damaged);
        }
        let file: Self = serde_json::from_slice(bytes).map_err(|_| RecordError::Damaged)?;
        if file.version != VERSION || file.id != *id {
            return Err(RecordError::Damaged);
        }
        Ok(file)
    }

    pub(super) fn encode(&self) -> Result<Vec<u8>, RecordError> {
        let bytes = serde_json::to_vec(self).map_err(|_| RecordError::Damaged)?;
        if bytes.len() > MAX_RECORD_BYTES {
            return Err(RecordError::TooLarge);
        }
        Ok(bytes)
    }
}

/// A validated installation: the original archive and the user's settings for it.
#[derive(Clone, Debug)]
pub struct ToolRecord {
    source_name: String,
    digest: Revision,
    enabled: bool,
    archive: Vec<u8>,
    package: Arc<ToolPackage>,
    shortcuts: BTreeMap<String, Chord>,
}

impl ToolRecord {
    /// An enabled record for a `.foil-ext` file. `source_name` is only displayed.
    pub fn new(source_name: &str, archive: Vec<u8>) -> Result<Self, RecordError> {
        if archive.len() > MAX_ARCHIVE_BYTES {
            return Err(RecordError::TooLarge);
        }
        let Package::Tool(package) = Package::read(&archive)? else {
            return Err(RecordError::NotTool);
        };
        let mut end = source_name.len().min(MAX_SOURCE_NAME_BYTES);
        while !source_name.is_char_boundary(end) {
            end -= 1;
        }
        Ok(Self {
            source_name: source_name[..end].into(),
            digest: Revision::of(&archive),
            enabled: true,
            archive,
            package: Arc::new(package),
            shortcuts: BTreeMap::new(),
        })
    }

    pub(super) fn decode(id: &ToolId, bytes: &[u8]) -> Result<Self, RecordError> {
        let file = RecordFile::parse(id, bytes)?;
        let archive = STANDARD
            .decode(&file.archive)
            .map_err(|_| RecordError::Damaged)?;
        let mut record = Self::new(&file.source_name, archive)?;
        if record.digest != file.digest || record.id() != id {
            return Err(RecordError::Damaged);
        }
        record.enabled = file.enabled;
        let mut chords = BTreeSet::new();
        if !file
            .shortcuts
            .iter()
            .all(|(command, chord)| record.declares(command) && chords.insert(chord))
        {
            return Err(RecordError::Shortcut);
        }
        record.shortcuts = file.shortcuts;
        Ok(record)
    }

    pub(super) fn encode(&self) -> Result<Vec<u8>, RecordError> {
        RecordFile {
            version: VERSION,
            id: self.id().clone(),
            source_name: self.source_name.clone(),
            digest: self.digest,
            enabled: self.enabled,
            archive: STANDARD.encode(&self.archive),
            shortcuts: self.shortcuts.clone(),
        }
        .encode()
    }

    pub fn id(&self) -> &ToolId {
        self.package.id()
    }

    pub fn source_name(&self) -> &str {
        &self.source_name
    }

    /// Of the original archive bytes.
    pub fn digest(&self) -> Revision {
        self.digest
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn archive(&self) -> &[u8] {
        &self.archive
    }

    pub fn package(&self) -> &Arc<ToolPackage> {
        &self.package
    }

    /// Keyed by local command ID.
    pub fn shortcuts(&self) -> &BTreeMap<String, Chord> {
        &self.shortcuts
    }

    /// Assigns or clears a command's shortcut. Conflicts with other tools and built-in actions
    /// are the caller's to check.
    pub fn set_shortcut(&mut self, command: &str, chord: Option<Chord>) -> Result<(), RecordError> {
        let Some(chord) = chord else {
            self.shortcuts.remove(command);
            return Ok(());
        };
        if !self.declares(command)
            || self
                .shortcuts
                .iter()
                .any(|(other, used)| other != command && *used == chord)
        {
            return Err(RecordError::Shortcut);
        }
        self.shortcuts.insert(command.into(), chord);
        Ok(())
    }

    /// Prepares this record to replace `previous`: the tool stays on or off, and commands that
    /// still exist keep their shortcuts.
    pub fn carry_over(&mut self, previous: &Self) {
        self.enabled = previous.enabled;
        self.shortcuts = previous
            .shortcuts
            .iter()
            .filter(|(command, _)| self.declares(command))
            .map(|(command, chord)| (command.clone(), chord.clone()))
            .collect();
    }

    fn declares(&self, command: &str) -> bool {
        self.package
            .commands()
            .iter()
            .any(|declared| declared.key().local() == command)
    }
}
