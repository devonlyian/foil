//! Text and structured-output model connections, including local and CLI adapters.

pub mod coordinator;
pub mod credentials;
pub mod provider;
mod runtime;
pub mod tools;

pub use tokio_util::sync::CancellationToken;
