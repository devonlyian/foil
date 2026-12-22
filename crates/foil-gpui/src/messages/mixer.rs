use super::{Locale, Message, sentence};

use crate::messages::timeline::db;
use foil_project::{
    review::{Row, Status},
    session::{Channel, ChannelId, DeviceId},
    time::Time,
};
use std::{ops::Range, time::Duration};

pub(crate) const INSERTS: Message = Message::new("Inserts", "인서트");
pub(crate) const SENDS: Message = Message::new("Sends", "센드");
pub(crate) const OUTPUT_BUS: Message = Message::new("Stereo out", "스테레오 출력");
pub(crate) const TRACK: Message = Message::new("Track", "트랙");
pub(crate) const INPUT: Message = Message::new("Input", "입력");
pub(crate) const INSPECTOR_OUTPUT: Message = Message::new("Output", "출력");
pub(crate) const MASTER: Message = Message::new("Master", "마스터");
pub(crate) const CLIP: Message = Message::new("Clip", "클립");
pub(crate) const CLIP_START: Message = Message::new("Start", "시작");
pub(crate) const CLIP_END: Message = Message::new("End", "끝");
pub(crate) const SHOW_EVENT_INSPECTOR: Message =
    Message::new("Show event inspector", "이벤트 인스펙터 표시");
pub(crate) const SHOW_CHANNEL_STRIP: Message =
    Message::new("Show channel strip", "채널 스트립 표시");
pub(crate) const SINGLE_CHANNEL: Message = Message::new("Single channel", "단일 채널");
pub(crate) const SELECT_CHANNEL: Message = Message::new("Select channel", "채널 선택");
pub(crate) const CHANNELS: Message = Message::new("Channels", "채널");
pub(crate) const FILTER_CHANNELS: Message = Message::new("Filter channels", "채널 필터");
pub(crate) const FILTER_KIND: Message = Message::new("Channel type", "채널 종류");
pub(crate) const FILTER_AUDIO: Message = Message::new("Audio", "오디오");
pub(crate) const NO_MATCHING_CHANNELS: Message =
    Message::new("No matching channels", "일치하는 채널이 없습니다");
pub(crate) const CLEAR_CHANNEL_FILTER: Message = Message::new("Clear filters", "필터 지우기");
pub(crate) const CHANNEL_STRIP: Message = Message::new("Channel strip", "채널 스트립");
pub(crate) const AUDIO_CHANNEL: Message = Message::new("Audio channel", "오디오 채널");
pub(crate) const INSTRUMENT_CHANNEL: Message = Message::new("Instrument channel", "악기 채널");
pub(crate) const NO_CHANNEL_SELECTED: Message =
    Message::new("No channel selected", "선택된 채널 없음");
pub(crate) const NO_TRACK_SELECTED: Message =
    Message::new("No track is selected.", "선택된 트랙이 없습니다.");
pub(crate) const TIME_RANGE: Message = Message::new("Time range", "시간 범위");
pub(crate) const GAIN: Message = Message::new("Gain", "게인");
pub(crate) const PAN: Message = Message::new("Pan", "팬");
pub(crate) const CLOSE: Message = Message::new("Close", "닫기");
pub(crate) const BACK_TO_INSERTS: Message =
    Message::new("Back to inserts", "인서트 목록으로 돌아가기");
pub(crate) const EMPTY: Message = Message::new("—", "—");
pub(crate) const FX: Message = Message::new("FX", "FX");
pub(crate) const SHOW_PREVIOUS: Message = Message::new("Previous mixer channel", "이전 믹서 채널");
pub(crate) const SHOW_NEXT: Message = Message::new("Next mixer channel", "다음 믹서 채널");
pub(crate) const ON: Message = Message::new("On", "켜짐");
pub(crate) const OFF: Message = Message::new("Off", "꺼짐");
pub(crate) const ENABLED: Message = Message::new("Enabled", "사용 중");
pub(crate) const BYPASSED: Message = Message::new("Bypassed", "우회 중");
pub(crate) const BYPASS: Message = Message::new("Bypass", "우회");
pub(crate) const ENABLE: Message = Message::new("Enable", "사용");
pub(crate) const EQ_BYPASSED: Message = Message::new("EQ bypassed", "EQ 우회 중");
pub(crate) const EQ_WRITE_SCOPE: Message = Message::new(
    "To change this EQ, approve the proposed range in Assistant or History.",
    "구간 오토메이션만 변경합니다. 트랙 전체의 기본값은 유지됩니다.",
);
pub(crate) const VISUAL_DEVICE: Message = Message::new(
    "Visual settings only. No plug-in or signal processing is running.",
    "화면 데모용 장치입니다. 실제 오디오는 처리하지 않습니다.",
);
pub(crate) const NO_EVENT_SELECTED: Message =
    Message::new("No event is selected.", "선택된 이벤트가 없습니다.");
pub(crate) const SILENCE: Message = Message::new("−∞", "−∞");
pub(crate) const LEVEL_UNIT: Message = Message::new("dBFS", "dBFS");
pub(crate) const GAIN_UNIT: Message = Message::new("dB", "dB");
pub(crate) const WORKING_RANGE: Message = Message::new("Working range", "현재 구간");
pub(crate) const AT_PLAYHEAD: Message = Message::new("At playhead", "재생 헤드 위치");
pub(crate) const PREVIEW_AT_PLAYHEAD: Message =
    Message::new("Preview at playhead", "재생 헤드 위치의 미리 듣기");
pub(crate) const PROPOSED_RANGE: Message = Message::new("Proposed range", "제안 구간");
pub(crate) const BARS: Message = Message::new("Bars", "마디");
pub(crate) const REVIEW_BARS: Message = Message::new("5–8", "5–8");
pub(crate) const LIMITER_SHORT: Message = Message::new("Lim", "리미터");
pub(crate) const LIMITER_BYPASSED: Message = Message::new("Lim×", "리미터×");
const OUTPUT: &str = "Output 1/2";

pub(crate) fn panel_title(channel: &str, section: &str) -> String {
    format!("{channel} · {section}")
}

pub(crate) const MISSING_DEVICE: Message = Message::new("Missing insert", "찾을 수 없는 인서트");

pub(crate) const ADD_INSERT: Message = Message::new("Add insert…", "인서트 추가…");
pub(crate) const ADD_SEND: Message = Message::new("Add send…", "센드 추가…");
pub(crate) const ADD_FX: Message = Message::new("Add FX return…", "FX 리턴 추가…");
pub(crate) const BROWSE_EFFECTS: Message = Message::new("Browse effects…", "이펙트 찾아보기…");
pub(crate) const RESCAN: Message = Message::new("Rescan Audio Units", "Audio Unit 다시 검색");
pub(crate) const RESCAN_SHORT: Message = Message::new("Rescan", "다시 검색");
pub(crate) const EFFECT_FILTERS: Message = Message::new("Local filters", "로컬 필터");
pub(crate) const NO_EFFECT_FILTERS: Message =
    Message::new("No filters available", "사용 가능한 필터가 없습니다");
pub(crate) const EFFECT_TYPE: Message = Message::new("Type", "종류");
pub(crate) const EFFECT_MANUFACTURER: Message = Message::new("Manufacturer", "제조사");
pub(crate) const CLEAR_EFFECT_FILTERS: Message = Message::new("Clear filters", "필터 지우기");
pub(crate) const RESET_EFFECT_SEARCH: Message =
    Message::new("Show all effects", "모든 이펙트 보기");
pub(crate) const EFFECT_COLLECTION: Message = Message::new("Effect collection", "이펙트 모음");
pub(crate) const EFFECT_FAVORITES: Message = Message::new("Favorites", "즐겨찾기");
pub(crate) const EFFECT_RECENT: Message = Message::new("Recent", "최근 사용");
pub(crate) const EFFECT_COLLECTION_SCOPE: Message =
    Message::new("Kept in this window only", "이 창에서만 유지");
pub(crate) const EFFECT_RECENT_ORDER: Message = Message::new("Most recent first", "최근 사용순");
pub(crate) const FAVORITE_EFFECT: Message = Message::new("Add to favorites", "즐겨찾기에 추가");
pub(crate) const UNFAVORITE_EFFECT: Message =
    Message::new("Remove from favorites", "즐겨찾기에서 제거");
pub(crate) const EFFECT_OPTIONS: Message = Message::new("Effect options", "이펙트 옵션");
pub(crate) const NO_EFFECT_FAVORITES: Message = Message::new(
    "No favorite effects.",
    "즐겨찾기에 추가한 이펙트가 없습니다.",
);
pub(crate) const NO_RECENT_EFFECTS: Message = Message::new(
    "No recently added effects.",
    "최근 추가한 이펙트가 없습니다.",
);
pub(crate) const SCANNING: Message = Message::new("Scanning Audio Units…", "Audio Unit 검색 중…");
pub(crate) const SCAN_FAILED: Message = Message::new(
    "Couldn’t scan Audio Units.",
    "Audio Unit을 검색하지 못했습니다.",
);
pub(crate) const NO_AUDIO_UNITS: Message =
    Message::new("No Audio Units found.", "설치된 Audio Unit이 없습니다.");
pub(crate) const NO_MATCHING_UNITS: Message = Message::new(
    "No matching Audio Units.",
    "검색과 일치하는 Audio Unit이 없습니다.",
);
pub(crate) const STEREO: Message = Message::new("Stereo", "스테레오");
pub(crate) const STEREO_UNCONFIRMED: Message =
    Message::new("Stereo unconfirmed", "스테레오 미확인");
pub(crate) const PROBING: Message = Message::new("Checking Audio Unit…", "Audio Unit 확인 중…");
pub(crate) const PROBE_FAILED: Message = Message::new(
    "Couldn’t add Audio Unit.",
    "Audio Unit을 추가하지 못했습니다.",
);
pub(crate) const RETRY: Message = Message::new("Retry", "다시 시도");
pub(crate) const SKIP: Message = Message::new("Skip", "건너뛰기");
pub(crate) const UNSKIP: Message = Message::new("Show in chooser", "추가 목록에 다시 표시");
pub(crate) const SKIPPED: Message = Message::new("Skipped", "건너뜀");
pub(crate) const PREPARING: Message = Message::new("Preparing", "준비 중");
pub(crate) const PREPARED: Message = Message::new("Ready", "준비됨");
pub(crate) const AUTO_BYPASSED: Message = Message::new("Automatically bypassed", "자동 바이패스");
pub(crate) const EFFECT_FAILED: Message = Message::new("Effect failed", "이펙트 오류");
pub(crate) const EDITOR_FAILED: Message = Message::new(
    "Couldn’t control the Audio Unit editor.",
    "Audio Unit 편집기를 제어하지 못했습니다.",
);
pub(crate) const FLUSH_FAILED: Message = Message::new(
    "Couldn’t capture the Audio Unit edits. Retry before continuing.",
    "Audio Unit 편집 상태를 가져오지 못했습니다. 계속하려면 다시 시도하세요.",
);
pub(crate) const FLUSHING: Message = Message::new(
    "Capturing Audio Unit edits…",
    "Audio Unit 편집 상태 확인 중…",
);
pub(crate) const FLUSH_STALE: Message = Message::new(
    "The project changed while capturing Audio Unit edits. Try again.",
    "Audio Unit 편집 상태를 가져오는 동안 곡이 변경되었습니다. 다시 시도하세요.",
);
pub(crate) const NO_EDITOR: Message = Message::new(
    "Connect an audio engine to open the editor.",
    "편집기를 열려면 오디오 엔진을 연결하세요.",
);
pub(crate) const EDITOR_NEEDS_OUTPUT: Message = Message::new(
    "Choose an audio output before opening the editor.",
    "편집기를 열려면 먼저 오디오 출력을 선택하세요.",
);
pub(crate) const OPEN_EDITOR: Message = Message::new("Open editor…", "편집기 열기…");
pub(crate) const CLOSE_EDITOR: Message = Message::new("Close editor", "편집기 닫기");
pub(crate) const FACTORY_PRESETS: Message = Message::new("Factory presets…", "기본 프리셋…");
pub(crate) const REPLACE_INSTRUMENT: Message = Message::new("Replace instrument…", "악기 교체…");
pub(crate) const INSTRUMENT_FAILED: Message = Message::new("Instrument failed", "악기 오류");
pub(crate) const INSTRUMENT_UNCHECKED: Message = Message::new("Not checked", "미확인");
pub(crate) const INSTRUMENT_UNSUPPORTED: Message = Message::new(
    "Audio Unit instruments aren’t supported on this platform.",
    "이 플랫폼에서는 Audio Unit 악기를 지원하지 않습니다.",
);
pub(crate) const MOVE_UP: Message = Message::new("Move earlier", "앞으로 이동");
pub(crate) const MOVE_DOWN: Message = Message::new("Move later", "뒤로 이동");
pub(crate) const REMOVE_INSERT: Message = Message::new("Remove insert", "인서트 제거");
pub(crate) const REMOVE_FX: Message = Message::new("Remove FX return", "FX 리턴 제거");
pub(crate) const SEND_DETAILS: Message = Message::new("Send settings…", "센드 설정…");
pub(crate) const BACK_TO_SENDS: Message = Message::new("Back to sends", "센드 목록으로");
pub(crate) const SEND_ENABLED: Message = Message::new("Send enabled", "센드 켜기");
pub(crate) const PRE_FADER: Message = Message::new("Pre-fader", "프리 페이더");
pub(crate) const POST_FADER: Message = Message::new("Post-fader", "포스트 페이더");
pub(crate) const PAN_LOCK: Message = Message::new("Follow channel pan", "채널 팬 따르기");
pub(crate) const DISCONNECT_SEND: Message = Message::new("Disconnect send", "센드 연결 해제");

pub(crate) fn effect_failure(kind: foil_audio::EffectFailureKind) -> Message {
    use foil_audio::EffectFailureKind::*;
    match kind {
        Unavailable => Message::new("Unavailable", "사용할 수 없음"),
        Missing => Message::new("Not installed", "설치되지 않음"),
        Version => Message::new("Version mismatch", "버전 불일치"),
        Authorization => Message::new("Awaiting authorization", "인증 대기 중"),
        Timeout => Message::new("Timed out", "응답 시간 초과"),
        Crash => Message::new("Host crashed", "호스트 비정상 종료"),
        Render => EFFECT_FAILED,
        Deadline => Message::new("Missed audio deadline", "오디오 처리 지연"),
        InstrumentOverflow => Message::new(
            "Instrument MIDI overflow. Reduce note density and retry.",
            "악기 MIDI 처리 한도를 초과했습니다. 음표 밀도를 줄이고 다시 시도하세요.",
        ),
    }
}

pub(crate) fn dropout_count(locale: Locale, count: u64) -> String {
    sentence!(locale, "Dropouts: {count}", "드롭아웃: {count}")
}

pub(crate) fn routing_error(locale: Locale, error: &foil_project::session::EditError) -> String {
    use foil_project::session::EditError::*;
    if locale == Locale::En {
        return error.to_string();
    }
    match error {
        StaleRouting => "곡이 변경되었습니다. 라우팅 편집을 다시 시도하세요.".into(),
        RoutingChannel(channel) => format!("라우팅 채널 {channel:?}을 사용할 수 없습니다."),
        RoutingDevice => "해당 채널에 인서트가 없습니다.".into(),
        RoutingIndex => "채널의 기존 인서트 위치를 선택하세요.".into(),
        InvalidAudioUnit => "Audio Unit ID 또는 표시 이름이 유효하지 않습니다.".into(),
        AudioUnitStateSize => "Audio Unit 상태가 지원 크기를 초과합니다.".into(),
        ReturnLimit(limit) => format!("FX 리턴은 최대 {limit}개까지 추가할 수 있습니다."),
        InvalidSend => "센드는 기존 소스 트랙과 FX 리턴을 연결해야 합니다.".into(),
        DuplicateSend => "이미 연결된 채널입니다.".into(),
        MissingSend => "센드 연결이 없습니다.".into(),
        _ => error.to_string(),
    }
}

pub(crate) fn open_device(locale: Locale, channel: &str, device: &str) -> String {
    sentence!(
        locale,
        "Open {channel} {device}…",
        "{channel}의 {device} 열기…"
    )
}

pub(crate) fn device_action(locale: Locale, channel: &str, device: &str, bypassed: bool) -> String {
    let verb = if bypassed {
        ENABLE.in_locale(locale)
    } else {
        BYPASS.in_locale(locale)
    };
    sentence!(
        locale,
        "{verb} {channel} {device}",
        "{channel}의 {device} {verb}"
    )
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
            "{channel} captured stereo peak: left {} dBFS, right {} dBFS. Not clipped.",
            "{channel} 캡처 스테레오 피크: 왼쪽 {} dBFS, 오른쪽 {} dBFS. 클리핑 없음.",
            peak(left),
            peak(right)
        ),
        _ => sentence!(
            locale,
            "{channel} captured stereo peak: no signal.",
            "{channel} 캡처 스테레오 피크: 신호 없음."
        ),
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
        return sentence!(
            locale,
            "{channel} sample peak: output unconnected.",
            "{channel} 샘플 피크: 출력 연결 안 됨."
        );
    }
    if hold == [None, None] {
        return sentence!(
            locale,
            "{channel} sample peak: no signal.",
            "{channel} 샘플 피크: 신호 없음."
        );
    }
    let [left, right] = hold.map(|db| db.map_or_else(|| SILENCE.in_locale(locale).into(), peak));
    let clip = if clipped {
        Message::new(" Clip latched.", " 클립 표시가 켜져 있습니다.").in_locale(locale)
    } else {
        ""
    };
    sentence!(
        locale,
        "{channel} sample peak: left {left} dBFS, right {right} dBFS.{clip}",
        "{channel} 샘플 피크: 왼쪽 {left} dBFS, 오른쪽 {right} dBFS.{clip}"
    )
}

pub(crate) fn clip_latch(locale: Locale, channel: &str, clipped: bool) -> String {
    let status = if clipped {
        Message::new("clipped", "클리핑 발생").in_locale(locale)
    } else {
        Message::new("not clipped", "클리핑 없음").in_locale(locale)
    };
    sentence!(
        locale,
        "Reset {channel} clip latch ({status})",
        "{channel} 클립 표시 초기화 ({status})"
    )
}

pub(crate) fn master_route(master: &str) -> String {
    format!("{master} → {OUTPUT}")
}

pub(crate) fn track_route(file: Option<&str>, track: &str) -> String {
    match file {
        Some(file) => format!("{file} → {track} → Master → {OUTPUT}"),
        None => format!("{track} → Master → {OUTPUT}"),
    }
}

pub(crate) fn elapsed(time: Time) -> String {
    super::transport::elapsed_time(Duration::from_secs_f64(time.seconds()))
}

pub(crate) fn source_info(locale: Locale, rate_hz: u32, channels: u16, duration: Time) -> String {
    let layout = if channels == 1 {
        Message::new("Mono", "모노").in_locale(locale)
    } else {
        Message::new("Stereo", "스테레오").in_locale(locale)
    };
    sentence!(
        locale,
        "{} · {layout} · File {}",
        "{} · {layout} · 파일 {}",
        super::output::rate(rate_hz),
        elapsed(duration)
    )
}

pub(crate) fn clip_source(locale: Locale, source: Range<Time>) -> String {
    let duration = Time::from_ticks(source.end.ticks() - source.start.ticks());
    sentence!(
        locale,
        "Clip {} · Source {}–{}",
        "클립 {} · 소스 {}–{}",
        elapsed(duration),
        elapsed(source.start),
        elapsed(source.end)
    )
}

pub(crate) fn primary_clip(locale: Locale, count: usize) -> String {
    sentence!(
        locale,
        "Primary clip · {count} selected",
        "대표 클립 · {count}개 선택"
    )
}

pub(crate) fn time_range(locale: Locale, count: usize, time: &Range<Time>) -> (String, String) {
    let count = match locale {
        Locale::En if count == 1 => format!("{count} track"),
        Locale::En => format!("{count} tracks"),
        Locale::Ko => format!("트랙 {count}개"),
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
        "{bounds} · {route} · {metadata} · Clip gain {}",
        "{bounds} · {route} · {metadata} · 클립 게인 {}",
        db(gain)
    )
}

pub(crate) fn slot_list_name(locale: Locale, channel: &str, inserts: bool, count: usize) -> String {
    match (locale, inserts, count) {
        (Locale::En, true, 1) => format!("{channel}: 1 insert…"),
        (Locale::En, true, _) => format!("{channel}: {count} inserts…"),
        (Locale::En, false, 1) => format!("{channel}: 1 send…"),
        (Locale::En, false, _) => format!("{channel}: {count} sends…"),
        (Locale::Ko, true, _) => format!("{channel}: 인서트 {count}개…"),
        (Locale::Ko, false, _) => format!("{channel}: 센드 {count}개…"),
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
        sentence!(locale, "Applied {}", "적용됨 {}", db(row.working_db))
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
