use super::{Locale, Message, catalog, sentence};

use foil_project::{
    review::{Block, Row, Status},
    session::{EditError, automation::PluginParameter},
};

use super::clip_edit::SNAP;

catalog! { "timeline":
    pub(crate) const SCROLL = "Timeline scroll", "타임라인 스크롤";
    pub(crate) const PAN_EARLIER = "Scroll left", "왼쪽으로 스크롤";
    pub(crate) const PAN_LATER = "Scroll right", "오른쪽으로 스크롤";
    pub(crate) const TRACKS_UP = "Scroll tracks up", "트랙 위로 스크롤";
    pub(crate) const TRACKS_DOWN = "Scroll tracks down", "트랙 아래로 스크롤";
    pub(crate) const GLOBAL_MUTE = "Global mute", "전체 뮤트";
    pub(crate) const GLOBAL_SOLO = "Global solo", "전체 솔로";
    pub(crate) const ACTIVATE_ALL_INSERTS = "Activate all inserts", "모든 인서트 활성화";
    pub(crate) const WAVEFORM_ZOOM = "Waveform zoom", "파형 확대";
    pub(crate) const WAVEFORM_ZOOM_DRAG =
        "Drag up or down to enlarge waveforms without changing the audio",
        "위아래로 끌어 오디오는 그대로 두고 파형만 키웁니다";
    pub(crate) const ZOOM = "Timeline zoom", "타임라인 확대/축소";
    pub(crate) const OVERVIEW = "Arrangement Overview", "편곡 개요";
    pub(crate) const OVERVIEW_PAN =
        "Drag or use Left and Right to pan without moving the playhead",
        "드래그하거나 방향키를 눌러 뷰를 이동하세요.";
    pub(crate) const RULER = "Time ruler", "시간 눈금자";
    pub(crate) const RULER_SEEK =
        "Click to seek, use Left and Right to step, or drag vertically to zoom",
        "클릭이나 좌우 방향키로 재생 위치를 옮기고, 위아래로 드래그해 확대하거나 축소합니다.";
    pub(crate) const INTRO = "Intro", "인트로";
    pub(crate) const VERSE = "Verse", "벌스";
    pub(crate) const CHORUS = "Chorus", "코러스";
    pub(crate) const MUTE = "Mute", "음소거";
    pub(crate) const MUTE_LIFTED = "lifted by solo", "솔로 때문에 풀림";
    pub(crate) const SOLO = "Solo", "솔로";
    pub(crate) const SOLO_SAFE = "Solo safe", "솔로 보호";
    pub(crate) const SOLO_SAFE_ON_HINT =
        "Shift-click to keep it open while others are soloed",
        "Shift+클릭: 다른 채널을 솔로해도 들리게 하기";
    pub(crate) const SOLO_SAFE_OFF_HINT =
        "Shift-click to let solo silence it",
        "Shift+클릭: 다른 채널을 솔로하면 가려지게 하기";
    pub(crate) const GAIN = "Track gain", "트랙 게인";
    pub(crate) const TRACK_OPTIONS = "Track settings", "트랙 설정";
    pub(crate) const TRACK_LIST = "Track list", "트랙 목록";
    pub(crate) const AUTOMATION = "Automation", "자동화";
    pub(crate) const VOLUME_AUTOMATION = "Volume automation", "볼륨 자동화";
    pub(crate) const PAN_AUTOMATION = "Pan automation", "팬 자동화";
    pub(crate) const SELECT_AUTOMATION_TRACK =
        "Select an audio or instrument track first.",
        "먼저 오디오 또는 악기 트랙을 선택하세요.";
    pub(crate) const INVALID_AUTOMATION = "Check point order and value.", "점의 순서와 값을 확인하세요.";
    pub(crate) const AUTOMATION_READ = "Read", "읽기";
    pub(crate) const AUTOMATION_READ_ON = "Read on", "읽기 켜짐";
    pub(crate) const AUTOMATION_READ_OFF = "Read off", "읽기 꺼짐";
    pub(crate) const AUTOMATION_EMPTY = "Add a point first.", "먼저 점을 추가하세요.";
    pub(crate) const AUTOMATION_UNAVAILABLE =
        "Finish the current action before editing automation.",
        "현재 작업을 마친 뒤 자동화를 편집하세요.";
    pub(crate) const AUTOMATION_SHAPE = "Interpolation", "보간";
    pub(crate) const AUTOMATION_SHAPE_SHORT = "Shape", "보간";
    pub(crate) const AUTOMATION_NO_SEGMENT =
        "Select a point with a following segment.",
        "다음 점이 있는 구간을 선택하세요.";
    pub(crate) const AUTOMATION_LINEAR = "Linear", "직선";
    pub(crate) const AUTOMATION_SMOOTH = "Smooth", "부드럽게";
    pub(crate) const AUTOMATION_CLOSE = "Close automation lane", "자동화 레인 닫기";
    pub(crate) const AUTOMATION_PARAM = "Automation parameter", "자동화 파라미터";
    pub(crate) const AUTOMATION_BASE = "Base", "기본값";
    pub(crate) const AUTOMATION_ADD_POINT = "Add point", "점 추가";
    pub(crate) const AUTOMATION_DELETE_POINT = "Delete point", "점 삭제";
    pub(crate) const AUTOMATION_KEYS =
        "Double-click or press Enter to add a point. Left/Right and Home/End select points. Alt+Left/Right moves the selected point; Up/Down changes its value (Shift for fine steps). Delete removes it. Esc cancels, clears selection, or returns to the track. Shift+F10 opens point commands.",
        "더블클릭하거나 Enter를 눌러 점을 추가합니다. 좌우 방향키와 Home/End로 점을 선택합니다. Alt+좌우 방향키로 점을 옮기고, 상하 방향키로 값을 바꿉니다(미세 조정은 Shift). Delete로 점을 삭제합니다. Esc로 취소하거나 선택을 해제하거나 트랙으로 돌아갑니다. Shift+F10으로 점 메뉴를 엽니다.";
    pub(crate) const PLUGIN_PARAMETERS = "Plug-in parameters…", "플러그인 파라미터…";
    pub(crate) const NO_PLUGINS = "No plug-ins on this track", "이 트랙에 플러그인 없음";
    pub(crate) const PARAMETERS_TITLE = "Automate a plug-in parameter", "플러그인 파라미터 자동화";
    pub(crate) const PARAMETERS_SEARCH = "Search parameters", "파라미터 검색";
    pub(crate) const PARAMETERS_LOADING = "Reading parameters", "파라미터를 읽는 중";
    pub(crate) const PARAMETERS_NONE =
        "This plug-in has no parameters to automate.",
        "이 플러그인에는 자동화할 파라미터가 없습니다.";
    pub(crate) const PARAMETERS_NO_MATCH = "No matching parameters", "일치하는 파라미터 없음";
    pub(crate) const PARAMETERS_DRAWN = "Has automation", "자동화 있음";
    pub(crate) const PARAMETERS_BYPASSED =
        "Bypassed. Turn it on in the mixer to see its parameters.",
        "우회 중입니다. 믹서에서 켜면 파라미터가 보입니다.";
    pub(crate) const PARAMETERS_OFFLINE =
        "Choose an audio output to see its parameters.",
        "오디오 출력을 선택하면 파라미터가 보입니다.";
    pub(crate) const PARAMETERS_FAILED =
        "Couldn’t read the parameters.",
        "파라미터를 읽지 못했습니다.";
    const PARAMETERS_UNAVAILABLE =
        "{reason}. Retry or replace it in the mixer.",
        "{reason}. 믹서에서 다시 시도하거나 교체하세요.";
    pub(crate) const PARAMETER_MISSING = "Not in plug-in", "플러그인에 없음";
    pub(crate) const PARAMETER_MISSING_HELP =
        "The installed plug-in doesn’t have this parameter, so the curve has no effect. The song keeps the curve.",
        "설치된 플러그인에 이 파라미터가 없어 곡선이 적용되지 않습니다. 곡선은 곡에 그대로 남습니다.";
    pub(crate) const NO_SOURCE_TRACKS = "No tracks to select", "선택할 트랙이 없습니다";
    pub(crate) const AUDIO_TRACK = "Audio track", "오디오 트랙";
    pub(crate) const INSTRUMENT_TRACK = "Instrument track", "악기 트랙";
    pub(crate) const CLIP_EDIT =
        "Double-click or press Enter to open Edit",
        "더블클릭하거나 Enter를 눌러 편집을 여세요";
    pub(crate) const AUDIO_CLIP_EDIT =
        "Drag to move or trim with Pointer. Press Enter to open Edit or Shift+Enter to toggle selection.",
        "포인터로 드래그해 이동하거나 자릅니다. Enter로 편집을 열고 Shift+Enter로 선택을 전환합니다.";
    pub(crate) const BOX_SELECT = "Select clips", "클립 선택";
    pub(crate) const SELECT_RANGE = "Select range", "범위 선택";
    pub(crate) const MOVE_CLIPS = "Move", "이동";
    pub(crate) const TRIM_CLIP = "Trim", "트리밍";
    pub(crate) const SPLIT_CLIPS = "Split", "나누기";
    pub(crate) const PAINT_CLIP = "Draw MIDI clip", "MIDI 클립 그리기";
    pub(crate) const PAINT_NEEDS_INSTRUMENT =
        "Draw on an instrument track. Record or import clips on audio tracks.",
        "악기 트랙에 그릴 수 있습니다. 오디오 트랙에서는 녹음하거나 파일을 가져오세요.";
    pub(crate) const PAINT_OCCUPIED = "Draw in an empty part of this track.", "트랙의 빈 구간에 그리세요.";
    pub(crate) const PAINT_SAME_TRACK =
        "Finish drawing on the track where you started.",
        "그리기를 시작한 트랙에서 마치세요.";
    const ERASE_CLIPS = "Erase clips · {count}", "클립 지우기 · {count}개";
    const SNAP_OFF = "Free", "스냅 끔";
    const PREVIEW_TRACKS = "{label} · {rows} tracks", "{label} · 트랙 {rows}개";
    const PREVIEW_REPLACES = "{label} · Replace {replace}", "{label} · {replace}개 교체";
    const PREVIEW_UNCHANGED = "{action} · No change · {snap}", "{action} · 변경 없음 · {snap}";
    const AUTOMATION_PULSE = "Pulse {pulse}", "펄스 {pulse}";
    const BAND = "Band {number}", "밴드 {number}";
    const APPLIED = "Applied", "적용됨";
    const APPLIED_VALUE = "Applied {value}", "적용됨 {value}";
    const EQ_BYPASSED_HELP =
        "EQ bypassed. Enable EQ to restore the path.",
        "EQ를 우회 중입니다. 경로를 복원하려면 EQ를 켜세요.";
    const TRACK_MUTED_HELP =
        "Track muted. Unmute the track to restore the path.",
        "트랙이 음소거되었습니다. 경로를 복원하려면 음소거를 해제하세요.";
    const MASTER_MUTED_HELP =
        "Master muted. Unmute Master to restore the path.",
        "마스터가 음소거되었습니다. 경로를 복원하려면 Master 음소거를 해제하세요.";
    const OTHER_SOLO_HELP =
        "Another track is soloed. Solo this track too or clear the other solos.",
        "다른 트랙이 솔로 상태입니다. 이 트랙도 솔로로 설정하거나 다른 솔로를 해제하세요.";
    const EQ_CHANGED_HELP =
        "The working EQ changed. Review or uncheck this proposal.",
        "현재 EQ가 변경되었습니다. 이 제안을 검토하거나 선택을 해제하세요.";
    const EQ_BYPASSED = "EQ bypassed", "EQ 우회 중";
    const TRACK_MUTED = "Track muted", "트랙 음소거됨";
    const MASTER_MUTED = "Master muted", "마스터 음소거됨";
    const OTHER_SOLO = "Other track soloed", "다른 트랙 솔로 중";
    const EQ_CHANGED = "EQ changed", "EQ 변경됨";
}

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

pub(crate) fn eraser_preview(locale: Locale, count: usize) -> String {
    sentence!(locale, ERASE_CLIPS, count)
}

fn snap_label(locale: Locale, snapped: bool) -> &'static str {
    if snapped { SNAP } else { SNAP_OFF }.in_locale(locale)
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
        label = sentence!(locale, PREVIEW_TRACKS, label, rows);
    }
    let _ = write!(label, " · {time} · {}", snap_label(locale, snapped));
    if replace != 0 {
        label = sentence!(locale, PREVIEW_REPLACES, label, replace);
    }
    label
}

pub(crate) fn preview_unchanged(locale: Locale, action: &str, snapped: bool) -> String {
    sentence!(
        locale,
        PREVIEW_UNCHANGED,
        action,
        snap = snap_label(locale, snapped)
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
    sentence!(locale, AUTOMATION_PULSE, pulse)
}

/// An equalizer band, counted from 1.
pub(crate) fn band(locale: Locale, number: usize) -> String {
    sentence!(locale, BAND, number)
}

pub(crate) fn parameters_unavailable(locale: Locale, reason: Message) -> String {
    let reason = reason.in_locale(locale).trim_end_matches('.');
    sentence!(locale, PARAMETERS_UNAVAILABLE, reason)
}

pub(crate) fn db(value: f32) -> String {
    let sign = if value.is_sign_negative() { "−" } else { "" };
    format!("{sign}{:.1} dB", value.abs())
}

/// A point's value in the plug-in's own range and unit.
pub(crate) fn plugin_amount(parameter: &PluginParameter, value: f32) -> String {
    let (minimum, maximum) = (parameter.minimum(), parameter.maximum());
    let plain = parameter.plain(value);
    let unit = parameter.unit();
    if parameter.is_logarithmic() {
        return ratio_amount(plain, unit);
    }
    if unit.is_empty() && !parameter.stepped() && (minimum, maximum) == (0., 1.) {
        return format!("{:.1}%", plain * 100.);
    }
    let decimals = if parameter.stepped() {
        0
    } else {
        (3. - (maximum - minimum).log10().floor()).clamp(0., 6.) as usize
    };
    let digits = format!("{:.decimals$}", plain.abs());
    let sign = if plain < 0. && digits.contains(|digit| ('1'..='9').contains(&digit)) {
        "−"
    } else {
        ""
    };
    let space = if unit.is_empty() || unit == "%" {
        ""
    } else {
        " "
    };
    format!("{sign}{digits}{space}{unit}")
}

/// Three significant digits, since equal steps on a logarithmic scale are ratios. The value is
/// positive.
fn ratio_amount(plain: f64, unit: &str) -> String {
    let step = 10_f64.powi(plain.log10().floor() as i32 - 2);
    let rounded = (plain / step).round() * step;
    let (shown, unit) = if unit == "Hz" && rounded >= 1_000. {
        (rounded / 1_000., "kHz")
    } else {
        (rounded, unit)
    };
    let decimals = (2. - shown.log10().floor()).clamp(0., 6.) as usize;
    let space = if unit.is_empty() { "" } else { " " };
    format!("{shown:.decimals$}{space}{unit}")
}

pub(crate) fn review_value(locale: Locale, row: Row, compact: bool) -> String {
    if let Some(work) = row.working.filter(|_| row.status == Status::Applied) {
        if compact {
            APPLIED.in_locale(locale).into()
        } else {
            sentence!(locale, APPLIED_VALUE, value = db(work.db))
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
        Some(Block::EqBypassed) => EQ_BYPASSED_HELP.in_locale(locale),
        Some(Block::ChannelMuted) => TRACK_MUTED_HELP.in_locale(locale),
        Some(Block::MasterMuted) => MASTER_MUTED_HELP.in_locale(locale),
        Some(Block::OtherSolo) => OTHER_SOLO_HELP.in_locale(locale),
        Some(Block::Conflict) => EQ_CHANGED_HELP.in_locale(locale),
        None => return value,
    };
    format!("{value} · {reason}")
}

pub(crate) fn review_block(locale: Locale, row: Row) -> Option<&'static str> {
    Some(match row.block? {
        Block::EqBypassed => EQ_BYPASSED.in_locale(locale),
        Block::ChannelMuted => TRACK_MUTED.in_locale(locale),
        Block::MasterMuted => MASTER_MUTED.in_locale(locale),
        Block::OtherSolo => OTHER_SOLO.in_locale(locale),
        Block::Conflict => EQ_CHANGED.in_locale(locale),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_values_show_the_precision_their_range_needs() {
        for (unit, range, stepped, value, expected) in [
            ("", 0. ..1., false, 0.625, "62.5%"),
            ("Hz", 20. ..20_020., false, 0.5, "10020 Hz"),
            ("dB", -24. ..24., false, 0.25, "−12.00 dB"),
            // Rounding to zero does not leave a sign behind.
            ("dB", -24. ..24., false, 0.49999, "0.00 dB"),
            ("%", 0. ..100., false, 0.5, "50.0%"),
            ("", 0. ..1., true, 0.7, "1"),
        ] {
            let parameter = PluginParameter::new("Value", unit, range, stepped).unwrap();
            assert_eq!(plugin_amount(&parameter, value), expected);
        }
    }

    #[test]
    fn logarithmic_values_keep_three_digits_and_name_kilohertz() {
        for (unit, range, plain, expected) in [
            ("Hz", 10. ..30_000., 12_345., "12.3 kHz"),
            ("Hz", 10. ..30_000., 999.7, "1.00 kHz"),
            ("Hz", 10. ..30_000., 82.41, "82.4 Hz"),
            ("", 0.025..40., std::f64::consts::FRAC_1_SQRT_2, "0.707"),
        ] {
            let parameter = PluginParameter::new("Value", unit, range, false)
                .unwrap()
                .logarithmic()
                .unwrap();
            assert_eq!(
                plugin_amount(&parameter, parameter.normalized(plain)),
                expected
            );
        }
    }
}
