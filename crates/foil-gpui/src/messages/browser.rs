use std::path::Path;

use super::{Locale, Message, catalog, display_path, sentence};

catalog! { "browser":
    pub(crate) const INSTRUMENTS = "Instruments", "악기";
    pub(crate) const EFFECTS = "Effects", "이펙트";
    pub(crate) const FILES = "Files", "파일";
    pub(crate) const POOL = "Pool", "풀(Pool)";
    pub(crate) const HOME = "Home", "홈";
    pub(crate) const SEARCH_IN = "Search in", "검색 위치";
    pub(crate) const INSTRUMENTS_CARD = "Browse playable instruments", "사용 가능한 악기 표시";
    pub(crate) const EFFECTS_CARD = "Browse installed effects", "설치된 이펙트 표시";
    pub(crate) const FILES_CARD = "Browse files and folders", "파일과 폴더 탐색";
    pub(crate) const POOL_CARD = "View files used in this session", "이 세션에서 사용되는 파일 표시";
    pub(crate) const SORT = "Sort:", "정렬:";
    pub(crate) const ALL = "All", "전체";
    pub(crate) const VENDOR = "Vendor", "제조사";
    pub(crate) const TYPE = "Type", "타입";
    pub(crate) const TRACK = "Track", "트랙";
    pub(crate) const LOCATION = "Location", "위치";
    pub(crate) const TAKE = "Take", "테이크";
    pub(crate) const RECORDING_SORT = "Recording", "레코딩";
    pub(crate) const BUILT_IN = "Built-in", "내장";
    pub(crate) const AUDIO_UNIT = "Audio Unit", "Audio Unit";
    pub(crate) const CLAP = "CLAP", "CLAP";
    pub(crate) const VST3 = "VST3", "VST3";
    pub(crate) const RESCAN_INSTRUMENTS = "Rescan", "다시 검색";
    pub(crate) const SCANNING_INSTRUMENTS = "Scanning instruments…", "악기 검색 중…";
    pub(crate) const NO_AU_INSTRUMENTS =
        "No plug-in instruments found.",
        "설치된 플러그인 악기가 없습니다.";
    pub(crate) const AU_SCAN_FAILED =
        "Couldn’t scan Audio Unit instruments.",
        "Audio Unit 악기를 검색하지 못했습니다.";
    pub(crate) const CHECK_AGAIN = "Check again", "다시 확인";
    const PLUGIN_PROBLEM =
        "1 plug-in file couldn’t be checked",
        "플러그인 파일 1개를 확인하지 못했습니다";
    const PLUGIN_PROBLEMS =
        "{count} plug-in files couldn’t be checked",
        "플러그인 파일 {count}개를 확인하지 못했습니다";
    pub(crate) const CANCEL_INSTRUMENT = "Cancel", "취소";
    pub(crate) const REPLACE_INSTRUMENT = "Replace", "교체";
    pub(crate) const APPLY_PRESET = "Apply preset", "프리셋 적용";
    pub(crate) const FACTORY_PRESETS = "Factory presets", "기본 프리셋";
    pub(crate) const NO_FACTORY_PRESETS = "No factory presets", "제공된 기본 프리셋 없음";
    pub(crate) const PICK_REPLACEMENT =
        "Choose an instrument to replace this slot.",
        "이 슬롯에 넣을 악기를 선택하세요.";
    pub(crate) const PREPARING_INSTRUMENT = "Preparing instrument…", "악기 준비 중…";
    pub(crate) const READING_PRESETS = "Reading factory presets…", "기본 프리셋 읽는 중…";
    pub(crate) const PREPARING_PRESET = "Preparing preset…", "프리셋 준비 중…";
    pub(crate) const INSTRUMENT_PREPARATION_FAILED =
        "Couldn’t prepare instrument.",
        "악기를 준비하지 못했습니다.";
    pub(crate) const PRESETS_FAILED = "Couldn’t read factory presets.", "기본 프리셋을 읽지 못했습니다.";
    pub(crate) const PRESET_FAILED = "Couldn’t prepare preset.", "프리셋을 준비하지 못했습니다.";
    pub(crate) const AWAITING_AUTHORIZATION = "Awaiting authorization", "인증 대기 중";
    pub(crate) const AUTHORIZE_INSTRUMENT =
        "Authorize the instrument with its manufacturer, then retry or skip.",
        "제조사에서 악기를 인증한 다음 다시 시도하거나 건너뛰세요.";
    pub(crate) const QUARANTINED_INSTRUMENT = "Quarantined after a host crash", "호스트 비정상 종료로 격리됨";
    pub(crate) const INSTRUMENT_TARGET_CHANGED =
        "The project changed. Open the instrument slot again.",
        "곡이 변경되었습니다. 악기 슬롯을 다시 여세요.";
    pub(crate) const STOP_INSTRUMENT_RECORDING =
        "Stop recording to change instruments.",
        "악기를 바꾸려면 녹음을 중지하세요.";
    pub(crate) const CLOSE_INSTRUMENT_COMPARISON =
        "Close A/B comparison to change instruments.",
        "악기를 바꾸려면 A/B 비교를 닫으세요.";
    pub(crate) const RESUME_INSTRUMENT_OUTPUT =
        "Resume output to change instruments.",
        "악기를 바꾸려면 출력을 재개하세요.";
    pub(crate) const SONG_INSTRUMENTS = "Song instruments", "곡 악기";
    pub(crate) const SONG_EFFECTS = "Song effects", "곡 이펙트";
    pub(crate) const AUDIO_EFFECT = "Audio effect", "오디오 이펙트";
    pub(crate) const MUSIC_EFFECT = "Music effect", "뮤직 이펙트";
    pub(crate) const FOLDER = "Folder", "폴더";
    pub(crate) const DESKTOP = "Desktop", "데스크톱";
    pub(crate) const DOCUMENTS = "Documents", "도큐먼트";
    pub(crate) const MUSIC = "Music", "뮤직";
    pub(crate) const MIDI = "MIDI file", "MIDI 파일";
    pub(crate) const SEARCH_INSTRUMENTS = "Search instruments", "악기 검색";
    pub(crate) const SEARCH_EFFECTS = "Search effects", "이펙트 검색";
    pub(crate) const SEARCH_FILES = "Search this folder", "현재 폴더 검색";
    pub(crate) const SEARCH_POOL = "Search project media", "프로젝트 미디어 검색";
    pub(crate) const NO_EFFECTS = "No effects listed", "표시할 이펙트 없음";
    pub(crate) const NO_POOL_MATCH =
        "No matching files or tracks. Try another name.",
        "일치하는 파일이나 트랙이 없습니다. 다른 이름으로 검색하세요.";
    pub(crate) const CHOOSE = "Choose folder…", "폴더 선택…";
    pub(crate) const PICKER = "Choose a folder to browse", "탐색할 폴더 선택";
    pub(crate) const PICKER_FAILED =
        "Couldn’t choose a folder. Try again.",
        "폴더를 선택할 수 없습니다. 다시 시도하세요.";
    pub(crate) const REFRESH = "Refresh", "새로 고침";
    pub(crate) const UP = "Parent folder", "상위 폴더";
    pub(crate) const CHOOSE_HINT =
        "Choose a local folder to browse WAV and MIDI files.",
        "로컬 폴더를 선택해 WAV 및 MIDI 파일을 찾아보세요.";
    pub(crate) const LOADING = "Reading folder…", "폴더 읽는 중…";
    pub(crate) const PROBING = "Checking WAV…", "WAV 확인 중…";
    pub(crate) const PREVIEW = "Preview", "미리 듣기";
    pub(crate) const STOP = "Stop preview", "미리 듣기 정지";
    pub(crate) const LOOP = "Loop", "반복";
    pub(crate) const LEVEL = "Preview level", "미리 듣기 레벨";
    pub(crate) const POSITION = "Preview position", "미리 듣기 위치";
    pub(crate) const OPENING = "Preparing preview…", "미리 듣기 준비 중…";
    pub(crate) const OUTPUT_REQUIRED =
        "Select an audio output to preview files.",
        "파일을 미리 들으려면 오디오 출력을 선택하세요.";
    pub(crate) const RECORDING =
        "Stop recording before previewing files.",
        "파일을 미리 들으려면 녹음을 중지하세요.";
    pub(crate) const COMPARING =
        "Close A/B comparison before previewing files.",
        "파일을 미리 들으려면 A/B 비교를 닫으세요.";
    pub(crate) const OUTPUT_FAILED =
        "Retry the selected audio output before previewing files.",
        "파일을 미리 들으려면 선택한 오디오 출력을 다시 시도하세요.";
    pub(crate) const PREVIEW_FAILED = "Couldn’t preview WAV", "WAV 미리 듣기 실패";
    pub(crate) const ADD = "Place file", "파일 배치";
    const INSTRUMENT_VERSION =
        "{vendor} · Version {major}.{minor}.{patch}",
        "{vendor} · 버전 {major}.{minor}.{patch}";
    const REPLACE_INSTRUMENT_TARGET =
        "Replace {instrument} on {track}",
        "{track} 트랙의 {instrument} 교체";
    const FACTORY_PRESET_TARGET =
        "Factory presets for {instrument} on {track}",
        "{track} 트랙의 {instrument} 기본 프리셋";
    const TAKE_NUMBER = "Take {ordinal}", "테이크 {ordinal}";
    const NO_MATCHING_FILES =
        "No matching files in {path}. Try another name.",
        "{path}에 일치하는 파일이 없습니다. 다른 이름으로 검색하세요.";
    const EMPTY_FOLDER = "No supported files or folders in {path}.", "{path}에 지원하는 파일 또는 폴더가 없습니다.";
    const FILE_ERROR =
        "Couldn’t read {path}. Check the file and refresh.\n{detail}",
        "{path}을(를) 읽을 수 없습니다. 파일을 확인하고 새로 고치세요.\n{detail}";
    const FOLDER_ERROR =
        "Couldn’t read {path}. Choose another folder or refresh.\n{detail}",
        "{path}을(를) 읽을 수 없습니다. 다른 폴더를 선택하거나 새로 고치세요.\n{detail}";
    const FORMAT = "{length} · {channels} ch · {rate} Hz", "{length} · {channels}채널 · {rate} Hz";
}

pub(crate) const PANIC: Message = Message::new(
    "Resume output before previewing files.",
    "파일을 미리 들으려면 출력을 재개하세요.",
);

pub(crate) fn instrument_version(locale: Locale, vendor: &str, version: u32) -> String {
    let major = version >> 16;
    let minor = (version >> 8) & 255;
    let patch = version & 255;
    sentence!(locale, INSTRUMENT_VERSION, vendor, major, minor, patch)
}

pub(crate) fn plugin_problems(locale: Locale, count: usize) -> String {
    if count == 1 {
        PLUGIN_PROBLEM.in_locale(locale).to_owned()
    } else {
        sentence!(locale, PLUGIN_PROBLEMS, count)
    }
}

pub(crate) fn replace_instrument_target(locale: Locale, track: &str, instrument: &str) -> String {
    sentence!(locale, REPLACE_INSTRUMENT_TARGET, instrument, track)
}

pub(crate) fn factory_preset_target(locale: Locale, track: &str, instrument: &str) -> String {
    sentence!(locale, FACTORY_PRESET_TARGET, instrument, track)
}

pub(crate) fn take(locale: Locale, ordinal: usize) -> String {
    sentence!(locale, TAKE_NUMBER, ordinal)
}

pub(crate) fn empty(locale: Locale, path: &Path, searching: bool) -> String {
    let path = display_path(path);
    if searching {
        sentence!(locale, NO_MATCHING_FILES, path)
    } else {
        sentence!(locale, EMPTY_FOLDER, path)
    }
}

pub(crate) fn file_error(locale: Locale, path: &Path, detail: &str) -> String {
    sentence!(locale, FILE_ERROR, path = display_path(path), detail)
}

pub(crate) fn folder_error(locale: Locale, path: &Path, detail: &str) -> String {
    sentence!(locale, FOLDER_ERROR, path = display_path(path), detail)
}

pub(crate) fn format(locale: Locale, channels: u16, rate: u32, length: &str) -> String {
    sentence!(locale, FORMAT, length, channels, rate)
}
