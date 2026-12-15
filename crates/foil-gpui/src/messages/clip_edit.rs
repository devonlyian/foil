use std::{ops::Range, time::Duration};

use foil_project::time::{TempoMap, Time};

use super::transport::{bar_position, elapsed_time};
use crate::timeline;

pub(crate) const POINTER: &str = "Pointer";
pub(crate) const RANGE: &str = "Range";
pub(crate) const SPLIT: &str = "Split";
pub(crate) const SPLIT_AT_CURSOR: &str = "Split at cursor";
pub(crate) const SPLIT_RANGE: &str = "Split range";
pub(crate) const DUPLICATE: &str = "Duplicate";
pub(crate) const COPY: &str = "Copy";
pub(crate) const PASTE: &str = "Paste";
pub(crate) const DELETE: &str = "Delete";
pub(crate) const MOVE_TRIM: &str = "Move and trim";
pub(crate) const MOVE_EARLIER: &str = "Move earlier";
pub(crate) const MOVE_LATER: &str = "Move later";
pub(crate) const MOVE_ABOVE: &str = "Move to track above";
pub(crate) const MOVE_BELOW: &str = "Move to track below";
pub(crate) const TRIM_START: &str = "Trim start to cursor";
pub(crate) const TRIM_END: &str = "Trim end to cursor";
pub(crate) const SNAP: &str = "Snap 1/16";
pub(crate) const ZOOM_IN: &str = "Zoom in";
pub(crate) const ZOOM_OUT: &str = "Zoom out";
pub(crate) const RESET_ZOOM: &str = "Reset zoom";
pub(crate) const ACTIONS_TOOLTIP: &str = "Clip editing and zoom";
pub(crate) const REPLACE_TITLE: &str = "Replace overlapping audio?";
pub(crate) const REPLACE_RANGE: &str = "Empty parts of the range also replace audio.";
pub(crate) const CANCEL: &str = "Cancel";
pub(crate) const REPLACE: &str = "Replace";

pub(crate) fn actions(tool: &str) -> String {
    format!("Clip actions · {tool}")
}

pub(crate) fn compact_tool(tool: &str, snap: bool) -> String {
    if snap {
        format!("{tool} · 1/16")
    } else {
        format!("{tool} · Free")
    }
}

pub(crate) fn selected_clips(count: usize) -> String {
    format!(
        "{count} {} selected",
        if count == 1 { "clip" } else { "clips" }
    )
}

pub(crate) fn selected_range(tracks: usize, range: &Range<Time>, tempo: &TempoMap) -> String {
    format!(
        "{tracks} {} · {}",
        if tracks == 1 { "track" } else { "tracks" },
        time_bounds(range, tempo)
    )
}

pub(crate) fn destination_time(range: &Range<Time>, tempo: &TempoMap) -> String {
    format!("Destination · {}", time_bounds(range, tempo))
}

pub(crate) fn time_bounds(range: &Range<Time>, tempo: &TempoMap) -> String {
    let position = |time: Time| {
        let beat = tempo.beat_at(time);
        let steps = (beat / timeline::SNAP).round() as usize;
        let bar = bar_position(steps / 16 + 1, steps / 4 % 4 + 1, steps % 4 + 1);
        if tempo.time_at(steps as f64 * timeline::SNAP) == Ok(time) {
            bar
        } else {
            let elapsed = elapsed_time(Duration::from_secs_f64(time.seconds()));
            format!("{bar} ({elapsed})")
        }
    };
    format!("{}–{}", position(range.start), position(range.end))
}

pub(crate) fn replacement_impact(clips: usize, tracks: usize) -> String {
    let clip = if clips == 1 { "clip" } else { "clips" };
    let track = if tracks == 1 { "track" } else { "tracks" };
    format!(
        "{clips} {clip} on {tracks} {track} will be shortened or removed. Source files stay unchanged."
    )
}
