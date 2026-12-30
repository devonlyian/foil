//! Permission question copy. Language packs can't replace any of it.

use crate::messages::{Locale, Message, sentence};

pub(crate) const TITLE: Message = Message::new(
    "Allow this extension command?",
    "이 확장 명령을 허용할까요?",
);
pub(crate) const EXTENSION: Message = Message::new("Extension", "확장");
pub(crate) const VERSION: Message = Message::new("Version", "버전");
pub(crate) const COMMAND: Message = Message::new("Command", "명령");
pub(crate) const SOURCE: Message = Message::new("Source", "출처");
pub(crate) const NOT_VERIFIED: Message = Message::new("Not verified", "확인되지 않음");
pub(crate) const ASKS_FOR: Message = Message::new("Asks to", "요청 권한");
pub(crate) const SEPARATE: Message = Message::new(
    "This doesn't approve any edit. You review and apply proposed edits separately.",
    "이 허용은 편집 승인이 아닙니다. 편집안은 따로 검토하고 적용합니다.",
);
pub(crate) const ONCE: Message = Message::new("Allow Once", "이번만");
pub(crate) const SONG: Message = Message::new("Allow While This Song Is Open", "이 곡을 연 동안");
pub(crate) const ALWAYS: Message = Message::new("Always Allow", "항상 허용");
pub(crate) const DENY: Message = Message::new("Deny", "거부");
pub(crate) const DENY_ALWAYS: Message = Message::new("Always Deny", "항상 거부");
pub(crate) const CANCEL: Message = Message::new("Cancel", "취소");
pub(crate) const BUSY: Message = Message::new(
    "Answer the open permission question first, then run the command again.",
    "열려 있는 권한 질문에 먼저 답한 뒤 명령을 다시 실행하세요.",
);
pub(crate) const DENIED: Message = Message::new(
    "Permission denied. The command didn't run.",
    "권한을 거부해 명령을 실행하지 않았습니다.",
);
pub(crate) const CHANGED: Message = Message::new(
    "The permission or extension changed, so the command didn't run. Run it again.",
    "권한이나 확장이 바뀌어 명령을 실행하지 않았습니다. 다시 실행하세요.",
);
pub(crate) const NOT_SAVED: Message = Message::new(
    "The permission wasn't saved, so the command didn't run. Run it again.",
    "권한을 저장하지 못해 명령을 실행하지 않았습니다. 다시 실행하세요.",
);

pub(crate) fn selected_notes(locale: Locale, count: usize) -> String {
    sentence!(locale, "Selected notes: {}", "선택한 노트: {}개", count)
}
