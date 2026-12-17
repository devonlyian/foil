use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use reqwest::{
    Client, RequestBuilder, Response,
    header::{ACCEPT, AUTHORIZATION, HeaderValue, USER_AGENT},
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, watch};
use url::Url;
use zeroize::Zeroizing;

use crate::{
    CancellationToken,
    credentials::{CredentialError, CredentialStore},
};

use super::{
    Action, BrowserAuthorization, CodexAccount, CodexLoginMethod, ConnectionId, MAX_RESPONSE_BYTES,
    ModelInfo, ModelReply, ModelRequest, ProviderError, ProviderId, Support, cancellable,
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
    auth: Url,
    backend: Url,
    ports: [u16; 2],
    sessions: Mutex<HashMap<ConnectionId, Arc<AsyncMutex<Session>>>>,
}

type TokenResult = Result<Arc<Tokens>, ProviderError>;
type TokenFlight = watch::Receiver<Option<TokenResult>>;

#[derive(Default)]
struct Session {
    tokens: Option<Arc<Tokens>>,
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
        let builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(90));
        let builder = if no_proxy {
            builder.no_proxy()
        } else {
            builder
        };
        Ok(Self {
            client: builder
                .build()
                .map_err(|_| error(Action::RuntimeUnavailable))?,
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
        store: Arc<dyn CredentialStore>,
        id: ConnectionId,
        tokens: Tokens,
    ) -> Result<(), ProviderError> {
        on_vault(Action::CredentialStore, move || {
            vault::set(store.as_ref(), id, &tokens)
        })
        .await
    }

    pub async fn delete(
        &self,
        store: Arc<dyn CredentialStore>,
        id: ConnectionId,
    ) -> Result<(), ProviderError> {
        let session = self.session(id)?;
        let flight = {
            let mut state = session.lock().await;
            state.removed = true;
            state.tokens = None;
            state.flight.clone()
        };
        if let Some(mut flight) = flight {
            // A rotating refresh may still be publishing tokens after its turn
            // was cancelled. Whether it succeeds or fails, deletion owns the vault next.
            drop(flight.wait_for(Option::is_some).await);
        }
        on_vault(Action::DeleteCredential, move || {
            vault::delete(store.as_ref(), id)
        })
        .await?;
        self.sessions
            .lock()
            .map_err(|_| error(Action::RuntimeUnavailable))?
            .remove(&id);
        Ok(())
    }

    pub async fn account(
        &self,
        store: Arc<dyn CredentialStore>,
        id: ConnectionId,
    ) -> Result<CodexAccount, ProviderError> {
        self.tokens(store, id, None)
            .await?
            .account
            .clone()
            .ok_or_else(invalid)
    }

    pub async fn models(
        &self,
        store: Arc<dyn CredentialStore>,
        id: ConnectionId,
    ) -> Result<Vec<ModelInfo>, ProviderError> {
        let mut url = self.backend.join("models").map_err(|_| invalid())?;
        url.query_pairs_mut()
            .append_pair("client_version", CLIENT_VERSION);
        let request = self.client.get(url).header(ACCEPT, "application/json");
        let response = self.authorized(store, id, request).await?;
        let value: Value = read_json(response).await?;
        model_list(&value)
    }

    pub async fn complete(
        &self,
        store: Arc<dyn CredentialStore>,
        id: ConnectionId,
        request: ModelRequest,
    ) -> Result<ModelReply, ProviderError> {
        if request.output_schema.is_some() {
            return Err(error(Action::SchemaUnsupported));
        }
        let body = responses::encode(&request);
        let url = self.backend.join("responses").map_err(|_| invalid())?;
        let wire = self
            .client
            .post(url)
            .header(ACCEPT, "text/event-stream")
            .header("OpenAI-Beta", "responses=experimental")
            .header("session-id", &body.session)
            .header("x-client-request-id", &body.session)
            .header("x-codex-routing-hint", format!("model={}", request.model))
            .json(&body.value);
        let response = self.authorized(store, id, wire).await?;
        responses::read(response, request, body.session).await
    }

    async fn authorized(
        &self,
        store: Arc<dyn CredentialStore>,
        id: ConnectionId,
        request: RequestBuilder,
    ) -> Result<Response, ProviderError> {
        let original = request.try_clone().ok_or_else(invalid)?;
        let tokens = self.tokens(store.clone(), id, None).await?;
        let response = send(headers(request, &tokens)?).await?;
        let response = if response.status().as_u16() == 401 {
            drop(response);
            let fresh = self.tokens(store, id, Some(&tokens)).await?;
            send(headers(original, &fresh)?).await?
        } else {
            response
        };
        if !response.status().is_success() {
            return Err(status_error(response, Action::Retry).await);
        }
        Ok(response)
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
        store: Arc<dyn CredentialStore>,
        id: ConnectionId,
        rejected: Option<&Arc<Tokens>>,
    ) -> TokenResult {
        let session = self.session(id)?;
        let mut state = session.lock().await;
        if state.removed {
            return Err(error(Action::Disconnected));
        }
        if let Some(denial) = state.denial {
            return Err(denial);
        }
        let flight = if let Some(flight) = &state.flight {
            flight.clone()
        } else {
            if let Some(tokens) = &state.tokens
                && !tokens.needs_refresh()?
                && !rejected.is_some_and(|rejected| Arc::ptr_eq(rejected, tokens))
            {
                return Ok(tokens.clone());
            }
            let (ready, flight) = watch::channel(None);
            state.flight = Some(flight.clone());
            let cached = state.tokens.clone();
            let worker = session.clone();
            let client = self.client.clone();
            let auth = self.auth.clone();
            // Own the exchange through vault publication. A waiter dropping its
            // request cannot lose rotated credentials or restart the same refresh.
            tokio::spawn(async move {
                let result = load_or_refresh(store, id, cached, &client, &auth).await;
                let mut state = worker.lock().await;
                state.tokens = result.as_ref().ok().filter(|_| !state.removed).cloned();
                state.denial = result
                    .as_ref()
                    .err()
                    .copied()
                    .filter(|error| error.action == Action::Reconnect);
                state.flight = None;
                ready.send_replace(Some(result));
            });
            flight
        };
        drop(state);
        let tokens = wait_tokens(flight).await?;
        // If a proactive reader joined an older flight just as this turn got a
        // 401, that flight may have only loaded the now-rejected token.
        if rejected.is_some_and(|rejected| Arc::ptr_eq(rejected, &tokens)) {
            return Err(error(Action::Reconnect));
        }
        Ok(tokens)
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

async fn load_or_refresh(
    store: Arc<dyn CredentialStore>,
    id: ConnectionId,
    cached: Option<Arc<Tokens>>,
    client: &Client,
    auth: &Url,
) -> TokenResult {
    let tokens = match cached {
        Some(tokens) => tokens,
        None => {
            let vault = store.clone();
            let tokens = on_vault(Action::CredentialStore, move || {
                vault::get(vault.as_ref(), id)
            })
            .await?;
            if !tokens.needs_refresh()? {
                return Ok(Arc::new(tokens));
            }
            Arc::new(tokens)
        }
    };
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
        vault::set(store.as_ref(), id, &persist)
    })
    .await?;
    Ok(fresh)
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
    request.send().await.map_err(transport)
}

fn transport(err: reqwest::Error) -> ProviderError {
    error(if err.is_timeout() {
        Action::TimedOut
    } else {
        Action::Retry
    })
}

async fn read_json<T: DeserializeOwned>(mut response: Response) -> Result<T, ProviderError> {
    if response
        .content_length()
        .is_some_and(|len| len > MAX_RESPONSE_BYTES as u64)
    {
        return Err(error(Action::ResponseTooLarge));
    }
    let mut bytes = Zeroizing::new(Vec::new());
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        if chunk.len() > MAX_RESPONSE_BYTES - bytes.len() {
            return Err(error(Action::ResponseTooLarge));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

async fn status_error(response: Response, fallback: Action) -> ProviderError {
    let status = response.status().as_u16();
    let body: Option<Value> = read_json(response).await.ok();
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
    ProviderError {
        status: Some(status),
        ..error(action)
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
