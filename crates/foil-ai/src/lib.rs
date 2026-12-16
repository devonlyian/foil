//! Text and structured-output model connections, including local and CLI adapters.

pub mod credentials;
pub mod provider;
mod runtime;
pub mod tools;

// The project dependency is the state/command boundary for the Assistant coordinator.
use foil_project as _;

pub use tokio_util::sync::CancellationToken;
