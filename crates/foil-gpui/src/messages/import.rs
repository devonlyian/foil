use super::{Locale, Message, sentence};

use std::path::Path;

use foil_project::time::TempoMap;

use super::transport::subgrid_time;

pub(crate) const IMPORT_WAV: Message = Message::new("Import WAV…", "WAV 가져오기…");
pub(crate) const ADD_TO_TRACK: Message =
    Message::new("Add to selected track…", "선택한 트랙에 추가…");
pub(crate) const OPEN_DEMO: Message = Message::new("Open demo", "데모 열기");
pub(crate) const CLOSE: Message = Message::new("Close", "닫기");
pub(crate) const CANCEL: Message = Message::new("Cancel", "취소");
pub(crate) const PICKER: Message =
    Message::new("Choose WAV files to import", "가져올 WAV 파일 선택");
pub(crate) const PICKER_LOST: Message = Message::new(
    "The file picker did not respond. Open Import WAV to try again.",
    "파일 선택 창이 응답하지 않았습니다. 다시 시도하세요.",
);
pub(crate) const CHECKING: Message = Message::new("Checking WAV files…", "WAV 파일 확인 중…");
pub(crate) const DETAILS: Message = Message::new("Details…", "상세…");
pub(crate) const DETAILS_TITLE: Message = Message::new("WAV import details", "WAV 가져오기 상세");
pub(crate) const EDIT_CANCELLED: Message = Message::new(
    "Import canceled because the project changed. Import the files again.",
    "프로젝트가 변경되어 가져오기를 취소했습니다. 파일을 다시 선택하세요.",
);
pub(crate) const PLACE_TITLE: Message = Message::new("Place WAV files", "WAV 파일 배치");
pub(crate) const NEW_TRACK: Message = Message::new("New track", "새 트랙");
pub(crate) const OCCUPIED: Message = Message::new(
    "Occupied · Import to a new track",
    "이미 오디오가 있음 · 새 트랙으로 가져오기",
);
pub(crate) const SEPARATE: Message = Message::new("Separate tracks", "각각 별도 트랙");
pub(crate) const SEQUENCE: Message = Message::new("One track in sequence", "한 트랙에 순서대로");
pub(crate) const IMPORT: Message = Message::new("Import", "가져오기");
pub(crate) const MEDIA_SEARCH: Message = Message::new(
    "Search instruments, files and tracks",
    "악기, 파일 및 트랙 검색",
);
pub(crate) const MEDIA_EMPTY: Message = Message::new(
    "No WAV files in this project",
    "이 프로젝트에는 WAV 파일이 없습니다",
);
pub(crate) const MEDIA_NO_RESULTS: Message = Message::new(
    "No matching files or tracks. Try another name.",
    "일치하는 파일이나 트랙이 없습니다. 다른 이름으로 검색하세요.",
);
pub(crate) const BUILDING: Message = Message::new("Building waveform…", "파형 생성 중…");
pub(crate) const UNAVAILABLE: Message =
    Message::new("Media unavailable", "미디어를 사용할 수 없음");
pub(crate) const WAVEFORM_FAILED: Message =
    Message::new("Waveform unavailable", "파형을 사용할 수 없음");
pub(crate) const RETRY: Message = Message::new("Retry", "다시 시도");

pub(crate) fn window_error(locale: Locale, error: &impl std::fmt::Display) -> String {
    sentence!(
        locale,
        "Could not open the demo: {error:#}. Open demo to try again.",
        "데모를 열지 못했습니다. 데모 열기를 다시 시도하세요.\n{error:#}"
    )
}
pub(crate) fn picker_error(locale: Locale, error: &impl std::fmt::Display) -> String {
    sentence!(
        locale,
        "Could not open the file picker: {error:#}. Open Import WAV to try again.",
        "파일 선택 창을 열지 못했습니다. WAV 가져오기를 다시 시도하세요.\n{error:#}"
    )
}
pub(crate) fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}
pub(crate) fn media_clip(locale: Locale, file_and_track: &str, clip: &str, start: &str) -> String {
    sentence!(
        locale,
        "{file_and_track} · {clip} · Starts at {start}",
        "{file_and_track} · {clip} · 시작: {start}"
    )
}
pub(crate) fn probe_error(locale: Locale, path: &Path, error: &dyn std::fmt::Display) -> String {
    sentence!(
        locale,
        "{}: {error}. Check access and select a readable mono or stereo PCM or float32 WAV.",
        "{} 파일을 확인하지 못했습니다. 접근 권한을 확인하고 읽을 수 있는 모노 또는 스테레오 PCM/32비트 부동 소수점 WAV를 선택하세요.\n{error}",
        file_name(path)
    )
}
pub(crate) fn project_position(beat: f64) -> String {
    let step = (beat * 4.).round() as u64;
    format!("{}.{}.{}", step / 16 + 1, step / 4 % 4 + 1, step % 4 + 1)
}
pub(crate) fn drop_preview(
    locale: Locale,
    tempo: TempoMap,
    beat: f64,
    count: usize,
    target: &str,
) -> String {
    let files = if count == 1 { "file" } else { "files" };
    let mut text = match locale {
        Locale::En => format!("{count} {files} · {target} · {}", project_position(beat)),
        Locale::Ko => format!("파일 {count}개 · {target} · {}", project_position(beat)),
    };
    if let Some(time) = subgrid_time(tempo, beat) {
        text.push_str(" · ");
        text.push_str(&time);
    }
    text
}
pub(crate) fn placement(
    locale: Locale,
    target: &str,
    at: f64,
    added: usize,
    total: usize,
) -> String {
    sentence!(
        locale,
        "{target} · {} · {added} new, {total} source tracks after import",
        "{target} · {} · 새 트랙 {added}개, 가져온 후 소스 트랙 {total}개",
        project_position(at)
    )
}
pub(crate) fn placement_file(
    locale: Locale,
    ix: usize,
    name: &str,
    start: f64,
    end: f64,
) -> String {
    sentence!(
        locale,
        "{}. {name} · {start:.3}–{end:.3} s",
        "{}. {name} · {start:.3}~{end:.3}초",
        ix + 1
    )
}
pub(crate) fn position_error(locale: Locale, error: &impl std::fmt::Display) -> String {
    sentence!(
        locale,
        "Cannot import at this position: {error}. Choose an earlier position and try again.",
        "이 위치에 가져올 수 없습니다. 더 앞선 위치를 선택해 다시 시도하세요.\n{error}"
    )
}

pub(crate) fn media_error(locale: Locale, path: &Path, error: &impl std::fmt::Display) -> String {
    sentence!(
        locale,
        "Restore the original file before retrying, or import the changed file as a new source.\n{}: {error}",
        "{} 파일이 변경되었습니다. 원본 파일을 복구한 뒤 다시 시도하거나 변경된 파일을 새 소스로 가져오세요.\n{error}",
        file_name(path)
    )
}

pub(crate) fn waveform_error(
    locale: Locale,
    path: &Path,
    error: &impl std::fmt::Display,
) -> String {
    sentence!(
        locale,
        "Couldn’t build the waveform for {}. Check the file before retrying.\n{error}",
        "{}의 파형을 만들지 못했습니다. 파일을 확인한 뒤 다시 시도하세요.\n{error}",
        file_name(path)
    )
}

pub(crate) fn cache_warning(locale: Locale, error: &impl std::fmt::Display) -> String {
    sentence!(
        locale,
        "Waveform disk cache unavailable; using memory only:\n{error}",
        "파형 디스크 캐시를 사용할 수 없어 메모리만 사용합니다.\n{error}"
    )
}

#[cfg(test)]
mod tests {
    use foil_project::time::TempoMap;

    use super::{Locale, drop_preview};

    #[test]
    fn unsnapped_drop_names_the_exact_time_without_changing_grid_labels() {
        let tempo = TempoMap::audio();
        assert_eq!(
            drop_preview(Locale::En, tempo, 1.25, 1, "New track"),
            "1 file · New track · 1.2.2"
        );
        assert_eq!(
            drop_preview(Locale::En, tempo, 1.26, 1, "New track"),
            "1 file · New track · 1.2.2 · 00:00.630"
        );
    }
}
