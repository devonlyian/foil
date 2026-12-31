//! Monitor-only Live Set preparation and performance.
mod deck;
mod editor;
pub use crate::routing::vocal::VocalError;
pub(crate) use editor::eligible_pitch_parameters;
pub use editor::{EditorEvent, Installation, LiveEditor, installation, pitch_parameters};
mod grid;
mod health;
pub(crate) use health::Observation;
pub use health::{
    CheckLength, Interruptions, LiveHealth, PROCESSING_BUDGET, ROUND_TRIP_TARGET, Soundcheck,
};
mod media;
mod mix;
pub use crate::engine::{LiveCommand, LiveHandle};
pub use grid::{BarPosition, LiveGrid};
pub use media::{BackingInfo, PreparedBacking, analyze, prepare_backing};
pub use mix::{LiveDeckFault, LiveMix, LivePlayback, LiveStatus, PreparedSong, PreparedTalk};
pub(crate) use mix::{LiveRender, LiveSwitches, RenderCommand, RenderPort};

/// Commanded correction, not a measurement of the output signal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PitchReading {
    pub hz: f64,
    pub target: i32,
    pub cents: f64,
    pub confidence: f64,
    pub bypassed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum PitchStatus {
    #[default]
    Off,
    Bypassed,
    NoKey,
    Tracking,
    Correcting(PitchReading),
    ExternalManual,
    ExternalMapped,
    Unavailable,
}

impl PitchStatus {
    pub(crate) fn without_input(self) -> Self {
        match self {
            Self::Off | Self::NoKey | Self::Unavailable => self,
            _ => Self::Bypassed,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LiveAudioError {
    #[error(transparent)]
    Vocal(#[from] VocalError),
    #[error("Invalid Live Set audio or device configuration")]
    Invalid,
    #[error("Live preparation cancelled")]
    Cancelled,
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
