//! Command run copy. Language packs can't replace any of it.

use crate::messages::{Locale, Message, sentence};

pub(crate) const SAFE_MODE: Message = Message::new(
    "Extensions don't run in safe mode. Restart Foil without it.",
    "안전 모드에서는 확장을 실행하지 않습니다. 안전 모드 없이 Foil을 다시 시작하세요.",
);
pub(crate) const UNAVAILABLE: Message = Message::new(
    "Extensions can't run right now. Check Extensions in Settings.",
    "지금은 확장을 실행할 수 없습니다. 설정의 확장을 확인하세요.",
);
pub(crate) const NOT_REGISTERED: Message = Message::new(
    "This command isn't available. Enable the extension or finish its update, then run again.",
    "이 명령을 사용할 수 없습니다. 확장을 켜거나 업데이트를 마친 뒤 다시 실행하세요.",
);
pub(crate) const DEMO: Message = Message::new(
    "Extensions can't edit the demo. Open or start a song.",
    "데모에서는 확장을 실행할 수 없습니다. 곡을 열거나 새로 만드세요.",
);
pub(crate) const ALREADY_RUNNING: Message = Message::new(
    "This extension is already running. Stop it or wait for it to finish.",
    "이 확장은 이미 실행 중입니다. 중지하거나 끝날 때까지 기다리세요.",
);
pub(crate) const PANIC: Message = Message::new(
    "Output is stopped by Panic. Resume audio, then run again.",
    "Panic으로 출력이 중단되었습니다. 오디오를 다시 켠 뒤 실행하세요.",
);
pub(crate) const RECORDING: Message = Message::new(
    "Finish recording, then run again.",
    "녹음을 마친 뒤 다시 실행하세요.",
);
pub(crate) const ENGINE_BUSY: Message = Message::new(
    "A plug-in is still finishing. Run again in a moment.",
    "플러그인 처리가 끝나지 않았습니다. 잠시 후 다시 실행하세요.",
);
pub(crate) const NOT_NOW: Message = Message::new(
    "Finish the current edit or close the open dialog, then run again.",
    "진행 중인 편집을 마치거나 열린 창을 닫은 뒤 다시 실행하세요.",
);
pub(crate) const REVIEW_BUSY: Message = Message::new(
    "Finish the current review first.",
    "진행 중인 검토를 먼저 마치세요.",
);
pub(crate) const SELECTION_CHANGED: Message = Message::new(
    "The selection or its locks changed. Run again.",
    "선택이나 잠금이 바뀌었습니다. 다시 실행하세요.",
);
pub(crate) const OVERLAP_CHANGED: Message = Message::new(
    "Overlap prevention changed. Run again.",
    "겹침 방지 설정이 바뀌었습니다. 다시 실행하세요.",
);
pub(crate) const SONG_CHANGED: Message = Message::new(
    "Song changed. Run again.",
    "곡이 바뀌었습니다. 다시 실행하세요.",
);
pub(crate) const RULES_CHANGED: Message = Message::new(
    "The permission rules changed. Run again.",
    "권한 규칙이 바뀌었습니다. 다시 실행하세요.",
);
pub(crate) const RULES_INVALID: Message = Message::new(
    "The permission rules can't be read. Fix the file, then reload the rules.",
    "권한 규칙을 읽을 수 없습니다. 파일을 고친 뒤 규칙을 다시 읽으세요.",
);
pub(crate) const REVOKED: Message = Message::new(
    "Permission revoked. Nothing was applied.",
    "권한이 철회되어 적용하지 않았습니다.",
);
pub(crate) const TOOL_CHANGED: Message = Message::new(
    "The extension changed or its permission was withdrawn. Nothing was applied. Run again.",
    "확장이 바뀌었거나 권한이 철회되어 적용하지 않았습니다. 다시 실행하세요.",
);
pub(crate) const NO_CHANGES: Message = Message::new("No changes", "변경 없음");
pub(crate) const PITCH_RANGE: Message = Message::new(
    "A note would be outside 0–127. Nothing was applied.",
    "음 높이가 0~127을 벗어나 적용하지 않았습니다.",
);
pub(crate) const TIMEOUT: Message = Message::new(
    "Extension stopped responding. Run again or disable it.",
    "확장이 응답하지 않습니다. 다시 실행하거나 비활성화하세요.",
);
pub(crate) const HOST_BUSY: Message = Message::new(
    "Other extensions are still running. Run again in a moment.",
    "다른 확장이 실행 중입니다. 잠시 후 다시 실행하세요.",
);
pub(crate) const SPAWN: Message = Message::new(
    "The extension host couldn't be started. Restart Foil, then run again.",
    "확장 호스트를 시작할 수 없습니다. Foil을 다시 시작한 뒤 실행하세요.",
);
pub(crate) const PROTOCOL: Message = Message::new(
    "The extension sent an invalid response. Nothing was applied. Run again or disable it.",
    "확장이 잘못된 응답을 보내 적용하지 않았습니다. 다시 실행하거나 비활성화하세요.",
);
pub(crate) const DISCONNECTED: Message = Message::new(
    "The extension stopped unexpectedly. Nothing was applied. Run again or disable it.",
    "확장이 예기치 않게 종료되어 적용하지 않았습니다. 다시 실행하거나 비활성화하세요.",
);
pub(crate) const INVALID_MODULE: Message = Message::new(
    "The extension's code couldn't be loaded. Update or disable it.",
    "확장 코드를 불러올 수 없습니다. 업데이트하거나 비활성화하세요.",
);
pub(crate) const REGISTRATION: Message = Message::new(
    "The extension didn't register its commands correctly. Update or disable it.",
    "확장이 명령을 올바르게 등록하지 않았습니다. 업데이트하거나 비활성화하세요.",
);
pub(crate) const FORBIDDEN: Message = Message::new(
    "The extension tried something it isn't allowed to do. Nothing was applied.",
    "확장이 허용되지 않은 작업을 시도해 적용하지 않았습니다.",
);
pub(crate) const INVALID_PROPOSAL: Message = Message::new(
    "The extension proposed an invalid edit. Nothing was applied.",
    "확장이 잘못된 편집안을 제출해 적용하지 않았습니다.",
);
pub(crate) const EXCEPTION: Message = Message::new(
    "The extension failed while running. Nothing was applied. Run again or disable it.",
    "확장 실행 중 오류가 발생해 적용하지 않았습니다. 다시 실행하거나 비활성화하세요.",
);
pub(crate) const RESOURCE_LIMIT: Message = Message::new(
    "The extension used too much memory or time. Nothing was applied.",
    "확장이 메모리나 시간 제한을 넘어 적용하지 않았습니다.",
);

pub(crate) fn denied(locale: Locale, capability: Message, origin: Message) -> String {
    sentence!(
        locale,
        "{} is denied by {}. Change it under Permissions in Extensions.",
        "{} 권한이 {}에서 거부되었습니다. 확장의 권한에서 변경하세요.",
        capability.in_locale(locale),
        origin.in_locale(locale)
    )
}
