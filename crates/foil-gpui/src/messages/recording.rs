use std::{path::Path, time::Duration};

use foil_project::session::ChannelId;

use super::transport::elapsed_time;

pub(crate) const RECOVERY_TITLE: &str = "Recover an interrupted recording?";
pub(crate) const RECOVERY_FAILED: &str = "Recording couldn’t be recovered";
pub(crate) const RECOVER: &str = "Recover recording…";
pub(crate) const LATER: &str = "Later";
pub(crate) const RETRY: &str = "Retry recovery";
pub(crate) const RECOVERING: &str = "Recovering recording…";
pub(crate) const OPEN_COPY: &str = "The recording opens as a new unsaved project.";
pub(crate) const NOT_INSPECTED: &str = "Preserved duration unavailable";
pub(crate) const CANCELED: &str = "Recovery was canceled. The current project was not replaced.";
pub(crate) const CHANGED: &str = "The current project changed while recovery was running.";
pub(crate) const NOT_FOUND: &str =
    "The recording is no longer available for recovery. It may be open in another Foil window.";
pub(crate) const NO_RECOVERY_FOLDER: &str = "Foil’s recovery folder is unavailable.";
pub(crate) const SNAPSHOT_PROTECTED: &str = "An existing unsaved project recovery could not be moved aside. Keep that recovery file somewhere safe before retrying.";

pub(crate) const ADD_TRACK: &str = "Add audio track";
pub(crate) const SETUP: &str = "Recording setup…";
pub(crate) const SETUP_TITLE: &str = "Recording setup";
pub(crate) const APPLY: &str = "Apply";
pub(crate) const CANCEL: &str = "Cancel";
pub(crate) const STOP_FIRST: &str = "Stop recording first.";
pub(crate) const STOP_PLAYBACK: &str = "Stop playback before recording.";
pub(crate) const STOP_SETUP: &str = "Stop playback before changing the recording setup.";
pub(crate) const BUSY: &str = "Finish the current operation before recording.";
pub(crate) const ARM_FIRST: &str = "Arm an audio track before recording.";
pub(crate) const OUTPUT_FIRST: &str = "Choose a supported rate in Audio output…";
pub(crate) const PREVIEW: &str = "Use headphones to avoid feedback.";
pub(crate) const ENABLE_MONITOR: &str = "Enable monitoring";
pub(crate) const MONITORING: &str = "Monitoring";
pub(crate) const PERMISSION_READY: &str =
    "Microphone access is ready. Press Record or Monitor again to continue.";
pub(crate) const ACCESS_INTERRUPTED: &str = "Microphone access could not be checked. Try again.";
pub(crate) const SAVE_PENDING: &str = "Save pending";
pub(crate) const STOPPED: &str = "Recording stopped";
pub(crate) const STOP_DETAILS: &str = "Recording stopped…";
pub(crate) const RESULT_CHANGED: &str =
    "The project changed before the recording could be applied.";
pub(crate) const NO_INPUT: &str = "Select an input device, then choose a route for each track.";
pub(crate) const REFRESH: &str = "Refresh inputs";
pub(crate) const INVALID_POSITION: &str =
    "Enter a bar, beat and sixteenth as bar.beat.sixteenth (for example, 1.1.1).";
pub(crate) const NO_ROUTE: &str = "None";
pub(crate) const DONE: &str = "Done";
pub(crate) const INPUT_DEVICE: &str = "Input device";
pub(crate) const CHANNELS: &str = "Channels";
pub(crate) const TRACK: &str = "Track";
pub(crate) const NO_TRACKS: &str = "No audio tracks";
pub(crate) const INPUT_ROUTE: &str = "Input route";
pub(crate) const OFFSET: &str = "Offset (frames)";
pub(crate) const COUNT_IN: &str = "Count-in";
pub(crate) const LOOP: &str = "Loop takes";
pub(crate) const PUNCH: &str = "Punch in/out";
pub(crate) const PREPARING: &str = "Preparing";
pub(crate) const WAITING_FOR_PUNCH: &str = "Waiting for punch";
pub(crate) const FINISHING: &str = "Finishing";
pub(crate) const MICROPHONE_ACCESS: &str = "Microphone access";
pub(crate) const FROM: &str = "From";
pub(crate) const TO: &str = "To";
pub(crate) const INVALID_OFFSET: &str = "Enter an offset in whole frames.";
pub(crate) const UNSUPPORTED_INPUT_RATE: &str = "No configuration at the output rate";
pub(crate) const COUNT_IN_OPTIONS: [&str; 3] = ["Off", "1 bar", "2 bars"];
pub(crate) const USE_SELECTION: &str = "Use selection";
pub(crate) const RECORDING_INPUT: &str = "Recording input";
pub(crate) const RECORDED_INPUT: &str = "Recorded input";
pub(crate) const RECORD_SHORTCUT: &str = "Record (R)";

pub(crate) fn count_in_remaining(beats: u8) -> String {
    format!("Count-in {beats}")
}

pub(crate) fn recording_take(pass: u64) -> String {
    format!("Recording · Take {pass}")
}

pub(crate) fn input_latency(status: &foil_audio::EngineStatus, rate_hz: u32) -> String {
    let latency = |value: Option<Duration>, estimated| {
        value.map_or_else(
            || super::output::UNAVAILABLE.to_owned(),
            |value| {
                let ms = value.as_secs_f64() * 1000.;
                if estimated {
                    format!("{ms:.1} ms (estimated)")
                } else {
                    format!("{ms:.1} ms")
                }
            },
        )
    };
    format!(
        "{} · Input {} · Output {}",
        super::output::rate(rate_hz),
        latency(status.input_latency, status.input_timing_estimated),
        latency(status.estimated_latency, true),
    )
}

pub(crate) fn track_toggle(label: &str, track: &str, enabled: bool) -> String {
    let state = if enabled { "On" } else { "Off" };
    format!("{label} · {track} · {state}")
}

pub(crate) fn input_peak(db: f32) -> String {
    if db.is_finite() {
        format!("In {db:.0}")
    } else {
        "In −∞".to_owned()
    }
}

pub(crate) fn input_peak_description(peak: &str, track: &str, overloads: u64) -> String {
    format!("{peak} dBFS · {track} · {overloads} input overloads")
}

pub(crate) fn pass_failure(applied: usize, total: usize) -> String {
    format!(
        "Could not apply take {} ({applied} applied, {} remaining)",
        applied + 1,
        total - applied,
    )
}

pub(crate) fn offset_hint(rate: Option<u32>) -> String {
    rate.map_or_else(
        || "Positive moves the recording earlier; up to one second either way.".to_owned(),
        |rate| format!("Positive moves the recording earlier (−{rate} to +{rate} frames)."),
    )
}

pub(crate) fn destination(path: &Path) -> String {
    format!("Recordings go to:\n{}", path.display())
}

pub(crate) fn input_signal(status: &foil_audio::EngineStatus) -> String {
    let block = status
        .observed_input_block_frames
        .map_or_else(|| "—".to_owned(), |frames| format!("{frames} frames"));
    format!(
        "Input block: {block} · xruns: {} · monitor drops: {} frames / {} underruns · recording losses: {}",
        status.input_xruns,
        status.monitor_dropped_frames,
        status.monitor_underruns,
        status.recording_losses,
    )
}

pub(crate) fn route(route: foil_audio::InputRoute) -> String {
    match route {
        foil_audio::InputRoute::Mono(channel) => format!("Mono {}", u32::from(channel) + 1),
        foil_audio::InputRoute::Stereo(left, right) => {
            format!("Stereo {}–{}", u32::from(left) + 1, u32::from(right) + 1)
        }
    }
}

pub(crate) fn track_id(id: ChannelId) -> String {
    match id {
        ChannelId::Audio(id) => format!("Audio track {id}"),
        id => format!("{id:?}"),
    }
}

pub(crate) fn tracks(names: &[String]) -> String {
    format!("Tracks: {}", names.join(", "))
}

pub(crate) fn preserved(frames: u64, rate_hz: u32) -> String {
    let elapsed = elapsed_time(Duration::from_millis(frames * 1000 / u64::from(rate_hz)));
    format!("Preserved: {elapsed} · {frames} frames")
}

pub(crate) fn original_location(path: &Path) -> String {
    format!("Original recording folder:\n{}", path.display())
}

pub(crate) fn snapshot_error(path: &Path, error: &impl std::fmt::Display) -> String {
    format!(
        "Could not write the recovered project to {}: {error}",
        path.display()
    )
}

pub(crate) fn release_error(path: &Path, error: &impl std::fmt::Display) -> String {
    format!(
        "The recovered project is preserved at {}, but Foil could not finish recovery: {error}",
        path.display()
    )
}

pub(crate) fn archive_reminder(detail: &str, path: &Path) -> String {
    format!(
        "{detail}\n\nOriginal recordings will stay in:\n{}",
        path.display()
    )
}
