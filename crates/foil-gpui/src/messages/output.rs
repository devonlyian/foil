use foil_audio::{BufferChoice, EngineStatus, PlaybackState};

pub(crate) const OPEN: &str = "Audio output…";
pub(crate) const TITLE: &str = "Audio output";
pub(crate) const DEVICE: &str = "Device";
pub(crate) const RATE: &str = "Sample rate";
pub(crate) const BUFFER: &str = "Buffer size";
pub(crate) const REFRESH: &str = "Refresh";
pub(crate) const APPLY: &str = "Apply";
pub(crate) const RETRY: &str = "Retry";
pub(crate) const DETAILS: &str = "Show details";
pub(crate) const HIDE_DETAILS: &str = "Hide details";
pub(crate) const UNAVAILABLE: &str = "Unavailable";
pub(crate) const UNCONNECTED: &str = "No output connected";
pub(crate) const SELECT_DEVICE: &str = "Select a device";
pub(crate) const NO_DEVICES: &str =
    "No audio outputs found. Connect an output and refresh the device list.";
pub(crate) const REFRESHING: &str = "Refreshing audio outputs…";
pub(crate) const APPLYING: &str = "Applying audio output…";
pub(crate) const APPLY_STOPS: &str =
    "Changing the output stops playback. Press Play to start again.";
pub(crate) const FAULT: &str = "Audio output needs attention";
pub(crate) const PANIC: &str = "Panic";
pub(crate) const PANIC_SHORTCUT: &str = "Mute audio output immediately (Ctrl+Shift+.)";
pub(crate) const MUTED: &str = "Output muted";
pub(crate) const RESUME: &str = "Resume output";

pub(crate) fn state(state: PlaybackState) -> &'static str {
    match state {
        PlaybackState::Stopped => "Stopped",
        PlaybackState::Opening => "Opening output…",
        PlaybackState::Buffering => "Buffering…",
        PlaybackState::Playing => "Playing",
        PlaybackState::Ended => "At project end",
        PlaybackState::Fault => FAULT,
    }
}

pub(crate) fn rate(hz: u32) -> String {
    format!("{} kHz", f64::from(hz) / 1000.)
}

pub(crate) fn buffer(choice: BufferChoice) -> String {
    match choice {
        BufferChoice::Default => "Device default".into(),
        BufferChoice::Fixed(frames) => format!("{frames} frames"),
    }
}

pub(crate) fn summary(status: &EngineStatus, has_error: bool) -> String {
    if status.panic_latched {
        return MUTED.into();
    }
    if has_error {
        return FAULT.into();
    }
    let state = state(status.state);
    let Some(actual) = &status.actual else {
        return state.into();
    };
    let device = status.catalog.label(&actual.choice.id);
    let block = status.observed_block_frames.map_or_else(
        || UNAVAILABLE.to_owned(),
        |frames| format!("{frames} frames"),
    );
    format!(
        "{state} · {} · {} · {block} · {} dropouts",
        device.as_deref().unwrap_or(UNAVAILABLE),
        rate(actual.choice.rate_hz),
        status.dropouts
    )
}

pub(crate) fn telemetry(status: &EngineStatus) -> [String; 4] {
    let actual = status.actual.as_ref().map_or_else(
        || UNCONNECTED.into(),
        |output| {
            let name = status.catalog.label(&output.choice.id);
            format!(
                "{} · {} · {} channels",
                name.as_deref().unwrap_or(UNAVAILABLE),
                rate(output.choice.rate_hz),
                output.channels
            )
        },
    );
    let block = if let Some(frames) = status.observed_block_frames {
        format!("Measured block: {frames} frames")
    } else if let Some(frames) = status.estimated_block_frames {
        format!("Estimated block: {frames} frames")
    } else {
        format!("Measured block: {UNAVAILABLE}")
    };
    let latency = status.estimated_latency.map_or_else(
        || UNAVAILABLE.to_owned(),
        |latency| format!("{:.1} ms", latency.as_secs_f64() * 1000.),
    );
    [
        actual,
        block,
        format!("Estimated output latency: {latency}"),
        format!("{} dropouts · {} xruns", status.dropouts, status.xruns),
    ]
}

pub(crate) const REALTIME_DENIED: &str = "The system did not grant real-time audio scheduling.";
pub(crate) const UNSUPPORTED_DEVICE: &str = "No supported stereo configuration";
pub(crate) const INVALID_DRAFT: &str =
    "This output choice is no longer available. Select a device and try again.";
pub(crate) const ALREADY_OPEN: &str = "An audio project is already open.";

pub(crate) fn non_finite(count: u64) -> String {
    format!("{count} invalid output samples were silenced")
}
