use std::{
    collections::HashMap,
    ptr,
    sync::{Mutex, PoisonError},
};

use foil_registry::packs::{Language, Pack};

use super::{Builtin, Locale, Message, placeholder, translatable};

/// The translations of one pack language, with the built-in language that fills the gaps.
#[derive(Debug, PartialEq)]
pub(crate) struct PackStrings {
    base: Builtin,
    strings: HashMap<&'static str, Box<str>>,
}

impl PackStrings {
    pub(super) const fn base(&self) -> Builtin {
        self.base
    }

    pub(super) fn get(&self, key: &str) -> Option<&str> {
        self.strings.get(key).map(|text| &**text)
    }
}

impl PartialEq for Locale {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::En, Self::En) | (Self::Ko, Self::Ko) => true,
            (Self::Pack(a), Self::Pack(b)) => ptr::eq(*a, *b),
            _ => false,
        }
    }
}

impl Eq for Locale {}

impl Locale {
    /// The built-in language that stands in for a pack language.
    pub(crate) fn fallback(tag: &str) -> Self {
        match Builtin::closest(tag) {
            Builtin::En => Self::En,
            Builtin::Ko => Self::Ko,
        }
    }

    /// Looks up a full tag before its base language, then the built-in text. Translations that
    /// no longer fit the app's message are left out.
    pub(crate) fn from_pack(pack: &Pack, tag: &str) -> Option<Self> {
        let find = |tag: &str| pack.languages.iter().find(|item| item.locale == tag);
        let exact = find(tag)?;
        let general = tag.split_once('-').and_then(|(base, _)| find(base));
        let mut strings = HashMap::new();
        for message in translatable() {
            let Some(key) = message.key else { continue };
            let name = key.to_ascii_lowercase();
            let text = [Some(exact), general]
                .into_iter()
                .flatten()
                .filter_map(|language| language.messages.get(&name))
                .find(|text| fits(message, text));
            if let Some(text) = text {
                strings.insert(key, text.as_str().into());
            }
        }
        Some(Self::Pack(share(PackStrings {
            base: Builtin::closest(tag),
            strings,
        })))
    }
}

/// Interface copy is `&'static str` everywhere, so pack text has to live as long as the app.
/// Equal translations are shared, which bounds the memory by the languages actually chosen.
fn share(strings: PackStrings) -> &'static PackStrings {
    static SHARED: Mutex<Vec<&'static PackStrings>> = Mutex::new(Vec::new());
    let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&known) = shared.iter().find(|known| ***known == strings) {
        return known;
    }
    let strings: &'static PackStrings = Box::leak(Box::new(strings));
    shared.push(strings);
    strings
}

/// The first translation whose placeholders differ from the app's message.
pub(crate) fn misplaced_argument(language: &Language) -> Option<String> {
    translatable().find_map(|message| {
        let key = message.key?.to_ascii_lowercase();
        let text = language.messages.get(&key)?;
        (!fits(message, text)).then_some(key)
    })
}

fn fits(message: Message, text: &str) -> bool {
    placeholders(message.en) == placeholders(text)
}

pub(super) fn placeholders(text: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let Some(end) = placeholder(text.as_bytes(), at) else {
            at += 1;
            continue;
        };
        names.push(&text[at + 1..end - 1]);
        at = end;
    }
    names.sort_unstable();
    names.dedup();
    names
}
