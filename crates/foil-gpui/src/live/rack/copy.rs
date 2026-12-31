//! Copy of the Live rack, Talk preset and scene panels.

use crate::messages::Message;

macro_rules! copy {
    ($($name:ident = $en:literal, $ko:literal;)+) => {
        $(pub(super) const $name: Message = Message::new($en, $ko);)+
    };
}

copy! {
    PITCH = "Pitch correction", "피치 보정";
    CHOOSE_PITCH = "Choose processor…", "보정기 선택…";
    PITCH_NONE = "None", "없음";
    PITCH_BUILT_IN = "Foil built-in", "Foil 내장";
    PITCH_EXTERNAL = "External", "외부";
    PITCH_ENABLE = "Enable", "켜기";
    PITCH_BYPASS = "Bypass", "우회";
    PITCH_WAIT = "Waiting for pitch", "음정 대기";
    PITCH_UNKNOWN = "Key unknown · Choose a key or use chromatic correction.", "키 미확정 · 직접 지정하거나 반음계를 선택하세요.";
    PITCH_ERROR = "Pitch correction unavailable. Check the slot and its connections.", "보정 불가 · 슬롯과 연결 상태를 확인하세요.";
    PITCH_TALK = "Talk · Return scene", "토크 중 · 복귀할 씬";
    PITCH_FX = "FX off", "FX 꺼짐";
    PITCH_ORIGINAL = "Set the key in the plug-in", "원본 창에서 키 설정";
    PITCH_MAPPED = "Mapped controls override plug-in settings.", "연결된 설정이 원본보다 우선합니다.";
    PITCH_LINKS = "Connections", "연결 항목";
    PITCH_WINDOW = "Plug-in window…", "원본 창…";
    PITCH_MAIN = "Main", "기본";
    PITCH_NOTES = "Scale", "음계";
    PITCH_TONE = "Tone", "음색";
    PITCH_VIBRATO = "Vibrato", "비브라토";
    PITCH_ESTIMATED = "Estimated", "추정";
    PITCH_INPUT = "Input", "입력";
    PITCH_TARGET = "Target", "목표";
    PITCH_AMOUNT_APPLIED = "Correction", "보정";
    PITCH_CHANGE = "Stop playback and turn off the mic to change the processor.", "보정기를 바꾸려면 재생을 정지하고 마이크를 끄세요.";
    PITCH_RELEASE = "Disconnect and bypass in every scene", "모든 씬에서 연결 해제 및 우회";
    PITCH_BUDGET = "Latency will be checked when you select this song.", "선곡할 때 처리 지연을 검사합니다.";
    SAVE_PITCH_FIRST = "Save or discard the pitch changes first.", "피치 변경을 먼저 씬에 저장하거나 버리세요.";
    PITCH_INVALID = "Keep at least one target in every scale.", "각 음계에 목표음을 하나 이상 남겨 두세요.";
    PITCH_INCOMPATIBLE = "Check the scale values and all twelve note connections.", "음계 대응값과 12개 음 연결을 확인하세요.";
    PITCH_REMOVE_NOTICE = "This slot corrects pitch. Removing it turns pitch correction off and disconnects its controls.",
        "이 슬롯은 보정기입니다. 제거하면 피치 보정이 꺼지고 연결이 해제됩니다.";
    PITCH_REPLACE_NOTICE = "This slot corrects pitch. Another plug-in or version turns pitch correction off and disconnects its controls.",
        "이 슬롯은 보정기입니다. 다른 플러그인이나 버전으로 바꾸면 피치 보정이 꺼지고 연결이 해제됩니다.";
    PRESET = "Vocal preset", "보컬 프리셋";
    TALK_PRESET = "Talk preset", "토크 프리셋";
    TALK_PRESET_OPEN = "Talk preset…", "토크 프리셋…";
    TALK_NOTE =
        "Talk replaces the song’s rack, mic level and mic mute. It never turns the mic on, lifts the safety mute or clears Panic.",
        "Talk는 곡의 랙·마이크 레벨·마이크 음소거를 대신합니다. 마이크를 켜거나 안전 음소거·Panic을 풀지 않습니다.";
    SETTINGS_NOTE = "Not loaded. Changes apply the next time you select this song.",
        "불러오지 않은 곡입니다. 변경 내용은 이 곡을 선택할 때 적용됩니다.";
    NO_SONG = "Select a song to see its vocal preset.", "곡을 선택하면 보컬 프리셋이 표시됩니다.";
    DONE = "Done", "완료";
    STOP_TO_EDIT = "Stop the backing track to change the rack.", "랙을 바꾸려면 반주를 정지하세요.";
    STOP_TO_EDIT_PLUGIN = "Stop the backing track and turn the mic off to open a plug-in window.",
        "플러그인 창을 열려면 반주를 정지하고 마이크를 끄세요.";
    INSERTS = "Inserts", "인서트";
    NO_INSERTS = "No inserts.", "인서트가 없습니다.";
    ADD_BUILT_IN = "Add effect", "이펙트 추가";
    ADD_PLUGIN = "Add plug-in…", "플러그인 추가…";
    SPATIAL = "Send effects", "센드 이펙트";
    REVERB = "Reverb", "리버브";
    DELAY = "Delay", "딜레이";
    BYPASS = "Bypass", "바이패스";
    EDIT = "Edit…", "편집…";
    MORE = "More", "더 보기";
    MOVE_UP = "Move up", "위로";
    MOVE_DOWN = "Move down", "아래로";
    REMOVE = "Remove…", "제거…";
    REMOVE_CONFIRM = "Remove", "제거";
    REMOVE_QUESTION = "Remove this insert from the preset?", "프리셋에서 이 인서트를 제거할까요?";
    WITHOUT = "Load without this slot", "이 슬롯 없이 준비";
    INCLUDE = "Include again", "다시 포함";
    EXCLUDED = "Left out until you close this set", "이 세트를 닫을 때까지 제외됨";
    NEEDS_APPROVAL = "Not loaded yet", "아직 로드하지 않음";
    MISSING = "Not installed", "설치되지 않음";
    VERSION = "Another version is installed", "다른 버전이 설치되어 있음";
    UNSUPPORTED = "This system can’t load it", "이 시스템에서 로드할 수 없음";
    RETRY = "Retry", "다시 시도";
    APPROVAL_TITLE = "This preset loads plug-ins from this computer.",
        "이 프리셋은 이 컴퓨터의 플러그인을 로드합니다.";
    APPROVAL_CHECK = "Search installed plug-ins…", "설치된 플러그인 검색…";
    APPROVAL_LOAD = "Load these plug-ins", "이 플러그인 로드";
    APPROVAL_BLOCKED = "Replace or leave out the slots that can’t load.",
        "로드할 수 없는 슬롯은 교체하거나 제외하세요.";
    SEARCH_AGAIN = "Search again", "다시 검색";
    RETRY_FAILED = "Retry failed files", "실패한 파일 다시 검색";
    SEARCHING = "Searching for plug-ins…", "플러그인 검색 중…";
    CANCEL = "Cancel", "취소";
    SEARCH_FILTER = "Filter plug-ins", "플러그인 필터";
    NONE_FOUND = "No effect plug-ins found.", "이펙트 플러그인이 없습니다.";
    PROBLEMS = "Files that couldn’t be read", "읽지 못한 파일";
    AU_FAILED = "Audio Units couldn’t be listed", "Audio Unit 목록을 가져오지 못함";
    MONO_ONLY = "Mono only", "모노 전용";
    CLOSE = "Close", "닫기";
    REPLACE = "Replace…", "교체…";
    LIMIT = "The rack holds 8 inserts, 5 of them plug-ins.", "랙에는 인서트 8개까지, 그중 플러그인은 5개까지 넣을 수 있습니다.";
    APPLY = "Apply", "적용";
    DISCARD = "Discard", "버리기";
    MIC_GAIN = "Mic", "마이크";
    BACKING_GAIN = "Backing", "반주";
    REVERB_SEND = "Reverb send", "리버브 센드";
    DELAY_SEND = "Delay send", "딜레이 센드";
    MUTE = "Mute", "음소거";
    SEND_ON = "Send on", "센드 켜짐";
    SEND_OFF = "Send off", "센드 꺼짐";
    SCENES = "Scenes", "씬";
    UNSAVED = "Scene changed, not saved", "씬 변경됨 · 저장 안 됨";
    SAVE_SCENE = "Save scene", "씬 저장";
    NEW_SCENE = "Save as new…", "새 씬으로 저장…";
    RENAME = "Rename…", "이름 변경…";
    START_SCENE = "Make start scene", "시작 씬으로 지정";
    IS_START = "Start", "시작";
    DELETE_SCENE = "Delete scene…", "씬 삭제…";
    DELETE_QUESTION = "Delete this scene?", "이 씬을 삭제할까요?";
    DELETE = "Delete", "삭제";
    SAVE = "Save", "저장";
    SCENE_NAME = "Scene name", "씬 이름";
    PARAMETERS = "Settings", "설정";
    ADD_BAND = "Add band", "밴드 추가";
    DELETE_BAND = "Delete band", "밴드 삭제";
    BAND_ON = "Band on", "밴드 켜짐";
    OPENING = "Opening the plug-in window…", "플러그인 창을 여는 중…";
    EDITING = "The plug-in window is open. Play and mic stay off.",
        "플러그인 창이 열려 있습니다. 재생과 마이크는 꺼진 상태로 유지됩니다.";
    FINISH = "Close window", "창 닫기";
    STAGED = "Plug-in settings changed.", "플러그인 설정이 변경되었습니다.";
    APPLY_FIRST = "Apply or discard the waiting plug-in settings first.",
        "대기 중인 플러그인 설정을 먼저 적용하거나 버리세요.";
    SLOT_CHANGED = "The slot changed since its window was opened. These settings can only be discarded.",
        "창을 연 뒤 슬롯이 바뀌었습니다. 이 설정은 버릴 수만 있습니다.";
    LATENCY = "Latency", "지연 시간";
}
