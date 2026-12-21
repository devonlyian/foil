use std::path::Path;

use super::{Locale, Message, display_path, sentence};

pub(crate) const INSTRUMENTS: Message = Message::new("Instruments", "악기");
pub(crate) const EFFECTS: Message = Message::new("Effects", "이펙트");
pub(crate) const FILES: Message = Message::new("Files", "파일");
pub(crate) const POOL: Message = Message::new("Pool", "풀(Pool)");
pub(crate) const HOME: Message = Message::new("Home", "홈");
pub(crate) const SEARCH_IN: Message = Message::new("Search in", "검색 위치");
pub(crate) const INSTRUMENTS_CARD: Message =
    Message::new("Browse playable instruments", "사용 가능한 악기 표시");
pub(crate) const EFFECTS_CARD: Message =
    Message::new("Browse installed effects", "설치된 이펙트 표시");
pub(crate) const FILES_CARD: Message = Message::new("Browse files and folders", "파일과 폴더 탐색");
pub(crate) const POOL_CARD: Message = Message::new(
    "View files used in this session",
    "이 세션에서 사용되는 파일 표시",
);
pub(crate) const SORT: Message = Message::new("Sort:", "정렬:");
pub(crate) const ALL: Message = Message::new("All", "전체");
pub(crate) const VENDOR: Message = Message::new("Vendor", "제조사");
pub(crate) const TYPE: Message = Message::new("Type", "타입");
pub(crate) const TRACK: Message = Message::new("Track", "트랙");
pub(crate) const LOCATION: Message = Message::new("Location", "위치");
pub(crate) const TAKE: Message = Message::new("Take", "테이크");
pub(crate) const RECORDING_SORT: Message = Message::new("Recording", "레코딩");
pub(crate) const BUILT_IN: Message = Message::new("Built-in", "내장");
pub(crate) const AUDIO_UNIT: Message = Message::new("Audio Unit", "Audio Unit");
pub(crate) const RESCAN_INSTRUMENTS: Message = Message::new("Rescan", "다시 검색");
pub(crate) const SCANNING_INSTRUMENTS: Message =
    Message::new("Scanning instruments…", "악기 검색 중…");
pub(crate) const NO_AU_INSTRUMENTS: Message = Message::new(
    "No Audio Unit instruments found.",
    "설치된 Audio Unit 악기가 없습니다.",
);
pub(crate) const AU_SCAN_FAILED: Message =
    Message::new("Couldn’t scan instruments.", "악기를 검색하지 못했습니다.");
pub(crate) const AU_INSTRUMENTS_UNAVAILABLE: Message = Message::new(
    "Audio Unit instruments require macOS.",
    "Audio Unit 악기는 macOS에서 사용할 수 있습니다.",
);
pub(crate) const CANCEL_INSTRUMENT: Message = Message::new("Cancel", "취소");
pub(crate) const REPLACE_INSTRUMENT: Message = Message::new("Replace", "교체");
pub(crate) const APPLY_PRESET: Message = Message::new("Apply preset", "프리셋 적용");
pub(crate) const FACTORY_PRESETS: Message = Message::new("Factory presets", "기본 프리셋");
pub(crate) const NO_FACTORY_PRESETS: Message =
    Message::new("No factory presets", "제공된 기본 프리셋 없음");
pub(crate) const PICK_REPLACEMENT: Message = Message::new(
    "Choose an instrument to replace this slot.",
    "이 슬롯에 넣을 악기를 선택하세요.",
);
pub(crate) const PREPARING_INSTRUMENT: Message =
    Message::new("Preparing instrument…", "악기 준비 중…");
pub(crate) const READING_PRESETS: Message =
    Message::new("Reading factory presets…", "기본 프리셋 읽는 중…");
pub(crate) const PREPARING_PRESET: Message = Message::new("Preparing preset…", "프리셋 준비 중…");
pub(crate) const INSTRUMENT_PREPARATION_FAILED: Message = Message::new(
    "Couldn’t prepare instrument.",
    "악기를 준비하지 못했습니다.",
);
pub(crate) const PRESETS_FAILED: Message = Message::new(
    "Couldn’t read factory presets.",
    "기본 프리셋을 읽지 못했습니다.",
);
pub(crate) const PRESET_FAILED: Message =
    Message::new("Couldn’t prepare preset.", "프리셋을 준비하지 못했습니다.");
pub(crate) const AWAITING_AUTHORIZATION: Message =
    Message::new("Awaiting authorization", "인증 대기 중");
pub(crate) const AUTHORIZE_INSTRUMENT: Message = Message::new(
    "Authorize the instrument with its manufacturer, then retry or skip.",
    "제조사에서 악기를 인증한 다음 다시 시도하거나 건너뛰세요.",
);
pub(crate) const QUARANTINED_INSTRUMENT: Message = Message::new(
    "Quarantined after a host crash",
    "호스트 비정상 종료로 격리됨",
);
pub(crate) const INSTRUMENT_TARGET_CHANGED: Message = Message::new(
    "The project changed. Open the instrument slot again.",
    "곡이 변경되었습니다. 악기 슬롯을 다시 여세요.",
);
pub(crate) const STOP_INSTRUMENT_RECORDING: Message = Message::new(
    "Stop recording to change instruments.",
    "악기를 바꾸려면 녹음을 중지하세요.",
);
pub(crate) const CLOSE_INSTRUMENT_COMPARISON: Message = Message::new(
    "Close A/B comparison to change instruments.",
    "악기를 바꾸려면 A/B 비교를 닫으세요.",
);
pub(crate) const RESUME_INSTRUMENT_OUTPUT: Message = Message::new(
    "Resume output to change instruments.",
    "악기를 바꾸려면 출력을 재개하세요.",
);

pub(crate) fn instrument_version(locale: Locale, vendor: &str, version: u32) -> String {
    let major = version >> 16;
    let minor = (version >> 8) & 255;
    let patch = version & 255;
    sentence!(
        locale,
        "{vendor} · Version {major}.{minor}.{patch}",
        "{vendor} · 버전 {major}.{minor}.{patch}"
    )
}

pub(crate) fn replace_instrument_target(locale: Locale, track: &str, instrument: &str) -> String {
    sentence!(
        locale,
        "Replace {instrument} on {track}",
        "{track} 트랙의 {instrument} 교체"
    )
}

pub(crate) fn factory_preset_target(locale: Locale, track: &str, instrument: &str) -> String {
    sentence!(
        locale,
        "Factory presets for {instrument} on {track}",
        "{track} 트랙의 {instrument} 기본 프리셋"
    )
}
pub(crate) const SONG_INSTRUMENTS: Message = Message::new("Song instruments", "곡 악기");
pub(crate) const SONG_EFFECTS: Message = Message::new("Song effects", "곡 이펙트");
pub(crate) const AUDIO_EFFECT: Message = Message::new("Audio effect", "오디오 이펙트");
pub(crate) const MUSIC_EFFECT: Message = Message::new("Music effect", "뮤직 이펙트");
pub(crate) const FOLDER: Message = Message::new("Folder", "폴더");
pub(crate) const DESKTOP: Message = Message::new("Desktop", "데스크톱");
pub(crate) const DOCUMENTS: Message = Message::new("Documents", "도큐먼트");
pub(crate) const MUSIC: Message = Message::new("Music", "뮤직");
pub(crate) const MIDI: Message = Message::new("MIDI file", "MIDI 파일");
pub(crate) const SEARCH_INSTRUMENTS: Message = Message::new("Search instruments", "악기 검색");
pub(crate) const SEARCH_EFFECTS: Message = Message::new("Search effects", "이펙트 검색");
pub(crate) const SEARCH_FILES: Message = Message::new("Search this folder", "현재 폴더 검색");
pub(crate) const SEARCH_POOL: Message =
    Message::new("Search project media", "프로젝트 미디어 검색");
pub(crate) const NO_EFFECTS: Message = Message::new("No effects listed", "표시할 이펙트 없음");
pub(crate) const NO_POOL_MATCH: Message = Message::new(
    "No matching files or tracks. Try another name.",
    "일치하는 파일이나 트랙이 없습니다. 다른 이름으로 검색하세요.",
);
pub(crate) const CHOOSE: Message = Message::new("Choose folder…", "폴더 선택…");
pub(crate) const PICKER: Message = Message::new("Choose a folder to browse", "탐색할 폴더 선택");
pub(crate) const PICKER_FAILED: Message = Message::new(
    "Couldn’t choose a folder. Try again.",
    "폴더를 선택할 수 없습니다. 다시 시도하세요.",
);
pub(crate) const REFRESH: Message = Message::new("Refresh", "새로 고침");
pub(crate) const UP: Message = Message::new("Parent folder", "상위 폴더");
pub(crate) const CHOOSE_HINT: Message = Message::new(
    "Choose a local folder to browse WAV and MIDI files.",
    "로컬 폴더를 선택해 WAV 및 MIDI 파일을 찾아보세요.",
);
pub(crate) const LOADING: Message = Message::new("Reading folder…", "폴더 읽는 중…");
pub(crate) const PROBING: Message = Message::new("Checking WAV…", "WAV 확인 중…");
pub(crate) const PREVIEW: Message = Message::new("Preview", "미리 듣기");
pub(crate) const STOP: Message = Message::new("Stop preview", "미리 듣기 정지");
pub(crate) const LOOP: Message = Message::new("Loop", "반복");
pub(crate) const LEVEL: Message = Message::new("Preview level", "미리 듣기 레벨");
pub(crate) const POSITION: Message = Message::new("Preview position", "미리 듣기 위치");
pub(crate) const OPENING: Message = Message::new("Preparing preview…", "미리 듣기 준비 중…");
pub(crate) const OUTPUT_REQUIRED: Message = Message::new(
    "Select an audio output to preview files.",
    "파일을 미리 들으려면 오디오 출력을 선택하세요.",
);
pub(crate) const PANIC: Message = Message::new(
    "Resume output before previewing files.",
    "파일을 미리 들으려면 출력을 재개하세요.",
);
pub(crate) const RECORDING: Message = Message::new(
    "Stop recording before previewing files.",
    "파일을 미리 들으려면 녹음을 중지하세요.",
);
pub(crate) const COMPARING: Message = Message::new(
    "Close A/B comparison before previewing files.",
    "파일을 미리 들으려면 A/B 비교를 닫으세요.",
);
pub(crate) const OUTPUT_FAILED: Message = Message::new(
    "Retry the selected audio output before previewing files.",
    "파일을 미리 들으려면 선택한 오디오 출력을 다시 시도하세요.",
);
pub(crate) const PREVIEW_FAILED: Message =
    Message::new("Couldn’t preview WAV", "WAV 미리 듣기 실패");
pub(crate) const ADD: Message = Message::new("Place file", "파일 배치");

pub(crate) fn take(locale: Locale, ordinal: usize) -> String {
    sentence!(locale, "Take {}", "테이크 {}", ordinal)
}

pub(crate) fn empty(locale: Locale, path: &Path, searching: bool) -> String {
    let path = display_path(path);
    if searching {
        sentence!(
            locale,
            "No matching files in {}. Try another name.",
            "{}에 일치하는 파일이 없습니다. 다른 이름으로 검색하세요.",
            path
        )
    } else {
        sentence!(
            locale,
            "No supported files or folders in {}.",
            "{}에 지원하는 파일 또는 폴더가 없습니다.",
            path
        )
    }
}

pub(crate) fn file_error(locale: Locale, path: &Path, detail: &str) -> String {
    sentence!(
        locale,
        "Couldn’t read {}. Check the file and refresh.\n{}",
        "{}을(를) 읽을 수 없습니다. 파일을 확인하고 새로 고치세요.\n{}",
        display_path(path),
        detail
    )
}

pub(crate) fn folder_error(locale: Locale, path: &Path, detail: &str) -> String {
    sentence!(
        locale,
        "Couldn’t read {}. Choose another folder or refresh.\n{}",
        "{}을(를) 읽을 수 없습니다. 다른 폴더를 선택하거나 새로 고치세요.\n{}",
        display_path(path),
        detail
    )
}

pub(crate) fn format(locale: Locale, channels: u16, rate: u32, length: &str) -> String {
    sentence!(
        locale,
        "{} · {} ch · {} Hz",
        "{} · {}채널 · {} Hz",
        length,
        channels,
        rate
    )
}
