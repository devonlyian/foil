use super::{Locale, catalog, sentence};

catalog! { "editor":
    pub(crate) const SELECT_TRACK = "Select a track to edit", "편집할 트랙을 선택하세요";
    pub(crate) const EDITOR_TOOLS = "Editor tools", "편집기 도구";
    pub(crate) const AUDIO_ACTIONS = "Actions", "작업";
    pub(crate) const SELECT_ONE_WAV = "Select one WAV clip to edit.", "편집할 WAV 클립을 하나 선택하세요.";
    pub(crate) const LOCATE_WAV_FIRST = "Locate this WAV file first.", "먼저 이 WAV 파일을 찾으세요.";
    pub(crate) const CURSOR_INSIDE_WAV = "Move the cursor inside the clip.", "커서를 클립 안으로 옮기세요.";
    pub(crate) const FINISH_AUDIO_EDIT = "Finish the current edit first.", "현재 편집을 먼저 마치세요.";
    pub(crate) const CLOSE_EDITOR = "Close editor", "편집기 닫기";
    pub(crate) const EDITOR_RULER = "Editor ruler", "편집기 눈금자";
    pub(crate) const EDITOR_LANE = "Editor lane", "편집기 레인";
    pub(crate) const WAVEFORM_LEVEL = "Waveform level (dBFS)", "파형 레벨 (dBFS)";
    pub(crate) const WAVEFORM = "Waveform", "파형";
    pub(crate) const AUDIO_SCROLL = "Audio editor scroll", "오디오 편집기 스크롤";
    pub(crate) const AUDIO_ZOOM = "Audio editor zoom", "오디오 편집기 확대/축소";
    pub(crate) const FIT_AUDIO = "Fit clip", "클립 전체 보기";
    pub(crate) const PIANO_ROLL = "Piano roll", "피아노 롤";
    pub(crate) const CLIP_GAIN = "Clip gain", "클립 게인";
    pub(crate) const VELOCITY_SCALE = "Velocity scale", "벨로시티 배율";
    pub(crate) const INSTRUMENT = "Instrument", "악기";
    pub(crate) const NOTE_CONTROLLERS = "Note controllers", "노트 컨트롤러";
    pub(crate) const CONTROLLER_LANES = "Controller lanes", "컨트롤러 레인";
    pub(crate) const MODULATION = "Modulation", "모듈레이션";
    pub(crate) const DEFAULT_VELOCITY = "Default velocity", "기본 벨로시티";
    pub(crate) const DEFAULT_VELOCITY_HELP =
        "Enter a whole number from 1 to 127.",
        "1부터 127까지의 정수를 입력하세요.";
    pub(crate) const DRAW_LENGTH = "Length", "길이";
    pub(crate) const FOLLOW_GRID = "Follow grid", "격자 따르기";
    pub(crate) const PREVENT_OVERLAPS = "Prevent overlaps", "겹침 방지";
    pub(crate) const PREVENT_OVERLAPS_HELP =
        "Edits are rejected if they make notes overlap on the same channel and pitch.",
        "같은 채널과 음높이에서 편집한 음이 겹치면 적용하지 않습니다.";
    pub(crate) const PREVIEW_NOTES = "Preview notes", "음표 미리 듣기";
    pub(crate) const PREVIEW_NOTES_HELP =
        "Hear notes as you select, draw, or change their pitch. The piano roll keys can preview notes without recording.",
        "음표를 선택하거나 그리거나 음높이를 바꿀 때 소리를 듣습니다. 피아노 롤 건반은 녹음 없이 미리 들을 수 있습니다.";
    pub(crate) const NOTE_PREVIEW_FAILED = "Could not preview note", "음표를 미리 들을 수 없습니다";
    pub(crate) const NOTE_OVERLAP =
        "Notes overlap. Change the position or length.",
        "음이 겹칩니다. 위치나 길이를 바꾸세요.";
    pub(crate) const SELECT_EDITOR_TRACK = "Editor track", "편집기 트랙";
    pub(crate) const VELOCITY = "Velocity", "벨로시티";
    pub(crate) const VOLUME = "Volume", "볼륨";
    pub(crate) const LOWER_GAIN = "Decrease clip gain", "클립 게인 낮추기";
    pub(crate) const RAISE_GAIN = "Increase clip gain", "클립 게인 높이기";
    pub(crate) const LOWER_VELOCITY = "Decrease velocity scale", "벨로시티 배율 낮추기";
    pub(crate) const RAISE_VELOCITY = "Increase velocity scale", "벨로시티 배율 높이기";
    pub(crate) const ADD_INSTRUMENT = "Add instrument track", "악기 트랙 추가";
    pub(crate) const NEW_MIDI_CLIP = "New MIDI clip…", "새 MIDI 클립…";
    pub(crate) const MIDI_CLIP = "MIDI clip", "MIDI 클립";
    pub(crate) const CREATE_CLIP = "Create MIDI clip", "MIDI 클립 만들기";
    pub(crate) const DROP_INSTRUMENT =
        "Drop on the empty row to add a track",
        "빈 행에 놓아 악기 트랙을 추가하세요";
    pub(crate) const DROP_NEW_TRACK = "New instrument track", "새 악기 트랙";
    pub(crate) const EMPTY_PIANO =
        "Double-click the grid or press Enter to add a note.",
        "그리드를 더블클릭하거나 Enter를 눌러 음을 추가하세요.";
    pub(crate) const PIANO_GRID = "Piano roll grid", "피아노 롤 그리드";
    pub(crate) const MIDI_START = "Start (song pulses)", "시작 (곡 펄스)";
    pub(crate) const MIDI_LENGTH = "Length (pulses)", "길이 (펄스)";
    pub(crate) const MIDI_BARS = "Length (bars)", "길이 (마디)";
    pub(crate) const MIDI_PITCH = "Pitch (0–127)", "음높이 (0–127)";
    pub(crate) const MIDI_CC_NUMBER = "CC number (0–127)", "CC 번호 (0–127)";
    pub(crate) const MIDI_CC_VALUE = "CC value (0–127)", "CC 값 (0–127)";
    pub(crate) const ADD_CC = "Add CC…", "CC 추가…";
    pub(crate) const QUANTIZE = "Quantize", "퀀타이즈";
    pub(crate) const QUANTIZE_STRENGTH = "Quantize strength (0–100%)", "퀀타이즈 강도 (0–100%)";
    pub(crate) const EDIT_EVENT = "Edit MIDI event", "MIDI 이벤트 편집";
    pub(crate) const EDIT_EVENT_MENU = "Edit event…", "이벤트 편집…";
    pub(crate) const PREVIOUS_MIDI_EVENT = "Previous MIDI event", "이전 MIDI 이벤트";
    pub(crate) const NEXT_MIDI_EVENT = "Next MIDI event", "다음 MIDI 이벤트";
    pub(crate) const MIDI_EVENTS = "MIDI events", "MIDI 이벤트";
    pub(crate) const INVALID_MIDI_FIELDS =
        "Enter whole numbers in range. Events must fit inside the clip.",
        "범위 안의 정수를 입력하세요. 이벤트는 클립 안에 있어야 합니다.";
    pub(crate) const CLIP_POSITION_HELP =
        "960 pulses per quarter note · bar length follows the time signature",
        "4분음표당 960펄스 · 마디 길이는 박자를 따름";
    const PIANO_NOTE =
        "{pitch} · pulse {start} · length {length} · velocity {velocity}",
        "{pitch} · 시작 {start}펄스 · 길이 {length}펄스 · 벨로시티 {velocity}";
    const PIANO_CC =
        "CC {controller} · pulse {pulse} · value {value}",
        "CC {controller} · 위치 {pulse}펄스 · 값 {value}";
}

pub(crate) fn piano_note(
    locale: Locale,
    pitch: &str,
    start: u64,
    length: u64,
    velocity: u8,
) -> String {
    sentence!(locale, PIANO_NOTE, pitch, start, length, velocity)
}

pub(crate) fn piano_cc(locale: Locale, controller: u8, pulse: u64, value: u8) -> String {
    sentence!(locale, PIANO_CC, controller, pulse, value)
}

pub(crate) fn material_name(clip: &str, kind: &str) -> String {
    format!("{clip} · {kind}")
}

pub(crate) fn clip_gain(db: f32) -> String {
    if db < 0. {
        format!("−{:.1} dB", db.abs())
    } else {
        format!("{db:.1} dB")
    }
}

pub(crate) fn velocity_scale(percent: f32) -> String {
    format!("{percent:.0}%")
}
