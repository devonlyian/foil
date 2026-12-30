use super::{Locale, catalog, sentence};

use std::path::Path;

use foil_project::time::TempoMap;

use super::transport::subgrid_time;

catalog! { "import":
    pub(crate) const IMPORT_WAV = "Import WAV…", "WAV 가져오기…";
    pub(crate) const ADD_TO_TRACK = "Add to selected track…", "선택한 트랙에 추가…";
    pub(crate) const OPEN_DEMO = "Open demo", "데모 열기";
    pub(crate) const CLOSE = "Close", "닫기";
    pub(crate) const CANCEL = "Cancel", "취소";
    pub(crate) const PICKER = "Choose WAV files to import", "가져올 WAV 파일 선택";
    pub(crate) const PICKER_LOST =
        "The file picker did not respond. Open Import WAV to try again.",
        "파일 선택 창이 응답하지 않았습니다. 다시 시도하세요.";
    pub(crate) const CHECKING = "Checking WAV files…", "WAV 파일 확인 중…";
    pub(crate) const DETAILS = "Details…", "상세…";
    pub(crate) const DETAILS_TITLE = "WAV import details", "WAV 가져오기 상세";
    pub(crate) const EDIT_CANCELLED =
        "Import canceled because the project changed. Import the files again.",
        "프로젝트가 변경되어 가져오기를 취소했습니다. 파일을 다시 선택하세요.";
    pub(crate) const PLACE_TITLE = "Place WAV files", "WAV 파일 배치";
    pub(crate) const NEW_TRACK = "New track", "새 트랙";
    pub(crate) const OCCUPIED = "Overlaps existing audio", "기존 오디오와 겹침";
    pub(crate) const AUDIO_TRACK_REQUIRED =
        "Choose an audio track or empty space",
        "오디오 트랙 또는 빈 공간 선택";
    pub(crate) const SEPARATE = "Separate tracks", "각각 별도 트랙";
    pub(crate) const SEQUENCE = "One track in sequence", "한 트랙에 순서대로";
    pub(crate) const IMPORT = "Import", "가져오기";
    pub(crate) const NEXT_TEMPO = "Next guess", "다음 후보";
    pub(crate) const UNKNOWN_TEMPO =
        "No file tempo — only the start follows",
        "파일 템포가 없어 시작 위치만 따라갑니다";
    pub(crate) const UNKNOWN_TEMPO_FIXED =
        "No file tempo — this track does not follow the song tempo",
        "파일 템포가 없으며, 이 트랙은 곡 템포를 따라가지 않습니다";
    const ADJUSTED_TEMPO = "Use {bpm} BPM · adjusted", "{bpm} BPM 사용 · 조정한 값";
    const METADATA_TEMPO = "{bpm} BPM · from the file", "{bpm} BPM · 파일 정보";
    const NAMED_TEMPO = "Use {bpm} BPM · from the file name", "{bpm} BPM 사용 · 파일 이름";
    const ONE_BAR_TEMPO = "Use {bpm} BPM · {bars} bar", "{bpm} BPM 사용 · {bars}마디";
    const BARS_TEMPO = "Use {bpm} BPM · {bars} bars", "{bpm} BPM 사용 · {bars}마디";
    pub(crate) const MEDIA_EMPTY = "No WAV files in this project", "이 프로젝트에는 WAV 파일이 없습니다";
    pub(crate) const BUILDING = "Building waveform…", "파형 생성 중…";
    pub(crate) const UNAVAILABLE = "Media unavailable", "미디어를 사용할 수 없음";
    pub(crate) const WAVEFORM_FAILED = "Waveform unavailable", "파형을 사용할 수 없음";
    pub(crate) const RETRY = "Retry", "다시 시도";
    const WINDOW_FAILED =
        "Could not open the demo: {error}. Open demo to try again.",
        "데모를 열지 못했습니다. 데모 열기를 다시 시도하세요.\n{error}";
    const PICKER_FAILED =
        "Could not open the file picker: {error}. Open Import WAV to try again.",
        "파일 선택 창을 열지 못했습니다. WAV 가져오기를 다시 시도하세요.\n{error}";
    const MEDIA_CLIP =
        "{file_and_track} · {clip} · Starts at {start}",
        "{file_and_track} · {clip} · 시작: {start}";
    const PROBE_FAILED =
        "{file}: {error}. Check access and select a readable mono or stereo PCM or float32 WAV.",
        "{file} 파일을 확인하지 못했습니다. 접근 권한을 확인하고 읽을 수 있는 모노 또는 스테레오 PCM/32비트 부동 소수점 WAV를 선택하세요.\n{error}";
    const DROP_ONE = "{count} file · {target} · {position}", "파일 {count}개 · {target} · {position}";
    const DROP_MANY = "{count} files · {target} · {position}", "파일 {count}개 · {target} · {position}";
    const PLACEMENT =
        "{target} · {position} · {added} new, {total} source tracks after import",
        "{target} · {position} · 새 트랙 {added}개, 가져온 후 소스 트랙 {total}개";
    const PLACEMENT_FILE = "{number}. {name} · {start}–{end} s", "{number}. {name} · {start}~{end}초";
    const POSITION_FAILED =
        "Cannot import at this position: {error}. Choose an earlier position and try again.",
        "이 위치에 가져올 수 없습니다. 더 앞선 위치를 선택해 다시 시도하세요.\n{error}";
    const MEDIA_CHANGED =
        "Restore the original file before retrying, or import the changed file as a new source.\n{file}: {error}",
        "{file} 파일이 변경되었습니다. 원본 파일을 복구한 뒤 다시 시도하거나 변경된 파일을 새 소스로 가져오세요.\n{error}";
    const WAVEFORM_BUILD_FAILED =
        "Couldn’t build the waveform for {file}. Check the file before retrying.\n{error}",
        "{file}의 파형을 만들지 못했습니다. 파일을 확인한 뒤 다시 시도하세요.\n{error}";
    const CACHE_UNAVAILABLE =
        "Waveform disk cache unavailable; using memory only:\n{error}",
        "파형 디스크 캐시를 사용할 수 없어 메모리만 사용합니다.\n{error}";
}

pub(crate) fn window_error(locale: Locale, error: &impl std::fmt::Display) -> String {
    sentence!(locale, WINDOW_FAILED, error = format_args!("{error:#}"))
}
pub(crate) fn picker_error(locale: Locale, error: &impl std::fmt::Display) -> String {
    sentence!(locale, PICKER_FAILED, error = format_args!("{error:#}"))
}
pub(crate) fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}
pub(crate) fn media_clip(locale: Locale, file_and_track: &str, clip: &str, start: &str) -> String {
    sentence!(locale, MEDIA_CLIP, file_and_track, clip, start)
}
pub(crate) fn probe_error(locale: Locale, path: &Path, error: &dyn std::fmt::Display) -> String {
    sentence!(locale, PROBE_FAILED, file = file_name(path), error)
}
pub(crate) fn project_position(tempo: &TempoMap, beat: f64) -> String {
    let pulse = super::transport::step_pulse(tempo, beat);
    let position = tempo.position(pulse);
    let subdivision = u64::from(position.offset()) * 4 / tempo.meter_at(pulse).beat_pulses() + 1;
    format!("{}.{}.{subdivision}", position.bar(), position.beat())
}
pub(crate) fn drop_preview(
    locale: Locale,
    tempo: &TempoMap,
    beat: f64,
    count: usize,
    target: &str,
) -> String {
    let position = project_position(tempo, beat);
    let mut text = if count == 1 {
        sentence!(locale, DROP_ONE, count, target, position)
    } else {
        sentence!(locale, DROP_MANY, count, target, position)
    };
    if let Some(time) = subgrid_time(tempo, beat) {
        text.push_str(" · ");
        text.push_str(&time);
    }
    text
}
pub(crate) fn placement(
    locale: Locale,
    tempo: &TempoMap,
    target: &str,
    at: f64,
    added: usize,
    total: usize,
) -> String {
    sentence!(
        locale,
        PLACEMENT,
        target,
        position = project_position(tempo, at),
        added,
        total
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
        PLACEMENT_FILE,
        number = ix + 1,
        name,
        start = format_args!("{start:.3}"),
        end = format_args!("{end:.3}")
    )
}
fn rounded(bpm: f64) -> f64 {
    (bpm * 1000.).round() / 1000.
}
pub(crate) fn metadata_tempo(locale: Locale, bpm: f64) -> String {
    sentence!(locale, METADATA_TEMPO, bpm = rounded(bpm))
}
pub(crate) fn use_tempo(locale: Locale, bpm: f64, bars: Option<u8>) -> String {
    let bpm = rounded(bpm);
    match bars {
        None => sentence!(locale, NAMED_TEMPO, bpm),
        Some(bars @ 1) => sentence!(locale, ONE_BAR_TEMPO, bpm, bars),
        Some(bars) => sentence!(locale, BARS_TEMPO, bpm, bars),
    }
}
pub(crate) fn adjusted_tempo(locale: Locale, bpm: f64) -> String {
    sentence!(locale, ADJUSTED_TEMPO, bpm = rounded(bpm))
}
pub(crate) fn position_error(locale: Locale, error: &impl std::fmt::Display) -> String {
    sentence!(locale, POSITION_FAILED, error)
}

pub(crate) fn media_error(locale: Locale, path: &Path, error: &impl std::fmt::Display) -> String {
    sentence!(locale, MEDIA_CHANGED, file = file_name(path), error)
}

pub(crate) fn waveform_error(
    locale: Locale,
    path: &Path,
    error: &impl std::fmt::Display,
) -> String {
    sentence!(locale, WAVEFORM_BUILD_FAILED, file = file_name(path), error)
}

pub(crate) fn cache_warning(locale: Locale, error: &impl std::fmt::Display) -> String {
    sentence!(locale, CACHE_UNAVAILABLE, error)
}

#[cfg(test)]
mod tests {
    use foil_project::time::TempoMap;

    use super::{Locale, drop_preview};

    #[test]
    fn unsnapped_drop_names_the_exact_time_without_changing_grid_labels() {
        let tempo = TempoMap::audio();
        assert_eq!(
            drop_preview(Locale::En, &tempo, 1.25, 1, "New track"),
            "1 file · New track · 1.2.2"
        );
        assert_eq!(
            drop_preview(Locale::En, &tempo, 1.26, 1, "New track"),
            "1 file · New track · 1.2.2 · 00:00.630"
        );
    }
}
