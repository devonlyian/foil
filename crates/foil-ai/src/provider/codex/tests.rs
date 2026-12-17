use std::net::Ipv4Addr;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::timeout,
};

use crate::credentials::{ApiKey, CredentialStore, Vault as EncryptedVault, tests::TestKeys};
use crate::provider::{
    AuthMethod, CodexRiskAcknowledgement, ConnectionProfile, FinishReason, ModelMessage,
    ProviderRegistry, PublishProfiles, SettingsPublishError, ToolChoice, ToolSpec, http, pkce,
};

use super::*;

const SECRET: &str = "codex-fixture-secret-never-log";
const ACCOUNT: &str = "fixture-account-a";
const MODEL: &str = "fixture-live-model";
const WAIT: Duration = Duration::from_secs(3);

#[derive(Default)]
struct Vault {
    entries: Mutex<HashMap<ConnectionId, String>>,
}

impl CredentialStore for Vault {
    fn get(&self, id: ConnectionId) -> Result<ApiKey, CredentialError> {
        self.entries
            .lock()
            .unwrap()
            .get(&id)
            .map(|key| ApiKey::new(key.clone()))
            .ok_or(CredentialError::Missing)
    }

    fn set(&self, id: ConnectionId, key: &ApiKey) -> Result<(), CredentialError> {
        self.entries
            .lock()
            .unwrap()
            .insert(id, key.expose().to_owned());
        Ok(())
    }

    fn delete(&self, id: ConnectionId) -> Result<(), CredentialError> {
        self.entries.lock().unwrap().remove(&id);
        Ok(())
    }
}

fn jwt(account: &str, suffix: &str) -> String {
    let payload = URL_SAFE_NO_PAD.encode(json!({"https://api.openai.com/auth": {
        "chatgpt_account_id":account,"chatgpt_plan_type":"plus","chatgpt_data_residency":"no_constraint"
    }, "fixture": suffix }).to_string());
    format!("e30.{payload}.{SECRET}")
}

fn reply_tokens(account: &str, suffix: &str) -> Value {
    json!({"access_token":jwt(account, suffix), "refresh_token":format!("{SECRET}.{suffix}"), "expires_in":3600})
}

fn tokens(account: &str, suffix: &str, expired: bool) -> Tokens {
    let mut tokens = Tokens {
        access: Zeroizing::new(jwt(account, suffix)),
        refresh: Zeroizing::new(format!("{SECRET}.{suffix}")),
        expires_at: if expired { 1 } else { u64::MAX },
        account: None,
    };
    tokens.parse_account().unwrap();
    tokens
}

async fn fixture() -> (TcpListener, Url) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    (listener, base)
}

fn registry(
    profiles: Vec<ConnectionProfile>,
    store: Arc<Vault>,
    base: Url,
    ports: [u16; 2],
) -> ProviderRegistry {
    registry_with_limits(profiles, store, base, ports, StreamLimits::default())
}

fn registry_with_limits(
    profiles: Vec<ConnectionProfile>,
    store: Arc<dyn CredentialStore>,
    base: Url,
    ports: [u16; 2],
    limits: StreamLimits,
) -> ProviderRegistry {
    let mut codex = Codex::at(
        base.clone(),
        base.join("backend-api/codex/").unwrap(),
        ports,
        true,
    )
    .unwrap();
    codex.stream_limits = limits;
    ProviderRegistry::build(profiles, http::Http::new().unwrap(), codex, store).unwrap()
}

fn profile() -> ConnectionProfile {
    let mut profile =
        ConnectionProfile::new(P, "Test ChatGPT account".into(), AuthMethod::CodexLogin);
    profile.model = Some(MODEL.into());
    profile
}

fn publish() -> PublishProfiles {
    Box::new(|profiles| {
        let saved = serde_json::to_string(profiles).unwrap();
        assert!(!saved.contains(SECRET) && !saved.contains(ACCOUNT));
        Ok(())
    })
}

struct Request {
    head: String,
    body: Vec<u8>,
}

impl Request {
    fn line(&self) -> &str {
        self.head.lines().next().unwrap()
    }
    fn header(&self, key: &str) -> &str {
        self.head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find_map(|(name, value)| name.eq_ignore_ascii_case(key).then(|| value.trim()))
            .unwrap_or("")
    }
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
    fn form(&self) -> HashMap<String, String> {
        url::form_urlencoded::parse(&self.body)
            .into_owned()
            .collect()
    }
}

async fn accept(listener: &TcpListener) -> (TcpStream, Request) {
    timeout(WAIT, async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        let head = loop {
            assert_ne!(stream.read_buf(&mut bytes).await.unwrap(), 0);
            if let Some(end) = bytes.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                break end + 4;
            }
        };
        let mut request = Request {
            head: String::from_utf8(bytes[..head].to_vec()).unwrap(),
            body: Vec::new(),
        };
        let size = request
            .header("content-length")
            .parse::<usize>()
            .unwrap_or(0);
        while bytes.len() < head + size {
            assert_ne!(stream.read_buf(&mut bytes).await.unwrap(), 0);
        }
        request.body = bytes.split_off(head);
        (stream, request)
    })
    .await
    .unwrap()
}

async fn json_response(mut stream: TcpStream, status: u16, value: &Value) {
    let data = value.to_string();
    stream.write_all(format!("HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}", data.len()).as_bytes()).await.unwrap();
}

async fn callback(port: u16, host: &str, target: &str) -> String {
    timeout(WAIT, async {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        stream
            .write_all(format!("GET {target} HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        response
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn provider_codex_pkce_uses_fallback_port_validates_callback_and_routes_separate_accounts() {
    let (auth, base) = fixture().await;
    let (busy, _) = fixture().await;
    let (reserved, _) = fixture().await;
    let fallback = reserved.local_addr().unwrap().port();
    drop(reserved);
    let store = Arc::new(Vault::default());
    let existing = profile();
    vault::set(
        store.as_ref(),
        existing.id,
        &tokens("fixture-account-b", "other", false),
    )
    .unwrap();
    let registry = registry(
        vec![existing.clone()],
        store,
        base,
        [busy.local_addr().unwrap().port(), fallback],
    );
    let profile = profile();
    let rejected = registry
        .start_codex_connection(
            profile.clone(),
            None,
            CodexLoginMethod::Browser,
            CodexRiskAcknowledgement::NotAcknowledged,
            publish(),
        )
        .await
        .err()
        .unwrap();
    assert_eq!(rejected.action, Action::CodexRiskAcknowledgementRequired);
    let attempt = registry
        .start_codex_connection(
            profile,
            None,
            CodexLoginMethod::Browser,
            CodexRiskAcknowledgement::Acknowledged,
            publish(),
        )
        .await
        .unwrap();
    let id = attempt.connection_id();
    assert!(
        !registry
            .connections()
            .unwrap()
            .iter()
            .any(|profile| profile.id == id)
    );
    assert!(attempt.browser().device_code().is_none());
    let url = Url::parse(attempt.browser().url()).unwrap();
    assert_eq!(url.path(), "/oauth/authorize");
    let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
    let host = format!("localhost:{fallback}");
    let redirect = format!("http://{host}/auth/callback");
    for (key, value) in [
        ("client_id", "app_EMoamEEZ73f0CkXaXp7hrann"),
        ("response_type", "code"),
        ("redirect_uri", redirect.as_str()),
        ("scope", "openid profile email offline_access"),
        ("code_challenge_method", "S256"),
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
        ("originator", "foil"),
    ] {
        assert_eq!(params[key], value);
    }
    assert_eq!(params.len(), 10);
    let state = &params["state"];
    assert!(!format!("{:?}", attempt.browser()).contains(state));
    let valid = format!("/auth/callback?code=one-use-code&state={state}");
    assert!(
        callback(
            fallback,
            &host,
            "/auth/callback?code=one-use-code&state=unrelated"
        )
        .await
        .starts_with("HTTP/1.1 400")
    );
    assert!(
        callback(fallback, "invalid.example", &valid)
            .await
            .starts_with("HTTP/1.1 400")
    );
    assert!(
        callback(fallback, &host, &valid.replace("/auth/callback", "/wrong"))
            .await
            .starts_with("HTTP/1.1 400")
    );
    let authorize = async {
        let (stream, request) = accept(&auth).await;
        assert_eq!(request.line(), "POST /oauth/token HTTP/1.1");
        assert_eq!(
            request.header("Content-Type"),
            "application/x-www-form-urlencoded"
        );
        let form = request.form();
        assert_eq!(form["grant_type"], "authorization_code");
        assert_eq!(form["client_id"], params["client_id"]);
        assert_eq!(form["redirect_uri"], redirect);
        assert_eq!(form["code"], "one-use-code");
        assert_eq!(
            URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes())),
            params["code_challenge"]
        );
        assert_ne!(form["code_verifier"], params["state"]);
        // The callback has consumed both listeners before the exchange begins.
        assert!(
            TcpStream::connect((Ipv4Addr::LOCALHOST, fallback))
                .await
                .is_err()
        );
        json_response(stream, 200, &reply_tokens(ACCOUNT, "login")).await;
    };
    let ((), result, page) =
        tokio::join!(authorize, attempt.wait(), callback(fallback, &host, &valid));
    result.unwrap();
    assert!(page.starts_with("HTTP/1.1 200"));
    let auth = registry
        .codex_account(id, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(auth.account_id(), ACCOUNT);
    assert_eq!(auth.plan_type(), Some("plus"));
    assert_eq!(
        registry
            .codex_account(existing.id, CancellationToken::new())
            .await
            .unwrap()
            .account_id(),
        "fixture-account-b"
    );
}

#[tokio::test]
async fn provider_codex_device_fallback_and_atomic_account_replacement() {
    let (auth, base) = fixture().await;
    let (busy_a, _) = fixture().await;
    let (busy_b, _) = fixture().await;
    let store = Arc::new(Vault::default());
    let old = profile();
    vault::set(store.as_ref(), old.id, &tokens(ACCOUNT, "old", false)).unwrap();
    let registry = registry(
        vec![old.clone()],
        store.clone(),
        base,
        [
            busy_a.local_addr().unwrap().port(),
            busy_b.local_addr().unwrap().port(),
        ],
    );
    let provider = async {
        let (stream, request) = accept(&auth).await;
        assert_eq!(
            request.line(),
            "POST /api/accounts/deviceauth/usercode HTTP/1.1"
        );
        assert_eq!(
            request.json(),
            json!({"client_id":"app_EMoamEEZ73f0CkXaXp7hrann"})
        );
        json_response(
            stream,
            200,
            &json!({"device_auth_id":"device-id","user_code":SECRET,"interval":"1"}),
        )
        .await;
        for (status, body) in [
            (403, json!({})),
            (
                200,
                json!({"authorization_code":"device-auth-code","code_verifier":"device-verifier"}),
            ),
        ] {
            let (stream, request) = accept(&auth).await;
            assert_eq!(
                request.line(),
                "POST /api/accounts/deviceauth/token HTTP/1.1"
            );
            assert_eq!(
                request.json(),
                json!({"device_auth_id":"device-id","user_code":SECRET})
            );
            json_response(stream, status, &body).await;
        }
        let (stream, request) = accept(&auth).await;
        let form = request.form();
        assert_eq!(request.line(), "POST /oauth/token HTTP/1.1");
        assert_eq!(
            form["redirect_uri"],
            "https://auth.openai.com/deviceauth/callback"
        );
        assert_eq!(form["code"], "device-auth-code");
        assert_eq!(form["code_verifier"], "device-verifier");
        json_response(stream, 200, &reply_tokens("replacement-account", "device")).await;
    };
    let login = async {
        let attempt = registry
            .start_codex_connection(
                old.clone(),
                Some(old.id),
                CodexLoginMethod::Browser,
                CodexRiskAcknowledgement::Acknowledged,
                publish(),
            )
            .await
            .unwrap();
        let id = attempt.connection_id();
        assert_ne!(id, old.id);
        assert_eq!(attempt.browser().device_code(), Some(SECRET));
        assert!(attempt.browser().url().ends_with("/codex/device"));
        assert!(!format!("{:?}", attempt.browser()).contains(SECRET));
        attempt.wait().await.unwrap();
        id
    };
    let ((), id) = tokio::join!(provider, login);
    assert_eq!(registry.connections().unwrap()[0].id, id);
    assert!(matches!(
        vault::get(store.as_ref(), old.id),
        Err(CredentialError::Missing)
    ));
    assert_eq!(
        registry
            .codex_account(id, CancellationToken::new())
            .await
            .unwrap()
            .account_id(),
        "replacement-account"
    );
    registry.remove_connection(id, publish()).await.unwrap();
    assert!(store.entries.lock().unwrap().is_empty());
}

#[tokio::test]
async fn provider_codex_expired_callback_cannot_publish_or_exchange() {
    let (auth, base) = fixture().await;
    let listener = pkce::Loopback::bind(P, 0, "/auth/callback", Duration::ZERO)
        .await
        .unwrap();
    let proof = pkce::Proof::new(P).unwrap();
    let url = Url::parse(&listener.redirect_uri()).unwrap();
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, url.port().unwrap()))
        .await
        .unwrap();
    stream
        .write_all(
            format!(
                "GET /auth/callback?state={}&code=fixture HTTP/1.1\r\nHost: localhost:{}\r\n\r\n",
                proof.state.as_str(),
                url.port().unwrap()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let adapter = Codex::at(base.clone(), base, [0, 0], true).unwrap();
    let result = adapter
        .finish_login(
            Flow::Browser { listener, proof },
            &CancellationToken::new(),
            |_| async {
                panic!("expired callback exchanged and published credentials");
                #[allow(unreachable_code)]
                Ok(())
            },
        )
        .await;
    assert_eq!(result.unwrap_err().action, Action::TimedOut);
    assert!(
        timeout(Duration::from_millis(10), auth.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn provider_codex_cancel_before_exchange_leaves_no_connection() {
    let (auth, base) = fixture().await;
    let store = Arc::new(Vault::default());
    let registry = registry(vec![], store.clone(), base, [0, 0]);
    let attempt = registry
        .start_codex_connection(
            profile(),
            None,
            CodexLoginMethod::Browser,
            CodexRiskAcknowledgement::Acknowledged,
            Box::new(|_| panic!("cancelled login tried to publish settings")),
        )
        .await
        .unwrap();
    let cancel = attempt.cancellation_token();
    let completion = tokio::spawn(attempt.wait());
    cancel.cancel();
    assert_eq!(
        timeout(WAIT, completion)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err()
            .action,
        Action::Cancelled,
    );
    assert!(registry.connections().unwrap().is_empty());
    assert!(store.entries.lock().unwrap().is_empty());
    assert!(
        timeout(Duration::from_millis(10), auth.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn provider_codex_cancel_during_publication_still_awaits_committed_connection() {
    let (auth, base) = fixture().await;
    let store = Arc::new(Vault::default());
    let registry = registry(vec![], store, base, [0, 0]);
    let (started, publishing) = oneshot::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let attempt = registry
        .start_codex_connection(
            profile(),
            None,
            CodexLoginMethod::Browser,
            CodexRiskAcknowledgement::Acknowledged,
            Box::new(move |profiles| {
                started
                    .send(profiles[0].id)
                    .map_err(|_| SettingsPublishError)?;
                resume.recv_timeout(WAIT).map_err(|_| SettingsPublishError)
            }),
        )
        .await
        .unwrap();
    let cancel = attempt.cancellation_token();
    let id = attempt.connection_id();
    let url = Url::parse(attempt.browser().url()).unwrap();
    let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
    let port = Url::parse(&params["redirect_uri"]).unwrap().port().unwrap();
    let host = format!("localhost:{port}");
    let request = format!("/auth/callback?state={}&code=fixture", params["state"]);
    let exchange = async {
        let (stream, request) = accept(&auth).await;
        assert_eq!(request.line(), "POST /oauth/token HTTP/1.1");
        json_response(stream, 200, &reply_tokens(ACCOUNT, "commit")).await;
    };
    let stop = async {
        assert_eq!(timeout(WAIT, publishing).await.unwrap().unwrap(), id);
        assert!(registry.connections().unwrap().is_empty());
        cancel.cancel();
        release.send(()).unwrap();
    };
    let ((), (), page, result) = tokio::join!(
        exchange,
        stop,
        callback(port, &host, &request),
        attempt.wait(),
    );
    result.unwrap();
    assert!(page.starts_with("HTTP/1.1 200"));
    assert_eq!(registry.connections().unwrap()[0].id, id);
    assert_eq!(
        registry
            .codex_account(id, CancellationToken::new())
            .await
            .unwrap()
            .account_id(),
        ACCOUNT,
    );
}

#[tokio::test]
async fn provider_codex_failed_settings_publication_discards_candidate_only() {
    let (auth, base) = fixture().await;
    let store = Arc::new(Vault::default());
    let current = profile();
    vault::set(store.as_ref(), current.id, &tokens(ACCOUNT, "keep", false)).unwrap();
    let registry = registry(vec![current.clone()], store.clone(), base, [0, 0]);
    let attempt = registry
        .start_codex_connection(
            current.clone(),
            Some(current.id),
            CodexLoginMethod::Browser,
            CodexRiskAcknowledgement::Acknowledged,
            Box::new(|_| Err(SettingsPublishError)),
        )
        .await
        .unwrap();
    let new_id = attempt.connection_id();
    let url = Url::parse(attempt.browser().url()).unwrap();
    let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
    let port = Url::parse(&params["redirect_uri"]).unwrap().port().unwrap();
    let request = format!("/auth/callback?state={}&code=fixture", params["state"]);
    let response = async {
        let (stream, _) = accept(&auth).await;
        json_response(stream, 200, &reply_tokens("candidate-account", "drop")).await;
    };
    let host = format!("localhost:{port}");
    let ((), result, page) =
        tokio::join!(response, attempt.wait(), callback(port, &host, &request));
    assert!(page.starts_with("HTTP/1.1 400"));
    assert_eq!(result.unwrap_err().action, Action::SaveSettings);
    assert!(matches!(
        vault::get(store.as_ref(), new_id),
        Err(CredentialError::Missing)
    ));
    assert_eq!(
        vault::get(store.as_ref(), current.id)
            .unwrap()
            .access
            .as_str(),
        jwt(ACCOUNT, "keep")
    );
    assert_eq!(registry.connections().unwrap()[0].id, current.id);
}

#[test]
fn provider_codex_large_tokens_use_the_shared_encrypted_store() {
    let root = tempfile::tempdir().unwrap();
    let keys = TestKeys::default();
    let store = EncryptedVault::at(root.path().to_path_buf(), keys.clone());
    let id = ConnectionId::new();
    let old = tokens(ACCOUNT, &"old".repeat(1400), false);
    let new = tokens(ACCOUNT, &"new".repeat(1400), false);
    assert!(old.access.len() > 2560 && old.refresh.len() > 2560);
    vault::set(&store, id, &old).unwrap();
    vault::replace(&store, id, &new).unwrap();
    let read = vault::get(&store, id).unwrap();
    assert_eq!(read.access.as_str(), new.access.as_str());
    assert_eq!(read.refresh.as_str(), new.refresh.as_str());
    assert_eq!(keys.creations(), 1);
    store.delete(id).unwrap();
    assert!(matches!(
        vault::get(&store, id),
        Err(CredentialError::Missing)
    ));
}

async fn model_reply(listener: &TcpListener, access: &str, empty: bool) {
    let (stream, request) = accept(listener).await;
    assert_eq!(
        request.line(),
        format!("GET /backend-api/codex/models?client_version={CLIENT_VERSION} HTTP/1.1")
    );
    assert_eq!(request.header("authorization"), format!("Bearer {access}"));
    assert_eq!(request.header("chatgpt-account-id"), ACCOUNT);
    assert_eq!(request.header("version"), CLIENT_VERSION);
    assert_eq!(request.header("originator"), "foil");
    let value = if empty {
        json!({"models":[]})
    } else {
        json!({"models":[
            {"slug":"visible-alternative","priority":3}, {"slug":MODEL,"priority":1,"display_name":"Live Model"},
            {"slug":"hidden-model","visibility":"hide"}, {"slug":"gpt-image-2"}
        ]})
    };
    json_response(stream, 200, &value).await;
}

async fn refresh_reply(listener: &TcpListener, old: &str, fresh: &str) {
    let (stream, request) = accept(listener).await;
    assert_eq!(request.line(), "POST /oauth/token HTTP/1.1");
    assert_eq!(
        request.form(),
        HashMap::from([
            ("client_id".into(), "app_EMoamEEZ73f0CkXaXp7hrann".into()),
            ("grant_type".into(), "refresh_token".into()),
            ("refresh_token".into(), format!("{SECRET}.{old}"))
        ])
    );
    json_response(stream, 200, &reply_tokens(ACCOUNT, fresh)).await;
}

#[tokio::test]
async fn provider_codex_expiry_refresh_coalesces_and_live_empty_catalog_is_authoritative() {
    let (listener, base) = fixture().await;
    let store = Arc::new(Vault::default());
    let profile = profile();
    vault::set(
        store.as_ref(),
        profile.id,
        &tokens(ACCOUNT, "expired", true),
    )
    .unwrap();
    let registry = registry(vec![profile.clone()], store.clone(), base, [0, 0]);
    assert!(
        registry
            .cached_models(profile.id)
            .unwrap()
            .iter()
            .any(|model| model.id == "gpt-6.3-astra")
    );
    let backend = async {
        refresh_reply(&listener, "expired", "fresh").await;
        for _ in 0..2 {
            model_reply(&listener, &jwt(ACCOUNT, "fresh"), false).await;
        }
    };
    let ((), a, b) = tokio::join!(
        backend,
        registry.models(profile.id),
        registry.models(profile.id)
    );
    for list in [a.unwrap(), b.unwrap()] {
        assert_eq!(
            list.iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            [MODEL, "visible-alternative"]
        );
        assert!(list[0].is_default);
    }
    let fresh = jwt(ACCOUNT, "fresh");
    let ((), empty) = tokio::join!(
        model_reply(&listener, &fresh, true),
        registry.models(profile.id)
    );
    assert!(empty.unwrap().is_empty());
    assert!(registry.cached_models(profile.id).unwrap().is_empty());
    assert_eq!(
        vault::get(store.as_ref(), profile.id)
            .unwrap()
            .refresh
            .as_str(),
        format!("{SECRET}.fresh")
    );
}

#[tokio::test]
async fn provider_codex_refresh_once_after_401_and_invalid_grant_is_terminal() {
    let (listener, base) = fixture().await;
    let store = Arc::new(Vault::default());
    let profile = profile();
    vault::set(
        store.as_ref(),
        profile.id,
        &tokens(ACCOUNT, "initial", false),
    )
    .unwrap();
    let registry = registry(vec![profile.clone()], store, base, [0, 0]);
    let backend = async {
        let (first, a) = accept(&listener).await;
        let (second, b) = accept(&listener).await;
        for (stream, request) in [(first, a), (second, b)] {
            assert_eq!(
                request.header("authorization"),
                format!("Bearer {}", jwt(ACCOUNT, "initial"))
            );
            json_response(stream, 401, &json!({"error":"expired"})).await;
        }
        refresh_reply(&listener, "initial", "renewed").await;
        for _ in 0..2 {
            model_reply(&listener, &jwt(ACCOUNT, "renewed"), false).await;
        }
    };
    let ((), first, second) = tokio::join!(
        backend,
        registry.models(profile.id),
        registry.models(profile.id)
    );
    first.unwrap();
    second.unwrap();
    let backend = async {
        let (stream, _) = accept(&listener).await;
        json_response(stream, 401, &json!({"error":"expired"})).await;
        let (stream, request) = accept(&listener).await;
        assert_eq!(request.form()["refresh_token"], format!("{SECRET}.renewed"));
        json_response(
            stream,
            400,
            &json!({"error":{"code":"invalid_grant","message":SECRET}}),
        )
        .await;
    };
    let ((), result) = tokio::join!(backend, registry.models(profile.id));
    let error = result.unwrap_err();
    assert_eq!(error.action, Action::Reconnect);
    assert!(!format!("{error:?} {error}").contains(SECRET));
    drop(listener);
    assert_eq!(
        registry.models(profile.id).await.unwrap_err().action,
        Action::Reconnect
    );
}

fn request(profile: &ConnectionProfile) -> ModelRequest {
    ModelRequest {
        connection: profile.id,
        model: MODEL.into(),
        instructions: "Use Foil's MIDI tools.".into(),
        messages: vec![ModelMessage::User {
            text: "Read the selected notes".into(),
        }],
        tools: vec![ToolSpec {
            name: "read_midi".into(),
            description: "Read notes".into(),
            parameters: json!({"type":"object"}),
        }],
        tool_choice: ToolChoice::Auto,
        output_schema: None,
        max_output_tokens: None,
    }
}

async fn start_stream(stream: &mut TcpStream) {
    start_stream_with_type(stream, Some(b"text/event-stream; charset=utf-8")).await;
}

async fn start_stream_with_type(stream: &mut TcpStream, media_type: Option<&[u8]>) {
    let mut headers =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n".to_vec();
    if let Some(media_type) = media_type {
        headers.extend_from_slice(b"Content-Type: ");
        headers.extend_from_slice(media_type);
        headers.extend_from_slice(b"\r\n");
    }
    headers.extend_from_slice(b"\r\n");
    stream.write_all(&headers).await.unwrap();
}

async fn chunk(stream: &mut TcpStream, data: &[u8]) {
    stream
        .write_all(format!("{:x}\r\n", data.len()).as_bytes())
        .await
        .unwrap();
    stream.write_all(data).await.unwrap();
    stream.write_all(b"\r\n").await.unwrap();
}

async fn sse(stream: &mut TcpStream, events: &[Value]) {
    let wire: String = events
        .iter()
        .map(|event| format!("data: {event}\r\n\r\n"))
        .collect();
    for bytes in wire.as_bytes().chunks(23) {
        chunk(stream, bytes).await;
    }
    // A completed event may cause the client to abandon the body before an EOF frame.
    match stream.write_all(b"0\r\n\r\n").await {
        Ok(()) | Err(_) => {}
    }
}

#[tokio::test]
async fn provider_codex_sse_text_native_calls_and_reasoning_replay() {
    let (listener, base) = fixture().await;
    let store = Arc::new(Vault::default());
    let profile = profile();
    vault::set(
        store.as_ref(),
        profile.id,
        &tokens(ACCOUNT, "stream", false),
    )
    .unwrap();
    let registry = registry(vec![profile.clone()], store, base, [0, 0]);
    let backend = async {
        let (mut stream, wire) = accept(&listener).await;
        assert_eq!(wire.line(), "POST /backend-api/codex/responses HTTP/1.1");
        assert_eq!(wire.header("accept"), "text/event-stream");
        assert_eq!(wire.header("accept-encoding"), "identity");
        assert_eq!(wire.header("openai-beta"), "");
        assert_eq!(wire.header("content-type"), "application/json");
        assert_eq!(wire.header("originator"), "foil");
        assert_eq!(wire.header("version"), CLIENT_VERSION);
        assert_eq!(
            wire.header("x-codex-routing-hint"),
            format!("model={MODEL}")
        );
        let body = wire.json();
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert_eq!(
            body["input"][0],
            json!({"type":"message","role":"developer","content":[{"type":"input_text","text":"Use Foil's MIDI tools."}]})
        );
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["strict"], false);
        assert_eq!(body["parallel_tool_calls"], true);
        assert_eq!(body["tool_choice"], "auto");
        assert_eq!(body["reasoning"], json!({"effort":"low","summary":"auto"}));
        assert_eq!(body["text"]["verbosity"], "low");
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
        assert_eq!(body["prompt_cache_key"], wire.header("session-id"));
        assert_eq!(
            wire.header("x-client-request-id"),
            wire.header("session-id")
        );
        assert!(
            ["instructions", "max_output_tokens", "temperature"]
                .into_iter()
                .all(|key| body.get(key).is_none())
        );
        start_stream(&mut stream).await;
        sse(&mut stream, &[
            json!({"type":"response.output_item.done","output_index":0,"item":{"type":"reasoning","id":"rs_fixture","encrypted_content":SECRET,"summary":[]}}),
            json!({"type":"response.output_text.delta","output_index":1,"content_index":0,"delta":"확인 "}),
            json!({"type":"response.output_text.delta","output_index":1,"content_index":0,"delta":"완료"}),
            json!({"type":"response.output_item.added","output_index":2,"item":{"type":"function_call","id":"fc_fixture","call_id":"call_fixture","name":"read_midi","arguments":""}}),
            json!({"type":"response.function_call_arguments.delta","output_index":2,"item_id":"fc_fixture","delta":"{\"clip_id\":"}),
            json!({"type":"response.function_call_arguments.delta","output_index":2,"item_id":"fc_fixture","delta":"\"7\"}"}),
            json!({"type":"response.output_item.done","output_index":2,"item":{"type":"function_call","id":"fc_fixture","call_id":"call_fixture","name":"read_midi","arguments":"","status":"completed"}}),
            json!({"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":4,"output_tokens":7}}}),
        ]).await;
        wire.header("session-id").to_owned()
    };
    let (session, reply) = tokio::join!(
        backend,
        registry.complete(request(&profile), CancellationToken::new())
    );
    let reply = reply.unwrap();
    assert_eq!(reply.text, "확인 완료");
    assert_eq!(reply.finish_reason, FinishReason::ToolCalls);
    assert_eq!(reply.tool_calls[0].id, "call_fixture");
    assert_eq!(reply.tool_calls[0].arguments_json, r#"{"clip_id":"7"}"#);
    assert_eq!(reply.usage.output_tokens, Some(7));
    assert!(!format!("{reply:?}").contains(SECRET));
    let mut next = request(&profile);
    next.messages.push(ModelMessage::Assistant {
        text: reply.text,
        tool_calls: reply.tool_calls,
        replay: reply.replay,
    });
    next.messages.push(ModelMessage::ToolResult {
        call_id: "call_fixture".into(),
        output_json: "{}".into(),
    });
    let back = async {
        let (mut stream, wire) = accept(&listener).await;
        let body = wire.json();
        assert_eq!(wire.header("session-id"), session);
        assert_eq!(body["input"][2]["encrypted_content"], SECRET);
        assert_eq!(body["input"][4]["id"], "fc_fixture");
        assert_eq!(
            body["input"][5],
            json!({"type":"function_call_output","call_id":"call_fixture","output":"{}"})
        );
        start_stream(&mut stream).await;
        sse(&mut stream, &[json!({"type":"response.completed", "response":{"output":[{
            "type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Done"}]
        }]}})]).await;
    };
    let ((), next) = tokio::join!(back, registry.complete(next, CancellationToken::new()));
    assert_eq!(next.unwrap().text, "Done");
}

#[tokio::test]
async fn provider_codex_indexless_stream_keeps_interleaved_items_separate() {
    let (listener, base) = fixture().await;
    let store = Arc::new(Vault::default());
    let profile = profile();
    vault::set(
        store.as_ref(),
        profile.id,
        &tokens(ACCOUNT, "indexless", false),
    )
    .unwrap();
    let registry = registry(vec![profile.clone()], store, base, [0, 0]);
    let backend = async {
        let (mut stream, _) = accept(&listener).await;
        start_stream(&mut stream).await;
        chunk(
            &mut stream,
            b"\xef\xbb\xbf: first comment\r\nevent: ping\r\ndata: \r\n\r\n",
        )
        .await;
        chunk(&mut stream, b"event: response.in_progress\ndata: {}\n\n").await;
        // Based on codex-api's indexless partial-answer fixture and OMP's
        // interleaved argument and idless function-call fixtures.
        sse(
            &mut stream,
            &[
                json!({"type":"response.created", "response":{"id":"resp_fixture"}}),
                json!({"type":"codex.response.metadata"}),
                json!({"type":"response.output_item.done","item":{"type":"configuration_update","reasoning":{"effort":"low"}}}),
                json!({"type":"response.output_item.added","item":{"type":"reasoning","id":"rs_fixture","summary":[]}}),
                json!({"type":"response.output_item.done","item":{"type":"reasoning","id":"rs_fixture","encrypted_content":"fixture","summary":[]}}),
                json!({"type":"response.output_item.added","item":{"type":"message","id":"msg_fixture","role":"assistant","content":[]}}),
                json!({"type":"response.output_text.delta","delta":"Two clips."}),
                json!({"type":"response.output_text.done"}),
                json!({"type":"response.output_item.done","item":{"type":"message","id":"msg_fixture","role":"assistant","content":[]}}),
                json!({"type":"response.output_item.added","item":{"type":"function_call","id":"fc_a","call_id":"call_a","name":"read_midi","arguments":""}}),
                json!({"type":"response.output_item.added","item":{"type":"function_call","call_id":"call_b","name":"read_midi","arguments":""}}),
                json!({"type":"response.function_call_arguments.delta","item_id":"fc_a","delta":"{\"clip_id\":"}),
                json!({"type":"response.function_call_arguments.delta","call_id":"call_b","delta":"{\"clip_id\":"}),
                json!({"type":"response.function_call_arguments.delta","delta":"ambiguous fragment"}),
                json!({"type":"response.function_call_arguments.delta","call_id":"call_b","delta":"\"8\"}"}),
                json!({"type":"response.function_call_arguments.delta","item_id":"fc_a","delta":"\"7\"}"}),
                json!({"type":"response.function_call_arguments.done","item_id":"fc_a","arguments":""}),
                json!({"type":"response.function_call_arguments.done","call_id":"call_b"}),
                json!({"type":"response.output_item.done","item":{"type":"function_call","call_id":"call_b","name":"read_midi","arguments":""}}),
                json!({"type":"response.output_item.done","item":{"type":"function_call","id":"fc_a","call_id":"call_a","name":"read_midi","arguments":""}}),
                json!({"type":"response.completed","response":{"id":"resp_fixture","status":null,"output":null,"usage":{"input_tokens":10,"output_tokens":12}}}),
            ],
        )
        .await;
    };
    let ((), reply) = tokio::join!(
        backend,
        registry.complete(request(&profile), CancellationToken::new())
    );
    let reply = reply.unwrap();
    assert_eq!(reply.text, "Two clips.");
    assert_eq!(reply.finish_reason, FinishReason::ToolCalls);
    assert_eq!(
        reply
            .tool_calls
            .iter()
            .map(|call| (call.id.as_str(), call.arguments_json.as_str()))
            .collect::<Vec<_>>(),
        [
            ("call_a", r#"{"clip_id":"7"}"#),
            ("call_b", r#"{"clip_id":"8"}"#)
        ],
    );
    assert_eq!(reply.usage.output_tokens, Some(12));
    assert!(reply.replay.is_some());
}

#[tokio::test]
async fn provider_codex_reports_stream_failure_context_without_output_content() {
    let (listener, base) = fixture().await;
    let store = Arc::new(Vault::default());
    let profile = profile();
    vault::set(
        store.as_ref(),
        profile.id,
        &tokens(ACCOUNT, "diagnostic", false),
    )
    .unwrap();
    let registry = registry(vec![profile.clone()], store, base, [0, 0]);
    for (events, expected) in [
        (
            vec![
                json!({"type":"response.output_item.done","item":{"type":"function_call","name":"read_midi","arguments":SECRET}}),
                json!({"type":"response.completed","response":{}}),
            ],
            "response.completed: function call is missing call_id",
        ),
        (
            vec![
                json!({"type":"response.output_text.delta","delta":SECRET,"output_index":"hidden"}),
            ],
            "response.output_text.delta: invalid output_index",
        ),
        (
            vec![json!({"type":"response.in_progress","message":SECRET})],
            "terminal response event missing",
        ),
    ] {
        let backend = async {
            let (mut stream, _) = accept(&listener).await;
            start_stream(&mut stream).await;
            sse(&mut stream, &events).await;
        };
        let ((), result) = tokio::join!(
            backend,
            registry.complete(request(&profile), CancellationToken::new())
        );
        let failure = result.unwrap_err();
        assert_eq!(failure.action, Action::InvalidResponse);
        let detail = failure.detail().unwrap().to_string();
        assert!(
            detail.starts_with(&format!("HTTP 200 · {expected} ·")),
            "{detail}"
        );
        assert!(
            detail.contains("content-type=text/event-stream"),
            "{detail}"
        );
        assert!(!format!("{failure:?} {failure}").contains(SECRET));
    }
}

#[tokio::test]
async fn provider_codex_limits_incomplete_events_and_cancel_do_not_produce_replies() {
    let (listener, base) = fixture().await;
    let store = Arc::new(Vault::default());
    let profile = profile();
    vault::set(
        store.as_ref(),
        profile.id,
        &tokens(ACCOUNT, "failure", false),
    )
    .unwrap();
    let registry = registry(vec![profile.clone()], store, base, [0, 0]);
    for (value, expected) in [
        (
            json!({"detail":{"type":"usage_limit_reached","message":SECRET}}),
            Action::UsageLimit,
        ),
        (
            json!({"error":{"type":"rate_limit_error","message":SECRET}}),
            Action::RateLimited,
        ),
    ] {
        let backend = async {
            let (stream, _) = accept(&listener).await;
            json_response(stream, 429, &value).await;
        };
        let ((), result) = tokio::join!(
            backend,
            registry.complete(request(&profile), CancellationToken::new())
        );
        let failure = result.unwrap_err();
        assert_eq!(failure.action, expected);
        assert!(!format!("{failure:?} {failure}").contains(SECRET));
    }
    for (event, expected) in [
        (
            json!({"type":"response.failed","response":{"error":{"code":"insufficient_quota","message":SECRET}}}),
            Action::UsageLimit,
        ),
        (
            json!({"type":"response.incomplete","response":{"status":"incomplete"}}),
            Action::Incomplete,
        ),
    ] {
        let backend = async {
            let (mut stream, _) = accept(&listener).await;
            start_stream(&mut stream).await;
            sse(&mut stream, &[event]).await;
        };
        let ((), result) = tokio::join!(
            backend,
            registry.complete(request(&profile), CancellationToken::new())
        );
        let failure = result.unwrap_err();
        assert_eq!(failure.action, expected);
        assert!(!format!("{failure:?} {failure}").contains(SECRET));
    }
    let cancel = CancellationToken::new();
    let (sent, waiting) = oneshot::channel();
    let backend = async {
        let (mut stream, _) = accept(&listener).await;
        start_stream(&mut stream).await;
        chunk(
            &mut stream,
            b"data: {\"type\":\"response.in_progress\"}\n\n",
        )
        .await;
        sent.send(()).unwrap();
        match timeout(WAIT, stream.read(&mut [0u8])).await.unwrap() {
            Ok(0) => {}
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
            other => panic!("cancelled stream wasn't closed: {other:?}"),
        }
    };
    let stop = async {
        waiting.await.unwrap();
        cancel.cancel();
    };
    let ((), (), result) = tokio::join!(
        backend,
        stop,
        registry.complete(request(&profile), cancel.clone())
    );
    assert_eq!(result.unwrap_err().action, Action::Cancelled);
}

#[tokio::test]
async fn provider_codex_distinguishes_first_event_and_idle_timeouts() {
    for first_event_seen in [false, true] {
        let (listener, base) = fixture().await;
        let store = Arc::new(Vault::default());
        let profile = profile();
        vault::set(
            store.as_ref(),
            profile.id,
            &tokens(ACCOUNT, "timing", false),
        )
        .unwrap();
        let registry = registry_with_limits(
            vec![profile.clone()],
            store,
            base,
            [0, 0],
            StreamLimits {
                first_event: Duration::from_millis(400),
                idle: Duration::from_millis(100),
            },
        );
        let backend = async {
            let (mut stream, _) = accept(&listener).await;
            start_stream(&mut stream).await;
            if first_event_seen {
                chunk(
                    &mut stream,
                    b"data: {\"type\":\"response.in_progress\"}\n\n",
                )
                .await;
            }
            let mut buffer = [0];
            timeout(WAIT, async {
                loop {
                    tokio::select! {
                        read = stream.read(&mut buffer) => match read {
                            Ok(0) => return,
                            Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => return,
                            other => panic!("timed-out stream wasn't closed: {other:?}"),
                        },
                        () = tokio::time::sleep(Duration::from_millis(25)) => {
                            // Bytes keep arriving, but comments aren't SSE response events.
                            if stream.write_all(b"d\r\n: keepalive\n\n\r\n").await.is_err() {
                                return;
                            }
                        }
                    }
                }
            }).await.unwrap();
        };
        let ((), result) = tokio::join!(
            backend,
            registry.complete(request(&profile), CancellationToken::new())
        );
        let error = result.unwrap_err();
        assert_eq!(error.action, Action::TimedOut);
        let detail = error.detail().unwrap().to_string();
        if first_event_seen {
            assert!(
                detail.starts_with("HTTP 200 · SSE idle timeout"),
                "{detail}"
            );
            assert!(
                detail.contains("last SSE event: response.in_progress"),
                "{detail}"
            );
        } else {
            assert!(
                detail.starts_with("HTTP 200 · first SSE event timeout"),
                "{detail}"
            );
            assert!(detail.contains("no SSE event received"), "{detail}");
        }
    }
}

#[tokio::test]
async fn provider_codex_keeps_steady_sse_alive_and_reports_phases_without_content() {
    use crate::provider::StreamPhase;
    let (listener, base) = fixture().await;
    let store = Arc::new(Vault::default());
    let profile = profile();
    vault::set(
        store.as_ref(),
        profile.id,
        &tokens(ACCOUNT, "phases", false),
    )
    .unwrap();
    let idle = Duration::from_millis(320);
    let first_event = Duration::from_millis(320);
    let registry = registry_with_limits(
        vec![profile.clone()],
        store,
        base,
        [0, 0],
        StreamLimits { first_event, idle },
    );
    let generation = registry.connection_generation(profile.id).unwrap();
    let monitor = StreamMonitor::new();
    let mut progress = monitor.updates();
    let (checked, mut check) = tokio::sync::mpsc::channel(1);
    let backend = async {
        let (mut stream, _) = accept(&listener).await;
        start_stream(&mut stream).await;
        let steps = [
            json!({"type":"response.reasoning_summary_text.delta","delta": SECRET}),
            json!({"type":"response.output_item.done","item":{
                "type":"function_call","call_id":"call_1","name":"read_midi","arguments":"{\"clip_id\":\"7\"}"
            }}),
            json!({"type":"response.output_text.delta","output_index":1,"content_index":0,"delta":"Ready."}),
        ];
        for event in steps {
            let event = format!("data: {event}\n\n");
            chunk(&mut stream, event.as_bytes()).await;
            timeout(WAIT, check.recv()).await.unwrap().unwrap();
            tokio::time::sleep(Duration::from_millis(125)).await;
        }
        sse(&mut stream, &[json!({"type":"response.completed","response":{"usage":{"input_tokens":13,"output_tokens":17}}})]).await;
    };
    let observer = async {
        for (phase, bytes) in [
            (StreamPhase::Reasoning, SECRET.len() as u64),
            (StreamPhase::ToolArguments, SECRET.len() as u64),
            (StreamPhase::Text, (SECRET.len() + "Ready.".len()) as u64),
        ] {
            let update = timeout(WAIT, async {
                loop {
                    let next = progress.changed().await.unwrap();
                    if !matches!(
                        next.phase,
                        StreamPhase::Waiting | StreamPhase::WaitingForKeychain
                    ) {
                        break next;
                    }
                }
            })
            .await
            .unwrap();
            assert_eq!(update.phase, phase);
            assert_eq!(update.output_bytes, bytes);
            assert!(!format!("{update:?}").contains(SECRET));
            checked.send(()).await.unwrap();
        }
    };
    let started = Instant::now();
    let ((), (), reply) = tokio::join!(
        backend,
        observer,
        registry.complete_observed(
            request(&profile),
            &generation,
            CancellationToken::new(),
            Some(monitor.clone())
        ),
    );
    assert!(started.elapsed() > idle);
    let reply = reply.unwrap();
    assert_eq!(reply.text, "Ready.");
    assert_eq!(reply.tool_calls[0].arguments_json, r#"{"clip_id":"7"}"#);
    assert_eq!(monitor.progress().output_tokens, Some(17));
}

#[tokio::test]
async fn provider_codex_wall_timer_retains_the_last_event_and_drops_the_stream() {
    use crate::provider::progress::RequestBudget;
    let (listener, base) = fixture().await;
    let store = Arc::new(Vault::default());
    let profile = profile();
    vault::set(store.as_ref(), profile.id, &tokens(ACCOUNT, "wall", false)).unwrap();
    let registry = registry(vec![profile.clone()], store, base, [0, 0]);
    let generation = registry.connection_generation(profile.id).unwrap();
    let backend = async {
        let (mut stream, _) = accept(&listener).await;
        start_stream(&mut stream).await;
        chunk(&mut stream, b"data: {\"type\":\"response.created\"}\n\n").await;
        match timeout(WAIT, stream.read(&mut [0])).await.unwrap() {
            Ok(0) => {}
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
            other => panic!("wall-expired stream wasn't closed: {other:?}"),
        }
    };
    let monitor = StreamMonitor::new().with_budget(RequestBudget::new(Duration::from_millis(300)));
    let ((), result) = tokio::join!(
        backend,
        registry.complete_observed(
            request(&profile),
            &generation,
            CancellationToken::new(),
            Some(monitor)
        ),
    );
    let error = result.unwrap_err();
    assert_eq!(error.action, Action::TimedOut);
    let detail = error.detail().unwrap().to_string();
    assert!(
        detail.starts_with("HTTP 200 · Assistant wall budget"),
        "{detail}"
    );
    assert!(
        detail.contains("last SSE event: response.created"),
        "{detail}"
    );
}

#[tokio::test]
async fn provider_codex_coordinator_budget_excludes_a_blocked_vault_read_and_can_stop() {
    use crate::provider::{StreamPhase, progress::RequestBudget};
    for stop in [false, true] {
        let (listener, base) = fixture().await;
        let root = tempfile::tempdir().unwrap();
        let profile = profile();
        let keys = TestKeys::default();
        let initialize = EncryptedVault::at(root.path().to_owned(), keys.clone());
        vault::set(
            &initialize,
            profile.id,
            &tokens(ACCOUNT, "native-access", false),
        )
        .unwrap();
        drop(initialize);

        let before = keys.reads();
        let (entered, release) = keys.block_next_read();
        let store = Arc::new(EncryptedVault::at(root.path().to_owned(), keys.clone()));
        let registry = registry_with_limits(
            vec![profile.clone()],
            store,
            base,
            [0, 0],
            StreamLimits {
                first_event: Duration::from_millis(300),
                idle: Duration::from_millis(300),
            },
        );
        let mut waiting = registry.keychain_wait().unwrap();
        let budget = RequestBudget::new(Duration::from_millis(300));
        let monitor = StreamMonitor::new().with_budget(budget.clone());
        let generation = registry.connection_generation(profile.id).unwrap();
        let cancel = CancellationToken::new();
        let mut running = tokio::spawn({
            let registry = registry.clone();
            let request = request(&profile);
            let cancel = cancel.clone();
            let monitor = monitor.clone();
            async move {
                registry
                    .complete_observed(request, &generation, cancel, Some(monitor))
                    .await
            }
        });
        timeout(WAIT, entered).await.unwrap().unwrap();
        assert!(waiting.is_waiting());
        assert_eq!(monitor.progress().phase, StreamPhase::WaitingForKeychain);

        if stop {
            cancel.cancel();
            let result = timeout(Duration::from_millis(300), &mut running)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(result.unwrap_err().action, Action::Cancelled);
            assert!(waiting.is_waiting()); // The native prompt itself is still owned by the OS.
            assert!(
                timeout(Duration::from_millis(25), listener.accept())
                    .await
                    .is_err()
            );
        } else {
            assert!(
                timeout(Duration::from_millis(425), &mut running)
                    .await
                    .is_err()
            );
        }

        assert!(budget.deadline().is_none());
        release.send(()).unwrap();
        timeout(WAIT, async {
            while waiting.is_waiting() {
                waiting.changed().await.unwrap();
            }
        })
        .await
        .unwrap();

        let answer = || async {
            let (mut stream, wire) = accept(&listener).await;
            assert_eq!(wire.line(), "POST /backend-api/codex/responses HTTP/1.1");
            start_stream(&mut stream).await;
            sse(&mut stream, &[json!({"type":"response.completed","response":{
                "output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Ready"}]}]
            }})]).await;
        };
        if stop {
            // Releasing a canceled request's native read cannot send a POST.
            assert!(
                timeout(Duration::from_millis(25), listener.accept())
                    .await
                    .is_err()
            );
        } else {
            let ((), result) = tokio::join!(answer(), running);
            assert_eq!(result.unwrap().unwrap().text, "Ready");
            assert!(budget.deadline().is_some());
        }
        let ((), next) = tokio::join!(
            answer(),
            registry.complete(request(&profile), CancellationToken::new())
        );
        assert_eq!(next.unwrap().text, "Ready");
        assert_eq!(keys.reads(), before + 1);
    }
}

async fn stream_fixture(
    first_ms: u64,
    idle_ms: u64,
) -> (TcpListener, ProviderRegistry, ConnectionProfile) {
    let (listener, base) = fixture().await;
    let store = Arc::new(Vault::default());
    let profile = profile();
    vault::set(
        store.as_ref(),
        profile.id,
        &tokens(ACCOUNT, "framing", false),
    )
    .unwrap();
    let registry = registry_with_limits(
        vec![profile.clone()],
        store,
        base,
        [0, 0],
        StreamLimits {
            first_event: Duration::from_millis(first_ms),
            idle: Duration::from_millis(idle_ms),
        },
    );
    (listener, registry, profile)
}

async fn await_stream_close(mut stream: TcpStream) {
    match timeout(WAIT, stream.read(&mut [0])).await.unwrap() {
        Ok(0) => {}
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
        other => panic!("stream not released after the reply: {other:?}"),
    }
}

#[tokio::test]
async fn provider_codex_dispatches_sse_with_normalized_or_omitted_content_type() {
    let (listener, registry, profile) = stream_fixture(900, 500).await;
    for content_type in [
        Some(b"text/event-stream; charset=utf-8".as_slice()),
        Some(b"TEXT/EVENT-STREAM \t; CHARSET=UTF-8".as_slice()),
        Some(b"text/event-stream; extra=\"\xff\"".as_slice()),
        None,
    ] {
        let backend = async {
            let (mut stream, _) = accept(&listener).await;
            start_stream_with_type(&mut stream, content_type).await;
            chunk(&mut stream, b"event: response.completed\r\ndata:{\"response\":{\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Ready\"}]}]}}\r\n\r\n").await;
            // This connection doesn't send EOF until Foil acts on the terminal frame.
            await_stream_close(stream).await;
        };
        let ((), result) = tokio::join!(
            backend,
            registry.complete(request(&profile), CancellationToken::new())
        );
        assert_eq!(result.unwrap().text, "Ready");
    }
}

#[tokio::test]
async fn provider_codex_rejects_explicit_non_sse_media_without_buffering_its_body() {
    let (listener, registry, profile) = stream_fixture(900, 500).await;
    let backend = async {
        let (mut stream, _) = accept(&listener).await;
        let media_type = format!("Text/Html; private={SECRET}");
        start_stream_with_type(&mut stream, Some(media_type.as_bytes())).await;
        // There is no body or EOF available to buffer before reporting the header error.
        await_stream_close(stream).await;
    };
    let ((), result) = tokio::join!(
        backend,
        registry.complete(request(&profile), CancellationToken::new())
    );
    let failure = result.unwrap_err();
    assert_eq!(failure.action, Action::InvalidResponse);
    let details = failure.detail().unwrap().to_string();
    assert!(
        details.starts_with("HTTP 200 · expected a text/event-stream response"),
        "{details}"
    );
    assert!(
        details.contains("content-type=text/html")
            && details.contains("0 bytes received · 0 SSE frames"),
        "{details}"
    );
    assert!(!format!("{failure:?} {failure} {details}").contains(SECRET));
}

#[tokio::test]
async fn provider_codex_sse_dispatches_lf_crlf_and_cr_without_waiting_for_eof() {
    let (listener, registry, profile) = stream_fixture(900, 500).await;
    for separator in ["\n", "\r\n", "\r"] {
        let wire = [
            ": comment before first event",
            "id: private-cursor",
            "retry: 250",
            "event: response.output_text.delta",
            "data:{",
            "data: \"output_index\": 0,",
            "data:\"delta\":\"Framed text\"}",
            "",
            "event: response.completed",
            "data:{\"response\":{}}",
            "",
            "",
        ]
        .join(separator);
        let backend = async {
            let (mut stream, _) = accept(&listener).await;
            start_stream(&mut stream).await;
            // Deliberately end chunks before any LF paired with CR.
            for bytes in wire.as_bytes().split_inclusive(|&byte| byte == b'\r') {
                if !bytes.is_empty() {
                    chunk(&mut stream, bytes).await;
                }
            }
            await_stream_close(stream).await;
        };
        let ((), result) = tokio::join!(
            backend,
            registry.complete(request(&profile), CancellationToken::new())
        );
        assert_eq!(result.unwrap().text, "Framed text");
    }
}

#[tokio::test]
async fn provider_codex_keepalives_do_not_preempt_the_first_event_budget() {
    let (listener, registry, profile) = stream_fixture(950, 75).await;
    let backend = async {
        let (mut stream, _) = accept(&listener).await;
        start_stream(&mut stream).await;
        for _ in 0..4 {
            tokio::time::sleep(Duration::from_millis(40)).await;
            chunk(&mut stream, b": still waiting\r\n\r\n").await;
        }
        // The delay exceeded the inter-event idle limit, but not the first-event limit.
        let data = b"event: response.completed\r\ndata:{\"response\":{\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Ready\"}]}]}}\r\n\r\n";
        chunk(&mut stream, data).await;
        await_stream_close(stream).await;
    };
    let ((), result) = tokio::join!(
        backend,
        registry.complete(request(&profile), CancellationToken::new())
    );
    assert_eq!(result.unwrap().text, "Ready");
}

#[tokio::test]
async fn provider_codex_timeout_trace_distinguishes_headers_body_and_unknown_events() {
    let (listener, registry, profile) = stream_fixture(400, 100).await;
    for (wire, expected) in [
        (None, "awaiting HTTP response headers · no HTTP response headers · content-type=absent · content-encoding=absent · 0 bytes received · 0 SSE frames".to_owned()),
        (Some(""), "received HTTP response headers · content-type=text/event-stream · content-encoding=absent · 0 bytes received · 0 SSE frames".to_owned()),
        (Some("data: incomplete"), "reading HTTP response body · content-type=text/event-stream · content-encoding=absent · 16 bytes received · 0 SSE frames".to_owned()),
        {
            let wire = ": ping\r\n\r\nevent: codex.rate_limits\r\ndata: {}\r\n\r\ndata: {\"type\":\"response.unfamiliar\"}\r\n\r\n";
            (Some(wire), format!("reading HTTP response body · content-type=text/event-stream · content-encoding=absent · {} bytes received · 3 SSE frames · first unrecognized event type: codex.rate_limits", wire.len()))
        },
    ] {
        let backend = async {
            let (mut stream, _) = accept(&listener).await;
            if let Some(wire) = wire {
                start_stream(&mut stream).await;
                if !wire.is_empty() {
                    chunk(&mut stream, wire.as_bytes()).await;
                }
            }
            await_stream_close(stream).await;
        };
        let ((), result) = tokio::join!(backend, registry.complete(request(&profile), CancellationToken::new()));
        let error = result.unwrap_err();
        assert_eq!(error.status, wire.map(|_| 200));
        assert_eq!(error.action, Action::TimedOut);
        let detail = error.detail().unwrap().to_string();
        assert!(detail.contains("first SSE event timeout") && detail.ends_with(&expected), "{detail}");
    }
}

#[tokio::test]
async fn provider_codex_reports_unadvertised_compression_without_decoding_it() {
    let (listener, registry, profile) = stream_fixture(900, 500).await;
    // gzip of `data: {"type":"response.created"}\\n\\n`.
    const GZIP_SSE: &[u8] = &[
        0x1f, 0x8b, 0x08, 0, 0, 0, 0, 0, 0, 0x03, 0x4b, 0x49, 0x2c, 0x49, 0xb4, 0x52, 0xa8, 0x56,
        0x2a, 0xa9, 0x2c, 0x48, 0x55, 0xb2, 0x52, 0x2a, 0x4a, 0x2d, 0x2e, 0xc8, 0xcf, 0x2b, 0x4e,
        0xd5, 0x4b, 0x2e, 0x4a, 0x4d, 0x2c, 0x49, 0x4d, 0x51, 0xaa, 0xe5, 0xe2, 0x02, 0, 0xd0,
        0x78, 0xae, 0x6d, 0x23, 0, 0, 0,
    ];
    let backend = async {
        let (mut stream, wire) = accept(&listener).await;
        assert_eq!(wire.header("accept-encoding"), "identity");
        let mut response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; private={SECRET}\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", GZIP_SSE.len()).into_bytes();
        response.extend_from_slice(GZIP_SSE);
        stream.write_all(&response).await.unwrap();
    };
    let ((), result) = tokio::join!(
        backend,
        registry.complete(request(&profile), CancellationToken::new())
    );
    let error = result.unwrap_err();
    let detail = error.detail().unwrap().to_string();
    assert_eq!(error.action, Action::InvalidResponse);
    assert!(
        detail.contains("content-type=text/event-stream · content-encoding=gzip"),
        "{detail}"
    );
    assert!(
        detail.contains("0 bytes received · 0 SSE frames"),
        "{detail}"
    );
    assert!(!format!("{error:?} {error} {detail}").contains(SECRET));
}

#[tokio::test]
async fn provider_codex_sse_bounds_an_event_across_chunks() {
    let (listener, base) = fixture().await;
    let store = Arc::new(Vault::default());
    let profile = profile();
    vault::set(
        store.as_ref(),
        profile.id,
        &tokens(ACCOUNT, "bounded", false),
    )
    .unwrap();
    let registry = registry(vec![profile.clone()], store, base, [0, 0]);
    let backend = async {
        let (mut stream, _) = accept(&listener).await;
        start_stream(&mut stream).await;
        chunk(&mut stream, b"data: ").await;
        let bytes = vec![b'a'; MAX_RESPONSE_BYTES / 2];
        chunk(&mut stream, &bytes).await;
        // No event delimiter: the decoder must fail before JSON parsing or EOF.
        chunk(&mut stream, &bytes).await;
    };
    let ((), response) = tokio::join!(
        backend,
        registry.complete(request(&profile), CancellationToken::new())
    );
    assert_eq!(response.unwrap_err().action, Action::ResponseTooLarge);
}
