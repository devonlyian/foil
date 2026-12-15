use crate::messages::timeline::db;
use foil_project::{
    review::{Row, Status},
    session::{Channel, ChannelId, DeviceId},
    time::Time,
};
use std::{ops::Range, time::Duration};

pub(crate) const INSERTS: &str = "Inserts";
pub(crate) const SENDS: &str = "Sends";
pub(crate) const OUTPUT_BUS: &str = "Stereo out";
pub(crate) const CLIP: &str = "Clip";
pub(crate) const TIME_RANGE: &str = "Time range";
pub(crate) const GAIN: &str = "Gain";
pub(crate) const PAN: &str = "Pan";
pub(crate) const CLOSE: &str = "Close";
pub(crate) const BACK_TO_INSERTS: &str = "Back to inserts";
pub(crate) const EMPTY: &str = "—";
pub(crate) const FX: &str = "FX";
pub(crate) const SHOW_PREVIOUS: &str = "Previous mixer channel";
pub(crate) const SHOW_NEXT: &str = "Next mixer channel";
pub(crate) const ON: &str = "On";
pub(crate) const OFF: &str = "Off";
pub(crate) const ENABLED: &str = "Enabled";
pub(crate) const BYPASSED: &str = "Bypassed";
pub(crate) const BYPASS: &str = "Bypass";
pub(crate) const ENABLE: &str = "Enable";
pub(crate) const EQ_BYPASSED: &str = "EQ bypassed";
pub(crate) const EQ_WRITE_SCOPE: &str =
    "To change this EQ, approve the proposed range in Assistant or History.";
pub(crate) const VISUAL_DEVICE: &str =
    "Visual settings only. No plug-in or signal processing is running.";
pub(crate) const NO_CLIP: &str = "This channel has no clip.";
pub(crate) const NO_CLIP_SELECTED: &str = "No clip selected";
pub(crate) const SILENCE: &str = "−∞";
pub(crate) const LEVEL_UNIT: &str = "dBFS";
pub(crate) const GAIN_UNIT: &str = "dB";
pub(crate) const WORKING_RANGE: &str = "Working range";
pub(crate) const AT_PLAYHEAD: &str = "At playhead";
pub(crate) const PREVIEW_AT_PLAYHEAD: &str = "Preview at playhead";
pub(crate) const PROPOSED_RANGE: &str = "Proposed range";
pub(crate) const BARS: &str = "Bars";
pub(crate) const REVIEW_BARS: &str = "5–8";
pub(crate) const LIMITER_SHORT: &str = "Lim";
pub(crate) const LIMITER_BYPASSED: &str = "Lim×";
const OUTPUT: &str = "Output 1/2";

pub(crate) fn panel_title(channel: &str, section: &str) -> String {
    format!("{channel} · {section}")
}

pub(crate) fn device_name(channel: &str, device: DeviceId) -> String {
    panel_title(channel, device.name())
}

pub(crate) fn open_device(channel: &str, device: DeviceId) -> String {
    format!("Open {channel} {}…", device.name())
}

pub(crate) fn device_action(channel: &str, device: DeviceId, bypassed: bool) -> String {
    let verb = if bypassed { ENABLE } else { BYPASS };
    format!("{verb} {channel} {}", device.name())
}

pub(crate) fn device_status(bypassed: bool) -> &'static str {
    if bypassed { BYPASSED } else { ENABLED }
}

pub(crate) fn device_short(device: DeviceId) -> &'static str {
    match device {
        DeviceId::Comp => "Comp",
        _ => device.name(),
    }
}

pub(crate) fn destination(source: ChannelId, master_name: &str) -> &str {
    if source == ChannelId::Master {
        OUTPUT_BUS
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

pub(crate) fn meter_description(channel: &str, levels: [Option<f32>; 2]) -> String {
    let [left, right] = levels;
    match (left, right) {
        (Some(left), Some(right)) => format!(
            "{channel} captured stereo peak: left {} dBFS, right {} dBFS. Not clipped.",
            peak(left),
            peak(right)
        ),
        _ => format!("{channel} captured stereo peak: no signal."),
    }
}

pub(crate) fn finite_db(db: f32) -> Option<f32> {
    db.is_finite().then_some(db)
}

pub(crate) fn sample_peak(connected: bool, db: f32) -> String {
    if connected {
        finite_db(db).map_or_else(|| SILENCE.into(), peak)
    } else {
        EMPTY.into()
    }
}

pub(crate) fn sample_meter_description(
    channel: &str,
    hold: [Option<f32>; 2],
    connected: bool,
    clipped: bool,
) -> String {
    if !connected {
        return format!("{channel} sample peak: output unconnected.");
    }
    if hold == [None, None] {
        return format!("{channel} sample peak: no signal.");
    }
    let [left, right] = hold.map(|db| db.map_or_else(|| SILENCE.into(), peak));
    let clip = if clipped { " Clip latched." } else { "" };
    format!("{channel} sample peak: left {left} dBFS, right {right} dBFS.{clip}")
}

pub(crate) fn clip_latch(channel: &str, clipped: bool) -> String {
    let status = if clipped { "clipped" } else { "not clipped" };
    format!("Reset {channel} clip latch ({status})")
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

pub(crate) fn source_info(rate_hz: u32, channels: u16, duration: Time) -> String {
    let layout = if channels == 1 { "Mono" } else { "Stereo" };
    format!(
        "{} · {layout} · File {}",
        super::output::rate(rate_hz),
        elapsed(duration)
    )
}

pub(crate) fn clip_source(source: Range<Time>) -> String {
    let duration = Time::from_ticks(source.end.ticks() - source.start.ticks());
    format!(
        "Clip {} · Source {}–{}",
        elapsed(duration),
        elapsed(source.start),
        elapsed(source.end)
    )
}

pub(crate) fn primary_clip(count: usize) -> String {
    format!("Primary clip · {count} selected")
}

pub(crate) fn time_range(count: usize, time: &Range<Time>) -> (String, String) {
    let noun = if count == 1 { "track" } else { "tracks" };
    (
        format!("{count} {noun}"),
        format!("{}–{}", elapsed(time.start), elapsed(time.end)),
    )
}

pub(crate) fn overview_source(route: &str, metadata: &str, bounds: &str, gain: f32) -> String {
    format!("{bounds} · {route} · {metadata} · Clip gain {}", db(gain))
}

pub(crate) fn slot_list_name(channel: &str, inserts: bool, count: usize) -> String {
    if inserts {
        let noun = if count == 1 { "insert" } else { "inserts" };
        format!("{channel}: {count} {noun}…")
    } else {
        let noun = if count == 1 { "send" } else { "sends" };
        format!("{channel}: {count} {noun}…")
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

pub(crate) fn eq_range_value(row: Row) -> String {
    if row.status == Status::Applied {
        format!("Applied {}", db(row.working_db))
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
