//! Multitrack recording: input devices, permission, take storage and the recovery journal.

mod align;
mod input;
mod journal;
mod monitor;
mod permission;
mod runtime;
mod schedule;
mod storage;
mod worker;

pub use input::*;
pub use journal::*;
pub use monitor::InputMeter;
pub(crate) use monitor::{DenseRoute, LiveTrack, Monitor, MonitorBlock, MonitorMask};
pub use permission::*;
pub use runtime::{
    RecordingDestination, RecordingEnd, RecordingId, RecordingPhase, RecordingPlan,
    RecordingResult, RecordingStatus,
};
pub(crate) use runtime::{RecordingRun, StopCause, audio_offset_ns};
pub(crate) use schedule::BeatGrid;
pub use schedule::{FrameSchedule, RecordSchedule};
pub use storage::*;
pub(crate) use worker::{CommitBlock, RecordTask, WorkerInput, commit_pipe};
