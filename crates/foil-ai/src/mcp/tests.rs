use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
    time::Duration,
};

use reqwest::{RequestBuilder, Response, StatusCode, header};
use serde_json::json;
use tokio::{io::AsyncWriteExt as _, net::TcpStream, time::timeout};

use super::*;
use crate::tools::{ReplyKind, ToolCall};

const WAIT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct MemoryStore {
    secrets: Mutex<HashMap<ConnectionId, String>>,
    locked: bool,
}

impl MemoryStore {
    fn secrets(&self) -> Result<MutexGuard<'_, HashMap<ConnectionId, String>>, CredentialError> {
        self.secrets
            .lock()
            .map_err(|_| CredentialError::Unavailable)
    }
}

impl CredentialStore for MemoryStore {
    fn get(&self, id: ConnectionId) -> Result<ApiKey, CredentialError> {
        if self.locked {
            return Err(CredentialError::Unavailable);
        }
        let secrets = self.secrets()?;
        let secret = secrets.get(&id).ok_or(CredentialError::Missing)?;
        Ok(ApiKey::new(secret.clone()))
    }

    fn set(&self, id: ConnectionId, key: &ApiKey) -> Result<(), CredentialError> {
        self.secrets()?.insert(id, key.expose().into());
        Ok(())
    }

    fn delete(&self, id: ConnectionId) -> Result<(), CredentialError> {
        self.secrets()?.remove(&id);
        Ok(())
    }
}

fn start() -> (McpServer, McpCalls) {
    McpServer::start(Arc::<MemoryStore>::default(), ConnectionId::new(), None).unwrap()
}

/// The token as a client would read it from the copied settings.
fn token(server: &McpServer) -> String {
    let config: Value = serde_json::from_str(server.client_config().expose()).unwrap();
    let foil = &config["mcpServers"]["foil"];
    assert_eq!(foil["type"], "http");
    assert_eq!(foil["url"], server.url());
    let authorization = foil["headers"]["Authorization"].as_str().unwrap();
    authorization.strip_prefix("Bearer ").unwrap().into()
}

fn anonymous(url: String, body: &Value) -> RequestBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(WAIT)
        .build()
        .unwrap()
        .post(url)
        .header(header::ACCEPT, "application/json, text/event-stream")
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_string())
}

fn post(server: &McpServer, body: &Value) -> RequestBuilder {
    anonymous(server.url(), body).bearer_auth(token(server))
}

async fn result(request: RequestBuilder) -> Value {
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    body["result"].clone()
}

fn tool_call(name: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0", "id": 7, "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    })
}

async fn next(calls: &mut McpCalls) -> McpCall {
    timeout(WAIT, calls.next()).await.unwrap().unwrap()
}

fn proposal() -> Value {
    json!({
        "base_revision": 3,
        "summary": "Answer the phrase",
        "edits": [
            { "tool": "add_midi_clip", "arguments": {
                "track_id": "2", "start_pulse": 3840, "length_pulses": 3840,
                "notes": [], "cc": [],
            } },
            { "tool": "edit_midi", "arguments": {
                "clip_id": "4", "insert_notes": [], "insert_cc": [], "update_notes": [],
                "update_cc": [], "delete_ids": ["9"],
            } },
        ],
    })
}

#[tokio::test]
async fn clients_of_both_protocol_generations_call_tools() {
    let (server, mut calls) = start();
    let legacy = |body: &Value| {
        post(&server, body)
            .header("mcp-protocol-version", "2025-06-18")
            .header(header::USER_AGENT, "claude-code/2.1 (cli)")
    };

    let initialized = result(post(
        &server,
        &json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": { "name": "claude-code", "version": "2.1" },
            },
        }),
    ))
    .await;
    assert_eq!(initialized["protocolVersion"], "2025-06-18");
    let notification = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    let response = legacy(&notification).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);

    let listed = result(legacy(
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    ))
    .await;
    let tools: Vec<_> = listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| {
            (
                tool["name"].as_str().unwrap(),
                tool["annotations"]["readOnlyHint"] == true,
            )
        })
        .collect();
    assert_eq!(
        tools,
        [
            ("session_summary", true),
            ("read_midi", true),
            ("measure_range", true),
            ("propose_edits", false),
        ]
    );

    let read = tool_call(
        "read_midi",
        json!({ "clip_id": "4", "start_pulse": 0, "end_pulse": 960 }),
    );
    let (answer, ()) = tokio::join!(result(legacy(&read)), async {
        let call = next(&mut calls).await;
        assert_eq!(call.client, "claude-code");
        assert_eq!(call.protocol, "2025-06-18");
        assert_eq!(
            call.request,
            McpRequest::ReadMidi(ReadMidi {
                clip_id: ToolId(4),
                start_pulse: 0,
                end_pulse: 960,
            })
        );
        call.reply(Ok(json!({ "notes": [] })));
    });
    assert_eq!(answer["structuredContent"], json!({ "notes": [] }));
    assert_eq!(answer["isError"], false);

    // 2026-07-28 has no handshake: every request describes itself.
    let mut propose = tool_call("propose_edits", proposal());
    propose["params"]["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "modern\u{7} client", "version": "1" },
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    let propose = post(&server, &propose)
        .header("mcp-protocol-version", "2026-07-28")
        .header("mcp-method", "tools/call")
        .header("mcp-name", "propose_edits")
        .header(header::USER_AGENT, "transport/1.0");
    let (answer, ()) = tokio::join!(result(propose), async {
        let call = next(&mut calls).await;
        assert_eq!(call.client, "modern client");
        assert_eq!(call.protocol, "2026-07-28");
        let McpRequest::Propose {
            base_revision,
            ref reply,
        } = call.request
        else {
            panic!("not a proposal: {:?}", call.request);
        };
        assert_eq!(base_revision, 3);
        assert_eq!(reply.kind, ReplyKind::Proposal);
        assert_eq!(reply.text, "Answer the phrase");
        assert!(matches!(
            reply.calls[..],
            [ToolCall::AddMidiClip(_), ToolCall::EditMidi(_)]
        ));
        call.reply(Err(McpRefusal::ReadOnly));
    });
    assert_eq!(answer["isError"], true);
    assert_eq!(
        answer["content"][0]["text"],
        "Edits are off for this project. Turn them on in Foil: Settings > External tools."
    );
}

#[tokio::test]
async fn an_invalid_request_never_reaches_the_host() {
    let (server, mut calls) = start();
    let mut broken = proposal();
    broken["edits"][1] = json!({ "tool": "add_midi_clip", "arguments": { "track_id": "2" } });
    let mut reading = proposal();
    reading["edits"] = json!([{ "tool": "session_summary", "arguments": {} }]);
    let mut empty = proposal();
    empty["edits"] = json!([]);
    let mut long = proposal();
    long["summary"] = "x".repeat(2001).into();
    for (name, arguments, reason) in [
        ("propose_edits", broken, "invalid arguments for AddMidiClip"),
        ("propose_edits", reading, "invalid assistant reply"),
        (
            "propose_edits",
            empty,
            "invalid arguments for propose_edits",
        ),
        ("propose_edits", long, "invalid arguments for propose_edits"),
        (
            "measure_range",
            json!({ "track_id": "1", "start_pulse": 960, "end_pulse": 960 }),
            "invalid pulse range",
        ),
        (
            "read_midi",
            json!({ "clip_id": 4, "start_pulse": 0, "end_pulse": 960 }),
            "invalid arguments for ReadMidi",
        ),
    ] {
        let answer = result(post(&server, &tool_call(name, arguments))).await;
        assert_eq!(answer["isError"], true, "{reason}");
        let text = answer["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with(reason), "{text}");
    }
    assert!(calls.0.try_recv().is_err());
}

#[tokio::test]
async fn requests_without_the_token_or_from_web_pages_are_refused() {
    let (server, mut calls) = start();
    let call = tool_call("session_summary", json!({}));
    let status = |request: RequestBuilder| async {
        let response: Response = request.send().await.unwrap();
        response.status()
    };

    let response = anonymous(server.url(), &call).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
    let wrong = anonymous(server.url(), &call).bearer_auth("wrong");
    assert_eq!(status(wrong).await, StatusCode::UNAUTHORIZED);

    let other = format!("http://127.0.0.1:{}/other", server.port());
    let unknown = anonymous(other.clone(), &call);
    assert_eq!(status(unknown).await, StatusCode::UNAUTHORIZED);
    let unknown = anonymous(other, &call).bearer_auth(token(&server));
    assert_eq!(status(unknown).await, StatusCode::NOT_FOUND);

    let rebound = post(&server, &call).header(header::HOST, "evil.test");
    assert_eq!(status(rebound).await, StatusCode::FORBIDDEN);
    let cross_origin = post(&server, &call).header(header::ORIGIN, "https://evil.test");
    assert_eq!(status(cross_origin).await, StatusCode::FORBIDDEN);

    // Exactly one byte over, so the server reads everything sent before it answers.
    let oversized = post(&server, &call).body("x".repeat(1024 * 1024 + 1));
    assert_eq!(status(oversized).await, StatusCode::PAYLOAD_TOO_LARGE);

    assert!(calls.0.try_recv().is_err());
}

/// A `session_summary` call on its own connection, which the caller can hang up.
async fn open_call(server: &McpServer) -> TcpStream {
    let body = tool_call("session_summary", json!({})).to_string();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\n\
         Accept: application/json, text/event-stream\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n{body}",
        token(server),
        body.len(),
    );
    let mut stream = TcpStream::connect(("127.0.0.1", server.port()))
        .await
        .unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    stream
}

#[tokio::test]
async fn hanging_up_or_stopping_the_server_cancels_calls_and_closes_the_port() {
    let (server, mut calls) = start();
    let port = server.port();

    let client = open_call(&server).await;
    let call = next(&mut calls).await;
    assert_eq!(call.client, "MCP client");
    assert_eq!(call.request, McpRequest::Summary);
    assert!(!call.cancel.is_cancelled());
    drop(client);
    timeout(WAIT, call.cancel.cancelled()).await.unwrap();

    let _client = open_call(&server).await;
    let call = next(&mut calls).await;
    drop(server);
    assert!(call.cancel.is_cancelled());
    assert!(timeout(WAIT, calls.next()).await.unwrap().is_none());
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
}

#[tokio::test]
async fn the_token_lasts_until_it_is_deleted() {
    let store = Arc::<MemoryStore>::default();
    let id = ConnectionId::new();
    let start = |port| McpServer::start(store.clone(), id, port);
    let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });

    let (server, _calls) = start(None).unwrap();
    let port = server.port();
    let old = token(&server);
    assert!(!format!("{server:?}").contains(&old));
    assert!(matches!(
        start(Some(port)),
        Err(McpStartError::PortInUse(taken)) if taken == port
    ));
    drop(server);

    let (server, _calls) = start(Some(port)).unwrap();
    assert_eq!(token(&server), old);
    drop(server);

    store.delete(id).unwrap();
    let (server, _calls) = start(Some(port)).unwrap();
    let revoked = anonymous(server.url(), &initialized).bearer_auth(&old);
    assert_eq!(
        revoked.send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let current = post(&server, &initialized);
    assert_eq!(current.send().await.unwrap().status(), StatusCode::ACCEPTED);

    let locked = Arc::new(MemoryStore {
        locked: true,
        ..Default::default()
    });
    assert!(matches!(
        McpServer::start(locked, id, None),
        Err(McpStartError::Credentials(CredentialError::Unavailable))
    ));
}
