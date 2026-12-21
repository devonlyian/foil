use super::{Locale, Message, display_path, sentence};

use std::{ops::Range, time::Duration};

use foil_project::time::{TempoMap, Time};

use super::transport::{bar_position, elapsed_time};
use crate::timeline::Grid;

pub(crate) const POINTER: Message = Message::new("Pointer", "포인터");
pub(crate) const RANGE: Message = Message::new("Range", "범위");
pub(crate) const SPLIT: Message = Message::new("Split", "나누기");
pub(crate) const ERASER: Message = Message::new("Eraser", "지우개");
pub(crate) const PAINT: Message = Message::new("Paint", "그리기");
pub(crate) const GRID_SIZE: Message = Message::new("Grid size", "그리드 간격");
pub(crate) const RULER_UNIT: Message = Message::new("Ruler", "눈금자");
pub(crate) const BARS: Message = Message::new("Bars", "마디");
pub(crate) const SECONDS: Message = Message::new("Seconds", "초");
pub(crate) const SNAP_MODE: Message = Message::new("Snap mode", "스냅 기준");
pub(crate) const GRID: Message = Message::new("Grid", "격자");
pub(crate) const ADAPTIVE: Message = Message::new("Adaptive", "어댑티브");
pub(crate) const TRACK_HEIGHT: Message = Message::new("Track height", "트랙 높이");
pub(crate) const TRACK_ACTIONS: Message = Message::new("Track actions", "트랙 작업");
pub(crate) const SPLIT_AT_CURSOR: Message = Message::new("Split at cursor", "커서 위치에서 나누기");
pub(crate) const SPLIT_RANGE: Message = Message::new("Split range", "범위 경계에서 나누기");
pub(crate) const DUPLICATE: Message = Message::new("Duplicate", "복제");
pub(crate) const COPY: Message = Message::new("Copy", "복사");
pub(crate) const PASTE: Message = Message::new("Paste", "붙여넣기");
pub(crate) const DELETE: Message = Message::new("Delete", "삭제");
pub(crate) const MOVE_TRIM: Message = Message::new("Move and trim", "이동 및 트리밍");
pub(crate) const MOVE_EARLIER: Message = Message::new("Move earlier", "앞으로 이동");
pub(crate) const MOVE_LATER: Message = Message::new("Move later", "뒤로 이동");
pub(crate) const MOVE_ABOVE: Message = Message::new("Move to track above", "위 트랙으로 이동");
pub(crate) const MOVE_BELOW: Message = Message::new("Move to track below", "아래 트랙으로 이동");
pub(crate) const TRIM_START: Message =
    Message::new("Trim start to cursor", "시작을 커서까지 자르기");
pub(crate) const TRIM_END: Message = Message::new("Trim end to cursor", "끝을 커서까지 자르기");
pub(crate) const SNAP: Message = Message::new("Snap", "스냅");
pub(crate) const ZOOM_IN: Message = Message::new("Zoom in", "확대");
pub(crate) const ZOOM_OUT: Message = Message::new("Zoom out", "축소");
pub(crate) const RESET_ZOOM: Message = Message::new("Reset zoom", "확대/축소 초기화");
pub(crate) const ACTIONS_TOOLTIP: Message =
    Message::new("Clip editing and zoom", "클립 편집 및 확대/축소");
pub(crate) const REPLACE_TITLE: Message =
    Message::new("Replace overlapping audio?", "겹치는 오디오를 교체할까요?");
pub(crate) const FADE_IMPACT_TITLE: Message =
    Message::new("Change existing fades?", "기존 페이드를 바꿀까요?");
pub(crate) const APPLY_EDIT: Message = Message::new("Apply edit", "편집 적용");
pub(crate) const REPLACE_RANGE: Message = Message::new(
    "Empty parts of the range also replace audio.",
    "범위 내의 빈 부분도 기존 오디오를 교체합니다.",
);
pub(crate) const CANCEL: Message = Message::new("Cancel", "취소");
pub(crate) const REPLACE: Message = Message::new("Replace", "교체");

/// Track size names in `Panels::LANE_HEIGHTS` order, as in Studio Pro.
pub(crate) const TRACK_SIZES: [Message; 8] = [
    Message::new("Minimal", "미니멀"),
    Message::new("Overview", "오버뷰"),
    Message::new("Tiny", "극소"),
    Message::new("Small", "스몰"),
    Message::new("Normal", "노멀"),
    Message::new("Medium", "중간"),
    Message::new("Large", "라지"),
    Message::new("X-Large", "X-라지"),
];

pub(crate) fn track_height(locale: Locale, size: &str) -> String {
    sentence!(locale, "Track height · {size}", "트랙 높이 · {size}")
}

pub(crate) fn actions(locale: Locale, tool: &str) -> String {
    sentence!(locale, "Clip actions · {tool}", "클립 작업 · {tool}")
}

pub(crate) fn snap_mode(locale: Locale, adaptive: bool, grid: Grid) -> String {
    let fraction = grid.label();
    if adaptive {
        sentence!(locale, "Adaptive · {fraction}", "어댑티브 · {fraction}")
    } else {
        sentence!(locale, "Grid · {fraction}", "격자 · {fraction}")
    }
}

pub(crate) fn compact_tool(locale: Locale, tool: &str, snap: Option<Grid>) -> String {
    if let Some(grid) = snap {
        format!("{tool} · {}", grid.label())
    } else {
        sentence!(locale, "{tool} · Free", "{tool} · 스냅 끔")
    }
}

pub(crate) fn selected_clips(locale: Locale, count: usize) -> String {
    match locale {
        Locale::En if count == 1 => format!("{count} clip selected"),
        Locale::En => format!("{count} clips selected"),
        Locale::Ko => format!("클립 {count}개 선택"),
    }
}

pub(crate) fn selected_range(
    locale: Locale,
    tracks: usize,
    range: &Range<Time>,
    tempo: &TempoMap,
) -> String {
    let time = time_bounds(range, tempo);
    match locale {
        Locale::En if tracks == 1 => format!("{tracks} track · {time}"),
        Locale::En => format!("{tracks} tracks · {time}"),
        Locale::Ko => format!("트랙 {tracks}개 · {time}"),
    }
}

pub(crate) fn destination_time(locale: Locale, range: &Range<Time>, tempo: &TempoMap) -> String {
    sentence!(
        locale,
        "Destination · {}",
        "대상 위치 · {}",
        time_bounds(range, tempo)
    )
}

pub(crate) fn time_bounds(range: &Range<Time>, tempo: &TempoMap) -> String {
    let position = |time: Time| {
        let beat = tempo.beat_at(time);
        let position_unit = Grid::Sixteenth.beats();
        let steps = (beat / position_unit).round() as usize;
        let bar = bar_position(steps / 16 + 1, steps / 4 % 4 + 1, steps % 4 + 1);
        if tempo.time_at(steps as f64 * position_unit) == Ok(time) {
            bar
        } else {
            let elapsed = elapsed_time(Duration::from_secs_f64(time.seconds()));
            format!("{bar} ({elapsed})")
        }
    };
    format!("{}–{}", position(range.start), position(range.end))
}

pub(crate) fn edit_error(locale: Locale, error: &foil_project::session::EditError) -> String {
    use foil_project::session::EditError;
    match error {
        EditError::InvalidSource(path) => sentence!(
            locale,
            "Unsupported or invalid WAV metadata: {}",
            "지원되는 WAV 파일을 선택하세요.\n{}",
            display_path(path)
        ),
        EditError::TimeOverflow(path) => sentence!(
            locale,
            "The WAV would extend beyond the supported project length: {}",
            "WAV가 지원되는 곡 길이를 초과합니다.\n{}",
            display_path(path)
        ),
        EditError::Overlap(path) => sentence!(
            locale,
            "{} overlaps a clip on the target track; import to a new track instead",
            "이 파일은 대상 트랙의 클립과 겹칩니다. 새 트랙으로 가져오세요.\n{}",
            display_path(path)
        ),
        EditError::MediaMismatch(path) => sentence!(
            locale,
            "{} has a different length, sample rate or channel count than the original",
            "원본과 길이, 샘플 레이트 또는 채널 수가 다릅니다.\n{}",
            display_path(path)
        ),
        _ if locale == Locale::En => error.to_string(),
        EditError::Invalid => "편집 대상 또는 값이 올바르지 않습니다.".into(),
        EditError::Unavailable => "이 편집은 사용할 수 없습니다.".into(),
        EditError::Blocked(_) => "현재 믹스의 라우팅 상태로 인해 제안을 적용할 수 없습니다.".into(),
        EditError::EmptyImport => "가져올 WAV 파일을 하나 이상 선택하세요.".into(),
        EditError::StaleImport => "파일을 확인하는 동안 프로젝트가 변경되었습니다.".into(),
        EditError::InvalidTarget(_) => {
            "지정한 트랙으로 가져올 수 없습니다. 다른 트랙을 선택하세요.".into()
        }
        EditError::TrackLimit { required, limit } => {
            format!("오디오 트랙이 {required}개 필요하지만 최대 {limit}개까지 사용할 수 있습니다.")
        }
        EditError::StaleRecording => {
            "녹음 중 프로젝트가 변경되었습니다. 녹음 파일을 적용하지 않았습니다.".into()
        }
        EditError::EmptyRecording => "녹음할 오디오 트랙을 하나 이상 선택하세요.".into(),
        EditError::InvalidRecordingTrack(_) => {
            "녹음 트랙을 사용할 수 없거나 중복 선택했습니다.".into()
        }
        EditError::StaleComp => "프로젝트가 변경되었습니다. 테이크를 다시 선택하세요.".into(),
        EditError::LinkedOriginal => "원본 레인을 선택하기 전에 트랙 연결을 해제하세요.".into(),
        EditError::LinkedComp {
            track,
            ordinal,
            start,
            end,
            ..
        } => format!(
            "{track}의 테이크 {ordinal}을 {:.3}~{:.3}초 범위에 적용할 수 없습니다. 범위를 줄이거나 트랙 연결을 해제하세요.",
            start.seconds(),
            end.seconds()
        ),
        EditError::CompBounds => "테이크 안에서 범위를 선택하세요.".into(),
        EditError::OfflineTake => {
            "테이크를 찾을 수 없습니다. 컴프를 편집하기 전에 원본 파일을 지정하세요.".into()
        }
        EditError::StaleClipEdit => "프로젝트가 변경되었습니다. 클립을 다시 선택하세요.".into(),
        EditError::StaleMidiEdit => {
            "프로젝트가 변경되었습니다. MIDI 편집을 다시 준비하세요.".into()
        }
        EditError::StaleProposal => {
            "프로젝트 또는 제안이 변경되었습니다. 변경 사항을 다시 비교하세요.".into()
        }
        EditError::ProposalPermission => {
            "현재 권한 또는 믹스 상태에서는 이 제안을 적용할 수 없습니다.".into()
        }
        EditError::ProposalBounds => "제안 또는 MIDI 제어 효과가 승인된 범위를 벗어납니다.".into(),
        EditError::ProposalLocked => "제안이 잠긴 음악에 영향을 줍니다.".into(),
        EditError::InvalidMidi => "MIDI 이벤트, 클립, 트랙 또는 템포가 올바르지 않습니다.".into(),
        EditError::MidiOverlap => "같은 트랙의 MIDI 클립은 서로 겹칠 수 없습니다.".into(),
        EditError::StaleAutomation => "프로젝트가 변경되었습니다. 자동화를 다시 편집하세요.".into(),
        EditError::AutomationReadOnly => "기본값을 편집하려면 자동화 읽기를 끄세요.".into(),
        EditError::StaleRouting => {
            "프로젝트가 변경되었습니다. 라우팅 편집을 다시 준비하세요.".into()
        }
        EditError::RoutingChannel(_) => "선택한 라우팅 채널을 사용할 수 없습니다.".into(),
        EditError::RoutingDevice => "선택한 채널에 해당 인서트가 없습니다.".into(),
        EditError::RoutingIndex => "채널 안에서 인서트 위치를 선택하세요.".into(),
        EditError::InvalidAudioUnit => "Audio Unit 식별 정보나 이름이 올바르지 않습니다.".into(),
        EditError::AudioUnitStateSize => {
            "Audio Unit 설정이 지원되는 저장 크기를 초과합니다.".into()
        }
        EditError::ReturnLimit(limit) => {
            format!("FX 리턴은 최대 {limit}개까지 추가할 수 있습니다.")
        }
        EditError::InvalidSend => "센드는 소스 트랙에서 FX 리턴으로만 연결할 수 있습니다.".into(),
        EditError::DuplicateSend => "이미 연결된 센드입니다.".into(),
        EditError::MissingSend => "해당 센드가 더 이상 연결되어 있지 않습니다.".into(),
        EditError::StaleRelink => "프로젝트가 변경되었습니다. 파일을 다시 찾으세요.".into(),
        EditError::ClipboardUnavailable => {
            "복사한 오디오를 사용할 수 없습니다. 가져온 파일을 복원하거나 다시 복사하세요.".into()
        }
        EditError::EmptySelection => "오디오 클립이나 오디오가 있는 범위를 선택하세요.".into(),
        EditError::TrackBounds => {
            "선택한 내용을 놓을 수 있는 기존 오디오 트랙을 선택하세요.".into()
        }
        EditError::ClipBounds => "클립을 소스 범위 안에서 곡 시작 이후에 배치하세요.".into(),
        EditError::FadeBounds => "두 페이드의 길이 합계는 WAV 클립 길이 이하여야 합니다.".into(),
        EditError::CrossfadeBoundary => "같은 트랙에서 맞닿은 WAV 클립 두 개를 선택하세요.".into(),
        EditError::CrossfadeLimit { maximum } => {
            format!(
                "이 경계에서 크로스페이드를 최대 {:.3}ms까지 설정할 수 있습니다.",
                maximum.seconds() * 1000.0
            )
        }
        EditError::Exhausted => "프로젝트에서 더 이상 편집 ID를 발급할 수 없습니다.".into(),
    }
}

pub(crate) fn replacement_impact(locale: Locale, clips: usize, tracks: usize) -> String {
    let clip = if clips == 1 { "clip" } else { "clips" };
    let track = if tracks == 1 { "track" } else { "tracks" };
    match locale {
        Locale::En => format!(
            "{clips} {clip} on {tracks} {track} will be shortened or removed. Source files stay unchanged."
        ),
        Locale::Ko => format!(
            "트랙 {tracks}개의 클립 {clips}개를 줄이거나 제거합니다. 원본 파일은 변경하지 않습니다."
        ),
    }
}
