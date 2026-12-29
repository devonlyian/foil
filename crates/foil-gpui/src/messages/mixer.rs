use super::{
    Locale, Message, catalog,
    clip_edit::{GROUP_LIMIT, INVALID_OUTPUT, INVALID_SIDECHAIN, MASTERING_LIMITER, ROUTING_CYCLE},
    sentence,
};

use crate::messages::timeline::db;
use foil_project::{
    review::{Row, Status},
    session::{Channel, ChannelId, DeviceId},
    time::Time,
};
use std::{ops::Range, time::Duration};

catalog! { "mixer":
    pub(crate) const INSERTS = "Inserts", "인서트";
    pub(crate) const SENDS = "Sends", "센드";
    pub(crate) const OUTPUT_BUS = "Stereo out", "스테레오 출력";
    pub(crate) const TRACK = "Track", "트랙";
    pub(crate) const INPUT = "Input", "입력";
    pub(crate) const INSPECTOR_OUTPUT = "Output", "출력";
    pub(crate) const SIDECHAIN = "Sidechain", "사이드체인";
    pub(crate) const SIDECHAIN_NONE = "None", "없음";
    pub(crate) const MISSING_SOURCE = "Missing source", "소스 없음";
    pub(crate) const SIDECHAIN_HELP =
        "Choose the channel that triggers this effect.",
        "이 이펙트를 트리거할 채널을 선택합니다.";
    pub(crate) const MASTER = "Master", "마스터";
    pub(crate) const GROUP = "Group", "그룹";
    pub(crate) const NEW_GROUP = "New group…", "새 그룹…";
    pub(crate) const NEW_GROUP_TITLE = "New group", "새 그룹";
    pub(crate) const GROUP_NAME = "Group name", "그룹 이름";
    pub(crate) const GROUP_MEMBERS = "Route to this group", "이 그룹으로 보낼 채널";
    pub(crate) const CREATE_GROUP = "Create", "만들기";
    pub(crate) const REMOVE_GROUP = "Remove group", "그룹 제거";
    const DEFAULT_GROUP = "Group {number}", "그룹 {number}";
    const CHANNEL_OUTPUT = "{channel} output: {output}", "{channel} 출력: {output}";
    pub(crate) const CLIP = "Clip", "클립";
    pub(crate) const CLIP_START = "Start", "시작";
    pub(crate) const CLIP_END = "End", "끝";
    pub(crate) const SHOW_EVENT_INSPECTOR = "Show event inspector", "이벤트 인스펙터 표시";
    pub(crate) const SHOW_CHANNEL_STRIP = "Show channel strip", "채널 스트립 표시";
    pub(crate) const SINGLE_CHANNEL = "Single channel", "단일 채널";
    pub(crate) const SELECT_CHANNEL = "Select channel", "채널 선택";
    pub(crate) const CHANNELS = "Channels", "채널";
    pub(crate) const FILTER_CHANNELS = "Filter channels", "채널 필터";
    pub(crate) const FILTER_KIND = "Channel type", "채널 종류";
    pub(crate) const FILTER_AUDIO = "Audio", "오디오";
    pub(crate) const NO_MATCHING_CHANNELS = "No matching channels", "일치하는 채널이 없습니다";
    pub(crate) const CLEAR_CHANNEL_FILTER = "Clear filters", "필터 지우기";
    pub(crate) const CHANNEL_STRIP = "Channel strip", "채널 스트립";
    pub(crate) const AUDIO_CHANNEL = "Audio channel", "오디오 채널";
    pub(crate) const INSTRUMENT_CHANNEL = "Instrument channel", "악기 채널";
    pub(crate) const NO_CHANNEL_SELECTED = "No channel selected", "선택된 채널 없음";
    pub(crate) const NO_TRACK_SELECTED = "No track is selected.", "선택된 트랙이 없습니다.";
    pub(crate) const TIME_RANGE = "Time range", "시간 범위";
    pub(crate) const GAIN = "Gain", "게인";
    pub(crate) const PAN = "Pan", "팬";
    pub(crate) const CLOSE = "Close", "닫기";
    pub(crate) const BACK_TO_INSERTS = "Back to inserts", "인서트 목록으로 돌아가기";
    pub(crate) const EMPTY = "—", "—";
    pub(crate) const FX = "FX", "FX";
    pub(crate) const SHOW_PREVIOUS = "Previous mixer channel", "이전 믹서 채널";
    pub(crate) const SHOW_NEXT = "Next mixer channel", "다음 믹서 채널";
    pub(crate) const ON = "On", "켜짐";
    pub(crate) const OFF = "Off", "꺼짐";
    pub(crate) const ENABLED = "Enabled", "사용 중";
    pub(crate) const BYPASSED = "Bypassed", "우회 중";
    pub(crate) const BYPASS = "Bypass", "우회";
    pub(crate) const ENABLE = "Enable", "사용";
    pub(crate) const EQ_BYPASSED = "EQ bypassed", "EQ 우회 중";
    pub(crate) const EQ_WRITE_SCOPE =
        "To change this EQ, approve the proposed range in Assistant or History.",
        "구간 오토메이션만 변경합니다. 트랙 전체의 기본값은 유지됩니다.";
    pub(crate) const VISUAL_DEVICE =
        "Visual settings only. No plug-in or signal processing is running.",
        "화면 데모용 장치입니다. 실제 오디오는 처리하지 않습니다.";
    pub(crate) const NO_EVENT_SELECTED = "No event is selected.", "선택된 이벤트가 없습니다.";
    pub(crate) const SILENCE = "−∞", "−∞";
    pub(crate) const LEVEL_UNIT = "dBFS", "dBFS";
    pub(crate) const GAIN_UNIT = "dB", "dB";
    pub(crate) const WORKING_RANGE = "Working range", "현재 구간";
    pub(crate) const AT_PLAYHEAD = "At playhead", "재생 헤드 위치";
    pub(crate) const PREVIEW_AT_PLAYHEAD = "Preview at playhead", "재생 헤드 위치의 미리 듣기";
    pub(crate) const PROPOSED_RANGE = "Proposed range", "제안 구간";
    pub(crate) const BARS = "Bars", "마디";
    pub(crate) const REVIEW_BARS = "5–8", "5–8";
    pub(crate) const LIMITER_SHORT = "Lim", "리미터";
    pub(crate) const LIMITER_BYPASSED = "Lim×", "리미터×";
    pub(crate) const MISSING_DEVICE = "Missing insert", "찾을 수 없는 인서트";
    pub(crate) const ADD_INSERT = "Add insert…", "인서트 추가…";
    pub(crate) const ADD_SEND = "Add send…", "센드 추가…";
    pub(crate) const ADD_FX = "Add FX return…", "FX 리턴 추가…";
    pub(crate) const BROWSE_EFFECTS = "Browse effects…", "이펙트 찾아보기…";
    pub(crate) const RESCAN = "Rescan plug-ins", "플러그인 다시 검색";
    pub(crate) const RESCAN_SHORT = "Rescan", "다시 검색";
    pub(crate) const EFFECT_FILTERS = "Local filters", "로컬 필터";
    pub(crate) const EFFECT_TYPE = "Type", "종류";
    pub(crate) const EFFECT_MANUFACTURER = "Manufacturer", "제조사";
    pub(crate) const CLEAR_EFFECT_FILTERS = "Clear filters", "필터 지우기";
    pub(crate) const RESET_EFFECT_SEARCH = "Show all effects", "모든 이펙트 보기";
    pub(crate) const EFFECT_COLLECTION = "Effect collection", "이펙트 모음";
    pub(crate) const EFFECT_FAVORITES = "Favorites", "즐겨찾기";
    pub(crate) const EFFECT_RECENT = "Recent", "최근 사용";
    pub(crate) const EFFECT_COLLECTION_SCOPE = "Kept in this window only", "이 창에서만 유지";
    pub(crate) const EFFECT_RECENT_ORDER = "Most recent first", "최근 사용순";
    pub(crate) const FAVORITE_EFFECT = "Add to favorites", "즐겨찾기에 추가";
    pub(crate) const UNFAVORITE_EFFECT = "Remove from favorites", "즐겨찾기에서 제거";
    pub(crate) const EFFECT_OPTIONS = "Effect options", "이펙트 옵션";
    pub(crate) const NO_EFFECT_FAVORITES = "No favorite effects.", "즐겨찾기에 추가한 이펙트가 없습니다.";
    pub(crate) const NO_RECENT_EFFECTS = "No recently added effects.", "최근 추가한 이펙트가 없습니다.";
    pub(crate) const SCANNING = "Scanning plug-ins…", "플러그인 검색 중…";
    pub(crate) const SCAN_FAILED = "Couldn’t scan Audio Units.", "Audio Unit을 검색하지 못했습니다.";
    pub(crate) const NO_MATCHING_UNITS = "No matching effects.", "검색과 일치하는 이펙트가 없습니다.";
    pub(crate) const STEREO = "Stereo", "스테레오";
    pub(crate) const STEREO_UNCONFIRMED = "Stereo unconfirmed", "스테레오 미확인";
    pub(crate) const PROBING = "Checking plug-in…", "플러그인 확인 중…";
    pub(crate) const PROBE_FAILED = "Couldn’t add plug-in.", "플러그인을 추가하지 못했습니다.";
    pub(crate) const RETRY = "Retry", "다시 시도";
    pub(crate) const SKIP = "Skip", "건너뛰기";
    pub(crate) const UNSKIP = "Show in chooser", "추가 목록에 다시 표시";
    pub(crate) const SKIPPED = "Skipped", "건너뜀";
    pub(crate) const PREPARING = "Preparing", "준비 중";
    pub(crate) const PREPARED = "Ready", "준비됨";
    pub(crate) const AUTO_BYPASSED = "Automatically bypassed", "자동 바이패스";
    pub(crate) const EFFECT_FAILED = "Effect failed", "이펙트 오류";
    pub(crate) const EDITOR_FAILED =
        "Couldn’t control the plug-in editor.",
        "플러그인 편집기를 제어하지 못했습니다.";
    pub(crate) const FLUSH_FAILED =
        "Couldn’t capture the plug-in edits. Retry before continuing.",
        "플러그인 편집 상태를 가져오지 못했습니다. 계속하려면 다시 시도하세요.";
    pub(crate) const FLUSHING = "Capturing plug-in edits…", "플러그인 편집 상태 확인 중…";
    pub(crate) const FLUSH_STALE =
        "The project changed while capturing plug-in edits. Try again.",
        "플러그인 편집 상태를 가져오는 동안 곡이 변경되었습니다. 다시 시도하세요.";
    pub(crate) const NO_EDITOR =
        "Connect an audio engine to open the editor.",
        "편집기를 열려면 오디오 엔진을 연결하세요.";
    pub(crate) const EDITOR_NEEDS_OUTPUT =
        "Choose an audio output before opening the editor.",
        "편집기를 열려면 먼저 오디오 출력을 선택하세요.";
    pub(crate) const OPEN_EDITOR = "Open editor…", "편집기 열기…";
    pub(crate) const CLOSE_EDITOR = "Close editor", "편집기 닫기";
    pub(crate) const FACTORY_PRESETS = "Factory presets…", "기본 프리셋…";
    pub(crate) const REPLACE_INSTRUMENT = "Replace instrument…", "악기 교체…";
    pub(crate) const INSTRUMENT_FAILED = "Instrument failed", "악기 오류";
    pub(crate) const INSTRUMENT_UNCHECKED = "Not checked", "미확인";
    pub(crate) const INSTRUMENT_UNSUPPORTED =
        "Audio Unit instruments aren’t supported on this platform.",
        "이 플랫폼에서는 Audio Unit 악기를 지원하지 않습니다.";
    pub(crate) const MOVE_UP = "Move earlier", "앞으로 이동";
    pub(crate) const MOVE_DOWN = "Move later", "뒤로 이동";
    pub(crate) const REMOVE_INSERT = "Remove insert", "인서트 제거";
    pub(crate) const REMOVE_FX = "Remove FX return", "FX 리턴 제거";
    pub(crate) const SEND_DETAILS = "Send settings…", "센드 설정…";
    pub(crate) const BACK_TO_SENDS = "Back to sends", "센드 목록으로";
    pub(crate) const SEND_ENABLED = "Send enabled", "센드 켜기";
    pub(crate) const PRE_FADER = "Pre-fader", "프리 페이더";
    pub(crate) const POST_FADER = "Post-fader", "포스트 페이더";
    pub(crate) const PAN_LOCK = "Follow channel pan", "채널 팬 따르기";
    pub(crate) const DISCONNECT_SEND = "Disconnect send", "센드 연결 해제";
    const FAILURE_UNAVAILABLE = "Unavailable", "사용할 수 없음";
    const FAILURE_NOT_INSTALLED = "Not installed", "설치되지 않음";
    const FAILURE_VERSION = "Version mismatch", "버전 불일치";
    const FAILURE_AUTHORIZATION = "Awaiting authorization", "인증 대기 중";
    const FAILURE_TIMEOUT = "Timed out", "응답 시간 초과";
    const FAILURE_CRASH = "Host crashed", "호스트 비정상 종료";
    const FAILURE_DEADLINE = "Missed audio deadline", "오디오 처리 지연";
    const FAILURE_MIDI_OVERFLOW =
        "Instrument MIDI overflow. Reduce note density and retry.",
        "악기 MIDI 처리 한도를 초과했습니다. 음표 밀도를 줄이고 다시 시도하세요.";
    const VERSION_CHANGED =
        "Saved with {saved}, using {installed}",
        "저장 버전 {saved}, 사용 중 {installed}";
    const DROPOUT_COUNT = "Dropouts: {count}", "드롭아웃: {count}";
    const ROUTING_STALE =
        "The project changed. Prepare the routing edit again.",
        "곡이 변경되었습니다. 라우팅 편집을 다시 시도하세요.";
    const ROUTING_CHANNEL =
        "The routing channel {channel} is unavailable.",
        "라우팅 채널 {channel}을 사용할 수 없습니다.";
    const ROUTING_DEVICE = "The insert is no longer on the selected channel.", "해당 채널에 인서트가 없습니다.";
    const ROUTING_INDEX =
        "Choose an existing insert position in this channel.",
        "채널의 기존 인서트 위치를 선택하세요.";
    const ROUTING_AUDIO_UNIT =
        "Invalid plug-in identity or display name.",
        "플러그인 ID 또는 표시 이름이 유효하지 않습니다.";
    const ROUTING_STATE_SIZE =
        "The plug-in settings exceed the supported size.",
        "플러그인 설정이 지원 크기를 초과합니다.";
    const ROUTING_RETURN_LIMIT =
        "The project can contain at most {limit} FX returns.",
        "FX 리턴은 최대 {limit}개까지 추가할 수 있습니다.";
    const ROUTING_SEND =
        "Sends must connect an existing track or group to an existing FX return.",
        "센드는 기존 트랙이나 그룹과 FX 리턴을 연결해야 합니다.";
    const ROUTING_DUPLICATE_SEND = "These channels are already connected.", "이미 연결된 채널입니다.";
    const ROUTING_MISSING_SEND = "The send is no longer connected.", "센드 연결이 없습니다.";
    const OPEN_DEVICE = "Open {channel} {device}…", "{channel}의 {device} 열기…";
    const ENABLE_DEVICE = "Enable {channel} {device}", "{channel}의 {device} 사용";
    const BYPASS_DEVICE = "Bypass {channel} {device}", "{channel}의 {device} 우회";
    const CAPTURED_PEAK =
        "{channel} captured stereo peak: left {left} dBFS, right {right} dBFS. Not clipped.",
        "{channel} 캡처 스테레오 피크: 왼쪽 {left} dBFS, 오른쪽 {right} dBFS. 클리핑 없음.";
    const CAPTURED_PEAK_SILENT =
        "{channel} captured stereo peak: no signal.",
        "{channel} 캡처 스테레오 피크: 신호 없음.";
    const SAMPLE_PEAK_UNCONNECTED =
        "{channel} sample peak: output unconnected.",
        "{channel} 샘플 피크: 출력 연결 안 됨.";
    const SAMPLE_PEAK_SILENT = "{channel} sample peak: no signal.", "{channel} 샘플 피크: 신호 없음.";
    const SAMPLE_PEAK =
        "{channel} sample peak: left {left} dBFS, right {right} dBFS.",
        "{channel} 샘플 피크: 왼쪽 {left} dBFS, 오른쪽 {right} dBFS.";
    const SAMPLE_PEAK_CLIPPED =
        "{channel} sample peak: left {left} dBFS, right {right} dBFS. Clip latched.",
        "{channel} 샘플 피크: 왼쪽 {left} dBFS, 오른쪽 {right} dBFS. 클립 표시가 켜져 있습니다.";
    const RESET_CLIP_LATCH =
        "Reset {channel} clip latch (not clipped)",
        "{channel} 클립 표시 초기화 (클리핑 없음)";
    const RESET_CLIP_LATCH_CLIPPED =
        "Reset {channel} clip latch (clipped)",
        "{channel} 클립 표시 초기화 (클리핑 발생)";
    const MONO = "Mono", "모노";
    const SOURCE_INFO = "{rate} · {layout} · File {duration}", "{rate} · {layout} · 파일 {duration}";
    const CLIP_SOURCE =
        "Clip {duration} · Source {start}–{end}",
        "클립 {duration} · 소스 {start}–{end}";
    const PRIMARY_CLIP = "Primary clip · {count} selected", "대표 클립 · {count}개 선택";
    const TRACK_COUNT_ONE = "{count} track", "트랙 {count}개";
    const TRACK_COUNT_MANY = "{count} tracks", "트랙 {count}개";
    const OVERVIEW_SOURCE =
        "{bounds} · {route} · {metadata} · Clip gain {gain}",
        "{bounds} · {route} · {metadata} · 클립 게인 {gain}";
    const INSERT_LIST_ONE = "{channel}: {count} insert…", "{channel}: 인서트 {count}개…";
    const INSERT_LIST_MANY = "{channel}: {count} inserts…", "{channel}: 인서트 {count}개…";
    const SEND_LIST_ONE = "{channel}: {count} send…", "{channel}: 센드 {count}개…";
    const SEND_LIST_MANY = "{channel}: {count} sends…", "{channel}: 센드 {count}개…";
    const APPLIED_VALUE = "Applied {value}", "적용됨 {value}";
}
const OUTPUT: &str = "Output 1/2";

pub(crate) fn panel_title(channel: &str, section: &str) -> String {
    format!("{channel} · {section}")
}

pub(crate) fn effect_failure(kind: foil_audio::EffectFailureKind) -> Message {
    use foil_audio::EffectFailureKind::*;
    match kind {
        Unavailable => FAILURE_UNAVAILABLE,
        Missing => FAILURE_NOT_INSTALLED,
        Version => FAILURE_VERSION,
        Authorization => FAILURE_AUTHORIZATION,
        Timeout => FAILURE_TIMEOUT,
        Crash => FAILURE_CRASH,
        Render => EFFECT_FAILED,
        Deadline => FAILURE_DEADLINE,
        InstrumentOverflow => FAILURE_MIDI_OVERFLOW,
    }
}

pub(crate) fn version_changed(locale: Locale, saved: &str, installed: &str) -> String {
    sentence!(locale, VERSION_CHANGED, saved, installed)
}

pub(crate) fn dropout_count(locale: Locale, count: u64) -> String {
    sentence!(locale, DROPOUT_COUNT, count)
}

pub(crate) fn routing_error(locale: Locale, error: &foil_project::session::EditError) -> String {
    use foil_project::session::EditError::*;
    let message = match error {
        StaleRouting => ROUTING_STALE,
        RoutingChannel(channel) => {
            return sentence!(
                locale,
                ROUTING_CHANNEL,
                channel = format_args!("{channel:?}")
            );
        }
        RoutingDevice => ROUTING_DEVICE,
        RoutingIndex => ROUTING_INDEX,
        InvalidPlugin => ROUTING_AUDIO_UNIT,
        PluginStateSize => ROUTING_STATE_SIZE,
        ReturnLimit(limit) => return sentence!(locale, ROUTING_RETURN_LIMIT, limit),
        GroupLimit(limit) => return sentence!(locale, GROUP_LIMIT, limit),
        RoutingCycle => ROUTING_CYCLE,
        InvalidOutput => INVALID_OUTPUT,
        InvalidSidechain => INVALID_SIDECHAIN,
        MasteringLimiter => MASTERING_LIMITER,
        InvalidSend => ROUTING_SEND,
        DuplicateSend => ROUTING_DUPLICATE_SEND,
        MissingSend => ROUTING_MISSING_SEND,
        FrozenTrack(_) | PrintDependency(_) => {
            return super::clip_edit::edit_error(locale, error);
        }
        _ => return error.to_string(),
    };
    message.in_locale(locale).into()
}

pub(crate) fn open_device(locale: Locale, channel: &str, device: &str) -> String {
    sentence!(locale, OPEN_DEVICE, channel, device)
}

pub(crate) fn device_action(locale: Locale, channel: &str, device: &str, bypassed: bool) -> String {
    if bypassed {
        sentence!(locale, ENABLE_DEVICE, channel, device)
    } else {
        sentence!(locale, BYPASS_DEVICE, channel, device)
    }
}

pub(crate) fn device_status(locale: Locale, bypassed: bool) -> &'static str {
    if bypassed {
        BYPASSED.in_locale(locale)
    } else {
        ENABLED.in_locale(locale)
    }
}

pub(crate) fn device_short(device: DeviceId, name: &str) -> &str {
    match device {
        DeviceId::Comp => "Comp",
        _ => name,
    }
}

pub(crate) fn destination(locale: Locale, source: ChannelId, master_name: &str) -> &str {
    if source == ChannelId::Master {
        OUTPUT_BUS.in_locale(locale)
    } else {
        master_name
    }
}

pub(crate) fn send_short(destination: &Channel) -> &str {
    match destination.id() {
        ChannelId::Reverb => "Rev",
        ChannelId::Delay => "Dly",
        _ => destination.name(),
    }
}

pub(crate) fn peak(dbfs: f32) -> String {
    let sign = if dbfs < 0. { "−" } else { "" };
    format!("{sign}{:.1}", dbfs.abs())
}

pub(crate) fn meter_description(locale: Locale, channel: &str, levels: [Option<f32>; 2]) -> String {
    let [left, right] = levels;
    match (left, right) {
        (Some(left), Some(right)) => sentence!(
            locale,
            CAPTURED_PEAK,
            channel,
            left = peak(left),
            right = peak(right)
        ),
        _ => sentence!(locale, CAPTURED_PEAK_SILENT, channel),
    }
}

pub(crate) fn finite_db(db: f32) -> Option<f32> {
    db.is_finite().then_some(db)
}

pub(crate) fn sample_peak(locale: Locale, connected: bool, db: f32) -> String {
    if connected {
        finite_db(db).map_or_else(|| SILENCE.in_locale(locale).into(), peak)
    } else {
        EMPTY.in_locale(locale).into()
    }
}

pub(crate) fn sample_meter_description(
    locale: Locale,
    channel: &str,
    hold: [Option<f32>; 2],
    connected: bool,
    clipped: bool,
) -> String {
    if !connected {
        return sentence!(locale, SAMPLE_PEAK_UNCONNECTED, channel);
    }
    if hold == [None, None] {
        return sentence!(locale, SAMPLE_PEAK_SILENT, channel);
    }
    let [left, right] = hold.map(|db| db.map_or_else(|| SILENCE.in_locale(locale).into(), peak));
    if clipped {
        sentence!(locale, SAMPLE_PEAK_CLIPPED, channel, left, right)
    } else {
        sentence!(locale, SAMPLE_PEAK, channel, left, right)
    }
}

pub(crate) fn clip_latch(locale: Locale, channel: &str, clipped: bool) -> String {
    if clipped {
        sentence!(locale, RESET_CLIP_LATCH_CLIPPED, channel)
    } else {
        sentence!(locale, RESET_CLIP_LATCH, channel)
    }
}

pub(crate) fn master_route(master: &str) -> String {
    format!("{master} → {OUTPUT}")
}

/// The name a new group starts with.
pub(crate) fn default_group(locale: Locale, number: usize) -> String {
    sentence!(locale, DEFAULT_GROUP, number)
}

pub(crate) fn channel_output(locale: Locale, channel: &str, output: &str) -> String {
    sentence!(locale, CHANNEL_OUTPUT, channel, output)
}

/// `chain` names the channel and every bus its signal passes through, ending at Master.
pub(crate) fn track_route(file: Option<&str>, chain: &[&str]) -> String {
    let chain = chain.join(" → ");
    match file {
        Some(file) => format!("{file} → {chain} → {OUTPUT}"),
        None => format!("{chain} → {OUTPUT}"),
    }
}

pub(crate) fn elapsed(time: Time) -> String {
    super::transport::elapsed_time(Duration::from_secs_f64(time.seconds()))
}

pub(crate) fn source_info(locale: Locale, rate_hz: u32, channels: u16, duration: Time) -> String {
    let layout = if channels == 1 { MONO } else { STEREO }.in_locale(locale);
    sentence!(
        locale,
        SOURCE_INFO,
        rate = super::output::rate(rate_hz),
        layout,
        duration = elapsed(duration)
    )
}

pub(crate) fn clip_source(locale: Locale, source: Range<Time>) -> String {
    let duration = Time::from_ticks(source.end.ticks() - source.start.ticks());
    sentence!(
        locale,
        CLIP_SOURCE,
        duration = elapsed(duration),
        start = elapsed(source.start),
        end = elapsed(source.end)
    )
}

pub(crate) fn primary_clip(locale: Locale, count: usize) -> String {
    sentence!(locale, PRIMARY_CLIP, count)
}

pub(crate) fn time_range(locale: Locale, count: usize, time: &Range<Time>) -> (String, String) {
    let count = if count == 1 {
        sentence!(locale, TRACK_COUNT_ONE, count)
    } else {
        sentence!(locale, TRACK_COUNT_MANY, count)
    };
    (
        count,
        format!("{}–{}", elapsed(time.start), elapsed(time.end)),
    )
}

pub(crate) fn overview_source(
    locale: Locale,
    route: &str,
    metadata: &str,
    bounds: &str,
    gain: f32,
) -> String {
    sentence!(
        locale,
        OVERVIEW_SOURCE,
        bounds,
        route,
        metadata,
        gain = db(gain)
    )
}

pub(crate) fn slot_list_name(locale: Locale, channel: &str, inserts: bool, count: usize) -> String {
    match (inserts, count) {
        (true, 1) => sentence!(locale, INSERT_LIST_ONE, channel, count),
        (true, _) => sentence!(locale, INSERT_LIST_MANY, channel, count),
        (false, 1) => sentence!(locale, SEND_LIST_ONE, channel, count),
        (false, _) => sentence!(locale, SEND_LIST_MANY, channel, count),
    }
}

pub(crate) fn eq_short(row: Row, with_value: bool) -> String {
    match (row.status, with_value) {
        (Status::Applied, _) => "EQ ✓".into(),
        (_, true) => format!("EQ Δ{}", peak(row.proposed.db)),
        (_, false) => "EQ Δ".into(),
    }
}

pub(crate) fn eq_band(row: Row) -> String {
    format!("{:.1} kHz", f32::from(row.proposed.hz) / 1000.)
}

pub(crate) fn eq_range_value(locale: Locale, row: Row) -> String {
    if row.status == Status::Applied {
        sentence!(locale, APPLIED_VALUE, value = db(row.working_db))
    } else {
        format!("Δ {}", db(row.proposed.db))
    }
}

pub(crate) fn clip_bars(start: f64, end: f64) -> String {
    format!(
        "{}–{}",
        (start / 4.) as usize + 1,
        (end / 4.).ceil() as usize
    )
}
