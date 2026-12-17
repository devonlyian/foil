pub(crate) mod adjustment;
pub(crate) mod assistant;
pub(crate) mod clip_edit;
pub(crate) mod comparison;
pub(crate) mod connections;
pub(crate) mod editor;
pub(crate) mod history;
pub(crate) mod import;
pub(crate) mod midi_file;
pub(crate) mod mixer;
pub(crate) mod output;
pub(crate) mod preferences;
pub(crate) mod project;
pub(crate) mod recording;
pub(crate) mod takes;
pub(crate) mod timeline;
pub(crate) mod transport;

use gpui_kit::{App, SharedString};
use std::{fmt, path::Path, sync::Arc};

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

macro_rules! sentence {
    ($locale:expr, $en:literal, $ko:literal $(, $args:expr)* $(,)?) => {
        match $locale {
            $crate::messages::Locale::En => format!($en $(, $args)*),
            $crate::messages::Locale::Ko => format!($ko $(, $args)*),
        }
    };
}
pub(crate) use sentence;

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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Locale {
    #[default]
    En,
    Ko,
}

impl Locale {
    pub(crate) fn system(tag: Option<&str>) -> Self {
        let Some(tag) = tag else { return Self::En };
        let normalized = tag.replace('_', "-").to_ascii_lowercase();
        [
            normalized.as_str(),
            normalized.split('-').next().unwrap_or_default(),
        ]
        .into_iter()
        .find_map(|tag| match tag {
            "ko" => Some(Self::Ko),
            "en" => Some(Self::En),
            _ => None,
        })
        .unwrap_or_default()
    }

    pub(crate) fn get(cx: &App) -> Self {
        crate::preferences::Preferences::locale(cx)
    }

    pub(crate) const fn tag(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Ko => "ko",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Message {
    en: &'static str,
    ko: &'static str,
}

impl Message {
    pub(crate) const fn new(en: &'static str, ko: &'static str) -> Self {
        Self { en, ko }
    }

    pub(crate) const fn in_locale(self, locale: Locale) -> &'static str {
        match locale {
            Locale::En => self.en,
            Locale::Ko => self.ko,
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

pub const VISUAL: Message = Message::new(
    "Visual only · No audio or disk save",
    "화면 데모 · 오디오 재생 및 저장 없음",
);
pub const CAPTURE: Message = Message::new("Captured meters", "캡처된 미터");
pub const UNSUPPORTED: Message = Message::new(
    "Unavailable in this visual prototype",
    "화면 데모에서는 사용할 수 없습니다",
);
pub const SAVED: Message = Message::new("Saved", "저장됨");
pub const DIRTY: Message = Message::new("Unsaved", "저장되지 않음");
pub const VIEW: Message = Message::new("View", "보기");
pub const ARRANGE: Message = Message::new("Arrange", "편곡");
pub const INSPECTOR: Message = Message::new("Inspector", "인스펙터");
pub const OVERVIEW: Message = Message::new("Overview", "개요");
pub const CHANNEL_OVERVIEW: Message = Message::new("Channel Overview", "채널 개요");
pub const MIX: Message = Message::new("Mix", "믹스");
pub const EDIT: Message = Message::new("Edit", "편집");
pub const BROWSER: Message = Message::new("Browser", "브라우저");
pub const HISTORY: Message = Message::new("History", "기록");
pub const ASSISTANT: Message = Message::new("Assistant", "어시스턴트");
pub const UNDO: Message = Message::new("Undo", "실행 취소");
pub const REDO: Message = Message::new("Redo", "다시 실행");
pub const CLOSE_PANEL: Message = Message::new("Close panel", "패널 닫기");
pub const DARK: Message = Message::new("Dark theme", "어두운 테마");
pub const LIGHT: Message = Message::new("Light theme", "밝은 테마");
pub const SEARCH: Message = Message::new("Search instruments and effects", "악기 및 이펙트 검색");
pub const RETURN_TIMELINE: Message = Message::new("Return to timeline", "타임라인으로 돌아가기");
pub const NO_RESULTS: Message = Message::new(
    "No matching devices. Try another device or track name.",
    "일치하는 장치가 없습니다. 다른 장치나 트랙 이름으로 검색하세요.",
);
pub fn device_result(device: &str, channel: &str) -> String {
    format!("{device} · {channel}")
}
pub const DRAFT: Message = Message::new("Local draft · Not sent", "로컬 초안 · 전송하지 않음");
pub const SNAP: Message = Message::new("Snap 1/16", "스냅 1/16");
pub const WORKSPACES: Message = Message::new("Mix   Master   Live", "믹스   마스터   라이브");
pub const TOOLS: Message = Message::new("Range   Split   Quantize", "범위   나누기   퀀타이즈");
pub const FAILED: Message = Message::new(
    "Edit unavailable. Check the selected targets and ranges.",
    "편집할 수 없습니다. 선택한 대상과 범위를 확인하세요.",
);
pub(crate) const CUT_TEXT: Message = Message::new("Cut", "잘라내기");
pub(crate) const COPY_TEXT: Message = Message::new("Copy", "복사");
pub(crate) const PASTE_TEXT: Message = Message::new("Paste", "붙여넣기");
pub(crate) const SELECT_ALL_TEXT: Message = Message::new("Select all", "모두 선택");
