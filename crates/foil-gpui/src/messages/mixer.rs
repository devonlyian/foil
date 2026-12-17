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
pub(crate) const CLIP: Message = Message::new("Clip", "클립");
pub(crate) const EVENT: Message = Message::new("Event", "이벤트");
pub(crate) const SINGLE_CHANNEL: Message = Message::new("Single channel", "단일 채널");
pub(crate) const SELECT_CHANNEL: Message = Message::new("Select channel", "채널 선택");
pub(crate) const NO_CHANNEL_SELECTED: Message =
    Message::new("No channel selected", "선택된 채널 없음");
pub(crate) const NO_TRACK_SELECTED: Message =
    Message::new("No track selected", "선택된 트랙이 없습니다");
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
pub(crate) const NO_CLIP: Message =
    Message::new("This channel has no clip.", "이 채널에는 클립이 없습니다.");
pub(crate) const NO_CLIP_SELECTED: Message = Message::new("No clip selected", "선택한 클립 없음");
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

fn elapsed(time: Time) -> String {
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
