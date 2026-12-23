//! Model connections owned by Foil. No project data is accepted by authentication or discovery.

mod codex;
mod http;
mod pkce;
pub(crate) mod progress;
mod types;

pub use progress::{StreamPhase, StreamProgress, StreamUpdates};
pub use types::*;

use progress::{StreamMonitor, WireStage};

use std::{
    collections::{HashMap, HashSet},
    fmt,
    future::Future,
    sync::{Arc, Mutex, MutexGuard},
};

use serde_json::{Value, json};
use tokio::sync::oneshot;
use url::Url;
use zeroize::Zeroizing;

use crate::{
    CancellationToken,
    credentials::{
        ApiKey, CredentialError, CredentialReader, CredentialStore, KeychainWait, OsCredentials,
    },
    runtime::{Runtime, receive},
};

use self::types::{MAX_OUTPUT_TOKENS, MAX_RESPONSE_BYTES};

/// Atomically publish the whole non-secret profile list. Called off the UI thread.
/// A failed publication must leave the previous settings intact.
pub type PublishProfiles =
    Box<dyn FnOnce(&[ConnectionProfile]) -> Result<(), SettingsPublishError> + Send>;

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("could not publish connection settings")]
pub struct SettingsPublishError;

/// Authorization details for handoff to the user's browser, never for logging.
pub struct BrowserAuthorization {
    url: Zeroizing<String>,
    device_code: Option<Zeroizing<String>>,
}

impl BrowserAuthorization {
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Present only for device-code login. Show to the user, but don't persist it.
    pub fn device_code(&self) -> Option<&str> {
        self.device_code.as_ref().map(|code| code.as_str())
    }

    fn from_url(url: Url) -> Self {
        Self {
            url: Zeroizing::new(url.into()),
            device_code: None,
        }
    }

    fn device(url: Url, device_code: Zeroizing<String>) -> Self {
        Self {
            url: Zeroizing::new(url.into()),
            device_code: Some(device_code),
        }
    }
}

impl fmt::Debug for BrowserAuthorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BrowserAuthorization([redacted])")
    }
}

pub struct LoginAttempt {
    provider: ProviderId,
    connection: ConnectionId,
    browser: BrowserAuthorization,
    result: oneshot::Receiver<Result<(), ProviderError>>,
    cancellation: CancellationToken,
}

impl LoginAttempt {
    /// The profile ID, including the fresh ID chosen when replacing a connection.
    pub fn connection_id(&self) -> ConnectionId {
        self.connection
    }

    pub fn browser(&self) -> &BrowserAuthorization {
        &self.browser
    }
    pub fn cancel(&self) {
        self.cancellation.cancel();
    }

    /// Cancel from another task while still awaiting the authoritative result with `wait`.
    /// Once settings publication begins, cancellation does not abort or roll it back.
    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    /// Resolves after login is verified, any settings are published, and the worker is cleaned up.
    pub async fn wait(mut self) -> Result<(), ProviderError> {
        (&mut self.result)
            .await
            .map_err(|_| ProviderError::new(self.provider, Action::RuntimeUnavailable))?
    }
}

impl Drop for LoginAttempt {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

/// In-memory approval scope for a specific live connection configuration.
#[derive(Clone)]
pub struct ConnectionGeneration(Arc<CancellationToken>);

impl ConnectionGeneration {
    pub fn is_current(&self) -> bool {
        !self.0.is_cancelled()
    }

    pub(crate) fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Clone)]
pub struct ProviderRegistry(Arc<Owner>);

struct Owner {
    runtime: Runtime,
    core: Arc<Core>,
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.core.lifetime.cancel();
    }
}

struct Core {
    http: http::Http,
    codex: codex::Codex,
    credentials: CredentialReader,
    state: Mutex<State>,
    mutations: tokio::sync::Mutex<()>,
    lifetime: CancellationToken,
}

#[derive(Default)]
struct State {
    connections: Vec<Connection>,
    cleanup: HashMap<ConnectionId, ProviderId>,
}

struct Connection {
    lease: Lease,
    models: Vec<ModelInfo>,
}

enum NewCredential {
    ApiKey(ApiKey),
    Codex(codex::Tokens),
}

#[derive(Clone)]
struct Lease {
    profile: ConnectionProfile,
    generation: ConnectionGeneration,
}

impl ProviderRegistry {
    pub fn new(profiles: Vec<ConnectionProfile>) -> Result<Self, ProviderError> {
        Self::with_credentials(profiles, Arc::new(OsCredentials::default()))
    }

    pub fn with_credentials(
        profiles: Vec<ConnectionProfile>,
        credentials: Arc<dyn CredentialStore>,
    ) -> Result<Self, ProviderError> {
        Self::build(
            profiles,
            http::Http::new()?,
            codex::Codex::new()?,
            credentials,
        )
    }

    fn build(
        profiles: Vec<ConnectionProfile>,
        http: http::Http,
        codex: codex::Codex,
        credentials: Arc<dyn CredentialStore>,
    ) -> Result<Self, ProviderError> {
        let core = Core {
            http,
            codex,
            credentials: CredentialReader::new(credentials),
            state: Mutex::default(),
            mutations: tokio::sync::Mutex::new(()),
            lifetime: CancellationToken::new(),
        };
        {
            let mut state = core.state()?;
            for mut profile in profiles {
                validate(&mut profile)?;
                require_fresh(&state, &profile)?;
                state.connections.push(core.connection(profile));
            }
        }
        let runtime =
            Runtime::new().map_err(|_| ProviderError::general(Action::RuntimeUnavailable))?;
        Ok(Self(Arc::new(Owner {
            runtime,
            core: Arc::new(core),
        })))
    }

    /// The vault these connections use, for other secrets Foil owns. Its calls block.
    pub fn credential_store(&self) -> Arc<dyn CredentialStore> {
        self.0.core.credentials.shared_store()
    }

    /// Observe OS credential-store prompts without requesting credentials.
    pub fn keychain_wait(&self) -> Option<KeychainWait> {
        self.0.core.credentials.store().keychain_wait()
    }

    pub fn connections(&self) -> Result<Vec<ConnectionProfile>, ProviderError> {
        Ok(self.0.core.state()?.profiles())
    }

    pub fn connection_generation(
        &self,
        id: ConnectionId,
    ) -> Result<ConnectionGeneration, ProviderError> {
        Ok(self.0.core.lease(id)?.generation)
    }

    pub fn pending_credential_deletions(
        &self,
    ) -> Result<Vec<(ConnectionId, ProviderId)>, ProviderError> {
        Ok(self
            .0
            .core
            .state()?
            .cleanup
            .iter()
            .map(|(&id, &provider)| (id, provider))
            .collect())
    }

    /// Add a keyless local connection. Use the key or OAuth APIs for authenticated profiles.
    pub async fn add_connection(
        &self,
        mut profile: ConnectionProfile,
        publish: PublishProfiles,
    ) -> Result<(), ProviderError> {
        validate(&mut profile)?;
        let p = profile.provider;
        if profile.auth_method != AuthMethod::Local {
            return Err(ProviderError::new(p, Action::InvalidProfile));
        }
        self.mutate(p, move |core| async move {
            let _lock = core.mutations.lock().await;
            let mut profiles = {
                let state = core.state()?;
                require_fresh(&state, &profile)?;
                state.profiles()
            };
            profiles.push(profile.clone());
            publish_on_worker(p, publish, profiles).await?;
            core.state()?.connections.push(core.connection(profile));
            Ok(())
        })
        .await
    }

    /// Only label, selected model and pricing can change in-place. No key is ever
    /// used with a changed endpoint. Create a fresh profile to change endpoint or auth.
    pub async fn update_connection(
        &self,
        mut profile: ConnectionProfile,
        publish: PublishProfiles,
    ) -> Result<(), ProviderError> {
        validate(&mut profile)?;
        self.mutate(profile.provider, move |core| async move {
            let _lock = core.mutations.lock().await;
            let p = profile.provider;
            let (index, mut profiles) = {
                let state = core.state()?;
                let index = state.index(profile.id)?;
                let lease = &state.connections[index].lease;
                if !lease.generation.is_current() {
                    return Err(ProviderError::new(p, Action::Disconnected));
                }
                same_endpoint(&lease.profile, &profile)?;
                (index, state.profiles())
            };
            profiles[index] = profile.clone();
            publish_on_worker(p, publish, profiles).await?;
            let mut state = core.state()?;
            let old = &mut state.connections[index];
            if old.lease.generation.is_current()
                && (old.lease.profile.model != profile.model
                    || old.lease.profile.pricing != profile.pricing)
            {
                core.renew(old, &profile);
            }
            old.lease.profile = profile;
            Ok(())
        })
        .await
    }

    /// Publish a new API-key connection after validating the candidate key.
    pub async fn store_api_key(
        &self,
        mut profile: ConnectionProfile,
        key: ApiKey,
        verify: KeyVerification,
        cancel: CancellationToken,
        publish: PublishProfiles,
    ) -> Result<ConnectionId, ProviderError> {
        validate(&mut profile)?;
        self.install_api_key(profile, None, key, verify, cancel, publish)
            .await
    }

    /// Validate/store under a fresh ID, publish the replacement, then retire the old key.
    /// If deletion fails, the new ID is still active and the old ID is listed for cleanup only.
    pub async fn replace_api_key(
        &self,
        id: ConnectionId,
        key: ApiKey,
        verify: KeyVerification,
        cancel: CancellationToken,
        publish: PublishProfiles,
    ) -> Result<ConnectionId, ProviderError> {
        let mut profile = self.0.core.lease(id)?.profile;
        profile.id = ConnectionId::new();
        self.install_api_key(profile, Some(id), key, verify, cancel, publish)
            .await
    }

    async fn install_api_key(
        &self,
        profile: ConnectionProfile,
        previous: Option<ConnectionId>,
        key: ApiKey,
        verify: KeyVerification,
        cancel: CancellationToken,
        publish: PublishProfiles,
    ) -> Result<ConnectionId, ProviderError> {
        let p = profile.provider;
        if profile.auth_method != AuthMethod::ApiKey {
            return Err(ProviderError::new(p, Action::InvalidProfile));
        }
        let token = match previous {
            Some(id) => self.0.core.lease(id)?.generation.0.child_token(),
            None => self.0.core.lifetime.child_token(),
        };
        check(p, &cancel)?;
        let guard = token.clone().drop_guard();
        let core = self.0.core.clone();
        let worker_token = token.clone();
        let mut result = self.0.runtime.dispatch(p, async move {
            core.validate_install(&profile, previous)?;
            validate_key(p, &key)?;
            cancellable(p, &worker_token, core.verify_key(&profile, &key, verify)).await?;
            core.commit_credential(
                profile,
                previous,
                NewCredential::ApiKey(key),
                publish,
                &worker_token,
            )
            .await
        })?;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                token.cancel();
                receive(p, result).await
            }
            result = &mut result => {
                guard.disarm();
                result.map_err(|_| ProviderError::new(p, Action::RuntimeUnavailable))?
            }
        }
    }

    /// Deny new requests and cancel active ones synchronously, before scheduling
    /// an explicit disconnect. Even if settings publication fails, access stays revoked.
    pub fn revoke_connection_access(&self, id: ConnectionId) -> Result<(), ProviderError> {
        let state = self.0.core.state()?;
        state.connections[state.index(id)?]
            .lease
            .generation
            .0
            .cancel();
        Ok(())
    }

    /// Remove local access, without signing out other apps or revoking the credential remotely.
    /// Active model requests are cancelled before publishing settings/deleting a credential.
    pub async fn remove_connection(
        &self,
        id: ConnectionId,
        publish: PublishProfiles,
    ) -> Result<(), ProviderError> {
        let p = {
            let state = self.0.core.state()?;
            state.connections[state.index(id)?].lease.profile.provider
        };
        self.mutate(p, move |core| async move {
            let _lock = core.mutations.lock().await;
            let (index, profiles, needs_key) = {
                let state = core.state()?;
                let index = state.index(id)?;
                let mut profiles = state.profiles();
                let profile = profiles.remove(index);
                state.connections[index].lease.generation.0.cancel();
                (index, profiles, profile.auth_method != AuthMethod::Local)
            };
            // If publication fails, the row remains available to retry removal but
            // its cancelled generation cannot run requests.
            publish_on_worker(p, publish, profiles).await?;
            {
                let mut state = core.state()?;
                state.connections.remove(index);
                if needs_key {
                    state.cleanup.insert(id, p);
                }
            }
            if needs_key {
                core.delete(p, id).await?;
            }
            Ok(())
        })
        .await
    }

    pub async fn retry_credential_deletion(&self, id: ConnectionId) -> Result<(), ProviderError> {
        let p = *self
            .0
            .core
            .state()?
            .cleanup
            .get(&id)
            .ok_or_else(|| ProviderError::general(Action::Disconnected))?;
        self.mutate(p, move |core| async move {
            let _lock = core.mutations.lock().await;
            if !core.state()?.cleanup.contains_key(&id) {
                return Err(ProviderError::new(p, Action::Disconnected));
            }
            core.delete(p, id).await
        })
        .await
    }

    /// Status and catalog requests do not send any music or conversation.
    pub async fn check_status(
        &self,
        id: ConnectionId,
        cancel: CancellationToken,
    ) -> Result<ConnectionStatus, ProviderError> {
        self.operate(id, cancel, |core, profile, token| async move {
            let p = profile.provider;
            if p == ProviderId::Codex {
                return match core.page(&profile, None, None, &token).await {
                    Ok((models, _)) => {
                        core.cache(&profile, &token, &models, true)?;
                        Ok(ConnectionStatus::Ready)
                    }
                    Err(error) if error.action == Action::Reconnect => {
                        Ok(ConnectionStatus::MissingCredential)
                    }
                    Err(error) => Err(error),
                };
            }
            cancellable(p, &token, async {
                let key = match core.key(&profile).await {
                    Err(e) if e.action == Action::Reconnect => {
                        return Ok(ConnectionStatus::MissingCredential);
                    }
                    result => result?,
                };
                if p == ProviderId::OpenRouter {
                    let key = key
                        .as_ref()
                        .ok_or_else(|| ProviderError::new(p, Action::Reconnect))?;
                    core.http.verify_router_key(&profile, key).await?;
                } else if let Err(e) = core.http.models(&profile, key.as_ref(), None).await {
                    if e.action == Action::CatalogUnavailable {
                        return Ok(if key.is_some() {
                            ConnectionStatus::KeyStoredUnverified
                        } else {
                            ConnectionStatus::CatalogUnavailable
                        });
                    }
                    return Err(e);
                }
                Ok(ConnectionStatus::Ready)
            })
            .await
        })
        .await
    }

    /// Read the selected profile's routing/display claims without sending project data.
    pub async fn codex_account(
        &self,
        id: ConnectionId,
        cancel: CancellationToken,
    ) -> Result<CodexAccount, ProviderError> {
        self.operate(id, cancel, |core, profile, token| async move {
            let p = profile.provider;
            if p != ProviderId::Codex {
                return Err(ProviderError::new(p, Action::InvalidProfile));
            }
            cancellable(
                p,
                &token,
                core.codex.account(core.credentials.clone(), profile.id),
            )
            .await
        })
        .await
    }

    /// Sign in to a new Codex connection, or replace `previous` under a fresh ID.
    /// Cancelled/failed login leaves the previous profile and tokens intact.
    pub async fn start_codex_connection(
        &self,
        mut profile: ConnectionProfile,
        previous: Option<ConnectionId>,
        method: CodexLoginMethod,
        risk: CodexRiskAcknowledgement,
        publish: PublishProfiles,
    ) -> Result<LoginAttempt, ProviderError> {
        validate(&mut profile)?;
        let p = profile.provider;
        if p != ProviderId::Codex {
            return Err(ProviderError::new(p, Action::InvalidProfile));
        }
        if risk != CodexRiskAcknowledgement::Acknowledged {
            return Err(ProviderError::new(
                p,
                Action::CodexRiskAcknowledgementRequired,
            ));
        }
        if previous == Some(profile.id) {
            profile.id = ConnectionId::new();
        }
        let token = match previous {
            Some(id) => self.0.core.lease(id)?.generation.0.child_token(),
            None => self.0.core.lifetime.child_token(),
        };
        self.start_login(p, profile.id, token, move |core, token, ready| async move {
            core.validate_install(&profile, previous)?;
            let (flow, browser) = core.codex.login(method, &token).await?;
            ready
                .send(browser)
                .map_err(|_| ProviderError::new(p, Action::Cancelled))?;
            core.codex
                .finish_login(flow, &token, |tokens| async {
                    core.commit_credential(
                        profile,
                        previous,
                        NewCredential::Codex(tokens),
                        publish,
                        &token,
                    )
                    .await?;
                    Ok(())
                })
                .await
        })
        .await
    }

    /// An OpenRouter authorization creates a new profile. Pass the old ID to
    /// replace an existing PKCE connection without discarding it on failure.
    pub async fn start_openrouter_login(
        &self,
        mut profile: ConnectionProfile,
        previous: Option<ConnectionId>,
        publish: PublishProfiles,
    ) -> Result<LoginAttempt, ProviderError> {
        validate(&mut profile)?;
        let p = profile.provider;
        if p != ProviderId::OpenRouter || profile.auth_method != AuthMethod::OpenRouterPkce {
            return Err(ProviderError::new(p, Action::InvalidProfile));
        }
        if previous == Some(profile.id) {
            profile.id = ConnectionId::new();
        }
        let token = match previous {
            Some(id) => self.0.core.lease(id)?.generation.0.child_token(),
            None => self.0.core.lifetime.child_token(),
        };
        self.start_login(p, profile.id, token, move |core, token, ready| async move {
            core.validate_install(&profile, previous)?;
            let (flow, browser) = cancellable(p, &token, pkce::Flow::start()).await?;
            ready
                .send(browser)
                .map_err(|_| ProviderError::new(p, Action::Cancelled))?;
            let callback = flow.accept(&token).await?;
            let result = async {
                let key = cancellable(p, &token, callback.exchange(&core.http)).await?;
                validate_key(p, &key)?;
                core.commit_credential(
                    profile,
                    previous,
                    NewCredential::ApiKey(key),
                    publish,
                    &token,
                )
                .await?;
                Ok(())
            }
            .await;
            callback.respond(result.is_ok()).await;
            result
        })
        .await
    }

    async fn start_login<F, Fut>(
        &self,
        p: ProviderId,
        connection: ConnectionId,
        token: CancellationToken,
        start: F,
    ) -> Result<LoginAttempt, ProviderError>
    where
        F: FnOnce(Arc<Core>, CancellationToken, oneshot::Sender<BrowserAuthorization>) -> Fut
            + Send
            + 'static,
        Fut: Future<Output = Result<(), ProviderError>> + Send + 'static,
    {
        let guard = token.clone().drop_guard();
        let (ready_tx, ready_rx) = oneshot::channel();
        let core = self.0.core.clone();
        let result = self
            .0
            .runtime
            .dispatch(p, start(core, token.clone(), ready_tx))?;
        let browser = match ready_rx.await {
            Ok(browser) => browser,
            Err(_) => {
                receive(p, result).await?;
                return Err(ProviderError::new(p, Action::InvalidResponse));
            }
        };
        guard.disarm();
        Ok(LoginAttempt {
            provider: p,
            connection,
            browser,
            result,
            cancellation: token,
        })
    }

    /// Probe only the built-in numeric-loopback defaults, without creating a profile.
    pub async fn discover_local(&self) -> Result<Vec<LocalDiscovery>, ProviderError> {
        self.discover_local_with_cancel(CancellationToken::new())
            .await
    }

    pub async fn discover_local_with_cancel(
        &self,
        cancel: CancellationToken,
    ) -> Result<Vec<LocalDiscovery>, ProviderError> {
        let provider = ProviderId::Ollama;
        self.run(
            provider,
            self.0.core.lifetime.child_token(),
            cancel,
            |core, token| async move {
                cancellable(provider, &token, async {
                    Ok(core.http.discover_local().await)
                })
                .await
            },
        )
        .await
    }

    pub fn cached_models(&self, id: ConnectionId) -> Result<Vec<ModelInfo>, ProviderError> {
        let state = self.0.core.state()?;
        Ok(state.connections[state.index(id)?].models.clone())
    }

    /// Refresh the entire catalog using the same pagination contract as `model_page`.
    pub async fn models(&self, id: ConnectionId) -> Result<Vec<ModelInfo>, ProviderError> {
        self.models_with_cancel(id, CancellationToken::new()).await
    }

    pub async fn models_with_cancel(
        &self,
        id: ConnectionId,
        cancel: CancellationToken,
    ) -> Result<Vec<ModelInfo>, ProviderError> {
        self.operate(id, cancel, |core, profile, token| async move {
            let p = profile.provider;
            let key = cancellable(p, &token, core.key(&profile)).await?;
            let mut models = Vec::new();
            let mut cursors = HashSet::new();
            let mut cursor = None;
            loop {
                let (mut page, next) = core
                    .page(&profile, key.as_ref(), cursor.as_deref(), &token)
                    .await?;
                models.append(&mut page);
                let Some(next) = next else {
                    break;
                };
                if cursors.len() >= 128 || !cursors.insert(next.clone()) {
                    return Err(ProviderError::new(p, Action::InvalidResponse));
                }
                cursor = Some(next);
            }
            let mut seen = HashSet::new();
            models.retain(|m| seen.insert(m.id.clone()));
            core.cache(&profile, &token, &models, true)?;
            Ok(models)
        })
        .await
    }

    pub async fn model_page(
        &self,
        id: ConnectionId,
        cursor: Option<ModelCursor>,
        cancel: CancellationToken,
    ) -> Result<ModelPage, ProviderError> {
        let Lease {
            profile,
            generation,
        } = self.0.core.lease(id)?;
        let p = profile.provider;
        if cursor.as_ref().is_some_and(|c| !c.0.matches(&generation)) {
            return Err(ProviderError::new(p, Action::InvalidRequest));
        }
        self.run(
            p,
            generation.0.child_token(),
            cancel,
            move |core, token| async move {
                let key = cancellable(p, &token, core.key(&profile)).await?;
                let (models, next) = core
                    .page(
                        &profile,
                        key.as_ref(),
                        cursor.as_ref().map(|c| c.1.as_str()),
                        &token,
                    )
                    .await?;
                if next
                    .as_ref()
                    .is_some_and(|next| cursor.as_ref().is_some_and(|c| c.1 == *next))
                {
                    return Err(ProviderError::new(p, Action::InvalidResponse));
                }
                core.cache(&profile, &token, &models, cursor.is_none())?;
                Ok(ModelPage {
                    models,
                    next: next.map(|next| ModelCursor(generation, next)),
                })
            },
        )
        .await
    }

    pub async fn complete(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<ModelReply, ProviderError> {
        let generation = self.connection_generation(request.connection)?;
        self.complete_in_generation(request, &generation, cancel)
            .await
    }

    /// Run only if the approved connection configuration is still current.
    pub async fn complete_in_generation(
        &self,
        request: ModelRequest,
        generation: &ConnectionGeneration,
        cancel: CancellationToken,
    ) -> Result<ModelReply, ProviderError> {
        self.complete_observed(request, generation, cancel, None)
            .await
    }

    pub(crate) async fn complete_observed(
        &self,
        request: ModelRequest,
        generation: &ConnectionGeneration,
        cancel: CancellationToken,
        stream: Option<StreamMonitor>,
    ) -> Result<ModelReply, ProviderError> {
        let lease = self.0.core.lease(request.connection)?;
        let p = lease.profile.provider;
        if !lease.generation.matches(generation) {
            return Err(ProviderError::new(p, Action::Cancelled));
        }
        self.run(
            p,
            lease.generation.0.child_token(),
            cancel,
            move |core, token| async move {
                let now = std::time::Instant::now();
                let stream = stream.unwrap_or_else(StreamMonitor::new);
                if let Some(deadline) = stream.budget().and_then(progress::RequestBudget::deadline)
                    && now >= deadline.end
                {
                    return Err(deadline.timeout(p, now, Some(&stream)));
                }
                let profile = lease.profile;
                if profile.model.as_deref() != Some(request.model.as_str())
                    || !valid_model_id(&request.model)
                    || !selectable(p, &request.model)
                    || !valid_request(p, &request)
                {
                    return Err(ProviderError::new(p, Action::InvalidRequest));
                }
                let structured = if request.output_schema.is_some() || request.has_tools() {
                    core.check_model_capability(&profile, &request)?
                } else {
                    Support::Unknown
                };
                let work = async {
                    if p == ProviderId::Codex {
                        return cancellable(
                            p,
                            &token,
                            core.codex.complete(
                                core.credentials.clone(),
                                profile.id,
                                request,
                                &stream,
                            ),
                        )
                        .await;
                    }
                    cancellable(p, &token, async {
                        if profile.auth_method.stores_key() {
                            stream.stage(WireStage::LoadingCredentials);
                        }
                        let key = core.key(&profile).await?;
                        stream.stage(WireStage::AwaitingHeaders);
                        core.http
                            .complete(&profile, key.as_ref(), request, structured)
                            .await
                    })
                    .await
                };
                let Some(budget) = stream.budget() else {
                    return work.await;
                };
                tokio::select! {
                    biased;
                    deadline = budget.expired() => {
                        token.cancel();
                        Err(deadline.timeout(p, std::time::Instant::now(), Some(&stream)))
                    }
                    result = work => result,
                }
            },
        )
        .await
    }

    /// Optional, potentially billable test of the selected model's JSON schema support.
    /// Only the fixed probe is sent. The caller must ask the user before invoking it.
    pub async fn probe_structured_output(
        &self,
        id: ConnectionId,
        cancel: CancellationToken,
    ) -> Result<Usage, ProviderError> {
        let generation = self.connection_generation(id)?;
        self.probe_structured_output_in_generation(id, &generation, cancel)
            .await
    }

    /// Run a confirmed fixed probe only against the connection terms the user saw.
    pub async fn probe_structured_output_in_generation(
        &self,
        id: ConnectionId,
        generation: &ConnectionGeneration,
        cancel: CancellationToken,
    ) -> Result<Usage, ProviderError> {
        let lease = self.0.core.lease(id)?;
        if !lease.generation.matches(generation) {
            return Err(ProviderError::new(
                lease.profile.provider,
                Action::Cancelled,
            ));
        }
        let request = probe_request(&lease.profile)?;
        let reply = self
            .complete_in_generation(request, generation, cancel)
            .await?;
        probe_result(lease.profile.provider, reply)
    }

    async fn mutate<T, F, Fut>(&self, p: ProviderId, work: F) -> Result<T, ProviderError>
    where
        T: Send + 'static,
        F: FnOnce(Arc<Core>) -> Fut,
        Fut: Future<Output = Result<T, ProviderError>> + Send + 'static,
    {
        receive(p, self.0.runtime.dispatch(p, work(self.0.core.clone()))?).await
    }

    async fn operate<T, F, Fut>(
        &self,
        id: ConnectionId,
        cancel: CancellationToken,
        work: F,
    ) -> Result<T, ProviderError>
    where
        T: Send + 'static,
        F: FnOnce(Arc<Core>, ConnectionProfile, CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, ProviderError>> + Send + 'static,
    {
        let lease = self.0.core.lease(id)?;
        self.run(
            lease.profile.provider,
            lease.generation.0.child_token(),
            cancel,
            |core, token| work(core, lease.profile, token),
        )
        .await
    }

    async fn run<T, F, Fut>(
        &self,
        p: ProviderId,
        token: CancellationToken,
        cancel: CancellationToken,
        work: F,
    ) -> Result<T, ProviderError>
    where
        T: Send + 'static,
        F: FnOnce(Arc<Core>, CancellationToken) -> Fut,
        Fut: Future<Output = Result<T, ProviderError>> + Send + 'static,
    {
        check(p, &token)?;
        check(p, &cancel)?;
        let _drop = token.clone().drop_guard();
        let mut response = self
            .0
            .runtime
            .dispatch(p, work(self.0.core.clone(), token.clone()))?;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                token.cancel();
                // Wait until the transport has released the response or callback.
                receive(p, response).await.and_then(|_| Err(ProviderError::new(p, Action::Cancelled)))
            }
            result = &mut response => {
                check(p, &cancel)?;
                let value = result.map_err(|_| ProviderError::new(p, Action::RuntimeUnavailable))??;
                check(p, &token)?;
                Ok(value)
            }
        }
    }
}

impl Core {
    fn state(&self) -> Result<MutexGuard<'_, State>, ProviderError> {
        self.state
            .lock()
            .map_err(|_| ProviderError::general(Action::RuntimeUnavailable))
    }

    fn lease(&self, id: ConnectionId) -> Result<Lease, ProviderError> {
        let state = self.state()?;
        let lease = &state.connections[state.index(id)?].lease;
        if !lease.generation.is_current() {
            return Err(ProviderError::new(
                lease.profile.provider,
                Action::Disconnected,
            ));
        }
        Ok(lease.clone())
    }

    fn connection(&self, profile: ConnectionProfile) -> Connection {
        let models = if profile.provider == ProviderId::Codex {
            codex::bundled_models()
        } else {
            http::bundled_models(profile.provider)
        };
        Connection {
            lease: Lease {
                profile,
                generation: ConnectionGeneration(Arc::new(self.lifetime.child_token())),
            },
            models,
        }
    }

    fn renew(&self, connection: &mut Connection, profile: &ConnectionProfile) {
        connection.lease.generation.0.cancel();
        connection.lease.generation = ConnectionGeneration(Arc::new(self.lifetime.child_token()));
        if profile.provider == ProviderId::Codex {
            // The account's live roster still applies. Only the user-entered price changes.
            for model in &mut connection.models {
                model.pricing = profile
                    .pricing
                    .filter(|_| profile.model.as_deref() == Some(&model.id));
            }
        } else {
            connection.models = http::bundled_models(profile.provider);
        }
    }

    fn validate_install(
        &self,
        profile: &ConnectionProfile,
        old: Option<ConnectionId>,
    ) -> Result<(), ProviderError> {
        let state = self.state()?;
        require_fresh(&state, profile)?;
        if let Some(id) = old {
            let lease = &state.connections[state.index(id)?].lease;
            if !lease.generation.is_current() {
                return Err(ProviderError::new(profile.provider, Action::Disconnected));
            }
            same_endpoint(&lease.profile, profile)?;
        }
        Ok(())
    }

    async fn key(&self, profile: &ConnectionProfile) -> Result<Option<ApiKey>, ProviderError> {
        if !profile.auth_method.stores_key() {
            return Ok(None);
        }
        let id = profile.id;
        let p = profile.provider;
        self.credentials
            .read(id)
            .await
            .map(Some)
            .map_err(|failure| {
                ProviderError::new(
                    p,
                    match failure {
                        CredentialError::Missing => Action::Reconnect,
                        CredentialError::Unavailable => Action::CredentialStore,
                    },
                )
            })
    }

    async fn verify_key(
        &self,
        profile: &ConnectionProfile,
        key: &ApiKey,
        verification: KeyVerification,
    ) -> Result<(), ProviderError> {
        let p = profile.provider;
        match verification {
            KeyVerification::Catalog if p == ProviderId::OpenRouter => {
                self.http.verify_router_key(profile, key).await
            }
            KeyVerification::Catalog => {
                self.http.models(profile, Some(key), None).await.map(|_| ())
            }
            KeyVerification::FixedJsonProbe => {
                let reply = self
                    .http
                    .complete(
                        profile,
                        Some(key),
                        probe_request(profile)?,
                        Support::Unknown,
                    )
                    .await?;
                probe_result(p, reply).map(|_| ())
            }
        }
    }

    async fn commit_credential(
        &self,
        profile: ConnectionProfile,
        previous: Option<ConnectionId>,
        credential: NewCredential,
        publish: PublishProfiles,
        cancel: &CancellationToken,
    ) -> Result<ConnectionId, ProviderError> {
        let _lock = self.mutations.lock().await;
        let p = profile.provider;
        let id = profile.id;
        check(p, cancel)?;
        self.validate_install(&profile, previous)?;
        let (index, mut profiles) = {
            let state = self.state()?;
            let index = previous.map(|id| state.index(id)).transpose()?;
            (index, state.profiles())
        };
        if let Some(index) = index {
            profiles[index] = profile.clone();
        } else {
            profiles.push(profile.clone());
        }
        let store = self.credentials.clone();
        let stored = match credential {
            NewCredential::ApiKey(key) => {
                let unavailable = |_| ProviderError::new(p, Action::CredentialStore);
                match tokio::task::spawn_blocking(move || store.store().set(id, &key)).await {
                    Ok(result) => result.map_err(unavailable),
                    Err(_) => Err(ProviderError::new(p, Action::CredentialStore)),
                }
            }
            NewCredential::Codex(tokens) => codex::Codex::store(store, id, tokens).await,
        };
        if let Err(error) = stored {
            // Rename may have succeeded even if the containing directory's sync failed.
            self.state()?.cleanup.insert(id, p);
            if let Err(cleanup) = self.delete(p, id).await
                && cleanup.action != Action::DeleteCredential
            {
                return Err(cleanup);
            }
            return Err(error);
        }
        let result = match check(p, cancel) {
            Ok(()) => publish_on_worker(p, publish, profiles).await,
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            self.state()?.cleanup.insert(id, p);
            self.delete(p, id).await?;
            return Err(error);
        }
        // Once settings publish succeeds, the replacement is committed. Never roll it back
        // because a caller stopped waiting or the retired credential could not be deleted.
        let connection = self.connection(profile);
        {
            let mut state = self.state()?;
            if let Some((index, retired)) = index.zip(previous) {
                state.connections[index].lease.generation.0.cancel();
                state.connections[index] = connection;
                state.cleanup.insert(retired, p);
            } else {
                state.connections.push(connection);
            }
        }
        if let Some(retired) = previous {
            match self.delete(p, retired).await {
                Ok(()) => {}
                Err(error) if error.action == Action::DeleteCredential => {
                    // Remains observable via pending_credential_deletions(); no old key can be used.
                }
                Err(error) => return Err(error),
            }
        }
        Ok(id)
    }

    async fn delete(&self, p: ProviderId, id: ConnectionId) -> Result<(), ProviderError> {
        let store = self.credentials.clone();
        if p == ProviderId::Codex {
            self.codex.delete(store, id).await?;
        } else {
            let failed = || ProviderError::new(p, Action::DeleteCredential);
            tokio::task::spawn_blocking(move || store.store().delete(id))
                .await
                .map_err(|_| failed())?
                .map_err(|_| failed())?;
        }
        self.state()?.cleanup.remove(&id);
        Ok(())
    }

    async fn page(
        &self,
        profile: &ConnectionProfile,
        key: Option<&ApiKey>,
        cursor: Option<&str>,
        token: &CancellationToken,
    ) -> Result<(Vec<ModelInfo>, Option<String>), ProviderError> {
        let p = profile.provider;
        let (mut models, next) = if p == ProviderId::Codex {
            (
                cancellable(
                    p,
                    token,
                    self.codex.models(self.credentials.clone(), profile.id),
                )
                .await?,
                None,
            )
        } else {
            cancellable(p, token, self.http.models(profile, key, cursor)).await?
        };
        if let Some(model) = models
            .iter_mut()
            .find(|model| profile.model.as_deref() == Some(model.id.as_str()))
        {
            if let Some(pricing) = profile.pricing {
                model.pricing = Some(pricing);
            }
            if p == ProviderId::Ollama {
                model.native_tools =
                    cancellable(p, token, self.http.ollama_tool_support(profile, &model.id))
                        .await?;
            }
        }
        Ok((models, next))
    }

    fn cache(
        &self,
        profile: &ConnectionProfile,
        cancel: &CancellationToken,
        models: &[ModelInfo],
        reset: bool,
    ) -> Result<(), ProviderError> {
        let mut state = self.state()?;
        check(profile.provider, cancel)?;
        let index = state.index(profile.id)?;
        let cached = &mut state.connections[index].models;
        if reset {
            cached.clear();
            cached.extend_from_slice(models);
        } else {
            for model in models {
                if let Some(old) = cached.iter_mut().find(|old| old.id == model.id) {
                    old.clone_from(model);
                } else {
                    cached.push(model.clone());
                }
            }
        }
        Ok(())
    }

    fn check_model_capability(
        &self,
        profile: &ConnectionProfile,
        request: &ModelRequest,
    ) -> Result<Support, ProviderError> {
        let state = self.state()?;
        let connection = &state.connections[state.index(profile.id)?];
        let model = connection
            .models
            .iter()
            .find(|model| model.id == request.model);
        if request.output_schema.is_some()
            && (profile.provider == ProviderId::Codex
                || model.is_some_and(|m| m.structured_output == Support::Unsupported))
        {
            return Err(ProviderError::new(
                profile.provider,
                Action::SchemaUnsupported,
            ));
        }
        if request.has_tools()
            && model.is_some_and(|model| model.native_tools == Support::Unsupported)
        {
            return Err(ProviderError::new(
                profile.provider,
                Action::ToolsUnsupported,
            ));
        }
        Ok(model.map_or(Support::Unknown, |model| model.structured_output))
    }
}

impl State {
    fn profiles(&self) -> Vec<ConnectionProfile> {
        self.connections
            .iter()
            .map(|c| c.lease.profile.clone())
            .collect()
    }
    fn index(&self, id: ConnectionId) -> Result<usize, ProviderError> {
        self.connections
            .iter()
            .position(|c| c.lease.profile.id == id)
            .ok_or_else(|| ProviderError::general(Action::Disconnected))
    }
}

async fn publish_on_worker(
    p: ProviderId,
    publish: PublishProfiles,
    profiles: Vec<ConnectionProfile>,
) -> Result<(), ProviderError> {
    let error = |_| ProviderError::new(p, Action::SaveSettings);
    tokio::task::spawn_blocking(move || publish(&profiles))
        .await
        .map_err(error)?
        .map_err(|_| ProviderError::new(p, Action::SaveSettings))
}

fn validate(profile: &mut ConnectionProfile) -> Result<(), ProviderError> {
    let p = profile.provider;
    let auth = profile.auth_method;
    let built_in_local = p.default_local_url().is_some();
    let valid = match p {
        ProviderId::Codex => auth == AuthMethod::CodexLogin,
        _ if built_in_local => auth == AuthMethod::Local,
        ProviderId::OpenRouter => matches!(auth, AuthMethod::OpenRouterPkce | AuthMethod::ApiKey),
        ProviderId::OpenAiCompatible => matches!(auth, AuthMethod::ApiKey | AuthMethod::Local),
        _ => auth == AuthMethod::ApiKey,
    };
    if !valid
        || profile.label.trim().is_empty()
        || profile.label.chars().any(char::is_control)
        || profile.model.as_deref().is_some_and(|m| {
            !valid_model_id(m)
                || !selectable(p, m)
                || (p == ProviderId::Codex && !codex::valid_slug(m))
        })
        || profile.pricing.is_some_and(|pricing| !pricing.valid())
        || !built_in_local && (p == ProviderId::OpenAiCompatible) != profile.base_url.is_some()
    {
        return Err(ProviderError::new(p, Action::InvalidProfile));
    }
    if profile.base_url.is_some() {
        profile.base_url = Some(http::configured_base(profile)?.into());
    }
    Ok(())
}

fn same_endpoint(old: &ConnectionProfile, new: &ConnectionProfile) -> Result<(), ProviderError> {
    if old.provider != new.provider
        || old.auth_method != new.auth_method
        || old.base_url != new.base_url
    {
        return Err(ProviderError::new(
            old.provider,
            Action::NewConnectionRequired,
        ));
    }
    Ok(())
}

fn require_fresh(state: &State, profile: &ConnectionProfile) -> Result<(), ProviderError> {
    if state.index(profile.id).is_ok() || state.cleanup.contains_key(&profile.id) {
        return Err(ProviderError::new(
            profile.provider,
            Action::DuplicateConnection,
        ));
    }
    Ok(())
}

fn validate_key(p: ProviderId, key: &ApiKey) -> Result<(), ProviderError> {
    let key = key.expose();
    if key.is_empty() || key.len() > 8192 || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(ProviderError::new(p, Action::Reconnect));
    }
    Ok(())
}

fn valid_model_id(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 1024
        && !model.chars().any(char::is_whitespace)
        && !model.chars().any(char::is_control)
}

fn selectable(p: ProviderId, model: &str) -> bool {
    model_restriction(p, model).is_none()
}

fn model_restriction(p: ProviderId, model: &str) -> Option<ModelRestriction> {
    if p == ProviderId::OpenRouter
        && matches!(
            model.split(':').next(),
            Some("openrouter/auto" | "openrouter/free" | "openrouter/bodybuilder")
        )
    {
        return Some(ModelRestriction::AutomaticRouting);
    }
    if matches!(p, ProviderId::OpenAi | ProviderId::Codex)
        && [
            "dall-e-",
            "gpt-image-",
            "gpt-live-",
            "sora-",
            "text-embedding-",
            "tts-",
            "whisper-",
            "omni-moderation-",
        ]
        .iter()
        .any(|prefix| model.starts_with(prefix))
    {
        return Some(ModelRestriction::NotTextModel);
    }
    None
}

fn valid_request(p: ProviderId, request: &ModelRequest) -> bool {
    fn object_schema(schema: &Value) -> bool {
        schema.is_object() && schema["type"] == "object"
    }
    if request
        .max_output_tokens
        .is_some_and(|limit| !(1..=MAX_OUTPUT_TOKENS).contains(&limit))
        || p == ProviderId::Codex && request.max_output_tokens.is_some()
        || p == ProviderId::Anthropic && request.max_output_tokens.is_none()
        || request
            .output_schema
            .as_ref()
            .is_some_and(|schema| !object_schema(schema) || !request.tools.is_empty())
        || request.tool_choice == ToolChoice::Required && request.tools.is_empty()
        || !matches!(request.messages.first(), Some(ModelMessage::User { .. }))
    {
        return false;
    }
    let mut names = HashSet::new();
    if request.tools.iter().any(|tool| {
        tool.name.is_empty()
            || tool.name.len() > 64
            || !tool
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || !names.insert(tool.name.as_str())
            || !object_schema(&tool.parameters)
    }) {
        return false;
    }
    let mut bytes = request.instructions.len();
    let mut pending = HashSet::new();
    for message in &request.messages {
        match message {
            ModelMessage::User { text } => {
                if !pending.is_empty() || text.trim().is_empty() {
                    return false;
                }
                bytes = bytes.saturating_add(text.len());
            }
            ModelMessage::Assistant {
                text,
                tool_calls,
                replay,
            } => {
                if !pending.is_empty() || (text.trim().is_empty() && tool_calls.is_empty()) {
                    return false;
                }
                if replay.is_some()
                    && !replay
                        .as_ref()
                        .is_some_and(|replay| replay.for_provider(p).is_some())
                {
                    return false;
                }
                bytes = bytes.saturating_add(text.len());
                for call in tool_calls {
                    if call.id.trim().is_empty() || !pending.insert(call.id.as_str()) {
                        return false;
                    }
                    bytes = bytes
                        .saturating_add(call.id.len())
                        .saturating_add(call.name.len())
                        .saturating_add(call.arguments_json.len());
                }
            }
            ModelMessage::ToolResult {
                call_id,
                output_json,
            } => {
                if !pending.remove(call_id.as_str()) {
                    return false;
                }
                bytes = bytes
                    .saturating_add(call_id.len())
                    .saturating_add(output_json.len());
            }
        }
        if bytes > MAX_RESPONSE_BYTES {
            return false;
        }
    }
    pending.is_empty()
}

fn probe_request(profile: &ConnectionProfile) -> Result<ModelRequest, ProviderError> {
    let model = profile
        .model
        .clone()
        .filter(|id| selectable(profile.provider, id))
        .ok_or_else(|| ProviderError::new(profile.provider, Action::InvalidRequest))?;
    Ok(ModelRequest {
        connection: profile.id,
        model,
        instructions: String::new(),
        messages: vec![ModelMessage::User {
            text: "Return only the JSON object {\"ok\":true}.".into(),
        }],
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
        max_output_tokens: profile.provider.can_limit_output_tokens().then_some(128),
        output_schema: Some(
            json!({"type":"object","required":["ok"],"properties":{"ok":{"type":"boolean"}},"additionalProperties":false}),
        ),
    })
}

fn probe_result(p: ProviderId, reply: ModelReply) -> Result<Usage, ProviderError> {
    if serde_json::from_str::<Value>(&reply.text).is_ok_and(|v| v == json!({"ok":true})) {
        Ok(reply.usage)
    } else {
        Err(ProviderError::new(p, Action::InvalidResponse))
    }
}

async fn cancellable<T>(
    p: ProviderId,
    cancel: &CancellationToken,
    future: impl Future<Output = Result<T, ProviderError>>,
) -> Result<T, ProviderError> {
    tokio::select! { biased; _ = cancel.cancelled() => Err(ProviderError::new(p, Action::Cancelled)), result = future => result }
}

fn check(p: ProviderId, cancel: &CancellationToken) -> Result<(), ProviderError> {
    if cancel.is_cancelled() {
        return Err(ProviderError::new(p, Action::Cancelled));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
