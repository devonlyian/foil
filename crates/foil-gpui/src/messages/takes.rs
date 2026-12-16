use std::{ops::Range, time::Duration};

use foil_project::time::{TICKS_PER_SECOND, Time};

use super::transport::elapsed_time;

pub(crate) const SHOW: &str = "Show takes";
pub(crate) const CLIP: &str = "Clip";
pub(crate) const TAKES: &str = "Takes";
pub(crate) const COMP: &str = "Active comp";
pub(crate) const EMPTY_COMP: &str = "No active clips";
pub(crate) const ORIGINALS: &str = "Preserved originals";
pub(crate) const ORIGINAL: &str = "Original";
pub(crate) const ACTIVE: &str = "Active";
pub(crate) const MISSING: &str = "Missing";
pub(crate) const WHOLE: &str = "Use whole take";
pub(crate) const LINK: &str = "Link tracks…";
pub(crate) const LINK_TITLE: &str = "Link tracks";
pub(crate) const LINK_HELP: &str = "Match by lane position";
pub(crate) const LINK_SCOPE: &str =
    "Select at least one other track. Takes are matched by number, not by recording time.";
pub(crate) const UNLINK: &str = "Unlink";
pub(crate) const UNLINKED: &str = "Tracks unlinked because a member was removed.";
pub(crate) const SWIPE: &str =
    "Swipe a take, or extend a range with Shift + arrow and press Enter.";

pub(crate) fn name(ordinal: Option<usize>) -> String {
    ordinal.map_or_else(|| ORIGINAL.into(), |ordinal| format!("Take {ordinal}"))
}

pub(crate) fn duration(time: Time) -> String {
    elapsed_time(Duration::from_millis(
        time.ticks() / (TICKS_PER_SECOND / 1000),
    ))
}

pub(crate) fn target(track: &str, take: &str, time: Range<Time>) -> String {
    format!(
        "{track} · {take} · {} – {}",
        duration(time.start),
        duration(time.end)
    )
}

pub(crate) fn linked_tracks(count: usize, names: &str) -> String {
    format!("{count} linked tracks: {names}")
}
