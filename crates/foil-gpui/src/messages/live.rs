//! Labels of the Live screen's title bar, toolbar, columns and footer.

use super::{Message, catalog};

catalog! { "live":
    pub(crate) const PLAY = "Play", "시작";
    pub(crate) const PAUSE = "Pause", "일시정지";
    pub(crate) const STOP = "Stop", "정지";
    pub(crate) const PREVIOUS = "Previous", "이전";
    pub(crate) const NEXT = "Next", "다음";
    pub(crate) const LOOP = "Loop", "루프";
    pub(crate) const CLICK = "Click", "클릭";
    pub(crate) const TALK = "Talk", "토크";
    pub(crate) const TALK_PRESET = "Talk preset…", "토크 프리셋…";
    pub(crate) const FX = "FX", "FX";

    pub(crate) const SET = "Set", "세트";
    pub(crate) const NEW = "New Live Set…", "새 라이브 세트…";
    pub(crate) const OPEN = "Open Live Set…", "라이브 세트 열기…";
    pub(crate) const SAVE = "Save", "저장";
    pub(crate) const SAVE_AS = "Save as…", "다른 이름으로 저장…";
    pub(crate) const CLOSE = "Close set", "세트 닫기";
    pub(crate) const ADD_BACKING = "Add backing…", "반주 추가…";
    pub(crate) const CANCEL = "Cancel", "취소";
    pub(crate) const DEVICES = "Devices…", "장치 설정…";
    pub(crate) const GAPS = "Gaps", "끊김";

    pub(crate) const SONGS = "Songs", "곡 목록";
    pub(crate) const BACKING = "Backing", "반주";
    pub(crate) const VOCAL = "Vocal", "보컬";
    pub(crate) const SCENES = "Scenes", "씬";

    pub(crate) const NO_DOCUMENT =
        "Create or open a Live Set to start.",
        "라이브 세트를 새로 만들거나 열어 시작하세요.";
    pub(crate) const NO_SONG = "No song selected", "선택한 곡 없음";
    pub(crate) const PREPARING = "Preparing {name}", "{name} 준비 중";
    pub(crate) const VOCAL_IN_USE = "Vocal preset in use: {name}", "사용 중인 보컬 프리셋: {name}";
    pub(crate) const READY = "Ready · Press Play", "준비됨 · 시작을 누르세요";
    pub(crate) const WAIT_TO_EDIT = "Change not applied. Wait for preparation to finish.", "변경을 적용하지 않았습니다. 준비가 끝난 뒤 다시 시도하세요.";
    pub(crate) const STOPPING = "Stopping…", "정지 중…";
    pub(crate) const RETRY_BACKING = "Backing unavailable · Press Play to retry preparation", "반주 사용 불가 · 시작을 눌러 다시 준비하세요";
    pub(crate) const ENDED =
        "Ended · Press Play to replay",
        "곡 끝 · 시작을 누르면 다시 재생합니다";

    pub(crate) const METER_MIC = "Mic", "마이크";
    pub(crate) const METER_BACKING = "Backing", "반주";
    pub(crate) const METER_OUT = "Output", "출력";
    pub(crate) const LIMITER = "Limiter −{db} dB", "리미터 −{db} dB";
}

pub(crate) const PANIC: Message = Message::new("Panic", "긴급 음소거");
pub(crate) const MONITOR_ONLY: Message = Message::new("Monitor only", "모니터 전용");
pub(crate) const TALK_HELD: Message = Message::new(
    "Talk stays on: vocal preset unavailable. Turn off the mic to mute.",
    "보컬 프리셋으로 복귀할 수 없어 토크 유지 중 · 음소거하려면 마이크를 끄세요.",
);
