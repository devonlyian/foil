use super::{Locale, Message, catalog, display_path, sentence};

use std::{ops::Range, time::Duration};

use foil_project::time::{TempoMap, Time};

use super::transport::{elapsed_time, loop_position, step_pulse};
use crate::timeline::Grid;

catalog! { "clip_edit":
    pub(crate) const POINTER = "Pointer", "포인터";
    pub(crate) const RANGE = "Range", "범위";
    pub(crate) const SPLIT = "Split", "나누기";
    pub(crate) const ERASER = "Eraser", "지우개";
    pub(crate) const PAINT = "Paint", "그리기";
    pub(crate) const GRID_SIZE = "Grid size", "그리드 간격";
    pub(crate) const RULER_UNIT = "Ruler", "눈금자";
    pub(crate) const BARS = "Bars", "마디";
    pub(crate) const SECONDS = "Seconds", "초";
    pub(crate) const SNAP_MODE = "Snap mode", "스냅 기준";
    pub(crate) const GRID = "Grid", "격자";
    pub(crate) const ADAPTIVE = "Adaptive", "어댑티브";
    pub(crate) const TRACK_HEIGHT = "Track height", "트랙 높이";
    pub(crate) const TRACK_ACTIONS = "Track actions", "트랙 작업";
    pub(crate) const SPLIT_AT_CURSOR = "Split at cursor", "커서 위치에서 나누기";
    pub(crate) const SPLIT_RANGE = "Split range", "범위 경계에서 나누기";
    pub(crate) const DUPLICATE = "Duplicate", "복제";
    pub(crate) const COPY = "Copy", "복사";
    pub(crate) const PASTE = "Paste", "붙여넣기";
    pub(crate) const DELETE = "Delete", "삭제";
    pub(crate) const MOVE_TRIM = "Move and trim", "이동 및 트리밍";
    pub(crate) const MOVE_EARLIER = "Move earlier", "앞으로 이동";
    pub(crate) const MOVE_LATER = "Move later", "뒤로 이동";
    pub(crate) const MOVE_ABOVE = "Move to track above", "위 트랙으로 이동";
    pub(crate) const MOVE_BELOW = "Move to track below", "아래 트랙으로 이동";
    pub(crate) const TRIM_START = "Trim start to cursor", "시작을 커서까지 자르기";
    pub(crate) const TRIM_END = "Trim end to cursor", "끝을 커서까지 자르기";
    pub(crate) const SNAP = "Snap", "스냅";
    pub(crate) const ZOOM_IN = "Zoom in", "확대";
    pub(crate) const ZOOM_OUT = "Zoom out", "축소";
    pub(crate) const RESET_ZOOM = "Reset zoom", "확대/축소 초기화";
    pub(crate) const ACTIONS_TOOLTIP = "Clip editing and zoom", "클립 편집 및 확대/축소";
    pub(crate) const REPLACE_TITLE = "Replace overlapping audio?", "겹치는 오디오를 교체할까요?";
    pub(crate) const FADE_IMPACT_TITLE = "Change existing fades?", "기존 페이드를 바꿀까요?";
    pub(crate) const APPLY_EDIT = "Apply edit", "편집 적용";
    pub(crate) const REPLACE_RANGE =
        "Empty parts of the range also replace audio.",
        "범위 내의 빈 부분도 기존 오디오를 교체합니다.";
    pub(crate) const CANCEL = "Cancel", "취소";
    pub(crate) const REPLACE = "Replace", "교체";
    pub(crate) const SIZE_MINIMAL = "Minimal", "미니멀";
    pub(crate) const SIZE_OVERVIEW = "Overview", "오버뷰";
    pub(crate) const SIZE_TINY = "Tiny", "극소";
    pub(crate) const SIZE_SMALL = "Small", "스몰";
    pub(crate) const SIZE_NORMAL = "Normal", "노멀";
    pub(crate) const SIZE_MEDIUM = "Medium", "중간";
    pub(crate) const SIZE_LARGE = "Large", "라지";
    pub(crate) const SIZE_EXTRA_LARGE = "X-Large", "X-라지";
    pub(crate) const TRACK_HEIGHT_VALUE = "Track height · {size}", "트랙 높이 · {size}";
    pub(crate) const CLIP_ACTIONS = "Clip actions · {tool}", "클립 작업 · {tool}";
    pub(crate) const ADAPTIVE_GRID = "Adaptive · {fraction}", "어댑티브 · {fraction}";
    pub(crate) const FIXED_GRID = "Grid · {fraction}", "격자 · {fraction}";
    pub(crate) const TOOL_SNAP_OFF = "{tool} · Free", "{tool} · 스냅 끔";
    pub(crate) const SELECTED_CLIPS_ONE = "{count} clip selected", "클립 {count}개 선택";
    pub(crate) const SELECTED_CLIPS_MANY = "{count} clips selected", "클립 {count}개 선택";
    pub(crate) const SELECTED_RANGE_ONE = "{tracks} track · {time}", "트랙 {tracks}개 · {time}";
    pub(crate) const SELECTED_RANGE_MANY = "{tracks} tracks · {time}", "트랙 {tracks}개 · {time}";
    pub(crate) const DESTINATION = "Destination · {time}", "대상 위치 · {time}";
    pub(crate) const INVALID_SOURCE =
        "Unsupported or invalid WAV metadata: {path}",
        "지원되는 WAV 파일을 선택하세요.\n{path}";
    pub(crate) const TIME_OVERFLOW =
        "The WAV would extend beyond the supported project length: {path}",
        "WAV가 지원되는 곡 길이를 초과합니다.\n{path}";
    pub(crate) const IMPORT_OVERLAP =
        "{path} overlaps a clip on the target track; import to a new track instead",
        "이 파일은 대상 트랙의 클립과 겹칩니다. 새 트랙으로 가져오세요.\n{path}";
    pub(crate) const MEDIA_MISMATCH =
        "{path} has a different length, sample rate or channel count than the original",
        "원본과 길이, 샘플 레이트 또는 채널 수가 다릅니다.\n{path}";
    pub(crate) const INVALID_EDIT =
        "Invalid edit target or value",
        "편집 대상 또는 값이 올바르지 않습니다.";
    pub(crate) const EDIT_UNAVAILABLE = "This edit is unavailable", "이 편집은 사용할 수 없습니다.";
    pub(crate) const PROPOSAL_BLOCKED =
        "The active mix blocks this proposal.",
        "현재 믹스의 라우팅 상태로 인해 제안을 적용할 수 없습니다.";
    pub(crate) const EMPTY_IMPORT =
        "Select at least one WAV file",
        "가져올 WAV 파일을 하나 이상 선택하세요.";
    pub(crate) const STALE_IMPORT =
        "The project changed while files were being checked",
        "파일을 확인하는 동안 프로젝트가 변경되었습니다.";
    pub(crate) const IMPORT_TARGET_UNAVAILABLE =
        "The selected import track is unavailable",
        "지정한 트랙으로 가져올 수 없습니다. 다른 트랙을 선택하세요.";
    const TIMING_FADE =
        "The fade between {left} and {right} no longer fits. Shorten it before changing the timing.",
        "{left}~{right} 사이의 페이드가 너무 깁니다. 페이드를 줄인 뒤 템포를 바꾸세요.";
    const STRETCH_RANGE =
        "Clip {clip} cannot stretch this far. Choose a closer tempo or Follow.",
        "{clip} 클립의 길이 조정 범위를 벗어났습니다. 더 가까운 템포나 시작만 따라가기를 선택하세요.";
    const FIT_PRECISION =
        "The playback speed cannot place the end within one frame. Choose a nearby end or split the clip.",
        "재생 속도 조절로 끝 위치를 한 프레임 이내로 맞출 수 없습니다. 가까운 끝 위치를 선택하거나 클립을 나누세요.";
    const TOO_MANY_LAYERS =
        "Too many simultaneous audio layers on {track}. Turn off Play overlaps or move a clip.",
        "{track} 트랙에서 동시에 재생할 수 있는 오디오 수를 초과했습니다. 겹친 오디오 함께 재생을 끄거나 클립을 옮기세요.";
    pub(crate) const IMPORT_TRACK_LIMIT =
        "The import would require {required} source tracks; the limit is {limit}",
        "오디오 트랙이 {required}개 필요하지만 최대 {limit}개까지 사용할 수 있습니다.";
    pub(crate) const STALE_RECORDING =
        "The project changed while recording. The recorded files were not applied.",
        "녹음 중 프로젝트가 변경되었습니다. 녹음 파일을 적용하지 않았습니다.";
    pub(crate) const NO_RECORDING_TRACK =
        "Choose at least one audio track to record.",
        "녹음할 오디오 트랙을 하나 이상 선택하세요.";
    pub(crate) const RECORDING_TRACK_UNAVAILABLE =
        "The recording track is unavailable or selected more than once.",
        "녹음 트랙을 사용할 수 없거나 중복 선택했습니다.";
    pub(crate) const STALE_COMP =
        "The project changed. Select the take again.",
        "프로젝트가 변경되었습니다. 테이크를 다시 선택하세요.";
    pub(crate) const LINKED_ORIGINAL =
        "Unlink the tracks before selecting an Original lane.",
        "원본 레인을 선택하기 전에 트랙 연결을 해제하세요.";
    pub(crate) const LINKED_COMP =
        "Take {ordinal} on {track} can’t be used for {start}–{end} s. Shorten the range or unlink the tracks.",
        "{track}의 테이크 {ordinal}을 {start}~{end}초 범위에 적용할 수 없습니다. 범위를 줄이거나 트랙 연결을 해제하세요.";
    pub(crate) const COMP_BOUNDS =
        "Keep the selection inside the take.",
        "테이크 안에서 범위를 선택하세요.";
    pub(crate) const OFFLINE_TAKE =
        "The take is missing. Locate its source before editing the comp.",
        "테이크를 찾을 수 없습니다. 컴프를 편집하기 전에 원본 파일을 지정하세요.";
    pub(crate) const STALE_CLIP_EDIT =
        "The project changed. Select the clips again.",
        "프로젝트가 변경되었습니다. 클립을 다시 선택하세요.";
    pub(crate) const STALE_MIDI_EDIT =
        "The project changed. Prepare the MIDI edit again.",
        "프로젝트가 변경되었습니다. MIDI 편집을 다시 준비하세요.";
    pub(crate) const STALE_PROPOSAL =
        "The project or proposal changed. Compare the changes again.",
        "프로젝트 또는 제안이 변경되었습니다. 변경 사항을 다시 비교하세요.";
    pub(crate) const PROPOSAL_PERMISSION =
        "The current permissions or mix do not allow this proposal.",
        "현재 권한 또는 믹스 상태에서는 이 제안을 적용할 수 없습니다.";
    pub(crate) const PROPOSAL_BOUNDS =
        "A proposed change or its MIDI control effect goes outside the approved range.",
        "제안 또는 MIDI 제어 효과가 승인된 범위를 벗어납니다.";
    pub(crate) const PROPOSAL_LOCKED =
        "A proposed change would affect locked music.",
        "제안이 잠긴 음악에 영향을 줍니다.";
    pub(crate) const INVALID_MIDI =
        "Invalid MIDI event, clip, track, or tempo",
        "MIDI 이벤트, 클립, 트랙 또는 템포가 올바르지 않습니다.";
    pub(crate) const MIDI_OVERLAP =
        "MIDI clips on the same track must not overlap",
        "같은 트랙의 MIDI 클립은 서로 겹칠 수 없습니다.";
    pub(crate) const STALE_AUTOMATION =
        "The project changed. Edit the automation again.",
        "프로젝트가 변경되었습니다. 자동화를 다시 편집하세요.";
    pub(crate) const AUTOMATION_READ_ONLY =
        "Turn off automation read to edit the base value.",
        "기본값을 편집하려면 자동화 읽기를 끄세요.";
    pub(crate) const STALE_ROUTING =
        "The project changed. Prepare the routing edit again.",
        "프로젝트가 변경되었습니다. 라우팅 편집을 다시 준비하세요.";
    pub(crate) const ROUTING_CHANNEL_UNAVAILABLE =
        "The routing channel is unavailable.",
        "선택한 라우팅 채널을 사용할 수 없습니다.";
    pub(crate) const MISSING_INSERT =
        "The insert is no longer on the selected channel.",
        "선택한 채널에 해당 인서트가 없습니다.";
    pub(crate) const INSERT_POSITION =
        "Choose an existing insert position in this channel.",
        "채널 안에서 인서트 위치를 선택하세요.";
    pub(crate) const INVALID_AUDIO_UNIT =
        "Invalid plug-in identity or display name.",
        "플러그인 식별 정보나 이름이 올바르지 않습니다.";
    pub(crate) const AUDIO_UNIT_STATE_SIZE =
        "The plug-in settings exceed the supported size.",
        "플러그인 설정이 지원되는 저장 크기를 초과합니다.";
    const AUTOMATION_LIMIT =
        "A plug-in can have at most {limit} automated parameters. Delete one of its curves first.",
        "플러그인 하나에서 최대 {limit}개의 파라미터를 자동화할 수 있습니다. 먼저 곡선 하나를 삭제하세요.";
    pub(crate) const RETURN_LIMIT =
        "The project can contain at most {limit} FX returns.",
        "FX 리턴은 최대 {limit}개까지 추가할 수 있습니다.";
    pub(crate) const INVALID_SEND =
        "Sends must connect an existing track or group to an existing FX return.",
        "센드는 기존 트랙이나 그룹과 FX 리턴을 연결해야 합니다.";
    pub(crate) const ROUTING_CYCLE =
        "That routing would feed a channel back into itself.",
        "이 라우팅은 채널 신호가 자기 자신으로 되돌아옵니다.";
    pub(crate) const GROUP_LIMIT =
        "The project can contain at most {limit} groups.",
        "그룹은 최대 {limit}개까지 추가할 수 있습니다.";
    pub(crate) const INVALID_OUTPUT =
        "A channel can output only to Master or a group.",
        "채널 출력은 마스터나 그룹만 선택할 수 있습니다.";
    pub(crate) const INVALID_SIDECHAIN =
        "This effect can’t use that sidechain source.",
        "이 이펙트에는 해당 사이드체인 소스를 사용할 수 없습니다.";
    pub(crate) const MIXED_PRINT_CHANNELS =
        "This track mixes mono and stereo clips. Select clips with the same number of channels, or put them on separate tracks.",
        "이 트랙에는 모노와 스테레오 클립이 섞여 있습니다. 채널 수가 같은 클립만 선택하거나 트랙을 나누세요.";
    pub(crate) const SPLIT_PRINT_SELECTION =
        "Select the intervening clips and both sides of crossfades.",
        "사이에 있는 클립과 크로스페이드 양쪽을 모두 선택하세요.";
    pub(crate) const MUTED_PART =
        "Some of the selected parts are muted. Unmute them before bouncing.",
        "선택한 파트 중 음소거된 것이 있습니다. 음소거를 해제한 뒤 바운스하세요.";
    pub(crate) const PRINT_SENDS =
        "This instrument feeds a pre-fader send or a sidechain, which its bounced parts could not. Bounce the track to a new track instead.",
        "이 악기는 프리 페이더 센드나 사이드체인에 쓰여 파트만 바운스할 수 없습니다. 트랙 전체를 새 트랙으로 바운스하세요.";
    pub(crate) const STALE_PRINT =
        "The song changed. Render again.",
        "곡이 바뀌었습니다. 다시 렌더하세요.";
    pub(crate) const FROZEN_TRACK =
        "This track is frozen. Unfreeze it to change its instrument, inserts or takes.",
        "프리즈된 트랙입니다. 악기, 인서트, 테이크를 바꾸려면 프리즈를 해제하세요.";
    pub(crate) const PRINT_DEPENDENCY =
        "The original of a frozen track needs this channel. Unfreeze that track first.",
        "프리즈된 트랙의 원본에 이 채널이 필요합니다. 그 트랙의 프리즈를 먼저 해제하세요.";
    pub(crate) const SHARED_TAKES =
        "Clips on different tracks share the takes of this track. Keep the clips of a take on its own track before freezing.",
        "이 트랙의 테이크를 다른 트랙의 클립도 쓰고 있습니다. 테이크의 클립을 원래 트랙으로 모은 뒤 프리즈하세요.";
    pub(crate) const OFFLINE_ORIGINAL =
        "The original audio of this track is missing. Locate it from the Project menu before unfreezing.",
        "이 트랙의 원본 오디오를 찾을 수 없습니다. 프로젝트 메뉴에서 파일 위치를 지정한 뒤 프리즈를 해제하세요.";
    pub(crate) const MASTERING_LIMITER =
        "The limiter at the end of mastering cannot be moved, removed or bypassed.",
        "마스터링 마지막의 리미터는 옮기거나 제거하거나 바이패스할 수 없습니다.";
    pub(crate) const DUPLICATE_SEND =
        "These channels are already connected.",
        "이미 연결된 센드입니다.";
    pub(crate) const MISSING_SEND =
        "The send is no longer connected.",
        "해당 센드가 더 이상 연결되어 있지 않습니다.";
    pub(crate) const STALE_RELINK =
        "The project changed. Locate the files again.",
        "프로젝트가 변경되었습니다. 파일을 다시 찾으세요.";
    pub(crate) const CLIPBOARD_UNAVAILABLE =
        "Copied audio is unavailable. Restore the import or copy again.",
        "복사한 오디오를 사용할 수 없습니다. 가져온 파일을 복원하거나 다시 복사하세요.";
    pub(crate) const EMPTY_SELECTION =
        "Select audio clips or a range containing audio.",
        "오디오 클립이나 오디오가 있는 범위를 선택하세요.";
    pub(crate) const TRACK_BOUNDS =
        "Choose existing audio tracks with room for the selection.",
        "선택한 내용을 놓을 수 있는 기존 오디오 트랙을 선택하세요.";
    pub(crate) const CLIP_BOUNDS =
        "Keep the clip inside the source and after project start.",
        "클립을 소스 범위 안에서 곡 시작 이후에 배치하세요.";
    pub(crate) const FADE_BOUNDS =
        "The two fades must fit inside the WAV clip.",
        "두 페이드의 길이 합계는 WAV 클립 길이 이하여야 합니다.";
    pub(crate) const CROSSFADE_BOUNDARY =
        "Choose two touching WAV clips on the same track.",
        "같은 트랙에서 맞닿은 WAV 클립 두 개를 선택하세요.";
    pub(crate) const CROSSFADE_LIMIT =
        "The crossfade can be at most {maximum} ms at this boundary.",
        "이 경계에서 크로스페이드를 최대 {maximum}ms까지 설정할 수 있습니다.";
    pub(crate) const INVALID_TIMING =
        "Use a valid tempo, time signature, and position",
        "템포, 박자, 위치를 올바르게 지정하세요.";
    pub(crate) const STALE_TIMING =
        "The project changed. Edit the tempo, time signature, or markers again.",
        "프로젝트가 변경되었습니다. 템포, 박자, 마커를 다시 편집하세요.";
    pub(crate) const INVALID_MARKER =
        "Markers need their own positions and names of 1 to 128 characters",
        "마커는 서로 다른 위치에 두고 이름을 1~128자로 입력하세요.";
    pub(crate) const IDS_EXHAUSTED =
        "The project has exhausted its edit identifiers",
        "프로젝트에서 더 이상 편집 ID를 발급할 수 없습니다.";
    pub(crate) const REPLACEMENT_CLIP_ON_TRACK =
        "{clips} clip on {tracks} track will be shortened or removed. Source files stay unchanged.",
        "트랙 {tracks}개의 클립 {clips}개를 줄이거나 제거합니다. 원본 파일은 변경하지 않습니다.";
    pub(crate) const REPLACEMENT_CLIP_ON_TRACKS =
        "{clips} clip on {tracks} tracks will be shortened or removed. Source files stay unchanged.",
        "트랙 {tracks}개의 클립 {clips}개를 줄이거나 제거합니다. 원본 파일은 변경하지 않습니다.";
    pub(crate) const REPLACEMENT_CLIPS_ON_TRACK =
        "{clips} clips on {tracks} track will be shortened or removed. Source files stay unchanged.",
        "트랙 {tracks}개의 클립 {clips}개를 줄이거나 제거합니다. 원본 파일은 변경하지 않습니다.";
    pub(crate) const REPLACEMENT_CLIPS_ON_TRACKS =
        "{clips} clips on {tracks} tracks will be shortened or removed. Source files stay unchanged.",
        "트랙 {tracks}개의 클립 {clips}개를 줄이거나 제거합니다. 원본 파일은 변경하지 않습니다.";
}

/// Track size names in `Panels::LANE_HEIGHTS` order, as in Studio Pro.
pub(crate) const TRACK_SIZES: [Message; 8] = [
    SIZE_MINIMAL,
    SIZE_OVERVIEW,
    SIZE_TINY,
    SIZE_SMALL,
    SIZE_NORMAL,
    SIZE_MEDIUM,
    SIZE_LARGE,
    SIZE_EXTRA_LARGE,
];

pub(crate) fn track_height(locale: Locale, size: &str) -> String {
    sentence!(locale, TRACK_HEIGHT_VALUE, size)
}

pub(crate) fn actions(locale: Locale, tool: &str) -> String {
    sentence!(locale, CLIP_ACTIONS, tool)
}

pub(crate) fn snap_mode(locale: Locale, adaptive: bool, grid: Grid) -> String {
    let fraction = grid.label();
    if adaptive {
        sentence!(locale, ADAPTIVE_GRID, fraction)
    } else {
        sentence!(locale, FIXED_GRID, fraction)
    }
}

pub(crate) fn compact_tool(locale: Locale, tool: &str, snap: Option<Grid>) -> String {
    if let Some(grid) = snap {
        format!("{tool} · {}", grid.label())
    } else {
        sentence!(locale, TOOL_SNAP_OFF, tool)
    }
}

pub(crate) fn selected_clips(locale: Locale, count: usize) -> String {
    if count == 1 {
        sentence!(locale, SELECTED_CLIPS_ONE, count)
    } else {
        sentence!(locale, SELECTED_CLIPS_MANY, count)
    }
}

pub(crate) fn selected_range(
    locale: Locale,
    tracks: usize,
    range: &Range<Time>,
    tempo: &TempoMap,
) -> String {
    let time = time_bounds(range, tempo);
    if tracks == 1 {
        sentence!(locale, SELECTED_RANGE_ONE, tracks, time)
    } else {
        sentence!(locale, SELECTED_RANGE_MANY, tracks, time)
    }
}

pub(crate) fn destination_time(locale: Locale, range: &Range<Time>, tempo: &TempoMap) -> String {
    sentence!(locale, DESTINATION, time = time_bounds(range, tempo))
}

pub(crate) fn time_bounds(range: &Range<Time>, tempo: &TempoMap) -> String {
    let position = |time: Time| {
        let beat = tempo.beat_at(time);
        let bar = loop_position(tempo, beat);
        if tempo.time_at_pulse(step_pulse(tempo, beat)) == Ok(time) {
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
    let message = match error {
        EditError::InvalidSource(path) => {
            return sentence!(locale, INVALID_SOURCE, path = display_path(path));
        }
        EditError::TimeOverflow(path) => {
            return sentence!(locale, TIME_OVERFLOW, path = display_path(path));
        }
        EditError::Overlap(path) => {
            return sentence!(locale, IMPORT_OVERLAP, path = display_path(path));
        }
        EditError::MediaMismatch(path) => {
            return sentence!(locale, MEDIA_MISMATCH, path = display_path(path));
        }
        EditError::TimingFade(a, b) => {
            return sentence!(
                locale,
                TIMING_FADE,
                left = format_args!("{a:?}"),
                right = format_args!("{b:?}")
            );
        }
        EditError::StretchRange(id) => {
            return sentence!(locale, STRETCH_RANGE, clip = format_args!("{id:?}"));
        }
        EditError::TooManyLayers(channel) => {
            return sentence!(locale, TOO_MANY_LAYERS, track = format_args!("{channel:?}"));
        }
        // Built-in English is the error's own text, which also names internal ids.
        _ if locale == Locale::En => return error.to_string(),
        EditError::TrackLimit { required, limit } => {
            return sentence!(locale, IMPORT_TRACK_LIMIT, required, limit);
        }
        EditError::LinkedComp {
            track,
            ordinal,
            start,
            end,
            ..
        } => {
            return sentence!(
                locale,
                LINKED_COMP,
                track,
                ordinal,
                start = format_args!("{:.3}", start.seconds()),
                end = format_args!("{:.3}", end.seconds()),
            );
        }
        EditError::AutomationLimit(limit) => return sentence!(locale, AUTOMATION_LIMIT, limit),
        EditError::ReturnLimit(limit) => return sentence!(locale, RETURN_LIMIT, limit),
        EditError::GroupLimit(limit) => return sentence!(locale, GROUP_LIMIT, limit),
        EditError::RoutingCycle => ROUTING_CYCLE,
        EditError::InvalidOutput => INVALID_OUTPUT,
        EditError::InvalidSidechain => INVALID_SIDECHAIN,
        EditError::MasteringLimiter => MASTERING_LIMITER,
        EditError::MixedPrintChannels(_) => MIXED_PRINT_CHANNELS,
        EditError::StalePrint => STALE_PRINT,
        EditError::SplitPrintSelection(_) => SPLIT_PRINT_SELECTION,
        EditError::MutedPart(_) => MUTED_PART,
        EditError::PrintSends(_) => PRINT_SENDS,
        EditError::FrozenTrack(_) => FROZEN_TRACK,
        EditError::PrintDependency(_) => PRINT_DEPENDENCY,
        EditError::SharedTakes(_) => SHARED_TAKES,
        EditError::OfflineOriginal(_) => OFFLINE_ORIGINAL,
        EditError::CrossfadeLimit { maximum } => {
            return sentence!(
                locale,
                CROSSFADE_LIMIT,
                maximum = format_args!("{:.3}", maximum.seconds() * 1000.0),
            );
        }
        EditError::Invalid => INVALID_EDIT,
        EditError::Unavailable => EDIT_UNAVAILABLE,
        EditError::Blocked(_) => PROPOSAL_BLOCKED,
        EditError::EmptyImport => EMPTY_IMPORT,
        EditError::StaleImport => STALE_IMPORT,
        EditError::InvalidTarget(_) => IMPORT_TARGET_UNAVAILABLE,
        EditError::StaleRecording => STALE_RECORDING,
        EditError::EmptyRecording => NO_RECORDING_TRACK,
        EditError::InvalidRecordingTrack(_) => RECORDING_TRACK_UNAVAILABLE,
        EditError::StaleComp => STALE_COMP,
        EditError::LinkedOriginal => LINKED_ORIGINAL,
        EditError::CompBounds => COMP_BOUNDS,
        EditError::OfflineTake => OFFLINE_TAKE,
        EditError::StaleClipEdit => STALE_CLIP_EDIT,
        EditError::StaleMidiEdit => STALE_MIDI_EDIT,
        EditError::StaleProposal => STALE_PROPOSAL,
        EditError::ProposalPermission => PROPOSAL_PERMISSION,
        EditError::ProposalBounds => PROPOSAL_BOUNDS,
        EditError::ProposalLocked => PROPOSAL_LOCKED,
        EditError::InvalidMidi => INVALID_MIDI,
        EditError::MidiOverlap => MIDI_OVERLAP,
        EditError::StaleAutomation => STALE_AUTOMATION,
        EditError::AutomationReadOnly => AUTOMATION_READ_ONLY,
        EditError::StaleRouting => STALE_ROUTING,
        EditError::RoutingChannel(_) => ROUTING_CHANNEL_UNAVAILABLE,
        EditError::RoutingDevice => MISSING_INSERT,
        EditError::RoutingIndex => INSERT_POSITION,
        EditError::InvalidPlugin => INVALID_AUDIO_UNIT,
        EditError::PluginStateSize => AUDIO_UNIT_STATE_SIZE,
        EditError::InvalidSend => INVALID_SEND,
        EditError::DuplicateSend => DUPLICATE_SEND,
        EditError::MissingSend => MISSING_SEND,
        EditError::StaleRelink => STALE_RELINK,
        EditError::ClipboardUnavailable => CLIPBOARD_UNAVAILABLE,
        EditError::EmptySelection => EMPTY_SELECTION,
        EditError::TrackBounds => TRACK_BOUNDS,
        EditError::ClipBounds => CLIP_BOUNDS,
        EditError::FitPrecision => FIT_PRECISION,
        EditError::FadeBounds => FADE_BOUNDS,
        EditError::CrossfadeBoundary => CROSSFADE_BOUNDARY,
        EditError::Exhausted => IDS_EXHAUSTED,
        EditError::InvalidTiming(_) => INVALID_TIMING,
        EditError::StaleTiming => STALE_TIMING,
        EditError::InvalidMarker => INVALID_MARKER,
    };
    message.in_locale(locale).into()
}

pub(crate) fn replacement_impact(locale: Locale, clips: usize, tracks: usize) -> String {
    match (clips == 1, tracks == 1) {
        (true, true) => sentence!(locale, REPLACEMENT_CLIP_ON_TRACK, clips, tracks),
        (true, false) => sentence!(locale, REPLACEMENT_CLIP_ON_TRACKS, clips, tracks),
        (false, true) => sentence!(locale, REPLACEMENT_CLIPS_ON_TRACK, clips, tracks),
        (false, false) => sentence!(locale, REPLACEMENT_CLIPS_ON_TRACKS, clips, tracks),
    }
}
