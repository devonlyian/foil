use super::{Locale, Message, sentence};

use foil_project::{
    review::{Block, Row, Status},
    session::EditError,
};

use super::clip_edit::{REPLACE, SNAP};

pub(crate) const SCROLL: Message = Message::new("Timeline scroll", "타임라인 스크롤");
pub(crate) const PAN_EARLIER: Message = Message::new("Scroll left", "왼쪽으로 스크롤");
pub(crate) const PAN_LATER: Message = Message::new("Scroll right", "오른쪽으로 스크롤");
pub(crate) const TRACKS_UP: Message = Message::new("Scroll tracks up", "트랙 위로 스크롤");
pub(crate) const TRACKS_DOWN: Message = Message::new("Scroll tracks down", "트랙 아래로 스크롤");
pub(crate) const GLOBAL_MUTE: Message = Message::new("Global mute", "전체 뮤트");
pub(crate) const GLOBAL_SOLO: Message = Message::new("Global solo", "전체 솔로");
pub(crate) const ACTIVATE_ALL_INSERTS: Message =
    Message::new("Activate all inserts", "모든 인서트 활성화");
pub(crate) const WAVEFORM_ZOOM: Message = Message::new("Waveform zoom", "파형 확대");
pub(crate) const WAVEFORM_ZOOM_DRAG: Message = Message::new(
    "Drag up or down to enlarge waveforms without changing the audio",
    "위아래로 끌어 오디오는 그대로 두고 파형만 키웁니다",
);
pub(crate) const ZOOM: Message = Message::new("Timeline zoom", "타임라인 확대/축소");
pub(crate) const OVERVIEW: Message = Message::new("Arrangement Overview", "편곡 개요");
pub(crate) const OVERVIEW_PAN: Message = Message::new(
    "Drag or use Left and Right to pan without moving the playhead",
    "드래그하거나 방향키를 눌러 뷰를 이동하세요.",
);
pub(crate) const RULER: Message = Message::new("Time ruler", "시간 눈금자");
pub(crate) const RULER_SEEK: Message = Message::new(
    "Click to seek, use Left and Right to step, or drag vertically to zoom",
    "클릭이나 좌우 방향키로 재생 위치를 옮기고, 위아래로 드래그해 확대하거나 축소합니다.",
);
pub(crate) const INTRO: Message = Message::new("Intro", "인트로");
pub(crate) const VERSE: Message = Message::new("Verse", "벌스");
pub(crate) const CHORUS: Message = Message::new("Chorus", "코러스");
pub(crate) const ARM: Message = Message::new("Record arm", "녹음 대기");
pub(crate) const MONITOR: Message = Message::new("Input monitoring", "입력 모니터링");
pub(crate) const RECORD_UNAVAILABLE: Message = Message::new(
    "Record arm requires an audio engine",
    "녹음 대기는 오디오 엔진이 필요합니다",
);
pub(crate) const MONITOR_UNAVAILABLE: Message = Message::new(
    "Input monitoring requires an audio engine",
    "입력 모니터링은 오디오 엔진이 필요합니다",
);
pub(crate) const MUTE: Message = Message::new("Mute", "음소거");
pub(crate) const SOLO: Message = Message::new("Solo", "솔로");
pub(crate) const GAIN: Message = Message::new("Track gain", "트랙 게인");
pub(crate) const TRACK_OPTIONS: Message = Message::new("Track settings", "트랙 설정");
pub(crate) const TRACK_LIST: Message = Message::new("Track list", "트랙 목록");
pub(crate) const AUTOMATION: Message = Message::new("Automation", "자동화");
pub(crate) const VOLUME_AUTOMATION: Message = Message::new("Volume automation", "볼륨 자동화");
pub(crate) const PAN_AUTOMATION: Message = Message::new("Pan automation", "팬 자동화");
pub(crate) const SELECT_AUTOMATION_TRACK: Message = Message::new(
    "Select an audio or instrument track first.",
    "먼저 오디오 또는 악기 트랙을 선택하세요.",
);
pub(crate) const INVALID_AUTOMATION: Message = Message::new(
    "Check point order and value.",
    "점의 순서와 값을 확인하세요.",
);
pub(crate) const AUTOMATION_READ: Message = Message::new("Read", "읽기");
pub(crate) const AUTOMATION_READ_ON: Message = Message::new("Read on", "읽기 켜짐");
pub(crate) const AUTOMATION_READ_OFF: Message = Message::new("Read off", "읽기 꺼짐");
pub(crate) const AUTOMATION_EMPTY: Message =
    Message::new("Add a point first.", "먼저 점을 추가하세요.");
pub(crate) const AUTOMATION_UNAVAILABLE: Message = Message::new(
    "Finish the current action before editing automation.",
    "현재 작업을 마친 뒤 자동화를 편집하세요.",
);
pub(crate) const AUTOMATION_SHAPE: Message = Message::new("Interpolation", "보간");
pub(crate) const AUTOMATION_SHAPE_SHORT: Message = Message::new("Shape", "보간");
pub(crate) const AUTOMATION_NO_SEGMENT: Message = Message::new(
    "Select a point with a following segment.",
    "다음 점이 있는 구간을 선택하세요.",
);
pub(crate) const AUTOMATION_LINEAR: Message = Message::new("Linear", "직선");
pub(crate) const AUTOMATION_SMOOTH: Message = Message::new("Smooth", "부드럽게");
pub(crate) const AUTOMATION_CLOSE: Message =
    Message::new("Close automation lane", "자동화 레인 닫기");
pub(crate) const AUTOMATION_PARAM: Message =
    Message::new("Automation parameter", "자동화 파라미터");
pub(crate) const AUTOMATION_BASE: Message = Message::new("Base", "기본값");
pub(crate) const AUTOMATION_ADD_POINT: Message = Message::new("Add point", "점 추가");
pub(crate) const AUTOMATION_DELETE_POINT: Message = Message::new("Delete point", "점 삭제");
pub(crate) const AUTOMATION_KEYS: Message = Message::new(
    "Double-click or press Enter to add a point. Left/Right and Home/End select points. Alt+Left/Right moves the selected point; Up/Down changes its value (Shift for fine gain). Delete removes it. Esc cancels, clears selection, or returns to the track. Shift+F10 opens point commands.",
    "더블클릭하거나 Enter를 눌러 점을 추가합니다. 좌우 방향키와 Home/End로 점을 선택합니다. Alt+좌우 방향키로 점을 옮기고, 상하 방향키로 값을 바꿉니다(볼륨 미세 조정은 Shift). Delete로 점을 삭제합니다. Esc로 취소하거나 선택을 해제하거나 트랙으로 돌아갑니다. Shift+F10으로 점 메뉴를 엽니다.",
);

pub(crate) const NO_SOURCE_TRACKS: Message =
    Message::new("No tracks to select", "선택할 트랙이 없습니다");
pub(crate) const AUDIO_TRACK: Message = Message::new("Audio track", "오디오 트랙");
pub(crate) const INSTRUMENT_TRACK: Message = Message::new("Instrument track", "악기 트랙");
pub(crate) const CLIP_EDIT: Message = Message::new(
    "Double-click or press Enter to open Edit",
    "더블클릭하거나 Enter를 눌러 편집을 여세요",
);
pub(crate) const AUDIO_CLIP_EDIT: Message = Message::new(
    "Drag to move or trim with Pointer. Press Enter to open Edit or Shift+Enter to toggle selection.",
    "포인터로 드래그해 이동하거나 자릅니다. Enter로 편집을 열고 Shift+Enter로 선택을 전환합니다.",
);
pub(crate) const BOX_SELECT: Message = Message::new("Select clips", "클립 선택");
pub(crate) const SELECT_RANGE: Message = Message::new("Select range", "범위 선택");
pub(crate) const MOVE_CLIPS: Message = Message::new("Move", "이동");
pub(crate) const TRIM_CLIP: Message = Message::new("Trim", "트리밍");
pub(crate) const SPLIT_CLIPS: Message = Message::new("Split", "나누기");
pub(crate) const PAINT_CLIP: Message = Message::new("Draw MIDI clip", "MIDI 클립 그리기");
pub(crate) const PAINT_NEEDS_INSTRUMENT: Message = Message::new(
    "Draw on an instrument track. Record or import clips on audio tracks.",
    "악기 트랙에 그릴 수 있습니다. 오디오 트랙에서는 녹음하거나 파일을 가져오세요.",
);
pub(crate) const PAINT_OCCUPIED: Message = Message::new(
    "Draw in an empty part of this track.",
    "트랙의 빈 구간에 그리세요.",
);
pub(crate) const PAINT_SAME_TRACK: Message = Message::new(
    "Finish drawing on the track where you started.",
    "그리기를 시작한 트랙에서 마치세요.",
);

pub(crate) fn eraser_preview(locale: Locale, count: usize) -> String {
    sentence!(locale, "Erase clips · {count}", "클립 지우기 · {count}개")
}

fn snap_label(locale: Locale, snapped: bool) -> &'static str {
    if snapped {
        SNAP
    } else {
        Message::new("Free", "스냅 끔")
    }
    .in_locale(locale)
}

pub(crate) fn clip_preview(
    locale: Locale,
    action: &str,
    track: &str,
    rows: usize,
    time: &str,
    snapped: bool,
    replace: usize,
) -> String {
    use std::fmt::Write as _;
    let mut label = format!("{action} · {track}");
    if rows > 1 {
        label.push_str(&sentence!(locale, " · {rows} tracks", " · 트랙 {rows}개"));
    }
    let _ = write!(label, " · {time} · {}", snap_label(locale, snapped));
    if replace != 0 {
        let replace_label = REPLACE.in_locale(locale);
        label.push_str(&sentence!(
            locale,
            " · {replace_label} {replace}",
            " · {replace}개 {replace_label}"
        ));
    }
    label
}

pub(crate) fn preview_unchanged(locale: Locale, action: &str, snapped: bool) -> String {
    sentence!(
        locale,
        "{action} · No change · {}",
        "{action} · 변경 없음 · {}",
        snap_label(locale, snapped)
    )
}

pub(crate) fn preview_invalid(
    locale: Locale,
    action: &str,
    error: &EditError,
    snapped: bool,
) -> String {
    let error = super::clip_edit::edit_error(locale, error);
    format!("{action} · {error} · {}", snap_label(locale, snapped))
}

pub(crate) fn automation_pulse(locale: Locale, pulse: u64) -> String {
    sentence!(locale, "Pulse {pulse}", "펄스 {pulse}")
}

pub(crate) fn db(value: f32) -> String {
    let sign = if value.is_sign_negative() { "−" } else { "" };
    format!("{sign}{:.1} dB", value.abs())
}

pub(crate) fn review_value(locale: Locale, row: Row, compact: bool) -> String {
    if let Some(work) = row.working.filter(|_| row.status == Status::Applied) {
        if compact {
            Message::new("Applied", "적용됨").in_locale(locale).into()
        } else {
            sentence!(locale, "Applied {}", "적용됨 {}", db(work.db))
        }
    } else if compact {
        format!("Δ {}", db(row.proposed.db).trim_end_matches(" dB"))
    } else {
        format!("Δ EQ {}", db(row.proposed.db))
    }
}

pub(crate) fn review_description(locale: Locale, row: Row) -> String {
    let value = review_value(locale, row, false);
    let reason = match row.block {
        Some(Block::EqBypassed) => Message::new(
            "EQ bypassed. Enable EQ to restore the path.",
            "EQ를 우회 중입니다. 경로를 복원하려면 EQ를 켜세요.",
        )
        .in_locale(locale),
        Some(Block::ChannelMuted) => Message::new(
            "Track muted. Unmute the track to restore the path.",
            "트랙이 음소거되었습니다. 경로를 복원하려면 음소거를 해제하세요.",
        )
        .in_locale(locale),
        Some(Block::MasterMuted) => Message::new(
            "Master muted. Unmute Master to restore the path.",
            "마스터가 음소거되었습니다. 경로를 복원하려면 Master 음소거를 해제하세요.",
        )
        .in_locale(locale),
        Some(Block::OtherSolo) => Message::new(
            "Another track is soloed. Solo this track too or clear the other solos.",
            "다른 트랙이 솔로 상태입니다. 이 트랙도 솔로로 설정하거나 다른 솔로를 해제하세요.",
        )
        .in_locale(locale),
        Some(Block::Conflict) => Message::new(
            "The working EQ changed. Review or uncheck this proposal.",
            "현재 EQ가 변경되었습니다. 이 제안을 검토하거나 선택을 해제하세요.",
        )
        .in_locale(locale),
        None => return value,
    };
    format!("{value} · {reason}")
}

pub(crate) fn review_block(locale: Locale, row: Row) -> Option<&'static str> {
    Some(match row.block? {
        Block::EqBypassed => Message::new("EQ bypassed", "EQ 우회 중").in_locale(locale),
        Block::ChannelMuted => Message::new("Track muted", "트랙 음소거됨").in_locale(locale),
        Block::MasterMuted => Message::new("Master muted", "마스터 음소거됨").in_locale(locale),
        Block::OtherSolo => {
            Message::new("Other track soloed", "다른 트랙 솔로 중").in_locale(locale)
        }
        Block::Conflict => Message::new("EQ changed", "EQ 변경됨").in_locale(locale),
    })
}
