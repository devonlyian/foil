pub(crate) mod adjustment;
pub(crate) mod analysis;
pub(crate) mod assistant;
pub(crate) mod audio_timing;
pub(crate) mod browser;
pub(crate) mod clip_edit;
pub(crate) mod comparison;
pub(crate) mod connections;
pub(crate) mod editor;
pub(crate) mod effects;
pub(crate) mod extensions;
pub(crate) mod external;
pub(crate) mod globals;
pub(crate) mod history;
pub(crate) mod import;
pub(crate) mod live;
pub(crate) mod mastering;
pub(crate) mod midi_file;
pub(crate) mod mixer;
pub(crate) mod output;
pub(crate) mod overlaps;
mod pack;
pub(crate) mod performance;
pub(crate) mod preferences;
pub(crate) mod print;
pub(crate) mod project;
pub(crate) mod recording;
pub(crate) mod reference;
pub(crate) mod takes;
pub(crate) mod tempo_analysis;
pub(crate) mod timeline;
pub(crate) mod transport;

use gpui_kit::{App, SharedString};
use std::{fmt, path::Path, sync::Arc};

pub(crate) use pack::{PackStrings, misplaced_argument};

/// Show canonical Windows drive and share paths in their usual display form.
pub(crate) fn display_path(path: &Path) -> impl fmt::Display + '_ {
    fmt::from_fn(move |f| {
        #[cfg(windows)]
        {
            use std::path::{Component, Prefix};

            if let Some(Component::Prefix(prefix)) = path.components().next() {
                let (remove, add) = match prefix.kind() {
                    Prefix::VerbatimDisk(_) if path.has_root() => (r"\\?\", ""),
                    Prefix::VerbatimUNC(..) => (r"\\?\UNC\", r"\\"),
                    _ => return fmt::Display::fmt(&path.display(), f),
                };
                if let Some(path) = path.to_string_lossy().strip_prefix(remove) {
                    return write!(f, "{add}{path}");
                }
            }
        }
        fmt::Display::fmt(&path.display(), f)
    })
}

#[cfg(all(test, windows))]
#[test]
fn display_path_uses_windows_drive_and_share_notation() {
    for (path, expected) in [
        (r"\\?\C:\Foil\녹음", r"C:\Foil\녹음"),
        (r"\\?\UNC\server\share\Foil", r"\\server\share\Foil"),
        (r"\\?\Volume{1234}\Foil", r"\\?\Volume{1234}\Foil"),
    ] {
        assert_eq!(display_path(Path::new(path)).to_string(), expected);
    }
}

/// Declares copy that language packs may translate. The lowercase constant name is the public
/// key (`transport.play`), so renaming a constant breaks installed packs.
macro_rules! catalog {
    ($prefix:literal: $($(#[$meta:meta])* $vis:vis const $name:ident = $en:literal, $ko:literal;)+) => {
        $($(#[$meta])* $vis const $name: $crate::messages::Message = $crate::messages::Message::keyed(
            concat!($prefix, ".", stringify!($name)),
            $en,
            $ko,
        );)+
        pub(crate) const CATALOG: &[$crate::messages::Message] = &[$($name),+];
    };
}
pub(crate) use catalog;

/// Formats a `catalog!` template from named arguments, or a literal pair that packs can't change.
macro_rules! sentence {
    ($locale:expr, $en:literal, $ko:literal $(, $args:expr)* $(,)?) => {
        match $locale.built_in() {
            $crate::messages::Builtin::En => format!($en $(, $args)*),
            $crate::messages::Builtin::Ko => format!($ko $(, $args)*),
        }
    };
    ($locale:expr, $template:path $(, $name:ident $(= $value:expr)?)+ $(,)?) => {{
        const { assert!($template.takes(&[$(stringify!($name)),+])) };
        $crate::messages::fill(
            $template.in_locale($locale),
            &[$((
                stringify!($name),
                &$crate::messages::sentence!(@value $name $(= $value)?) as &dyn std::fmt::Display,
            )),+],
        )
    }};
    (@value $name:ident) => { $name };
    (@value $name:ident = $value:expr) => { $value };
}
pub(crate) use sentence;

/// The end of a `{name}` placeholder that starts at `at`. Other braces are plain text.
const fn placeholder(text: &[u8], at: usize) -> Option<usize> {
    if text[at] != b'{' {
        return None;
    }
    let mut end = at + 1;
    while end < text.len() {
        match text[end] {
            b'a'..=b'z' | b'0'..=b'9' | b'_' => end += 1,
            b'}' if end > at + 1 => return Some(end + 1),
            _ => return None,
        }
    }
    None
}

/// Whether `text` uses every name in `args` and no other braces.
const fn uses_exactly(text: &str, args: &[&str]) -> bool {
    let text = text.as_bytes();
    let mut found = 0u64;
    let mut at = 0;
    while at < text.len() {
        let Some(end) = placeholder(text, at) else {
            if matches!(text[at], b'{' | b'}') {
                return false;
            }
            at += 1;
            continue;
        };
        let mut arg = 0;
        while arg < args.len() && !is_name(text, at + 1, end - 1, args[arg]) {
            arg += 1;
        }
        if arg == args.len() {
            return false;
        }
        found |= 1 << arg;
        at = end;
    }
    found == (1 << args.len()) - 1
}

const fn is_name(text: &[u8], start: usize, end: usize, name: &str) -> bool {
    let name = name.as_bytes();
    if end - start != name.len() {
        return false;
    }
    let mut ix = 0;
    while ix < name.len() {
        if text[start + ix] != name[ix] {
            return false;
        }
        ix += 1;
    }
    true
}

pub(crate) fn fill(template: &str, args: &[(&str, &dyn fmt::Display)]) -> String {
    fmt::from_fn(|f| {
        let mut plain = 0;
        let mut at = 0;
        while at < template.len() {
            let Some(end) = placeholder(template.as_bytes(), at) else {
                at += 1;
                continue;
            };
            let name = &template[at + 1..end - 1];
            if let Some((_, value)) = args.iter().find(|(arg, _)| *arg == name) {
                f.write_str(&template[plain..at])?;
                value.fmt(f)?;
                plain = end;
            }
            at = end;
        }
        f.write_str(&template[plain..])
    })
    .to_string()
}

macro_rules! notice {
    ($formatter:path $(, $arg:ident = $value:expr => $kind:ident)+ $(,)?) => {{
        $(let $arg = $crate::messages::notice!(@own $kind, $value);)+
        $crate::messages::Notice::formatted(move |locale| {
            $formatter(locale $(, $crate::messages::notice!(@read $kind, $arg))+)
        })
    }};
    (@own detail, $value:expr) => { format!("{:#}", $value) };
    (@own ref, $value:expr) => { $value };
    (@own copy, $value:expr) => { $value };
    (@read detail, $arg:ident) => { &$arg };
    (@read ref, $arg:ident) => { &$arg };
    (@read copy, $arg:ident) => { $arg };
}
pub(crate) use notice;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum Locale {
    #[default]
    En,
    Ko,
    Pack(&'static PackStrings),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Builtin {
    En,
    Ko,
}

impl Builtin {
    fn closest(tag: &str) -> Self {
        match tag.split('-').next() {
            Some("ko") => Self::Ko,
            _ => Self::En,
        }
    }
}

impl Locale {
    pub(crate) fn system(tag: Option<&str>) -> Self {
        tag.map_or(Self::En, |tag| {
            Self::fallback(&tag.replace('_', "-").to_ascii_lowercase())
        })
    }

    pub(crate) fn get(cx: &App) -> Self {
        crate::preferences::Preferences::locale(cx)
    }

    /// The built-in language of copy that a pack doesn't translate.
    pub(crate) const fn built_in(self) -> Builtin {
        match self {
            Self::En => Builtin::En,
            Self::Ko => Builtin::Ko,
            Self::Pack(strings) => strings.base(),
        }
    }

    pub(crate) const fn tag(self) -> &'static str {
        match self.built_in() {
            Builtin::En => "en",
            Builtin::Ko => "ko",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Message {
    key: Option<&'static str>,
    en: &'static str,
    ko: &'static str,
}

impl Message {
    /// Copy that language packs can't replace: consent, permissions, Panic and recording safety.
    pub(crate) const fn new(en: &'static str, ko: &'static str) -> Self {
        Self { key: None, en, ko }
    }

    /// Use `catalog!`, which also lists the message for packs.
    pub(crate) const fn keyed(key: &'static str, en: &'static str, ko: &'static str) -> Self {
        Self {
            key: Some(key),
            en,
            ko,
        }
    }

    pub(crate) const fn takes(self, args: &[&str]) -> bool {
        uses_exactly(self.en, args) && uses_exactly(self.ko, args)
    }

    pub(crate) fn in_locale(self, locale: Locale) -> &'static str {
        if let (Locale::Pack(strings), Some(key)) = (locale, self.key)
            && let Some(text) = strings.get(key)
        {
            return text;
        }
        match locale.built_in() {
            Builtin::En => self.en,
            Builtin::Ko => self.ko,
        }
    }

    pub(crate) fn text(self, cx: &App) -> &'static str {
        self.in_locale(Locale::get(cx))
    }
}

/// Retains a message key or a formatter with its owned arguments, not a translation.
#[derive(Clone)]
pub(crate) enum Notice {
    Static(Message),
    Formatted(Arc<dyn Fn(Locale) -> String + Send + Sync>),
}

impl From<Message> for Notice {
    fn from(message: Message) -> Self {
        Self::Static(message)
    }
}

impl Notice {
    pub(crate) fn formatted(format: impl Fn(Locale) -> String + Send + Sync + 'static) -> Self {
        Self::Formatted(Arc::new(format))
    }

    pub(crate) fn detail(message: Message, detail: impl std::fmt::Display) -> Self {
        let detail = format!("{detail:#}");
        Self::formatted(move |locale| format!("{}\n{detail}", message.in_locale(locale)))
    }

    /// Whether both came from the same event, not just the same wording.
    pub(crate) fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Static(a), Self::Static(b)) => a == b,
            (Self::Formatted(a), Self::Formatted(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    pub(crate) fn is(&self, message: Message) -> bool {
        matches!(self, Self::Static(key) if *key == message)
    }

    pub(crate) fn in_locale(&self, locale: Locale) -> SharedString {
        match self {
            Self::Static(message) => message.in_locale(locale).into(),
            Self::Formatted(format) => format(locale).into(),
        }
    }

    pub(crate) fn render(&self, cx: &App) -> SharedString {
        self.in_locale(Locale::get(cx))
    }
}

catalog! { "app":
    pub const VISUAL = "Visual only · No audio or disk save", "화면 데모 · 오디오 재생 및 저장 없음";
    pub const CAPTURE = "Captured meters", "캡처된 미터";
    pub const SAVED = "Saved", "저장됨";
    pub const DIRTY = "Unsaved", "저장되지 않음";
    pub const VIEW = "View", "보기";
    pub const ARRANGE = "Arrange", "편곡";
    pub const INSPECTOR = "Inspector", "인스펙터";
    pub const OVERVIEW = "Overview", "개요";
    pub const CHANNEL_OVERVIEW = "Channel Overview", "채널 개요";
    pub const MIX = "Mix", "믹스";
    pub const EDIT = "Edit", "편집";
    pub const BROWSER = "Browser", "브라우저";
    pub const HISTORY = "History", "기록";
    pub const ANALYSIS = "Analysis", "분석";
    pub const ASSISTANT = "Assistant", "어시스턴트";
    pub const UNDO = "Undo", "실행 취소";
    pub const REDO = "Redo", "다시 실행";
    pub const CLOSE_PANEL = "Close panel", "패널 닫기";
    pub const DARK = "Dark theme", "어두운 테마";
    pub const LIGHT = "Light theme", "밝은 테마";
    pub const RETURN_TIMELINE = "Return to timeline", "타임라인으로 돌아가기";
    pub const NO_RESULTS =
        "No matching devices. Try another device or track name.",
        "일치하는 장치가 없습니다. 다른 장치나 트랙 이름으로 검색하세요.";
    pub const DRAFT = "Local draft · Not sent", "로컬 초안 · 전송하지 않음";
    pub const FAILED =
        "Edit unavailable. Check the selected targets and ranges.",
        "편집할 수 없습니다. 선택한 대상과 범위를 확인하세요.";
    pub(crate) const CUT_TEXT = "Cut", "잘라내기";
    pub(crate) const COPY_TEXT = "Copy", "복사";
    pub(crate) const PASTE_TEXT = "Paste", "붙여넣기";
    pub(crate) const SELECT_ALL_TEXT = "Select all", "모두 선택";
}

pub fn device_result(device: &str, channel: &str) -> String {
    format!("{device} · {channel}")
}

/// Every message that a language pack may translate.
pub(crate) fn translatable() -> impl Iterator<Item = Message> {
    [
        CATALOG,
        adjustment::CATALOG,
        analysis::CATALOG,
        assistant::CATALOG,
        audio_timing::CATALOG,
        browser::CATALOG,
        clip_edit::CATALOG,
        comparison::CATALOG,
        connections::CATALOG,
        crate::comparison::CHANGES_CATALOG,
        crate::output::EFFECTS_CATALOG,
        editor::CATALOG,
        effects::CATALOG,
        extensions::CATALOG,
        globals::CATALOG,
        history::CATALOG,
        import::CATALOG,
        live::CATALOG,
        mastering::CATALOG,
        midi_file::CATALOG,
        mixer::CATALOG,
        output::CATALOG,
        overlaps::CATALOG,
        performance::CATALOG,
        preferences::CATALOG,
        print::CATALOG,
        project::CATALOG,
        recording::CATALOG,
        reference::CATALOG,
        takes::CATALOG,
        tempo_analysis::CATALOG,
        timeline::CATALOG,
        transport::CATALOG,
    ]
    .into_iter()
    .flatten()
    .copied()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{pack::placeholders, *};

    #[test]
    fn catalog_keys_are_unique_and_translations_take_the_same_arguments() {
        let mut keys = HashSet::new();
        for message in translatable() {
            let key = message.key.unwrap();
            assert!(keys.insert(key.to_ascii_lowercase()), "{key}");
            assert!(message.takes(&placeholders(message.en)), "{key}");
        }
    }

    #[test]
    fn sentences_place_named_arguments_in_each_language() {
        catalog! { "test":
            const MOVED = "Move {name} by {beats} beats", "{beats}박만큼 {name} 이동";
        }
        let name = "{beats}";
        let text = |locale| sentence!(locale, MOVED, name, beats = format_args!("{:.1}", 1.25));
        assert_eq!(text(Locale::En), "Move {beats} by 1.2 beats");
        assert_eq!(text(Locale::Ko), "1.2박만큼 {beats} 이동");
        assert_eq!(CATALOG, [MOVED]);
        assert!(!MOVED.takes(&["name"]) && !MOVED.takes(&["name", "beats", "bars"]));
    }

    #[test]
    fn safety_copy_is_not_translatable() {
        for message in [
            assistant::ASK,
            assistant::REVIEW,
            assistant::PLAN,
            assistant::AGENT,
            assistant::MODE,
            assistant::SEND,
            assistant::REVIEW_SEND,
            assistant::CONTINUE,
            assistant::CHECKBOX_COST,
            assistant::DISCLOSURE,
            assistant::NEVER_SENT,
            assistant::AUTH_CHANGED,
            browser::PANIC,
            connections::CODEX_LOGIN_RISK_WARNING,
            connections::CODEX_ACKNOWLEDGE,
            connections::OPENROUTER_LOGIN,
            connections::PROBE,
            connections::PROBE_AND_SAVE_KEY,
            connections::BILLING,
            connections::BILLING_KEY,
            connections::DISCONNECT_NOTE,
            connections::CODEX_DISCONNECT_NOTE,
            connections::NO_ACCESS,
            recording::STOP_FIRST,
            recording::STOP_PLAYBACK,
            recording::STOP_SETUP,
            recording::BUSY,
            recording::PREVIEW,
            recording::ENABLE_MONITOR,
            recording::MONITORING,
            recording::PERMISSION_READY,
            recording::ACCESS_INTERRUPTED,
            recording::MICROPHONE_ACCESS,
            recording::STOPPED,
            recording::STOP_DETAILS,
            recording::RECORD_SHORTCUT,
            recording::MIDI_ARM_COMMAND,
            recording::MIDI_MONITOR_COMMAND,
            recording::FINISH_ERROR,
            output::MUTED,
            output::PANIC_LATCHED,
            output::RESUME,
            timeline::ARM,
            timeline::MONITOR,
            timeline::MONITOR_UNAVAILABLE,
            timeline::RECORD_UNAVAILABLE,
            transport::RECORD,
            transport::RECORD_UNAVAILABLE,
        ] {
            assert_eq!(message.key, None, "{}", message.en);
        }
    }
}
