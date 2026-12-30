//! Language and theme packs: reading `.foil-ext` archives and keeping the installed ones.
//!
//! A pack is validated as a whole each time it is read, and is never unpacked to disk.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::Value;
use serde_json::error::Category;
use tempfile::NamedTempFile;
use zip::ZipArchive;

pub mod tools;

/// The largest `.foil-ext` file [`Pack::read`] accepts. Callers bound their own reads with it.
pub const MAX_ARCHIVE_BYTES: usize = 4 * 1024 * 1024;

// Also bounds the manifest's contributions, which may share a file and so outnumber the entries.
const MAX_ENTRIES: usize = 64;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_RESOURCE_BYTES: u64 = 1024 * 1024;
const MAX_MESSAGE_CHARS: usize = 2000;
const MAX_NAME_CHARS: usize = 80;
const MAX_ID_BYTES: usize = 100;
const API_VERSION: u32 = 1;
const MANIFEST: &str = "foil-extension.json";
const SUFFIX: &str = ".foil-ext";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pack {
    /// `publisher.name`, safe to use as a file name.
    pub id: String,
    pub name: String,
    pub version: String,
    pub languages: Vec<Language>,
    pub themes: Vec<Theme>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Language {
    /// Lowercase BCP 47 tag.
    pub locale: String,
    /// The file inside the pack, to name in problems found after reading.
    pub path: String,
    /// Message keys are not checked against any catalog.
    pub messages: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    Dark,
    Light,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Theme {
    /// Unique within its pack only.
    pub id: String,
    pub label: String,
    /// The file inside the pack, to name in problems found after reading.
    pub path: String,
    pub base: Base,
    pub colors: Colors,
}

/// The overridable theme colors as `0xRRGGBB`. `None` keeps the base palette's color.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Colors {
    pub bg: Option<u32>,
    pub panel: Option<u32>,
    pub control: Option<u32>,
    pub hairline: Option<u32>,
    pub outline: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PackError {
    #[error("The pack is too large. A pack is limited to 4 MiB and 64 files.")]
    TooLarge,
    #[error("This is not a readable .foil-ext (ZIP) file, or it contains the same file twice.")]
    Archive,
    #[error("The pack has no foil-extension.json at its root.")]
    MissingManifest,
    #[error("The pack needs extension API version {0}. Foil supports version 1.")]
    ApiVersion(u32),
    #[error(
        "The pack asks to run code or use permissions. Foil installs only language and theme packs."
    )]
    RunsCode,
    #[error("{file} has a missing or invalid “{field}”.")]
    Field { file: String, field: &'static str },
    #[error("{file} is missing, damaged or too large.")]
    File { file: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(rename = "apiVersion")]
    _api_version: IgnoredAny,
    #[serde(default)]
    contributes: Contributes,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Contributes {
    #[serde(default)]
    languages: Vec<LanguageEntry>,
    #[serde(default)]
    themes: Vec<ThemeEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LanguageEntry {
    #[serde(default)]
    locale: String,
    #[serde(default)]
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeEntry {
    #[serde(default)]
    id: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeFile {
    #[serde(default)]
    base: String,
    #[serde(default)]
    colors: BTreeMap<String, String>,
}

type Zip<'a> = ZipArchive<Cursor<&'a [u8]>>;

impl Pack {
    /// Validates a whole `.foil-ext` archive; a pack with any invalid part is rejected.
    pub fn read(archive: &[u8]) -> Result<Self, PackError> {
        let (zip, bytes, executable) = open_archive(archive)?;
        if executable {
            return Err(PackError::RunsCode);
        }
        Self::resource(zip, &bytes)
    }

    fn resource(mut zip: Zip, bytes: &[u8]) -> Result<Self, PackError> {
        let manifest: Manifest = parse(bytes, MANIFEST, "structure")?;
        if !valid_id(&manifest.id) {
            return Err(field(MANIFEST, "id"));
        }
        if !valid_label(&manifest.name) {
            return Err(field(MANIFEST, "name"));
        }
        if !valid_version(&manifest.version) {
            return Err(field(MANIFEST, "version"));
        }
        let Contributes { languages, themes } = manifest.contributes;
        if !(1..=MAX_ENTRIES).contains(&(languages.len() + themes.len())) {
            return Err(field(MANIFEST, "contributes"));
        }
        Ok(Self {
            id: manifest.id,
            name: manifest.name,
            version: manifest.version,
            languages: read_languages(&mut zip, languages)?,
            themes: read_themes(&mut zip, themes)?,
        })
    }
}

fn open_archive(archive: &[u8]) -> Result<(Zip<'_>, Vec<u8>, bool), PackError> {
    if archive.len() > MAX_ARCHIVE_BYTES {
        return Err(PackError::TooLarge);
    }
    let mut zip = ZipArchive::new(Cursor::new(archive)).map_err(|_| PackError::Archive)?;
    if zip.has_duplicate_names() {
        return Err(PackError::Archive);
    }
    if zip.len() > MAX_ENTRIES {
        return Err(PackError::TooLarge);
    }
    if zip.index_for_name(MANIFEST).is_none() {
        return Err(PackError::MissingManifest);
    }
    let bytes = read_entry(&mut zip, MANIFEST, MAX_MANIFEST_BYTES)?;
    let executable = classify(&bytes)?;
    Ok((zip, bytes, executable))
}

fn classify(bytes: &[u8]) -> Result<bool, PackError> {
    // Version and code checks come first so that a newer or runnable package is named as such
    // rather than as one with unknown fields.
    let loose: Value = parse(bytes, MANIFEST, "structure")?;
    match loose
        .get("apiVersion")
        .and_then(Value::as_u64)
        .and_then(|version| u32::try_from(version).ok())
    {
        Some(API_VERSION) => {}
        Some(version) => return Err(PackError::ApiVersion(version)),
        None => return Err(field(MANIFEST, "apiVersion")),
    }
    let contributes = loose.get("contributes");
    Ok(["main", "permissions"]
        .iter()
        .any(|key| loose.get(key).is_some())
        || ["commands", "menus", "views"]
            .iter()
            .any(|key| contributes.and_then(|value| value.get(key)).is_some()))
}

fn read_languages(zip: &mut Zip, entries: Vec<LanguageEntry>) -> Result<Vec<Language>, PackError> {
    let mut languages: Vec<Language> = Vec::with_capacity(entries.len());
    for entry in entries {
        let mut locale = entry.locale;
        locale.make_ascii_lowercase();
        if !valid_locale(&locale) || languages.iter().any(|other| other.locale == locale) {
            return Err(field(MANIFEST, "locale"));
        }
        let bytes = read_resource(zip, &entry.path)?;
        let messages: BTreeMap<String, String> = parse(&bytes, &entry.path, "message")?;
        if !messages.values().all(|message| valid_message(message)) {
            return Err(field(&entry.path, "message"));
        }
        languages.push(Language {
            locale,
            path: entry.path,
            messages,
        });
    }
    Ok(languages)
}

fn read_themes(zip: &mut Zip, entries: Vec<ThemeEntry>) -> Result<Vec<Theme>, PackError> {
    let mut themes: Vec<Theme> = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.id.len() > MAX_ID_BYTES
            || !valid_id_part(&entry.id)
            || themes.iter().any(|other| other.id == entry.id)
        {
            return Err(field(MANIFEST, "id"));
        }
        if !valid_label(&entry.label) {
            return Err(field(MANIFEST, "label"));
        }
        let bytes = read_resource(zip, &entry.path)?;
        let file: ThemeFile = parse(&bytes, &entry.path, "structure")?;
        let base = match file.base.as_str() {
            "dark" => Base::Dark,
            "light" => Base::Light,
            _ => return Err(field(&entry.path, "base")),
        };
        let mut colors = Colors::default();
        for (token, value) in &file.colors {
            let (color, name) = match token.as_str() {
                "--bg" => (&mut colors.bg, "--bg"),
                "--panel" => (&mut colors.panel, "--panel"),
                "--control" => (&mut colors.control, "--control"),
                "--hairline" => (&mut colors.hairline, "--hairline"),
                "--outline" => (&mut colors.outline, "--outline"),
                _ => return Err(field(&entry.path, "colors")),
            };
            *color = Some(parse_color(value).ok_or_else(|| field(&entry.path, name))?);
        }
        themes.push(Theme {
            id: entry.id,
            label: entry.label,
            path: entry.path,
            base,
            colors,
        });
    }
    Ok(themes)
}

fn read_resource(zip: &mut Zip, path: &str) -> Result<Vec<u8>, PackError> {
    if !valid_path(path) {
        return Err(field(MANIFEST, "path"));
    }
    read_entry(zip, path, MAX_RESOURCE_BYTES)
}

fn read_entry(zip: &mut Zip, name: &str, limit: u64) -> Result<Vec<u8>, PackError> {
    let damaged = || PackError::File { file: name.into() };
    let entry = zip.by_name(name).map_err(|_| damaged())?;
    let declared = entry.size();
    // The size in the header is the archive's claim, so bound the bytes actually inflated.
    let mut bytes = Vec::new();
    entry
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| damaged())?;
    if bytes.len() as u64 > limit || declared != bytes.len() as u64 {
        return Err(damaged());
    }
    Ok(bytes)
}

/// Well-formed JSON of the wrong shape is reported against `shape`.
fn parse<T: DeserializeOwned>(
    bytes: &[u8],
    file: &str,
    shape: &'static str,
) -> Result<T, PackError> {
    serde_json::from_slice(bytes).map_err(|error| match error.classify() {
        Category::Data => field(file, shape),
        Category::Io | Category::Syntax | Category::Eof => PackError::File { file: file.into() },
    })
}

fn field(file: &str, field: &'static str) -> PackError {
    PackError::Field {
        file: file.into(),
        field,
    }
}

fn valid_id(id: &str) -> bool {
    id.len() <= MAX_ID_BYTES
        && id.split_once('.').is_some_and(|(publisher, name)| {
            valid_id_part(publisher) && valid_id_part(name) && !reserved_on_windows(publisher)
        })
}

fn valid_id_part(part: &str) -> bool {
    !part.is_empty()
        && !part.starts_with('-')
        && !part.ends_with('-')
        && part
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Windows treats a file whose name starts with one of these and a dot as a device.
fn reserved_on_windows(publisher: &str) -> bool {
    matches!(publisher, "con" | "prn" | "aux" | "nul")
        || publisher
            .strip_prefix("com")
            .or_else(|| publisher.strip_prefix("lpt"))
            .is_some_and(|port| matches!(port.as_bytes(), [b'1'..=b'9']))
}

fn valid_label(label: &str) -> bool {
    !label.is_empty()
        && label.chars().count() <= MAX_NAME_CHARS
        && !label.chars().any(char::is_control)
}

fn valid_version(version: &str) -> bool {
    version.split('.').count() == 3
        && version.split('.').all(|number| {
            number.bytes().all(|byte| byte.is_ascii_digit()) && number.parse::<u32>().is_ok()
        })
}

fn valid_locale(locale: &str) -> bool {
    let mut subtags = locale.split('-');
    subtags.next().is_some_and(|language| {
        (2..=3).contains(&language.len()) && language.bytes().all(|byte| byte.is_ascii_alphabetic())
    }) && subtags.all(|subtag| {
        (2..=8).contains(&subtag.len()) && subtag.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

fn valid_message(message: &str) -> bool {
    !message.is_empty()
        && message.chars().count() <= MAX_MESSAGE_CHARS
        && !message.chars().any(|c| c.is_control() && c != '\n')
}

fn valid_path(path: &str) -> bool {
    // A colon would let a Windows drive make the path absolute.
    !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

fn parse_color(value: &str) -> Option<u32> {
    let digits = value.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(digits, 16).ok()
}

/// The folder of installed packs, one `<id>.foil-ext` file each. All methods block on disk.
#[derive(Clone, Debug)]
pub struct PackStore(PathBuf);

#[derive(Clone, Debug)]
pub struct Stored {
    /// From the file name, so a damaged pack can still be removed.
    pub id: String,
    pub pack: Result<Pack, PackError>,
}

/// Serializes the cross-kind ID check and publication, including across app instances.
pub fn lock_package_dir(dir: &Path) -> io::Result<File> {
    fs::create_dir_all(dir)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".publish.lock"))?;
    lock.try_lock()?;
    Ok(lock)
}

impl PackStore {
    pub fn new(dir: PathBuf) -> Self {
        Self(dir)
    }

    /// Reads and validates every installed pack, sorted by ID.
    pub fn list(&self) -> io::Result<Vec<Stored>> {
        let entries = match fs::read_dir(&self.0) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut packs = Vec::new();
        for entry in entries {
            let entry = entry?;
            let file_name = entry.file_name();
            let Some(id) = file_name
                .to_str()
                .and_then(|name| name.strip_suffix(SUFFIX))
                .filter(|id| valid_id(id))
            else {
                continue;
            };
            let path = entry.path();
            if path.is_dir() {
                continue;
            }
            packs.push(Stored {
                pack: load(&path, id),
                id: id.into(),
            });
        }
        packs.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        Ok(packs)
    }

    /// Writes `archive`, the bytes `pack` was read from, replacing any pack with the same ID.
    /// The previous file stays as it was if this fails.
    pub fn install(&self, pack: &Pack, archive: &[u8]) -> io::Result<()> {
        let path = self.path(&pack.id)?;
        let _guard = lock_package_dir(&self.0)?;
        let tool = self.0.join("tools").join(format!("{}.json", pack.id));
        match tool.symlink_metadata() {
            Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut file = NamedTempFile::new_in(&self.0)?;
        file.write_all(archive)?;
        file.as_file().sync_all()?;
        file.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    /// Succeeds if the pack is already gone.
    pub fn remove(&self, id: &str) -> io::Result<()> {
        match fs::remove_file(self.path(id)?) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    // `Pack` fields and `remove` arguments are open to callers, so check before joining.
    fn path(&self, id: &str) -> io::Result<PathBuf> {
        if !valid_id(id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid pack ID",
            ));
        }
        Ok(self.0.join(format!("{id}{SUFFIX}")))
    }
}

fn load(path: &Path, id: &str) -> Result<Pack, PackError> {
    let mut archive = Vec::new();
    File::open(path)
        .and_then(|file| {
            file.take(MAX_ARCHIVE_BYTES as u64 + 1)
                .read_to_end(&mut archive)
        })
        .map_err(|_| PackError::File {
            file: format!("{id}{SUFFIX}"),
        })?;
    let pack = Pack::read(&archive)?;
    if pack.id != id {
        return Err(field(MANIFEST, "id"));
    }
    Ok(pack)
}

#[cfg(test)]
mod tests;
