//! Shortcut assignment in the extension manager. A pack can't rename the keys a command takes.

use crate::messages::{Locale, Message, sentence};

pub(crate) const NONE: Message = Message::new("No shortcut", "단축키 없음");

pub(crate) fn assign_name(locale: Locale, command: &str, current: &str) -> String {
    sentence!(
        locale,
        "Shortcut for {command}: {current}",
        "{command} 단축키: {current}"
    )
}

pub(crate) fn used_by_foil(locale: Locale, chord: &str) -> String {
    sentence!(
        locale,
        "{chord} — used by Foil",
        "{chord} — Foil에서 사용 중"
    )
}

pub(crate) fn used_by_command(locale: Locale, chord: &str, command: &str) -> String {
    sentence!(
        locale,
        "{chord} — used by {command}",
        "{chord} — {command}에서 사용 중"
    )
}
