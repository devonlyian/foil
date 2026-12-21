use super::Message;

pub(crate) const SELECT_TRACK: Message =
    Message::new("Select a track to edit", "편집할 트랙을 선택하세요");
pub(crate) const EDITOR_TOOLS: Message = Message::new("Editor tools", "편집기 도구");
pub(crate) const AUDIO_ACTIONS: Message = Message::new("Actions", "작업");
pub(crate) const SELECT_ONE_WAV: Message = Message::new(
    "Select one WAV clip to edit.",
    "편집할 WAV 클립을 하나 선택하세요.",
);
pub(crate) const LOCATE_WAV_FIRST: Message = Message::new(
    "Locate this WAV file first.",
    "먼저 이 WAV 파일을 찾으세요.",
);
pub(crate) const CURSOR_INSIDE_WAV: Message = Message::new(
    "Move the cursor inside the clip.",
    "커서를 클립 안으로 옮기세요.",
);
pub(crate) const FINISH_AUDIO_EDIT: Message = Message::new(
    "Finish the current edit first.",
    "현재 편집을 먼저 마치세요.",
);
pub(crate) const CLOSE_EDITOR: Message = Message::new("Close editor", "편집기 닫기");
pub(crate) const EDITOR_RULER: Message = Message::new("Editor ruler", "편집기 눈금자");
pub(crate) const EDITOR_LANE: Message = Message::new("Editor lane", "편집기 레인");
pub(crate) const WAVEFORM_LEVEL: Message =
    Message::new("Waveform level (dBFS)", "파형 레벨 (dBFS)");
pub(crate) const WAVEFORM: Message = Message::new("Waveform", "파형");
pub(crate) const AUDIO_SCROLL: Message =
    Message::new("Audio editor scroll", "오디오 편집기 스크롤");
pub(crate) const AUDIO_ZOOM: Message = Message::new("Audio editor zoom", "오디오 편집기 확대/축소");
pub(crate) const FIT_AUDIO: Message = Message::new("Fit clip", "클립 전체 보기");
pub(crate) const PIANO_ROLL: Message = Message::new("Piano roll", "피아노 롤");
pub(crate) const CLIP_GAIN: Message = Message::new("Clip gain", "클립 게인");
pub(crate) const VELOCITY_SCALE: Message = Message::new("Velocity scale", "벨로시티 배율");
pub(crate) const INSTRUMENT: Message = Message::new("Instrument", "악기");
pub(crate) const NOTE_CONTROLLERS: Message = Message::new("Note controllers", "노트 컨트롤러");
pub(crate) const CONTROLLER_LANES: Message = Message::new("Controller lanes", "컨트롤러 레인");
pub(crate) const MODULATION: Message = Message::new("Modulation", "모듈레이션");
pub(crate) const DEFAULT_VELOCITY: Message = Message::new("Default velocity", "기본 벨로시티");
pub(crate) const DEFAULT_VELOCITY_HELP: Message = Message::new(
    "Enter a whole number from 1 to 127.",
    "1부터 127까지의 정수를 입력하세요.",
);
pub(crate) const DRAW_LENGTH: Message = Message::new("Length", "길이");
pub(crate) const FOLLOW_GRID: Message = Message::new("Follow grid", "격자 따르기");
pub(crate) const PREVENT_OVERLAPS: Message = Message::new("Prevent overlaps", "겹침 방지");
pub(crate) const PREVENT_OVERLAPS_HELP: Message = Message::new(
    "Edits are rejected if they make notes overlap on the same channel and pitch.",
    "같은 채널과 음높이에서 편집한 음이 겹치면 적용하지 않습니다.",
);
pub(crate) const PREVIEW_NOTES: Message = Message::new("Preview notes", "음표 미리 듣기");
pub(crate) const PREVIEW_NOTES_HELP: Message = Message::new(
    "Hear notes as you select, draw, or change their pitch. The piano roll keys can preview notes without recording.",
    "음표를 선택하거나 그리거나 음높이를 바꿀 때 소리를 듣습니다. 피아노 롤 건반은 녹음 없이 미리 들을 수 있습니다.",
);
pub(crate) const NOTE_PREVIEW_FAILED: Message =
    Message::new("Could not preview note", "음표를 미리 들을 수 없습니다");
pub(crate) const NOTE_OVERLAP: Message = Message::new(
    "Notes overlap. Change the position or length.",
    "음이 겹칩니다. 위치나 길이를 바꾸세요.",
);
pub(crate) const SELECT_EDITOR_TRACK: Message = Message::new("Editor track", "편집기 트랙");
pub(crate) const VELOCITY: Message = Message::new("Velocity", "벨로시티");
pub(crate) const VOLUME: Message = Message::new("Volume", "볼륨");
pub(crate) const LOWER_GAIN: Message = Message::new("Decrease clip gain", "클립 게인 낮추기");
pub(crate) const RAISE_GAIN: Message = Message::new("Increase clip gain", "클립 게인 높이기");
pub(crate) const LOWER_VELOCITY: Message =
    Message::new("Decrease velocity scale", "벨로시티 배율 낮추기");
pub(crate) const RAISE_VELOCITY: Message =
    Message::new("Increase velocity scale", "벨로시티 배율 높이기");

pub(crate) const ADD_INSTRUMENT: Message = Message::new("Add instrument track", "악기 트랙 추가");
pub(crate) const NEW_MIDI_CLIP: Message = Message::new("New MIDI clip…", "새 MIDI 클립…");
pub(crate) const MIDI_CLIP: Message = Message::new("MIDI clip", "MIDI 클립");
pub(crate) const CREATE_CLIP: Message = Message::new("Create MIDI clip", "MIDI 클립 만들기");
pub(crate) const DROP_INSTRUMENT: Message = Message::new(
    "Drop on the empty row to add a track",
    "빈 행에 놓아 악기 트랙을 추가하세요",
);
pub(crate) const DROP_NEW_TRACK: Message = Message::new("New instrument track", "새 악기 트랙");
pub(crate) const EMPTY_PIANO: Message = Message::new(
    "Double-click the grid or press Enter to add a note.",
    "그리드를 더블클릭하거나 Enter를 눌러 음을 추가하세요.",
);
pub(crate) const PIANO_GRID: Message = Message::new("Piano roll grid", "피아노 롤 그리드");
pub(crate) const MIDI_START: Message = Message::new("Start (song pulses)", "시작 (곡 펄스)");
pub(crate) const MIDI_LENGTH: Message = Message::new("Length (pulses)", "길이 (펄스)");
pub(crate) const MIDI_BARS: Message = Message::new("Length (bars)", "길이 (마디)");
pub(crate) const MIDI_PITCH: Message = Message::new("Pitch (0–127)", "음높이 (0–127)");
pub(crate) const MIDI_CC_NUMBER: Message = Message::new("CC number (0–127)", "CC 번호 (0–127)");
pub(crate) const MIDI_CC_VALUE: Message = Message::new("CC value (0–127)", "CC 값 (0–127)");
pub(crate) const ADD_CC: Message = Message::new("Add CC…", "CC 추가…");
pub(crate) const QUANTIZE: Message = Message::new("Quantize", "퀀타이즈");
pub(crate) const QUANTIZE_STRENGTH: Message =
    Message::new("Quantize strength (0–100%)", "퀀타이즈 강도 (0–100%)");
pub(crate) const EDIT_EVENT: Message = Message::new("Edit MIDI event", "MIDI 이벤트 편집");
pub(crate) const EDIT_EVENT_MENU: Message = Message::new("Edit event…", "이벤트 편집…");
pub(crate) const PREVIOUS_MIDI_EVENT: Message =
    Message::new("Previous MIDI event", "이전 MIDI 이벤트");
pub(crate) const NEXT_MIDI_EVENT: Message = Message::new("Next MIDI event", "다음 MIDI 이벤트");
pub(crate) const MIDI_EVENTS: Message = Message::new("MIDI events", "MIDI 이벤트");
pub(crate) const INVALID_MIDI_FIELDS: Message = Message::new(
    "Enter whole numbers in range. Events must fit inside the clip.",
    "범위 안의 정수를 입력하세요. 이벤트는 클립 안에 있어야 합니다.",
);
pub(crate) const CLIP_POSITION_HELP: Message = Message::new(
    "960 pulses per beat · 4 beats per bar",
    "한 박에 960펄스 · 한 마디에 4박",
);

pub(crate) fn piano_note(
    locale: super::Locale,
    pitch: &str,
    start: u64,
    length: u64,
    velocity: u8,
) -> String {
    super::sentence!(
        locale,
        "{pitch} · pulse {start} · length {length} · velocity {velocity}",
        "{pitch} · 시작 {start}펄스 · 길이 {length}펄스 · 벨로시티 {velocity}",
    )
}

pub(crate) fn piano_cc(locale: super::Locale, controller: u8, pulse: u64, value: u8) -> String {
    super::sentence!(
        locale,
        "CC {controller} · pulse {pulse} · value {value}",
        "CC {controller} · 위치 {pulse}펄스 · 값 {value}",
    )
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
