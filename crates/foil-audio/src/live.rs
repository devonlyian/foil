//! Monitor-only Live Set preparation and performance.
mod deck;
mod editor;
pub use crate::routing::vocal::VocalError;
pub use editor::{EditorEvent, Installation, LiveEditor, installation};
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
