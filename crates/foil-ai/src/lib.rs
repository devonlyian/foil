//! Model connections and native Assistant tools for cloud and local providers, and the local
//! MCP server through which external tools reach the same edit checks.

pub mod coordinator;
pub mod credentials;
pub mod mcp;
pub mod provider;
mod runtime;
pub mod tools;

pub use tokio_util::sync::CancellationToken;
