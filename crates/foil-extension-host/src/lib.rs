//! The restricted child process that runs one extension command and exits.
//!
//! The extension sees only the `foil` object passed to `activate`. Everything it
//! sends is bounded plain data that the parent validates again.

mod channel;
mod runtime;

use foil_extensions::protocol::FailureCode;

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("invalid extension host request")]
    Protocol,
    #[error("extension host pipe failed")]
    Pipe(#[from] std::io::Error),
    #[error("extension failed: {0:?}")]
    Extension(FailureCode),
}

/// Serves exactly one request from standard input and answers on standard output.
pub fn run_stdio() -> Result<(), HostError> {
    runtime::serve(
        Box::new(std::io::stdin().lock()),
        Box::new(std::io::stdout().lock()),
    )
}
