//! Permission rule copy. Language packs can't replace any of it.

use crate::messages::{Locale, Message, sentence};

pub(crate) const INTRO: Message = Message::new(
    "Saved rules take effect right away, without Apply in Settings. Edits to the song still need your approval.",
    "저장한 규칙은 설정의 적용과 관계없이 바로 반영됩니다. 곡 편집은 따로 승인해야 합니다.",
);
pub(crate) const APPLIES_TO: Message = Message::new("Applies to", "적용 대상");
pub(crate) const ALL_EXTENSIONS: Message = Message::new("All extensions", "전체 기본값");
pub(crate) const READ_NOTES: Message = Message::new("Read selected note IDs", "선택 노트 ID 읽기");
pub(crate) const PROPOSE_EDITS: Message = Message::new("Propose edits", "편집안 제출");
pub(crate) const INHERIT: Message = Message::new("Inherit", "상속");
pub(crate) const ASK: Message = Message::new("Ask", "묻기");
pub(crate) const ALLOW: Message = Message::new("Allow", "허용");
pub(crate) const DENY: Message = Message::new("Deny", "거부");
pub(crate) const FROM_DEFAULT: Message = Message::new("from the default", "전체 기본값");
pub(crate) const FROM_EXTENSION: Message = Message::new("from the extension rule", "확장 규칙");
pub(crate) const FROM_COMMAND: Message = Message::new("from the command rule", "명령 규칙");
pub(crate) const DENIED_ABOVE: Message = Message::new(
    "A broader rule denies this, so a rule here can't allow it.",
    "상위 규칙이 거부하므로 여기서 허용해도 효과가 없습니다.",
);
pub(crate) const SAVE: Message = Message::new("Save Rules", "규칙 저장");
pub(crate) const REVOKE: Message = Message::new("Revoke Now", "지금 철회");
pub(crate) const REVOKE_HINT: Message = Message::new(
    "Revoke Now stops running commands and discards unapproved proposals before saving.",
    "지금 철회는 저장하기 전에 실행 중인 명령과 승인하지 않은 편집안을 중단합니다.",
);
pub(crate) const RULES_FILE: Message = Message::new("Rules file", "규칙 파일");
pub(crate) const COPY_PATH: Message = Message::new("Copy Path", "경로 복사");
pub(crate) const RELOAD: Message = Message::new("Reload Rules", "규칙 다시 읽기");
pub(crate) const RETRY_SAVE: Message = Message::new("Retry Save", "다시 저장");
pub(crate) const UNAVAILABLE: Message = Message::new(
    "The permission rules file is unavailable.",
    "권한 규칙 파일을 사용할 수 없습니다.",
);
pub(crate) const INVALID: Message = Message::new(
    "The permission rules can't be read, so extensions can't run. Fix the file, then reload the rules.",
    "권한 규칙을 읽을 수 없어 확장을 실행할 수 없습니다. 파일을 고친 뒤 규칙을 다시 읽으세요.",
);
pub(crate) const WATCH_FAILED: Message = Message::new(
    "Foil stopped following the permission rules, so extensions can't run. Reload the rules.",
    "권한 규칙의 변경을 확인할 수 없어 확장을 실행할 수 없습니다. 규칙을 다시 읽으세요.",
);
pub(crate) const CONFLICT: Message = Message::new(
    "The rules file changed, so nothing was saved. Reload the rules to replace your changes.",
    "규칙 파일이 바뀌어 저장하지 않았습니다. 규칙을 다시 읽으면 변경 중인 내용이 버려집니다.",
);
pub(crate) const NOT_SAVED: Message = Message::new(
    "The permission rules weren't saved.",
    "권한 규칙을 저장하지 못했습니다.",
);
pub(crate) const UNSAVED: Message = Message::new(
    "A restriction is in effect but not saved. It is lost when Foil closes.",
    "제한이 적용되었지만 저장되지 않았습니다. Foil을 닫으면 사라집니다.",
);

pub(crate) fn decision(locale: Locale, rule: Message, origin: Message) -> String {
    sentence!(
        locale,
        "In effect: {} · {}",
        "최종 규칙: {} · {}",
        rule.in_locale(locale),
        origin.in_locale(locale)
    )
}
