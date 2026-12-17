use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

use super::*;

mod native;

const SECRET: &str = "foil-fixture-key-do-not-log";
const TEXT: &str = "fixture musical request, not an authentication value";

#[derive(Default)]
struct Store {
    keys: Mutex<HashMap<ConnectionId, String>>,
    fail_set: AtomicBool,
    fail_delete: AtomicBool,
}

impl CredentialStore for Store {
    fn get(&self, id: ConnectionId) -> Result<ApiKey, CredentialError> {
        self.keys
            .lock()
            .unwrap()
            .get(&id)
            .map(|v| ApiKey::new(v.clone()))
            .ok_or(CredentialError::Missing)
    }
    fn set(&self, id: ConnectionId, key: &ApiKey) -> Result<(), CredentialError> {
        if self.fail_set.load(Ordering::Relaxed) {
            return Err(CredentialError::Unavailable);
        }
        self.keys
            .lock()
            .unwrap()
            .insert(id, key.expose().to_owned());
        Ok(())
    }
    fn delete(&self, id: ConnectionId) -> Result<(), CredentialError> {
        if self.fail_delete.load(Ordering::Relaxed) {
            return Err(CredentialError::Unavailable);
        }
        self.keys.lock().unwrap().remove(&id);
        Ok(())
    }
}

fn keep_settings() -> PublishProfiles {
    Box::new(|profiles| {
        let json = serde_json::to_string(profiles).unwrap();
        assert!(!json.contains(SECRET));
        Ok(())
    })
}

fn profile(p: ProviderId, auth: AuthMethod, model: &str) -> ConnectionProfile {
    let mut profile = ConnectionProfile::new(p, p.to_string(), auth);
    profile.model = Some(model.into());
    profile
}

fn request(profile: &ConnectionProfile) -> ModelRequest {
    ModelRequest {
        connection: profile.id,
        model: profile.model.clone().unwrap(),
        instructions: String::new(),
        messages: vec![ModelMessage::User { text: TEXT.into() }],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
        output_schema: Some(
            json!({"type":"object","properties":{"answer":{"type":"integer"}},"required":["answer"],"additionalProperties":false}),
        ),
        max_output_tokens: Some(256),
    }
}

fn registry(
    profiles: Vec<ConnectionProfile>,
    store: Arc<Store>,
    base: Option<Url>,
) -> ProviderRegistry {
    let mut http = http::Http::new().unwrap();
    if let Some(base) = base {
        for provider in ProviderId::ALL {
            http.endpoints.insert(provider, base.clone());
        }
    }
    ProviderRegistry::build(profiles, http, super::codex::Codex::new().unwrap(), store).unwrap()
}

struct Request {
    head: String,
    body: Value,
}

async fn listen() -> (TcpListener, Url) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    (listener, url)
}

async fn accept(listener: &TcpListener) -> (TcpStream, Request) {
    let (mut stream, _) = timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut buffer = Vec::new();
    let mut bytes = [0u8; 1024];
    let head_length = loop {
        let read = stream.read(&mut bytes).await.unwrap();
        assert!(read != 0);
        buffer.extend_from_slice(&bytes[..read]);
        if let Some(index) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break index + 4;
        }
    };
    let head = std::str::from_utf8(&buffer[..head_length])
        .unwrap()
        .to_owned();
    let length = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
        .map_or(0, |(_, v)| v.trim().parse::<usize>().unwrap());
    while buffer.len() < head_length + length {
        let read = stream.read(&mut bytes).await.unwrap();
        assert!(read != 0);
        buffer.extend_from_slice(&bytes[..read]);
    }
    let body = if length == 0 {
        Value::Null
    } else {
        serde_json::from_slice(&buffer[head_length..]).unwrap()
    };
    (stream, Request { head, body })
}

async fn raw_reply(mut stream: TcpStream, status: u16, body: &str) -> std::io::Result<()> {
    let wire = format!(
        "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(wire.as_bytes()).await
}

async fn serve(listener: &TcpListener, check: impl FnOnce(Request) -> Value) {
    let (stream, request) = accept(listener).await;
    raw_reply(stream, 200, &check(request).to_string())
        .await
        .unwrap();
}

#[tokio::test]
async fn provider_serializes_each_http_protocol_and_normalizes_only_finished_text() {
    let (listener, endpoint) = listen().await;
    let store = Arc::new(Store::default());
    let mut profiles = Vec::new();
    for p in ProviderId::ALL
        .into_iter()
        .filter(|p| *p != ProviderId::Codex)
    {
        let auth = if p.default_local_url().is_some() {
            AuthMethod::Local
        } else {
            AuthMethod::ApiKey
        };
        let mut profile = profile(
            p,
            auth,
            if p == ProviderId::Gemini {
                "models/test"
            } else {
                "test"
            },
        );
        if p == ProviderId::OpenAiCompatible {
            profile.base_url = Some("https://compatible.example/v1".into());
        }
        if auth == AuthMethod::ApiKey {
            store.set(profile.id, &ApiKey::new(SECRET.into())).unwrap();
        }
        profiles.push(profile);
    }
    let registry = registry(profiles.clone(), store, Some(endpoint));
    let text = r#"{"answer":42}"#;
    let server = tokio::spawn(async move {
        serve(&listener, |r| {
            assert!(r.head.starts_with("POST /responses "));
            assert!(r.head.contains(&format!("authorization: Bearer {SECRET}")));
            assert_eq!(r.body["input"][0]["content"], TEXT);
            assert_eq!(r.body["store"], false);
            assert_eq!(r.body["max_output_tokens"], 256);
            assert_eq!(r.body["text"]["format"]["strict"], true);
            json!({"status":"completed","output":[{"type":"reasoning"},{"type":"message","content":[{"type":"output_text","text":text}]}],"usage":{"input_tokens":10,"output_tokens":4}})
        }).await;
        serve(&listener, |r| {
            assert!(r.head.starts_with("POST /chat/completions "));
            assert_eq!(r.body["messages"][0]["content"], TEXT);
            assert_eq!(r.body["response_format"]["type"], "json_schema");
            assert_eq!(r.body["provider"]["require_parameters"], true);
            assert_eq!(r.body["provider"]["allow_fallbacks"], false);
            assert_eq!(r.body["stream"], false);
            json!({"choices":[{"finish_reason":"stop","message":{"content":text}}],"usage":{"prompt_tokens":10,"completion_tokens":4,"cost":0.01}})
        }).await;
        serve(&listener, |r| {
            assert!(r.head.starts_with("POST /messages "));
            assert!(r.head.contains("anthropic-version: 2026-10-21"));
            assert!(r.head.contains(&format!("x-api-key: {SECRET}")));
            assert_eq!(r.body["max_tokens"], 256);
            assert_eq!(r.body["output_config"]["format"]["schema"]["type"], "object");
            json!({"stop_reason":"end_turn","content":[{"type":"thinking","thinking":"not visible"},{"type":"text","text":text}],"usage":{"input_tokens":10,"output_tokens":4}})
        }).await;
        serve(&listener, |r| {
            assert!(r.head.starts_with("POST /models/test:generateContent "));
            assert!(r.head.contains(&format!("x-goog-api-key: {SECRET}")));
            assert_eq!(r.body["generationConfig"]["responseMimeType"], "application/json");
            assert_eq!(r.body["generationConfig"]["responseJsonSchema"]["type"], "object");
            json!({"candidates":[{"finishReason":"STOP","content":{"parts":[{"thought":true,"text":"not visible"},{"text":text}]}}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":4}})
        }).await;
        serve(&listener, |r| {
            assert!(r.head.starts_with("GET /tags "));
            json!({"models":[{"model":"test"},{"model":"remote","remote_host":"https://elsewhere.example"},{"model":"other:cloud"}]})
        }).await;
        serve(&listener, |r| {
            assert!(r.head.starts_with("POST /chat "));
            assert!(!r.head.contains("authorization:"));
            assert_eq!(r.body["options"]["num_predict"], 256);
            assert_eq!(r.body["format"]["type"], "object");
            json!({"done":true,"done_reason":"stop","message":{"content":text},"prompt_eval_count":10,"eval_count":4})
        }).await;
        for _ in 0..2 {
            serve(&listener, |r| {
                assert!(r.head.starts_with("POST /chat/completions "));
                assert!(!r.head.contains("authorization:"));
                assert_eq!(r.body["max_tokens"], 256);
                json!({"choices":[{"finish_reason":"stop","message":{"content":text}}],"usage":{"prompt_tokens":10,"completion_tokens":4}})
            }).await;
        }
        serve(&listener, |r| {
            assert!(r.head.starts_with("POST /chat/completions "));
            assert!(r.body.get("provider").is_none());
            json!({"choices":[{"finish_reason":"stop","message":{"content":text}}],"usage":{"prompt_tokens":10,"completion_tokens":4}})
        }).await;
    });
    for profile in &profiles {
        let reply = registry
            .complete(request(profile), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(reply.text, text);
        assert_eq!(reply.usage.input_tokens, Some(10));
        assert_eq!(reply.usage.output_tokens, Some(4));
        assert_eq!(
            reply.usage.cost_usd,
            (profile.provider == ProviderId::OpenRouter).then_some(0.01)
        );
        assert!(!format!("{reply:?}").contains(text));
    }
    server.await.unwrap();
}

#[tokio::test]
async fn provider_models_page_without_following_provider_supplied_urls() {
    let (listener, endpoint) = listen().await;
    let openrouter = profile(ProviderId::OpenRouter, AuthMethod::ApiKey, "a/1");
    let gemini = profile(ProviderId::Gemini, AuthMethod::ApiKey, "test");
    let store = Arc::new(Store::default());
    for p in [&openrouter, &gemini] {
        store.set(p.id, &ApiKey::new(SECRET.into())).unwrap();
    }
    let registry = registry(
        vec![openrouter.clone(), gemini.clone()],
        store,
        Some(endpoint),
    );
    let server = tokio::spawn(async move {
        serve(&listener, |r| {
            assert!(r.head.contains("offset=0&limit=50"));
            let models: Vec<_> = (0..50).map(|i| json!({"id":format!("a/{i}"),"pricing":{"prompt":"0.0001","completion":"0.0002"},"supported_parameters":["structured_outputs"]})).collect();
            json!({"data":models,"next":"https://untrusted.example/foo"})
        }).await;
        serve(&listener, |r| {
            assert!(r.head.contains("offset=50&limit=50"));
            json!({"data":[{"id":"b/next"}]})
        })
        .await;
        serve(&listener, |r| {
            assert!(r.head.starts_with("GET /models "));
            json!({"models":[{"name":"models/embed","supportedGenerationMethods":["embedContent"]}],"nextPageToken":"x & y"})
        }).await;
        serve(&listener, |r| {
            assert!(r.head.starts_with("GET /models?pageToken=x+%26+y "));
            json!({"models":[{"name":"models/test","supportedGenerationMethods":["generateContent"]}]})
        }).await;
    });
    let first = registry
        .model_page(openrouter.id, None, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        first.models[1].pricing.unwrap().output_usd_per_token,
        0.0002
    );
    assert_eq!(first.models[1].structured_output, Support::Supported);
    assert_eq!(
        first.models[1].assistant_write_restriction(),
        Some(ModelRestriction::NativeToolsUnsupported)
    );
    assert_eq!(
        registry
            .model_page(gemini.id, first.next.clone(), CancellationToken::new())
            .await
            .err()
            .unwrap()
            .action,
        Action::InvalidRequest
    );
    let second = registry
        .model_page(openrouter.id, first.next, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(second.models[0].id, "b/next");
    assert!(second.next.is_none());
    let models = registry.models(gemini.id).await.unwrap();
    assert_eq!(
        models.into_iter().map(|m| m.id).collect::<Vec<_>>(),
        ["test"]
    );
    server.await.unwrap();
}

#[tokio::test]
async fn provider_transport_redacts_429_malformed_truncated_and_oversized_replies() {
    let (listener, base) = listen().await;
    let mut profile = profile(ProviderId::OpenAiCompatible, AuthMethod::Local, "test");
    profile.base_url = Some(base.to_string());
    let registry = registry(vec![profile.clone()], Arc::default(), None);
    let server = tokio::spawn(async move {
        for (status, body) in [(429, SECRET.to_owned()), (200, format!("[\"{SECRET}\"")),
            (200, json!({"choices":[{"finish_reason":"length","message":{"content":"{\"answer\":42}"}}]}).to_string()),
            (200, json!({"choices":[{"finish_reason":"stop","message":{"content":format!("```json{SECRET}```")}}]}).to_string())] {
            let (stream, _) = accept(&listener).await;
            raw_reply(stream, status, &body).await.unwrap();
        }
        let (mut stream, _) = accept(&listener).await;
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                    MAX_RESPONSE_BYTES + 1
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });
    for (action, status) in [
        (Action::RateLimited, 429),
        (Action::InvalidResponse, 200),
        (Action::Incomplete, 200),
        (Action::InvalidResponse, 200),
        (Action::ResponseTooLarge, 200),
    ] {
        let error = registry
            .complete(request(&profile), CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!((error.action, error.status), (action, Some(status)));
        assert!(!format!("{error:?} {error}").contains(SECRET));
        assert!(!format!("{error:?} {error}").contains(TEXT));
    }
    server.await.unwrap();
}

#[tokio::test]
async fn provider_cancel_or_disconnect_wins_against_a_late_reply() {
    for disconnect in [false, true] {
        let (listener, base) = listen().await;
        let mut profile = profile(ProviderId::OpenAiCompatible, AuthMethod::Local, "test");
        profile.base_url = Some(base.to_string());
        let registry = registry(vec![profile.clone()], Arc::default(), None);
        let cancel = CancellationToken::new();
        let pending = {
            let registry = registry.clone();
            let token = cancel.clone();
            let request = request(&profile);
            tokio::spawn(async move { registry.complete(request, token).await })
        };
        let (stream, _) = accept(&listener).await;
        if disconnect {
            registry.revoke_connection_access(profile.id).unwrap();
            assert_eq!(
                registry
                    .complete(request(&profile), CancellationToken::new())
                    .await
                    .unwrap_err()
                    .action,
                Action::Disconnected,
            );
        } else {
            cancel.cancel();
        }
        assert_eq!(
            timeout(Duration::from_secs(3), pending)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err()
                .action,
            Action::Cancelled
        );
        let late =
            json!({"choices":[{"finish_reason":"stop","message":{"content":"{\"answer\":42}"}}]})
                .to_string();
        // A cancelled HTTP future may already have closed the socket.
        drop(raw_reply(stream, 200, &late).await);
        if disconnect {
            assert_eq!(
                registry
                    .complete(request(&profile), CancellationToken::new())
                    .await
                    .unwrap_err()
                    .action,
                Action::Disconnected
            );
        }
    }
}

#[tokio::test]
async fn provider_http_failure_exposes_only_bounded_protocol_identifiers() {
    let (listener, base) = listen().await;
    let profile = profile(ProviderId::OpenAi, AuthMethod::ApiKey, "test");
    let store = Arc::new(Store::default());
    store.set(profile.id, &ApiKey::new(SECRET.into())).unwrap();
    let registry = registry(vec![profile.clone()], store, Some(base));
    for (response, wanted) in [
        (
            json!({"error":{"type":"invalid_request_error","code":"invalid_json_schema",
            "param":"tools[0].parameters", "message":SECRET,"internal":SECRET}}),
            "HTTP 400 · type=invalid_request_error · code=invalid_json_schema · param=tools[0].parameters",
        ),
        (
            json!({"error":{"type":"private_token_can_be_ascii", "code":SECRET,
            "param":format!("tools[0].{}", "parameters".repeat(12)), "message":SECRET}}),
            "HTTP 400",
        ),
    ] {
        let backend = async {
            let (stream, _) = accept(&listener).await;
            raw_reply(stream, 400, &response.to_string()).await.unwrap();
        };
        let ((), result) = tokio::join!(
            backend,
            registry.complete(request(&profile), CancellationToken::new())
        );
        let failure = result.unwrap_err();
        assert_eq!(failure.detail().unwrap().to_string(), wanted);
        assert!(!format!("{failure:?} {failure}").contains(SECRET));
    }
}

#[tokio::test]
async fn provider_compatible_endpoint_is_origin_bound_and_never_follows_redirects() {
    let mut p = profile(ProviderId::OpenAiCompatible, AuthMethod::Local, "test");
    for url in [
        "http://localhost:8080/v1",
        "http://127.1/v1",
        "https://external.example/v1",
        "http://@127.0.0.1/v1",
        "http://127.0.0.1/v1?x",
        "http://127.0.0.1/v1#private",
    ] {
        p.base_url = Some(url.into());
        assert_eq!(
            validate(&mut p).unwrap_err().action,
            Action::InvalidProfile,
            "{url}"
        );
    }
    let (listener, base) = listen().await;
    let (other, other_base) = listen().await;
    p.base_url = Some(base.join("v1").unwrap().into());
    let registry = registry(vec![p.clone()], Arc::default(), None);
    p.base_url = Some(other_base.to_string());
    assert_eq!(
        registry
            .update_connection(p.clone(), keep_settings())
            .await
            .unwrap_err()
            .action,
        Action::NewConnectionRequired
    );
    let server = tokio::spawn(async move {
        let (mut stream, request) = accept(&listener).await;
        assert!(request.head.starts_with("POST /v1/chat/completions "));
        stream.write_all(format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {other_base}sink\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    });
    let error = registry
        .complete(request(&p), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.status, Some(307));
    server.await.unwrap();
    assert!(
        matches!(other.into_std().unwrap().accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
    );
    p.id = ConnectionId::new();
    registry
        .add_connection(p.clone(), keep_settings())
        .await
        .unwrap();
    assert!(
        registry
            .connections()
            .unwrap()
            .iter()
            .any(|profile| profile.id == p.id)
    );
}

#[tokio::test]
async fn credentials_key_store_or_publish_failure_cannot_replace_existing_profile() {
    let (listener, endpoint) = listen().await;
    let p = profile(ProviderId::OpenRouter, AuthMethod::ApiKey, "test");
    let store = Arc::new(Store::default());
    let old = ApiKey::new(format!("old-{SECRET}"));
    store.set(p.id, &old).unwrap();
    let registry = registry(vec![p.clone()], store.clone(), Some(endpoint));
    let server = tokio::spawn(async move {
        for _ in 0..3 {
            serve(&listener, |r| {
                assert!(r.head.starts_with("GET /key "));
                assert!(r.head.contains(&format!("authorization: Bearer {SECRET}")));
                json!({"data":{"label":"fixture"}})
            })
            .await;
        }
    });
    let replacement = || ApiKey::new(SECRET.into());
    assert!(!format!("{:?}", replacement()).contains(SECRET));
    store.fail_set.store(true, Ordering::Relaxed);
    let error = registry
        .replace_api_key(
            p.id,
            replacement(),
            KeyVerification::Catalog,
            CancellationToken::new(),
            Box::new(|_| panic!("published settings before storing candidate key")),
        )
        .await
        .unwrap_err();
    assert_eq!(error.action, Action::CredentialStore);
    assert!(!format!("{error:?} {error}").contains(SECRET));
    assert_eq!(store.get(p.id).unwrap().expose(), old.expose());
    store.fail_set.store(false, Ordering::Relaxed);
    let error = registry
        .replace_api_key(
            p.id,
            replacement(),
            KeyVerification::Catalog,
            CancellationToken::new(),
            Box::new(|_| Err(SettingsPublishError)),
        )
        .await
        .unwrap_err();
    assert_eq!(error.action, Action::SaveSettings);
    assert_eq!(store.keys.lock().unwrap().len(), 1);
    assert_eq!(registry.connections().unwrap()[0].id, p.id);
    store.fail_delete.store(true, Ordering::Relaxed);
    let store_in_publish = store.clone();
    let id = registry
        .replace_api_key(
            p.id,
            replacement(),
            KeyVerification::Catalog,
            CancellationToken::new(),
            Box::new(move |profiles| {
                assert_ne!(profiles[0].id, p.id);
                assert!(store_in_publish.get(p.id).is_ok());
                assert_eq!(
                    store_in_publish.get(profiles[0].id).unwrap().expose(),
                    SECRET
                );
                Ok(())
            }),
        )
        .await
        .unwrap();
    assert_eq!(registry.connections().unwrap()[0].id, id);
    assert_eq!(
        registry
            .check_status(p.id, CancellationToken::new())
            .await
            .unwrap_err()
            .action,
        Action::Disconnected
    );
    assert_eq!(
        registry.pending_credential_deletions().unwrap(),
        [(p.id, p.provider)]
    );
    store.fail_delete.store(false, Ordering::Relaxed);
    registry.retry_credential_deletion(p.id).await.unwrap();
    assert!(matches!(store.get(p.id), Err(CredentialError::Missing)));
    server.await.unwrap();
}

#[tokio::test]
async fn provider_pkce_rejects_wrong_state_and_replay_then_stores_only_the_exchanged_key() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};

    let (listener, endpoint) = listen().await;
    let p = profile(ProviderId::OpenRouter, AuthMethod::OpenRouterPkce, "test");
    let store = Arc::new(Store::default());
    let registry = registry(vec![], store.clone(), Some(endpoint));
    let login = registry
        .start_openrouter_login(p.clone(), None, keep_settings())
        .await
        .unwrap();
    let browser = login.browser();
    let auth = Url::parse(browser.url()).unwrap();
    let parameters: HashMap<_, _> = auth.query_pairs().into_owned().collect();
    let target = Url::parse(&parameters["callback_url"]).unwrap();
    let port = target.port().unwrap();
    let state = &parameters["state"];
    assert!(!format!("{browser:?}").contains(state));
    let host = format!("localhost:{port}");
    let send_callback = |host: String, state: String| async move {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        stream.write_all(format!("GET /callback?code=authorization-code&state={state} HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes()).await.unwrap();
        stream
    };
    let mut invalid = send_callback(host.clone(), "fake-state".into()).await;
    let mut page = String::new();
    invalid.read_to_string(&mut page).await.unwrap();
    assert!(page.starts_with("HTTP/1.1 400"));
    let mut invalid = send_callback("wrong-host".into(), state.clone()).await;
    page.clear();
    invalid.read_to_string(&mut page).await.unwrap();
    assert!(page.starts_with("HTTP/1.1 400"));
    assert!(registry.connections().unwrap().is_empty());
    let mut valid = send_callback(host, state.clone()).await;
    let (stream, request) = accept(&listener).await;
    assert!(request.head.starts_with("POST /auth/keys "));
    assert_eq!(request.body["code"], "authorization-code");
    assert_eq!(request.body["code_challenge_method"], "S256");
    assert_eq!(request.body.as_object().unwrap().len(), 3);
    let verifier = request.body["code_verifier"].as_str().unwrap();
    assert_ne!(verifier, state);
    assert_eq!(
        URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
        parameters["code_challenge"]
    );
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
    raw_reply(stream, 200, &json!({"key":SECRET}).to_string())
        .await
        .unwrap();
    login.wait().await.unwrap();
    page.clear();
    valid.read_to_string(&mut page).await.unwrap();
    assert!(page.starts_with("HTTP/1.1 200"));
    for secret in [SECRET, state, verifier, "authorization-code"] {
        assert!(!page.contains(secret));
    }
    assert_eq!(store.get(p.id).unwrap().expose(), SECRET);
}

#[tokio::test]
async fn provider_pkce_cancellation_closes_listener_without_issuing_key() {
    let registry = registry(vec![], Arc::default(), None);
    let p = profile(ProviderId::OpenRouter, AuthMethod::OpenRouterPkce, "test");
    let attempt = registry
        .start_openrouter_login(p, None, keep_settings())
        .await
        .unwrap();
    let url = Url::parse(attempt.browser().url()).unwrap();
    let url = url
        .query_pairs()
        .find(|(key, _)| key == "callback_url")
        .unwrap()
        .1;
    let port = Url::parse(&url).unwrap().port().unwrap();
    attempt.cancel();
    assert_eq!(attempt.wait().await.unwrap_err().action, Action::Cancelled);
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
    assert!(registry.connections().unwrap().is_empty());
}

#[tokio::test]
async fn provider_an_old_approval_cannot_send_after_connection_terms_change() {
    let (listener, base) = listen().await;
    let mut profile = profile(ProviderId::OpenAiCompatible, AuthMethod::Local, "test");
    profile.base_url = Some(base.to_string());
    let registry = registry(vec![profile.clone()], Arc::default(), None);
    let old = registry.connection_generation(profile.id).unwrap();
    profile.pricing = Some(ModelPricing {
        input_usd_per_token: 0.01,
        output_usd_per_token: 0.02,
    });
    registry
        .update_connection(profile.clone(), keep_settings())
        .await
        .unwrap();
    let error = registry
        .complete_in_generation(request(&profile), &old, CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.action, Action::Cancelled);
    assert_eq!(
        registry
            .probe_structured_output_in_generation(profile.id, &old, CancellationToken::new())
            .await
            .unwrap_err()
            .action,
        Action::Cancelled,
    );
    assert!(!old.is_current());
    assert!(
        matches!(listener.into_std().unwrap().accept(), Err(err) if err.kind() == std::io::ErrorKind::WouldBlock)
    );
}

#[tokio::test]
async fn credentials_provider_cannot_reflect_key_into_a_catalog_or_the_conversation() {
    let (listener, endpoint) = listen().await;
    let profile = profile(ProviderId::OpenAi, AuthMethod::ApiKey, "test");
    let store = Arc::new(Store::default());
    store.set(profile.id, &ApiKey::new(SECRET.into())).unwrap();
    let registry = registry(vec![profile.clone()], store, Some(endpoint));
    let server = tokio::spawn(async move {
        serve(&listener, |_| json!({"data":[{"id":SECRET}]})).await;
        serve(&listener, |_| {
            json!({"status":"completed","output":[{"type":"message","content":[
                {"type":"output_text","text": json!({"answer":SECRET}).to_string()}
            ]}]})
        })
        .await;
    });
    let error = registry.models(profile.id).await.unwrap_err();
    assert_eq!(error.action, Action::InvalidResponse);
    assert!(!format!("{error:?} {error}").contains(SECRET));
    assert!(
        registry
            .cached_models(profile.id)
            .unwrap()
            .iter()
            .all(|model| !model.id.contains(SECRET))
    );
    let error = registry
        .complete(request(&profile), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.action, Action::InvalidResponse);
    assert!(!format!("{error:?} {error}").contains(SECRET));
    server.await.unwrap();
}

#[tokio::test]
async fn provider_model_publication_does_not_reopen_a_revoked_connection() {
    let mut profile = profile(ProviderId::Ollama, AuthMethod::Local, "initial");
    let id = profile.id;
    let registry = registry(vec![profile.clone()], Arc::default(), None);
    let (started, publishing) = oneshot::channel();
    let (resume, paused) = std::sync::mpsc::channel();
    profile.model = Some("different".into());
    let update = {
        let registry = registry.clone();
        tokio::spawn(async move {
            registry
                .update_connection(
                    profile,
                    Box::new(move |_| {
                        started.send(()).map_err(|_| SettingsPublishError)?;
                        paused.recv().map_err(|_| SettingsPublishError)
                    }),
                )
                .await
        })
    };
    publishing.await.unwrap();
    registry.revoke_connection_access(id).unwrap();
    resume.send(()).unwrap();
    update.await.unwrap().unwrap();
    assert!(matches!(
        registry.connection_generation(id),
        Err(error) if error.action == Action::Disconnected,
    ));
    registry
        .remove_connection(id, keep_settings())
        .await
        .unwrap();
    assert!(registry.connections().unwrap().is_empty());
}

#[tokio::test]
async fn credentials_disconnect_stays_revoked_when_settings_or_key_deletion_fails() {
    let profile = profile(ProviderId::OpenRouter, AuthMethod::ApiKey, "test");
    let store = Arc::new(Store::default());
    store.set(profile.id, &ApiKey::new(SECRET.into())).unwrap();
    let registry = registry(vec![profile.clone()], store.clone(), None);
    let removal_failed = registry
        .remove_connection(profile.id, Box::new(|_| Err(SettingsPublishError)))
        .await
        .unwrap_err();
    assert_eq!(removal_failed.action, Action::SaveSettings);
    assert_eq!(
        registry
            .complete(request(&profile), CancellationToken::new())
            .await
            .unwrap_err()
            .action,
        Action::Disconnected
    );
    store.fail_delete.store(true, Ordering::Relaxed);
    assert_eq!(
        registry
            .remove_connection(profile.id, keep_settings())
            .await
            .unwrap_err()
            .action,
        Action::DeleteCredential
    );
    assert!(registry.connections().unwrap().is_empty());
    assert_eq!(
        registry.pending_credential_deletions().unwrap(),
        [(profile.id, profile.provider)]
    );
    assert_eq!(
        registry
            .check_status(profile.id, CancellationToken::new())
            .await
            .unwrap_err()
            .action,
        Action::Disconnected
    );
    store.fail_delete.store(false, Ordering::Relaxed);
    registry
        .retry_credential_deletion(profile.id)
        .await
        .unwrap();
    assert!(matches!(
        store.get(profile.id),
        Err(CredentialError::Missing)
    ));
}
