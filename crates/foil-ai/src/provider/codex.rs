use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use reqwest::{
    Client, RequestBuilder, Response,
    header::{ACCEPT, ACCEPT_ENCODING, AUTHORIZATION, CONTENT_ENCODING, HeaderValue, USER_AGENT},
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::{
    sync::{Mutex as AsyncMutex, watch},
    time::{Instant, timeout_at},
};
use url::Url;
use zeroize::Zeroizing;

use crate::{
    CancellationToken,
    credentials::{CredentialError, CredentialReader},
};

use super::{
    Action, BrowserAuthorization, CodexAccount, CodexLoginMethod, ConnectionId, MAX_RESPONSE_BYTES,
    ModelInfo, ModelReply, ModelRequest, ProviderError, ProviderId, Support, TimeoutLimit,
    cancellable, http,
    progress::{StreamMonitor, WireStage},
};

mod oauth;
mod responses;
#[cfg(test)]
mod tests;
mod vault;

use oauth::Flow;
pub(super) use oauth::Tokens;

const P: ProviderId = ProviderId::Codex;
// Match OMP's pinned fallback in packages/catalog/src/wire/codex.ts.
// Recheck the upstream pin at release time: the same version must be used in
// both discovery and inference because the service gates model IDs on it.
const CLIENT_VERSION: &str = "0.172.0";

pub(super) struct Codex {
    client: Client,
    streaming: Client,
    stream_limits: StreamLimits,
    auth: Url,
    backend: Url,
    ports: [u16; 2],
    sessions: Mutex<HashMap<ConnectionId, Arc<AsyncMutex<Session>>>>,
}

#[derive(Clone, Copy)]
struct StreamLimits {
    first_event: Duration,
    idle: Duration,
}

impl Default for StreamLimits {
    fn default() -> Self {
        Self {
            first_event: Duration::from_secs(90),
            idle: Duration::from_secs(60),
        }
    }
}

type TokenResult = Result<Arc<Tokens>, ProviderError>;
type TokenFlight = watch::Receiver<Option<TokenResult>>;

#[derive(Default)]
struct Session {
    tokens: Weak<Tokens>,
    denial: Option<ProviderError>,
    flight: Option<TokenFlight>,
    removed: bool,
}

impl Codex {
    pub fn new() -> Result<Self, ProviderError> {
        fn endpoint(value: &str) -> Result<Url, ProviderError> {
            Url::parse(value).map_err(|_| error(Action::RuntimeUnavailable))
        }
        Self::at(
            endpoint("https://auth.openai.com/")?,
            endpoint("https://chatgpt.com/backend-api/codex/")?,
            [1455, 1457],
            false,
        )
    }

    fn at(auth: Url, backend: Url, ports: [u16; 2], no_proxy: bool) -> Result<Self, ProviderError> {
        let builder = || {
            let client = Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(10));
            if no_proxy { client.no_proxy() } else { client }
        };
        let unavailable = |_| error(Action::RuntimeUnavailable);
        Ok(Self {
            client: builder()
                .timeout(Duration::from_secs(90))
                .build()
                .map_err(unavailable)?,
            // Preserve the actual Content-Encoding for diagnostics even if Cargo
            // later unifies a decompression feature from another dependency.
            streaming: builder()
                .no_gzip()
                .no_brotli()
                .no_zstd()
                .no_deflate()
                .build()
                .map_err(unavailable)?,
            stream_limits: StreamLimits::default(),
            auth,
            backend,
            ports,
            sessions: Mutex::default(),
        })
    }

    pub async fn login(
        &self,
        method: CodexLoginMethod,
        cancel: &CancellationToken,
    ) -> Result<(Flow, BrowserAuthorization), ProviderError> {
        cancellable(
            P,
            cancel,
            Flow::start(
                &self.client,
                &self.auth,
                method == CodexLoginMethod::DeviceCode,
                self.ports,
            ),
        )
        .await
    }

    pub async fn finish_login<R, F, Work>(
        &self,
        flow: Flow,
        cancel: &CancellationToken,
        commit: F,
    ) -> Result<R, ProviderError>
    where
        F: FnOnce(Tokens) -> Work,
        Work: Future<Output = Result<R, ProviderError>>,
    {
        flow.finish(&self.client, &self.auth, cancel, commit).await
    }

    pub async fn store(
        store: CredentialReader,
        id: ConnectionId,
        tokens: Tokens,
    ) -> Result<(), ProviderError> {
        on_vault(Action::CredentialStore, move || {
            vault::set(store.store(), id, &tokens)
        })
        .await
    }

    pub async fn delete(
        &self,
        store: CredentialReader,
        id: ConnectionId,
    ) -> Result<(), ProviderError> {
        let session = self.session(id)?;
        let flight = {
            let mut state = session.lock().await;
            state.removed = true;
            state.tokens = Weak::new();
            state.flight.clone()
        };
        if let Some(mut flight) = flight {
            // A rotating refresh may still be publishing tokens after its turn
            // was cancelled. Whether it succeeds or fails, deletion owns the vault next.
            drop(flight.wait_for(Option::is_some).await);
        }
        on_vault(Action::DeleteCredential, move || store.store().delete(id)).await?;
        self.sessions
            .lock()
            .map_err(|_| error(Action::RuntimeUnavailable))?
            .remove(&id);
        Ok(())
    }

    pub async fn account(
        &self,
        store: CredentialReader,
        id: ConnectionId,
    ) -> Result<CodexAccount, ProviderError> {
        self.tokens(store, id, None, None)
            .await?
            .account
            .clone()
            .ok_or_else(invalid)
    }

    pub async fn models(
        &self,
        store: CredentialReader,
        id: ConnectionId,
    ) -> Result<Vec<ModelInfo>, ProviderError> {
        let mut url = self.backend.join("models").map_err(|_| invalid())?;
        url.query_pairs_mut()
            .append_pair("client_version", CLIENT_VERSION);
        let request = self.client.get(url).header(ACCEPT, "application/json");
        let (response, _) = self.authorized(store, id, request, None).await?;
        let status = response.status().as_u16();
        let value: Value = read_json(response).await?;
        model_list(&value).map_err(|error| {
            error
                .with_status(status)
                .with_upstream(&value)
                .with_expectation(None, "model catalog has no models array")
        })
    }

    pub async fn complete(
        &self,
        store: CredentialReader,
        id: ConnectionId,
        request: ModelRequest,
        stream: &StreamMonitor,
    ) -> Result<ModelReply, ProviderError> {
        if request.output_schema.is_some() {
            return Err(error(Action::SchemaUnsupported));
        }
        let body = responses::encode(&request);
        let url = self.backend.join("responses").map_err(|_| invalid())?;
        let wire = self
            .streaming
            .post(url)
            // The current full OMP/Codex HTTP route does not require a beta header.
            .header(ACCEPT, "text/event-stream")
            .header(ACCEPT_ENCODING, "identity")
            .header("session-id", &body.session)
            .header("x-client-request-id", &body.session)
            .header("x-codex-routing-hint", format!("model={}", request.model))
            .json(&body.value);
        let (response, started) = self
            .authorized(store, id, wire, Some(stream))
            .await
            .map_err(|error| stream.diagnose(error))?;
        let clock = responses::StreamClock {
            started,
            first_event: started + self.stream_limits.first_event,
            idle: self.stream_limits.idle,
        };
        responses::read(response, request, body.session, stream, clock)
            .await
            .map_err(|error| stream.diagnose(error))
    }

    async fn authorized(
        &self,
        store: CredentialReader,
        id: ConnectionId,
        request: RequestBuilder,
        stream: Option<&StreamMonitor>,
    ) -> Result<(Response, Instant), ProviderError> {
        let original = request.try_clone().ok_or_else(invalid)?;
        let tokens = self.tokens(store.clone(), id, None, stream).await?;
        let (response, started) = self.send_authorized(request, &tokens, stream).await?;
        let (response, started) = if response.status().as_u16() == 401 {
            drop(response);
            if let Some(stream) = stream {
                stream.stage(WireStage::RefreshingCredentials);
            }
            let fresh = self.tokens(store, id, Some(&tokens), stream).await?;
            self.send_authorized(original, &fresh, stream).await?
        } else {
            (response, started)
        };
        if stream.is_some()
            && response
                .headers()
                .get_all(CONTENT_ENCODING)
                .iter()
                .any(|coding| {
                    !coding.to_str().is_ok_and(|value| {
                        value
                            .split(',')
                            .all(|token| token.trim().eq_ignore_ascii_case("identity"))
                    })
                })
        {
            return Err(error(Action::InvalidResponse).with_expectation(
                None,
                "provider returned a content encoding other than identity",
            ));
        }
        if !response.status().is_success() {
            let read = status_error(response, Action::Retry, stream);
            return Err(match stream {
                Some(stream) => timeout_at(started + self.stream_limits.first_event, read)
                    .await
                    .unwrap_or_else(|_| {
                        stream.timeout(P, TimeoutLimit::FirstStreamEvent, started.elapsed())
                    }),
                None => read.await,
            });
        }
        Ok((response, started))
    }

    async fn send_authorized(
        &self,
        request: RequestBuilder,
        tokens: &Tokens,
        stream: Option<&StreamMonitor>,
    ) -> Result<(Response, Instant), ProviderError> {
        let request = headers(request, tokens)?;
        // Keychain reads and refreshes finish before this HTTP attempt starts.
        let started = Instant::now();
        let response = if let Some(stream) = stream {
            stream.stage(WireStage::AwaitingHeaders);
            let response = timeout_at(started + self.stream_limits.first_event, send(request))
                .await
                .map_err(|_| {
                    stream.timeout(P, TimeoutLimit::FirstStreamEvent, started.elapsed())
                })??;
            stream.headers(response.status().as_u16(), response.headers());
            response
        } else {
            send(request).await?
        };
        Ok((response, started))
    }

    fn session(&self, id: ConnectionId) -> Result<Arc<AsyncMutex<Session>>, ProviderError> {
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| error(Action::RuntimeUnavailable))?;
        Ok(sessions.entry(id).or_default().clone())
    }

    async fn tokens(
        &self,
        store: CredentialReader,
        id: ConnectionId,
        rejected: Option<&Tokens>,
        stream: Option<&StreamMonitor>,
    ) -> TokenResult {
        if let Some(stream) = stream {
            stream.stage(WireStage::LoadingCredentials);
        }
        let session = self.session(id)?;
        let mut state = session.lock().await;
        if state.removed {
            return Err(error(Action::Disconnected));
        }
        if let Some(denial) = &state.denial {
            return Err(denial.clone());
        }
        let flight = if let Some(flight) = &state.flight {
            if let Some(stream) = stream {
                stream.stage(WireStage::RefreshingCredentials);
            }
            flight.clone()
        } else {
            let tokens = match state.tokens.upgrade() {
                Some(tokens) => tokens,
                None => {
                    // Credential reads are cancellable waits; only a refresh
                    // that may rotate an issued token owns a background task.
                    let key = store.read(id).await.map_err(credential_error)?;
                    Arc::new(vault::decode(key).map_err(credential_error)?)
                }
            };
            if !tokens.needs_refresh()?
                && !rejected
                    .is_some_and(|rejected| rejected.access.as_str() == tokens.access.as_str())
            {
                state.tokens = Arc::downgrade(&tokens);
                return Ok(tokens);
            }
            if let Some(stream) = stream {
                stream.stage(WireStage::RefreshingCredentials);
            }
            let (ready, flight) = watch::channel(None);
            state.flight = Some(flight.clone());
            let worker = session.clone();
            let client = self.client.clone();
            let auth = self.auth.clone();
            // Own the exchange through vault publication. A waiter dropping its
            // request cannot lose rotated credentials or restart the same refresh.
            tokio::spawn(async move {
                let result = refresh_tokens(store, id, tokens, &client, &auth).await;
                let mut state = worker.lock().await;
                state.tokens = result
                    .as_ref()
                    .ok()
                    .filter(|_| !state.removed)
                    .map_or_else(Weak::new, Arc::downgrade);
                state.denial = result
                    .as_ref()
                    .err()
                    .filter(|error| error.action == Action::Reconnect)
                    .cloned();
                state.flight = None;
                ready.send_replace(Some(result));
            });
            flight
        };
        drop(state);
        wait_tokens(flight).await
    }
}

async fn wait_tokens(mut flight: TokenFlight) -> TokenResult {
    flight
        .wait_for(Option::is_some)
        .await
        .map_err(|_| error(Action::RuntimeUnavailable))?
        .as_ref()
        .ok_or_else(invalid)?
        .clone()
}

async fn refresh_tokens(
    store: CredentialReader,
    id: ConnectionId,
    tokens: Arc<Tokens>,
    client: &Client,
    auth: &Url,
) -> TokenResult {
    let fresh = oauth::refresh(client, auth, &tokens.refresh).await?;
    if tokens.account.as_ref().map(CodexAccount::account_id)
        != fresh.account.as_ref().map(CodexAccount::account_id)
    {
        // Never reroute an existing connection to a different account on refresh.
        return Err(error(Action::Reconnect));
    }
    let fresh = Arc::new(fresh);
    let persist = fresh.clone();
    on_vault(Action::CredentialStore, move || {
        vault::replace(store.store(), id, &persist)
    })
    .await?;
    Ok(fresh)
}

fn credential_error(failure: CredentialError) -> ProviderError {
    error(match failure {
        CredentialError::Missing => Action::Reconnect,
        CredentialError::Unavailable => Action::CredentialStore,
    })
}

async fn on_vault<T: Send + 'static>(
    action: Action,
    operation: impl FnOnce() -> Result<T, CredentialError> + Send + 'static,
) -> Result<T, ProviderError> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|_| error(action))?
        .map_err(|failure| {
            error(match failure {
                CredentialError::Missing if action == Action::CredentialStore => Action::Reconnect,
                _ => action,
            })
        })
}

fn headers(request: RequestBuilder, tokens: &Tokens) -> Result<RequestBuilder, ProviderError> {
    let account = tokens.account.as_ref().ok_or_else(invalid)?;
    let mut bearer = HeaderValue::from_str(&Zeroizing::new(format!(
        "Bearer {}",
        tokens.access.as_str()
    )))
    .map_err(|_| invalid())?;
    bearer.set_sensitive(true);
    let mut account_id = HeaderValue::from_str(account.account_id()).map_err(|_| invalid())?;
    account_id.set_sensitive(true);
    let mut request = request
        .header(AUTHORIZATION, bearer)
        .header("chatgpt-account-id", account_id)
        .header("originator", "foil")
        .header("version", CLIENT_VERSION)
        .header(USER_AGENT, concat!("Foil/", env!("CARGO_PKG_VERSION")));
    if let Some(residency) = &account.residency {
        request = request.header("x-openai-internal-codex-residency", residency);
    }
    Ok(request)
}

pub(super) fn bundled_models() -> Vec<ModelInfo> {
    // Curated text subset of OMP's provider catalog; the account's live list replaces it.
    [
        ("gpt-5.5", "GPT-5.5", true),
        ("gpt-6.1-sol", "GPT-6.1 Sol", false),
        ("gpt-6.1-terra", "GPT-6.1 Terra", false),
        ("gpt-6.2-sol", "GPT-6.2 Sol", false),
        ("gpt-6.2-astra", "GPT-6.2 Astra", false),
        ("gpt-6.3-astra", "GPT-6.3 Astra", false),
    ]
    .into_iter()
    .map(|(id, name, default)| model(id, name, default))
    .collect()
}

pub(super) fn valid_slug(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn model_list(value: &Value) -> Result<Vec<ModelInfo>, ProviderError> {
    // OMP's discovery/codex.ts reads /codex/models (not the web /models roster).
    // The endpoint returns a complete roster, not a cursor-paginated catalog.
    let rows = value
        .get("models")
        .or_else(|| value.get("data"))
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for row in rows {
        let id = row["slug"]
            .as_str()
            .or_else(|| row["id"].as_str())
            .filter(|id| valid_slug(id));
        let Some(id) = id else { continue };
        if row["visibility"].as_str().is_some_and(|visibility| {
            matches!(visibility.to_ascii_lowercase().as_str(), "hide" | "hidden")
        }) || row["input_modalities"]
            .as_array()
            .is_some_and(|input| !input.is_empty() && !input.iter().any(|v| v == "text"))
            || super::model_restriction(P, id).is_some()
            || !seen.insert(id)
        {
            continue;
        }
        let name = row["display_name"]
            .as_str()
            .filter(|name| !name.trim().is_empty() && !name.chars().any(char::is_control))
            .unwrap_or(id);
        let priority = row["priority"].as_i64().unwrap_or(i64::MAX);
        models.push((priority, model(id, name, false)));
    }
    models.sort_unstable_by(|(a, left), (b, right)| a.cmp(b).then_with(|| left.id.cmp(&right.id)));
    if let Some((_, model)) = models.first_mut() {
        model.is_default = true;
    }
    Ok(models.into_iter().map(|(_, model)| model).collect())
}

fn model(id: &str, name: &str, is_default: bool) -> ModelInfo {
    ModelInfo {
        provider: P,
        id: id.to_owned(),
        display_name: name.to_owned(),
        structured_output: Support::Unsupported,
        native_tools: Support::Supported,
        pricing: None,
        max_input_tokens: None,
        max_output_tokens: None,
        local: false,
        is_default,
    }
}

async fn send(request: RequestBuilder) -> Result<Response, ProviderError> {
    let started = Instant::now();
    request
        .send()
        .await
        .map_err(|err| http::transport_error(P, err, started.elapsed()))
}

async fn read_json<T: DeserializeOwned>(response: Response) -> Result<T, ProviderError> {
    http::read_json_response(response, P).await
}

async fn status_error(
    response: Response,
    fallback: Action,
    stream: Option<&StreamMonitor>,
) -> ProviderError {
    let status = response.status().as_u16();
    let body: Option<Value> = http::read_json_observed(response, P, |bytes| {
        if let Some(stream) = stream {
            stream.received(bytes);
        }
    })
    .await
    .ok();
    http_error(status, fallback, body.as_ref())
}

fn http_error(status: u16, fallback: Action, body: Option<&Value>) -> ProviderError {
    let action = match status {
        401 | 403 => Action::Reconnect,
        402 => Action::UsageLimit,
        _ => body.and_then(failure_action).unwrap_or(if status == 429 {
            Action::RateLimited
        } else {
            fallback
        }),
    };
    let error = error(action).with_status(status);
    if let Some(body) = body {
        error.with_upstream(body)
    } else {
        error
    }
}

fn failure_action(value: &Value) -> Option<Action> {
    let nested = value.get("error");
    let detail = value.get("detail");
    let kind = [
        value.get("type"),
        value.get("code"),
        value.get("message"),
        nested,
        detail,
        nested.and_then(|v| v.get("code")),
        nested.and_then(|v| v.get("type")),
        nested.and_then(|v| v.get("message")),
        detail.and_then(|v| v.get("code")),
        detail.and_then(|v| v.get("type")),
        detail.and_then(|v| v.get("message")),
    ];
    let mut rate = false;
    for text in kind.into_iter().flatten().filter_map(Value::as_str) {
        let text = Zeroizing::new(text.to_ascii_lowercase());
        if [
            "usage_limit",
            "usage limit",
            "usagelimiterror",
            "insufficient_quota",
            "out of budget",
            "quota exceeded",
            "billing",
            "available balance",
        ]
        .iter()
        .any(|pattern| text.contains(pattern))
        {
            return Some(Action::UsageLimit);
        }
        rate |= text.contains("rate_limit") || text.contains("rate limit");
    }
    rate.then_some(Action::RateLimited)
}

fn error(action: Action) -> ProviderError {
    ProviderError::new(P, action)
}

fn invalid() -> ProviderError {
    error(Action::InvalidResponse)
}
