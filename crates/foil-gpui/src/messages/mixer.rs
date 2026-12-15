use crate::{
    messages::timeline::db,
    review::{Row, Status},
    session::{ChannelId, DeviceId},
};

pub(crate) const INSERTS: &str = "Inserts";
pub(crate) const SENDS: &str = "Sends";
pub(crate) const OUTPUT_BUS: &str = "Stereo out";
pub(crate) const CLIP: &str = "Clip";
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

pub(crate) fn panel_title(channel: ChannelId, section: &str) -> String {
    format!("{} · {section}", channel.name())
}

pub(crate) fn device_name(channel: ChannelId, device: DeviceId) -> String {
    panel_title(channel, device.name())
}

pub(crate) fn open_device(channel: ChannelId, device: DeviceId) -> String {
    format!("Open {} {}…", channel.name(), device.name())
}

pub(crate) fn device_action(channel: ChannelId, device: DeviceId, bypassed: bool) -> String {
    let verb = if bypassed { ENABLE } else { BYPASS };
    format!("{verb} {} {}", channel.name(), device.name())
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

pub(crate) fn destination(source: ChannelId) -> &'static str {
    if source == ChannelId::Master {
        OUTPUT_BUS
    } else {
        ChannelId::Master.name()
    }
}

pub(crate) fn send_short(destination: ChannelId) -> &'static str {
    match destination {
        ChannelId::Reverb => "Rev",
        ChannelId::Delay => "Dly",
        _ => destination.name(),
    }
}

pub(crate) fn peak(dbfs: f32) -> String {
    let sign = if dbfs < 0. { "−" } else { "" };
    format!("{sign}{:.1}", dbfs.abs())
}

pub(crate) fn meter_description(channel: ChannelId, levels: [Option<f32>; 2]) -> String {
    let [left, right] = levels;
    match (left, right) {
        (Some(left), Some(right)) => format!(
            "{} captured stereo peak: left {} dBFS, right {} dBFS. Not clipped.",
            channel.name(),
            peak(left),
            peak(right)
        ),
        _ => format!("{} captured stereo peak: no signal.", channel.name()),
    }
}

pub(crate) fn slot_list_name(channel: ChannelId, inserts: bool, count: usize) -> String {
    if inserts {
        let noun = if count == 1 { "insert" } else { "inserts" };
        format!("{}: {count} {noun}…", channel.name())
    } else {
        let noun = if count == 1 { "send" } else { "sends" };
        format!("{}: {count} {noun}…", channel.name())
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
