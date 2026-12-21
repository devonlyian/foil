use std::path::Path;

use super::{Locale, Message, display_path};

pub(crate) const OPEN: Message = Message::new("Settings…", "설정…");
pub(crate) const TITLE: Message = Message::new("Preferences", "환경설정");
pub(crate) const GENERAL: Message = Message::new("General", "일반");
pub(crate) const DISPLAY: Message = Message::new("Display", "화면");
pub(crate) const APPLY_OR_CANCEL: Message = Message::new(
    "Apply or cancel your changes first.",
    "먼저 적용하거나 취소하세요.",
);
pub(crate) const FINISH_TYPING: Message = Message::new(
    "Finish entering text first.",
    "텍스트 입력을 먼저 마치세요.",
);
pub(crate) const AUDIO: Message = Message::new("Audio setup", "오디오 설정");
pub(crate) const AUDIO_DEVICE: Message = Message::new("Audio device", "오디오 장치");
pub(crate) const CONFIRM: Message = Message::new("OK", "확인");
pub(crate) const LANGUAGE: Message = Message::new("Language", "언어");
pub(crate) const THEME: Message = Message::new("Theme", "테마");
pub(crate) const SYSTEM: Message = Message::new("System", "시스템 설정 따르기");
// Language choices use each language's own name so a reader of either one can find it.
pub(crate) const ENGLISH: Message = Message::new("English", "English");
pub(crate) const KOREAN: Message = Message::new("한국어", "한국어");
pub(crate) const DARK: Message = Message::new("Dark", "어둡게");
pub(crate) const LIGHT: Message = Message::new("Light", "밝게");
pub(crate) const APPLY: Message = Message::new("Apply", "적용");
pub(crate) const CANCEL: Message = Message::new("Cancel", "취소");
pub(crate) const SAVING: Message = Message::new("Saving settings…", "설정 저장 중…");
pub(crate) const PROBLEM: Message = Message::new("Settings need attention…", "설정 확인 필요…");
pub(crate) const NO_PATH: Message = Message::new(
    "Foil’s settings folder is unavailable. Check your system’s user configuration folder and restart Foil.",
    "Foil 설정 폴더에 접근할 수 없습니다. 시스템의 사용자 설정 폴더를 확인하고 Foil을 다시 시작하세요.",
);

pub(crate) fn unreadable(locale: Locale, path: &Path) -> String {
    let path = display_path(path);
    match locale {
        Locale::En => format!(
            "Couldn’t read settings at {path}. Check that the file is accessible, then try Apply again."
        ),
        Locale::Ko => format!(
            "{path}의 설정을 읽지 못했습니다. 파일에 접근할 수 있는지 확인한 뒤 다시 적용하세요."
        ),
    }
}

pub(crate) fn invalid(locale: Locale, path: &Path) -> String {
    let path = display_path(path);
    match locale {
        Locale::En => format!(
            "Settings at {path} are damaged or from an unsupported version. Move the file somewhere safe, then apply your settings again."
        ),
        Locale::Ko => format!(
            "{path}의 설정이 손상되었거나 지원하지 않는 버전입니다. 파일을 안전한 곳으로 옮긴 뒤 설정을 다시 적용하세요."
        ),
    }
}

pub(crate) fn unwritable(locale: Locale, path: &Path) -> String {
    let path = display_path(path);
    match locale {
        Locale::En => format!(
            "Couldn’t save settings at {path}. Check that the folder is writable, then try Apply again."
        ),
        Locale::Ko => format!(
            "{path}에 설정을 저장하지 못했습니다. 폴더에 쓸 수 있는지 확인한 뒤 다시 적용하세요."
        ),
    }
}
