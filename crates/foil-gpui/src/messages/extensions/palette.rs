use crate::messages::Message;

pub(crate) const OPEN: Message = Message::new("Extension commands…", "확장 명령…");
pub(crate) const TITLE: Message = Message::new("Extension commands", "확장 명령");
pub(crate) const SEARCH: Message = Message::new("Search extension commands", "확장 명령 검색");
pub(crate) const NONE: Message = Message::new("No commands", "사용 가능한 명령 없음");
pub(crate) const NO_MATCH: Message = Message::new("No matches", "검색 결과 없음");
pub(crate) const CLOSE: Message = Message::new("Close", "닫기");
