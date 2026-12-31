use crate::messages::Message;
pub(crate) const REVIEW: Message = Message::new("Extension review", "확장 제안 검토");
pub(crate) const REVOKED: Message = Message::new(
    "Permission revoked. Nothing was applied.",
    "권한이 철회되어 적용하지 않았습니다.",
);
pub(crate) const STALE: Message = Message::new(
    "Song changed. Run again.",
    "곡이 바뀌었습니다. 다시 실행하세요.",
);
pub(crate) const RUNNING: Message = Message::new("Running", "실행 중");
pub(crate) const STOP: Message = Message::new("Stop", "중지");
pub(crate) const CANCELLED: Message = Message::new(
    "Extension stopped. Nothing was applied.",
    "확장을 중지했습니다. 변경한 내용이 없습니다.",
);
pub(crate) const RETRY: Message = Message::new("Run again", "다시 실행");
