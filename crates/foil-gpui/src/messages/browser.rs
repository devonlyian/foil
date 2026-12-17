use std::path::Path;

use super::{Locale, Message, display_path, sentence};

pub(crate) const INSTRUMENTS: Message = Message::new("Instruments", "악기");
pub(crate) const EFFECTS: Message = Message::new("Effects", "이펙트");
pub(crate) const FILES: Message = Message::new("Files", "파일");
pub(crate) const POOL: Message = Message::new("Pool", "풀");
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
