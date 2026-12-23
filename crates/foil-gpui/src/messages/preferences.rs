use std::path::Path;

use super::{Locale, Message, catalog, display_path, sentence};

catalog! { "preferences":
    pub(crate) const OPEN = "Settings…", "설정…";
    pub(crate) const TITLE = "Preferences", "환경설정";
    pub(crate) const GENERAL = "General", "일반";
    pub(crate) const DISPLAY = "Display", "화면";
    pub(crate) const APPLY_OR_CANCEL = "Apply or cancel your changes first.", "먼저 적용하거나 취소하세요.";
    pub(crate) const FINISH_TYPING = "Finish entering text first.", "텍스트 입력을 먼저 마치세요.";
    pub(crate) const AUDIO = "Audio setup", "오디오 설정";
    pub(crate) const AUDIO_DEVICE = "Audio device", "오디오 장치";
    pub(crate) const CONFIRM = "OK", "확인";
    pub(crate) const LANGUAGE = "Language", "언어";
    pub(crate) const THEME = "Theme", "테마";
    pub(crate) const SYSTEM = "System", "시스템 설정 따르기";
    pub(crate) const DARK = "Dark", "어둡게";
    pub(crate) const LIGHT = "Light", "밝게";
    pub(crate) const APPLY = "Apply", "적용";
    pub(crate) const CANCEL = "Cancel", "취소";
    pub(crate) const SAVING = "Saving settings…", "설정 저장 중…";
    pub(crate) const PROBLEM = "Settings need attention…", "설정 확인 필요…";
    pub(crate) const NO_PATH =
        "Foil’s settings folder is unavailable. Check your system’s user configuration folder and restart Foil.",
        "Foil 설정 폴더에 접근할 수 없습니다. 시스템의 사용자 설정 폴더를 확인하고 Foil을 다시 시작하세요.";
    const UNREADABLE =
        "Couldn’t read settings at {path}. Check that the file is accessible, then try Apply again.",
        "{path}의 설정을 읽지 못했습니다. 파일에 접근할 수 있는지 확인한 뒤 다시 적용하세요.";
    const DAMAGED =
        "Settings at {path} are damaged or from an unsupported version. Move the file somewhere safe, then apply your settings again.",
        "{path}의 설정이 손상되었거나 지원하지 않는 버전입니다. 파일을 안전한 곳으로 옮긴 뒤 설정을 다시 적용하세요.";
    const UNWRITABLE =
        "Couldn’t save settings at {path}. Check that the folder is writable, then try Apply again.",
        "{path}에 설정을 저장하지 못했습니다. 폴더에 쓸 수 있는지 확인한 뒤 다시 적용하세요.";
}

// Language choices use each language's own name so a reader of either one can find it.
pub(crate) const ENGLISH: Message = Message::new("English", "English");
pub(crate) const KOREAN: Message = Message::new("한국어", "한국어");

pub(crate) fn unreadable(locale: Locale, path: &Path) -> String {
    let path = display_path(path);
    sentence!(locale, UNREADABLE, path)
}

pub(crate) fn invalid(locale: Locale, path: &Path) -> String {
    let path = display_path(path);
    sentence!(locale, DAMAGED, path)
}

pub(crate) fn unwritable(locale: Locale, path: &Path) -> String {
    let path = display_path(path);
    sentence!(locale, UNWRITABLE, path)
}
