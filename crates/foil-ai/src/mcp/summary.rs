//! What `session_summary` tells an external tool. The host fills it from the open song.

use serde::Serialize;
use uuid::Uuid;

use crate::{coordinator::TimingSummary, tools::ToolId};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SongSummary {
    pub project: String,
    pub branch: String,
    /// Pass this back as `base_revision` when proposing edits.
    pub revision: u64,
    /// The tempo at the playhead, in quarter notes per minute.
    pub tempo_bpm: f64,
    /// The time signature at the playhead.
    pub meter: String,
    pub timing: TimingSummary,
    pub pulses_per_quarter: u64,
    pub playhead_pulse: u64,
    pub selected_clips: Vec<ToolId>,
    pub edits_allowed: bool,
    /// The latest proposal from an external tool, if there was one.
    pub review: Option<SongReview>,
    pub tracks: Vec<SongTrack>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SongReview {
    pub proposal_id: Uuid,
    pub state: ReviewState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    WaitingForReview,
    Applied,
    NotApplied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SongTrack {
    pub track_id: ToolId,
    pub name: String,
    pub kind: SongTrackKind,
    pub clips: Vec<SongClip>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SongTrackKind {
    Instrument,
    Audio,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SongClip {
    pub clip_id: ToolId,
    pub name: String,
    pub kind: SongClipKind,
    pub start_pulse: u64,
    pub end_pulse: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SongClipKind {
    Midi,
    Audio,
}
