//! Copy for adding, updating, reloading and removing tools. None of it can come from a pack.

use crate::messages::{Locale, Message, sentence};

pub(crate) const UNAVAILABLE: Message = Message::new(
    "Extensions can’t run right now. Check the permission rules or restart Foil.",
    "지금은 확장을 실행할 수 없습니다. 권한 규칙을 확인하거나 Foil을 다시 시작하세요.",
);
pub(crate) const RELOADED: Message = Message::new(
    "The extension is being updated. Nothing was applied.",
    "확장을 업데이트하는 중입니다. 변경한 내용이 없습니다.",
);
pub(crate) const RULES_CHANGED: Message = Message::new(
    "The permission rules changed. Review the extension again.",
    "권한 규칙이 바뀌었습니다. 확장을 다시 확인하세요.",
);
pub(crate) const BUSY: Message = Message::new(
    "This extension is still being changed. Try again when it finishes.",
    "이 확장을 아직 변경하는 중입니다. 끝난 뒤 다시 시도하세요.",
);
pub(crate) const RESOURCE_ID: Message = Message::new(
    "A language or theme pack already uses this ID.",
    "언어 팩 또는 테마 팩이 이미 이 ID를 사용합니다.",
);
pub(crate) const ID_IN_USE: Message = Message::new(
    "An extension with this ID is already added. Remove it or close its folder first.",
    "같은 ID의 확장이 이미 있습니다. 먼저 제거하거나 폴더를 닫으세요.",
);
pub(crate) const TOO_MANY: Message = Message::new(
    "Foil holds at most 64 extensions. Remove one first.",
    "확장은 64개까지 둘 수 있습니다. 먼저 하나를 제거하세요.",
);
pub(crate) const STALE: Message = Message::new(
    "The extension changed in the meantime. Review it again.",
    "그동안 확장이 바뀌었습니다. 다시 확인하세요.",
);
pub(crate) const EXHAUSTED: Message = Message::new(
    "Restart Foil to keep using extensions.",
    "확장을 계속 사용하려면 Foil을 다시 시작하세요.",
);
pub(crate) const DAMAGED: Message = Message::new(
    "This extension’s stored copy is damaged. It can only be removed.",
    "저장된 확장 사본이 손상되었습니다. 제거만 할 수 있습니다.",
);
pub(crate) const UNTRUSTED: Message = Message::new(
    "Review this extension before enabling it.",
    "켜기 전에 이 확장을 확인하세요.",
);
pub(crate) const DISABLED: Message = Message::new(
    "Enable the extension before reloading it.",
    "다시 불러오려면 먼저 확장을 켜세요.",
);
pub(crate) const FOLDER_INVALID: Message = Message::new(
    "The extension folder can’t be used.",
    "확장 폴더를 사용할 수 없습니다.",
);
pub(crate) const FOLDER_MOVED: Message = Message::new(
    "The extension folder was moved or replaced, so the extension is off. Close the folder and open it again.",
    "확장 폴더가 옮겨졌거나 교체되어 확장을 껐습니다. 폴더를 닫고 다시 여세요.",
);
pub(crate) const ID_CHANGED: Message = Message::new(
    "The folder now holds a different extension ID. Close the folder and open it again.",
    "폴더의 확장 ID가 바뀌었습니다. 폴더를 닫고 다시 여세요.",
);
pub(crate) const AUTO_RELOAD_STOPPED: Message =
    Message::new("Auto reload stopped", "자동 다시 불러오기 중지");
pub(crate) const TIMEOUT: Message = Message::new(
    "Extension stopped responding. Run again or disable it.",
    "확장이 응답하지 않습니다. 다시 실행하거나 비활성화하세요.",
);
pub(crate) const HOST_BUSY: Message = Message::new(
    "Other extensions are running. Try again when they finish.",
    "다른 확장이 실행 중입니다. 끝난 뒤 다시 시도하세요.",
);
pub(crate) const CHECK_FAILED: Message = Message::new(
    "The extension couldn’t be loaded.",
    "확장을 불러올 수 없습니다.",
);
pub(crate) const READ_ONLY: Message = Message::new(
    "Another Foil is managing extensions, so they are read-only here.",
    "다른 Foil이 확장을 관리하고 있어 여기서는 읽기 전용입니다.",
);
pub(crate) const CHANGED_ON_DISK: Message = Message::new(
    "The extension changed on disk. Restart Foil and try again.",
    "디스크의 확장이 바뀌었습니다. Foil을 다시 시작한 뒤 시도하세요.",
);
pub(crate) const SAVE_FAILED: Message = Message::new(
    "The extension couldn’t be saved.",
    "확장을 저장할 수 없습니다.",
);
pub(crate) const DISABLE_NOT_SAVED: Message = Message::new(
    "The extension is off now, but it may be on again after a restart.",
    "지금은 확장을 껐지만 다시 시작하면 켜질 수 있습니다.",
);
pub(crate) const REMOVE_FAILED: Message = Message::new(
    "The extension is off, but it couldn’t be removed.",
    "확장을 껐지만 제거하지 못했습니다.",
);
pub(crate) const NO_STORE: Message = Message::new(
    "Foil’s extensions folder is unavailable.",
    "Foil 확장 폴더에 접근할 수 없습니다.",
);

pub(crate) fn update_failed(locale: Locale, version: &str) -> String {
    sentence!(
        locale,
        "Update failed. Version {version} is still active.",
        "업데이트하지 못했습니다. {version} 버전을 계속 사용합니다."
    )
}
