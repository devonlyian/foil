//! Tool packages: `.foil-ext` files that contribute commands implemented in JavaScript.
//!
//! Reading a package never runs its code.

use std::borrow::Borrow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::marker::PhantomData;
use std::str::FromStr;

use serde::de::value::MapAccessDeserializer;
use serde::de::{Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use super::{
    MANIFEST, MAX_ENTRIES, MAX_ID_BYTES, MAX_MANIFEST_BYTES, MAX_RESOURCE_BYTES, PackError, field,
    parse, valid_id, valid_label, valid_version,
};

mod archive;

pub use archive::Package;

const MAIN: &str = "main.js";
const ENGLISH: &str = "l10n/en.json";
const KOREAN: &str = "l10n/ko.json";
const MENU_TARGET: &str = "pianoRoll.selection";
const MAX_LOCAL_ID_BYTES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PackageError {
    #[error(transparent)]
    Pack(#[from] PackError),
    // The offending name is untrusted input, so it is not repeated.
    #[error(
        "A tool package may contain only foil-extension.json, main.js, l10n/en.json and l10n/ko.json."
    )]
    Content,
}

/// A validated `publisher.name` ID, safe to use as a file name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ToolId(String);

impl ToolId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ToolId {
    type Error = &'static str;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        if valid_id(&id) {
            Ok(Self(id))
        } else {
            Err("invalid tool ID")
        }
    }
}

impl FromStr for ToolId {
    type Err = &'static str;

    fn from_str(id: &str) -> Result<Self, Self::Err> {
        id.to_owned().try_into()
    }
}

impl From<ToolId> for String {
    fn from(id: ToolId) -> Self {
        id.0
    }
}

impl Borrow<str> for ToolId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ToolId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

macro_rules! contribution_key {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// `None` unless `local` is a valid command or view ID.
            pub fn new(tool: &ToolId, local: &str) -> Option<Self> {
                valid_local_id(local).then(|| Self(format!("{tool}/{local}")))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn tool_id(&self) -> &str {
                self.parts().0
            }

            pub fn local(&self) -> &str {
                self.parts().1
            }

            fn parts(&self) -> (&str, &str) {
                // Every constructor requires the separator.
                self.0.split_once('/').unwrap_or_default()
            }
        }

        impl TryFrom<String> for $name {
            type Error = &'static str;

            fn try_from(key: String) -> Result<Self, Self::Error> {
                if key
                    .split_once('/')
                    .is_some_and(|(tool, local)| valid_id(tool) && valid_local_id(local))
                {
                    Ok(Self(key))
                } else {
                    Err("invalid contribution key")
                }
            }
        }

        impl FromStr for $name {
            type Err = &'static str;

            fn from_str(key: &str) -> Result<Self, Self::Err> {
                key.to_owned().try_into()
            }
        }

        impl From<$name> for String {
            fn from(key: $name) -> Self {
                key.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(&self.0)
            }
        }
    };
}

contribution_key!(
    /// The permanent `publisher.name/command` key of a command.
    CommandKey
);
contribution_key!(
    /// The `publisher.name/view` key of a view.
    ViewKey
);

/// A permission a tool can declare.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Capability {
    #[serde(rename = "selection.notes.read")]
    ReadNotes,
    #[serde(rename = "edits.propose")]
    ProposeEdits,
}

impl Capability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadNotes => "selection.notes.read",
            Self::ProposeEdits => "edits.propose",
        }
    }
}

/// A JSON object in which no key appears twice. `serde`'s own maps keep the last value instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UniqueMap<K, V>(pub BTreeMap<K, V>);

impl<K, V> Default for UniqueMap<K, V> {
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}

impl<'de, K: Deserialize<'de> + Ord, V: Deserialize<'de>> Deserialize<'de> for UniqueMap<K, V> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        unique_map(deserializer).map(Self)
    }
}

/// [`UniqueMap`] for `#[serde(deserialize_with)]`.
pub fn unique_map<'de, D, K, V>(deserializer: D) -> Result<BTreeMap<K, V>, D::Error>
where
    D: Deserializer<'de>,
    K: Deserialize<'de> + Ord,
    V: Deserialize<'de>,
{
    struct Entries<K, V>(PhantomData<(K, V)>);

    impl<'de, K: Deserialize<'de> + Ord, V: Deserialize<'de>> Visitor<'de> for Entries<K, V> {
        type Value = BTreeMap<K, V>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an object without repeated keys")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
            let mut map = BTreeMap::new();
            while let Some((key, value)) = access.next_entry()? {
                if map.insert(key, value).is_some() {
                    return Err(A::Error::custom("repeated key"));
                }
            }
            Ok(map)
        }
    }

    deserializer.deserialize_map(Entries(PhantomData))
}

/// A struct written as a JSON object. Derived `Deserialize` would also take an array.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for Fields<T> {
            type Value = Object<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, access: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(access)).map(Object)
            }
        }

        deserializer.deserialize_map(Fields(PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Manifest {
    id: String,
    name: String,
    version: String,
    // Checked by `classify`.
    #[serde(rename = "apiVersion")]
    _api_version: u32,
    main: String,
    permissions: Vec<String>,
    contributes: Object<Contributes>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Contributes {
    commands: Vec<Object<CommandEntry>>,
    #[serde(default)]
    menus: Vec<Object<MenuEntry>>,
    #[serde(default)]
    views: Vec<Object<ViewEntry>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CommandEntry {
    id: String,
    title_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MenuEntry {
    target: String,
    command: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ViewEntry {
    id: String,
    title_key: String,
    command: String,
}

/// A contribution's title in the languages the package provides.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Title {
    key: String,
    english: String,
    korean: Option<String>,
}

impl Title {
    fn get(&self, locale: &str) -> &str {
        match &self.korean {
            Some(korean) if locale == "ko" => korean,
            _ => &self.english,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    key: CommandKey,
    title: Title,
}

impl Command {
    pub fn key(&self) -> &CommandKey {
        &self.key
    }

    pub fn title_key(&self) -> &str {
        &self.title.key
    }

    /// The title for `locale`, in English if the package has none for it.
    pub fn title(&self, locale: &str) -> &str {
        self.title.get(locale)
    }
}

/// A panel entry that invokes one command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    key: ViewKey,
    title: Title,
    command: CommandKey,
}

impl View {
    pub fn key(&self) -> &ViewKey {
        &self.key
    }

    pub fn title_key(&self) -> &str {
        &self.title.key
    }

    /// The title for `locale`, in English if the package has none for it.
    pub fn title(&self, locale: &str) -> &str {
        self.title.get(locale)
    }

    pub fn command(&self) -> &CommandKey {
        &self.command
    }
}

/// A validated tool package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolPackage {
    id: ToolId,
    name: String,
    version: String,
    permissions: BTreeSet<Capability>,
    commands: Vec<Command>,
    menus: Vec<CommandKey>,
    views: Vec<View>,
    source: String,
}

impl ToolPackage {
    /// Validates a whole package from its files, keyed by their `/`-separated relative paths.
    pub fn from_files(mut files: BTreeMap<String, Vec<u8>>) -> Result<Self, PackageError> {
        let manifest =
            take(&mut files, MANIFEST, MAX_MANIFEST_BYTES)?.ok_or(PackError::MissingManifest)?;
        if !super::classify(&manifest)? {
            return Err(field(MANIFEST, "main").into());
        }
        let Object(manifest) = parse::<Object<Manifest>>(&manifest, MANIFEST, "structure")?;
        let id = ToolId::try_from(manifest.id).map_err(|_| field(MANIFEST, "id"))?;
        if !valid_text(&manifest.name) {
            return Err(field(MANIFEST, "name").into());
        }
        if !valid_version(&manifest.version) {
            return Err(field(MANIFEST, "version").into());
        }
        if manifest.main != MAIN {
            return Err(field(MANIFEST, "main").into());
        }
        let permissions = read_permissions(&manifest.permissions)?;

        let source = take(&mut files, MAIN, MAX_RESOURCE_BYTES)?.ok_or_else(|| damaged(MAIN))?;
        let source = String::from_utf8(source)
            .ok()
            .filter(|source| !source.trim().is_empty() && !source.contains('\0'))
            .ok_or_else(|| damaged(MAIN))?;
        let english = take(&mut files, ENGLISH, MAX_RESOURCE_BYTES)?
            .ok_or_else(|| damaged(ENGLISH))
            .and_then(|bytes| read_titles(&bytes, ENGLISH))?;
        let korean = match take(&mut files, KOREAN, MAX_RESOURCE_BYTES)? {
            Some(bytes) => read_titles(&bytes, KOREAN)?,
            None => BTreeMap::new(),
        };
        if !files.is_empty() {
            return Err(PackageError::Content);
        }
        let title = |key: String| {
            let Some(text) = english.get(&key).filter(|_| valid_title_key(&key)) else {
                return Err(field(MANIFEST, "titleKey"));
            };
            Ok(Title {
                english: text.clone(),
                korean: korean.get(&key).cloned(),
                key,
            })
        };

        let Object(contributes) = manifest.contributes;
        let total = contributes.commands.len() + contributes.menus.len() + contributes.views.len();
        if contributes.commands.is_empty() || total > MAX_ENTRIES {
            return Err(field(MANIFEST, "contributes").into());
        }

        let mut commands: Vec<Command> = Vec::with_capacity(contributes.commands.len());
        for Object(entry) in contributes.commands {
            let key = CommandKey::new(&id, &entry.id)
                .filter(|key| commands.iter().all(|other| other.key != *key))
                .ok_or_else(|| field(MANIFEST, "id"))?;
            commands.push(Command {
                key,
                title: title(entry.title_key)?,
            });
        }
        let declared = |local: &str| {
            commands
                .iter()
                .find(|command| command.key.local() == local)
                .map(|command| command.key.clone())
                .ok_or_else(|| field(MANIFEST, "command"))
        };

        let mut menus = Vec::with_capacity(contributes.menus.len());
        for Object(entry) in contributes.menus {
            if entry.target != MENU_TARGET {
                return Err(field(MANIFEST, "target").into());
            }
            let command = declared(&entry.command)?;
            if menus.contains(&command) {
                return Err(field(MANIFEST, "menus").into());
            }
            menus.push(command);
        }

        let mut views: Vec<View> = Vec::with_capacity(contributes.views.len());
        for Object(entry) in contributes.views {
            let key = ViewKey::new(&id, &entry.id)
                .filter(|key| views.iter().all(|other| other.key != *key))
                .ok_or_else(|| field(MANIFEST, "id"))?;
            views.push(View {
                key,
                title: title(entry.title_key)?,
                command: declared(&entry.command)?,
            });
        }

        Ok(Self {
            id,
            name: manifest.name,
            version: manifest.version,
            permissions,
            commands,
            menus,
            views,
            source,
        })
    }

    pub fn id(&self) -> &ToolId {
        &self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn permissions(&self) -> &BTreeSet<Capability> {
        &self.permissions
    }

    pub fn commands(&self) -> &[Command] {
        &self.commands
    }

    /// The commands in the piano roll's selection menu.
    pub fn menus(&self) -> &[CommandKey] {
        &self.menus
    }

    pub fn views(&self) -> &[View] {
        &self.views
    }

    /// The `main.js` module.
    pub fn source(&self) -> &str {
        &self.source
    }
}

fn read_permissions(names: &[String]) -> Result<BTreeSet<Capability>, PackError> {
    let mut permissions = BTreeSet::new();
    for name in names {
        let capability = [Capability::ReadNotes, Capability::ProposeEdits]
            .into_iter()
            .find(|capability| capability.as_str() == name)
            .filter(|capability| permissions.insert(*capability));
        if capability.is_none() {
            return Err(field(MANIFEST, "permissions"));
        }
    }
    Ok(permissions)
}

fn read_titles(bytes: &[u8], file: &str) -> Result<BTreeMap<String, String>, PackError> {
    let UniqueMap(titles) = parse::<UniqueMap<String, String>>(bytes, file, "message")?;
    if !titles
        .iter()
        .all(|(key, title)| valid_title_key(key) && valid_text(title))
    {
        return Err(field(file, "message"));
    }
    Ok(titles)
}

fn take(
    files: &mut BTreeMap<String, Vec<u8>>,
    name: &str,
    limit: u64,
) -> Result<Option<Vec<u8>>, PackError> {
    match files.remove(name) {
        Some(bytes) if bytes.len() as u64 > limit => Err(damaged(name)),
        bytes => Ok(bytes),
    }
}

fn damaged(file: &str) -> PackError {
    PackError::File { file: file.into() }
}

fn valid_local_id(id: &str) -> bool {
    id.len() <= MAX_LOCAL_ID_BYTES
        && id.starts_with(|c: char| c.is_ascii_alphabetic())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn valid_title_key(key: &str) -> bool {
    (1..=MAX_ID_BYTES).contains(&key.len())
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// A name or title shown as is: no surrounding space and nothing that reorders nearby text.
fn valid_text(text: &str) -> bool {
    valid_label(text)
        && text.trim() == text
        && !text.chars().any(|c| {
            matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}
