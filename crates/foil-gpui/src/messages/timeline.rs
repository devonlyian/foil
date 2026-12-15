use std::ops::Range;

use foil_project::{
    review::{Block, Row, Status},
    session::EditError,
    time::{TempoMap, Time},
};

use super::clip_edit::{REPLACE, SNAP, time_bounds};

pub(crate) const TRACKS: &str = "Tracks";
pub(crate) const OVERVIEW: &str = "Arrangement Overview";
pub(crate) const OVERVIEW_PAN: &str =
    "Drag or use Left and Right to pan without moving the playhead";
pub(crate) const RULER: &str = "Time ruler";
pub(crate) const RULER_SEEK: &str =
    "Click to seek or use Left and Right to move by a sixteenth note";
pub(crate) const INTRO: &str = "Intro";
pub(crate) const VERSE: &str = "Verse";
pub(crate) const CHORUS: &str = "Chorus";
pub(crate) const ARM: &str = "Record arm";
pub(crate) const MONITOR: &str = "Input monitoring";
pub(crate) const RECORD_UNAVAILABLE: &str = "Record arm requires an audio engine";
pub(crate) const MONITOR_UNAVAILABLE: &str = "Input monitoring requires an audio engine";
pub(crate) const MONITOR_UNIMPLEMENTED: &str = "Input monitoring is not implemented yet";
pub(crate) const MUTE: &str = "Mute";
pub(crate) const SOLO: &str = "Solo";
pub(crate) const GAIN: &str = "Track gain";
pub(crate) const CLIP_EDIT: &str = "Double-click or press Enter to open Edit";
pub(crate) const AUDIO_CLIP_EDIT: &str = "Drag to move or trim with Pointer. Press Enter to open Edit or Shift+Enter to toggle selection.";
pub(crate) const BOX_SELECT: &str = "Select clips";
pub(crate) const SELECT_RANGE: &str = "Select range";
pub(crate) const MOVE_CLIPS: &str = "Move";
pub(crate) const TRIM_CLIP: &str = "Trim";
pub(crate) const SPLIT_CLIPS: &str = "Split";

fn snap_label(snapped: bool) -> &'static str {
    if snapped { SNAP } else { "Free" }
}

pub(crate) fn clip_preview(
    action: &str,
    track: &str,
    rows: usize,
    tempo: &TempoMap,
    time: &Range<Time>,
    snapped: bool,
    replace: usize,
) -> String {
    use std::fmt::Write as _;
    let time = time_bounds(time, tempo);
    let mut label = format!("{action} · {track}");
    if rows > 1 {
        let _ = write!(label, " · {rows} tracks");
    }
    let _ = write!(label, " · {time} · {}", snap_label(snapped));
    if replace != 0 {
        let _ = write!(label, " · {REPLACE} {replace}");
    }
    label
}

pub(crate) fn preview_unchanged(action: &str, snapped: bool) -> String {
    format!("{action} · No change · {}", snap_label(snapped))
}

pub(crate) fn preview_invalid(action: &str, error: &EditError, snapped: bool) -> String {
    format!("{action} · {error} · {}", snap_label(snapped))
}

pub(crate) fn db(value: f32) -> String {
    let sign = if value.is_sign_negative() { "−" } else { "" };
    format!("{sign}{:.1} dB", value.abs())
}

pub(crate) fn review_value(row: Row, compact: bool) -> String {
    if let Some(work) = row.working.filter(|_| row.status == Status::Applied) {
        if compact {
            "Applied".into()
        } else {
            format!("Applied {}", db(work.db))
        }
    } else if compact {
        format!("Δ {}", db(row.proposed.db).trim_end_matches(" dB"))
    } else {
        format!("Δ EQ {}", db(row.proposed.db))
    }
}

pub(crate) fn review_description(row: Row) -> String {
    let value = review_value(row, false);
    let reason = match row.block {
        Some(Block::EqBypassed) => "EQ bypassed. Enable EQ to restore the path.",
        Some(Block::ChannelMuted) => "Track muted. Unmute the track to restore the path.",
        Some(Block::MasterMuted) => "Master muted. Unmute Master to restore the path.",
        Some(Block::OtherSolo) => {
            "Another track is soloed. Solo this track too or clear the other solos."
        }
        Some(Block::Conflict) => "The working EQ changed. Review or uncheck this proposal.",
        None => return value,
    };
    format!("{value} · {reason}")
}

pub(crate) fn review_block(row: Row) -> Option<&'static str> {
    Some(match row.block? {
        Block::EqBypassed => "EQ bypassed",
        Block::ChannelMuted => "Track muted",
        Block::MasterMuted => "Master muted",
        Block::OtherSolo => "Other track soloed",
        Block::Conflict => "EQ changed",
    })
}
