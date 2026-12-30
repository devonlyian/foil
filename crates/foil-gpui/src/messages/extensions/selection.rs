// Why a command can't run is the app's to say, so packs can't replace it.
use crate::messages::Message;

pub(crate) const COMMANDS: Message = Message::new("Extension commands", "확장 명령");
pub(crate) const SELECT_NOTES: Message =
    Message::new("Select MIDI notes", "MIDI 노트를 선택하세요");
pub(crate) const TOO_MANY: Message = Message::new(
    "Select 256 notes or fewer.",
    "노트를 256개 이하로 선택하세요.",
);
pub(crate) const ONE_CLIP: Message = Message::new(
    "Select notes in a single MIDI clip.",
    "MIDI 클립 하나에서 노트를 선택하세요.",
);
pub(crate) const FINISH_EDIT: Message = Message::new(
    "Finish the current note edit first.",
    "진행 중인 노트 편집을 먼저 마치세요.",
);
pub(crate) const UNAVAILABLE: Message = Message::new(
    "These notes can't be edited here.",
    "여기서는 이 노트를 편집할 수 없습니다.",
);
