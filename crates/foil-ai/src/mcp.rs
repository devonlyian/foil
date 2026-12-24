//! Local MCP server for external AI tools. It listens on loopback only, authenticates every
//! request and hands validated calls to the host; it never reads or edits the song itself.

use std::{
    io,
    net::{Ipv4Addr, TcpListener},
    sync::Arc,
    thread::{self, JoinHandle},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    CancellationToken,
    credentials::{ApiKey, CredentialError, CredentialStore},
    provider::ConnectionId,
    tools::{MeasureRange, ReadMidi, ToolId, ToolReply},
};

mod handler;
mod http;
mod summary;
#[cfg(test)]
mod tests;

pub use summary::*;

const CALL_CAPACITY: usize = 8;

/// A running server. Dropping it cancels every call and closes the port before returning.
#[derive(Debug)]
pub struct McpServer {
    port: u16,
    token: ApiKey,
    stop: CancellationToken,
    thread: Option<JoinHandle<()>>,
}

impl McpServer {
    /// Blocks: reads the access token from `store`, creating it if there is none, and
    /// listens on `127.0.0.1`. Without a `port` the system picks a free one.
    ///
    /// Deleting `credential` from the store revokes the token at the next start.
    pub fn start(
        store: Arc<dyn CredentialStore>,
        credential: ConnectionId,
        port: Option<u16>,
    ) -> Result<(Self, McpCalls), McpStartError> {
        let token = access_token(store.as_ref(), credential)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port.unwrap_or(0))).map_err(
            |error| match port {
                Some(port) if error.kind() == io::ErrorKind::AddrInUse => {
                    McpStartError::PortInUse(port)
                }
                _ => McpStartError::Io(error),
            },
        )?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()?;
        let listener = {
            let _runtime = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let (calls, receiver) = mpsc::channel(CALL_CAPACITY);
        let stop = CancellationToken::new();
        let serve = http::serve(
            listener,
            Sha256::digest(token.expose()).into(),
            handler::service(calls, stop.clone()),
            stop.clone(),
        );
        let thread = thread::Builder::new()
            .name("foil-mcp".into())
            .spawn(move || runtime.block_on(serve))?;
        let server = Self {
            port,
            token,
            stop,
            thread: Some(thread),
        };
        Ok((server, McpCalls(receiver)))
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }

    /// Client settings as JSON. They contain the access token, so never log them.
    pub fn client_config(&self) -> ApiKey {
        let config = serde_json::json!({
            "mcpServers": {
                "foil": {
                    "type": "http",
                    "url": self.url(),
                    "headers": { "Authorization": format!("Bearer {}", self.token.expose()) },
                }
            }
        });
        ApiKey::new(config.to_string())
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self.stop.cancel();
        // The server thread only runs async tasks, so this returns at once. Afterwards the
        // port is closed and a new server can take it. A panicked thread has closed it too.
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}

fn access_token(store: &dyn CredentialStore, id: ConnectionId) -> Result<ApiKey, McpStartError> {
    match store.get(id) {
        Ok(token) => Ok(token),
        Err(CredentialError::Missing) => {
            let mut bytes = Zeroizing::new([0; 32]);
            getrandom::fill(bytes.as_mut()).map_err(io::Error::other)?;
            let token = ApiKey::new(URL_SAFE_NO_PAD.encode(bytes.as_ref()));
            store.set(id, &token).map_err(McpStartError::Credentials)?;
            Ok(token)
        }
        Err(error) => Err(McpStartError::Credentials(error)),
    }
}

/// Calls from connected clients, in arrival order. Ends after the server is dropped.
pub struct McpCalls(mpsc::Receiver<McpCall>);

impl McpCalls {
    /// The next call whose client is still waiting. Safe to drop before it resolves.
    pub async fn next(&mut self) -> Option<McpCall> {
        loop {
            let call = self.0.recv().await?;
            if !call.cancel.is_cancelled() {
                return Some(call);
            }
        }
    }
}

/// One tool call waiting for the host. Dropping it answers [`McpRefusal::Unavailable`].
#[derive(Debug)]
pub struct McpCall {
    pub id: Uuid,
    /// The name the client gave itself. It is not authenticated.
    pub client: String,
    /// The MCP protocol version of the request, such as `2025-06-18`.
    pub protocol: String,
    pub request: McpRequest,
    /// Cancelled when the client disconnects or the server stops.
    pub cancel: CancellationToken,
    reply: oneshot::Sender<Result<Value, McpRefusal>>,
}

impl McpCall {
    pub fn reply(self, result: Result<Value, McpRefusal>) {
        // A client that has gone away no longer needs the answer.
        self.reply.send(result).ok();
    }

    /// A call without a server, and the receiver of its reply.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(
        client: &str,
        protocol: &str,
        request: McpRequest,
    ) -> (Self, oneshot::Receiver<Result<Value, McpRefusal>>) {
        let (reply, receiver) = oneshot::channel();
        let call = Self {
            id: Uuid::new_v4(),
            client: client.into(),
            protocol: protocol.into(),
            request,
            cancel: CancellationToken::new(),
            reply,
        };
        (call, receiver)
    }
}

/// A validated request. IDs, ranges and permissions still have to be checked against the song.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpRequest {
    Summary,
    ReadMidi(ReadMidi),
    Measure {
        track: ToolId,
        range: MeasureRange,
    },
    Propose {
        base_revision: u64,
        reply: ToolReply,
    },
}

/// Why the host did not answer a call. The text is shown to the external tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum McpRefusal {
    #[error("Edits are off for this project. Turn them on in Foil: Settings > External tools.")]
    ReadOnly,
    #[error("The song changed. Call session_summary again and use its revision.")]
    Stale,
    #[error("A proposal is already waiting for review in Foil. Ask the user to decide it first.")]
    ReviewPending,
    #[error("Foil is busy. Try again shortly.")]
    Busy,
    #[error(
        "No project is open in Foil. Ask the user to open or create one; the demo can't be used."
    )]
    NoProject,
    #[error("That track, clip or range is not in the song. Call session_summary for current IDs.")]
    OutsideSong,
    #[error("That range has too many notes and CC events. Ask for less at a time.")]
    TooLarge,
    #[error("Foil can't apply these edits to the song. Check IDs, ranges and overlapping clips.")]
    Invalid,
    #[error("The user stopped this request in Foil.")]
    Stopped,
    #[error("Foil couldn't handle this request. Try again later.")]
    Unavailable,
}

#[derive(Debug, thiserror::Error)]
pub enum McpStartError {
    #[error("could not read or save the access token in the credential store")]
    Credentials(CredentialError),
    #[error("port {0} is already in use")]
    PortInUse(u16),
    #[error("could not start the local MCP server: {0}")]
    Io(#[from] io::Error),
}
