use crate::messages::Message;
pub(crate) const SAFE: Message = Message::new("Safe mode", "안전 모드");
pub(crate) const UNAVAILABLE: Message = Message::new(
    "Extension tools are unavailable. Check your settings and data folders, then restart Foil.",
    "확장 도구를 사용할 수 없습니다. 설정과 데이터 폴더를 확인한 뒤 Foil을 다시 시작하세요.",
);
pub(crate) const BUSY: Message = Message::new(
    "Another Foil window owns the extension store. Tools are read-only and cannot run here.",
    "다른 Foil 창에서 확장 저장소를 사용 중입니다. 이 창에서는 도구를 읽기만 할 수 있고 실행할 수 없습니다.",
);
pub(crate) const POLICY: Message = Message::new(
    "Cannot read extension rules. Fix the file and reload rules.",
    "확장 규칙을 읽을 수 없습니다. 파일을 수정하고 규칙을 다시 읽으세요.",
);
pub(crate) const COLLISION: Message = Message::new(
    "This ID is already used by a resource pack. Remove one copy to use the other.",
    "리소스 팩과 ID가 같습니다. 한쪽을 제거한 뒤 다시 시도하세요.",
);
