//! Model connections owned by Foil. No project data is accepted by authentication or discovery.

mod codex;
mod http;
mod pkce;
mod types;

pub use types::*;

use std::{
    collections::{HashMap, HashSet},
    fmt,
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

use serde_json::{Value, json};
use tokio::sync::oneshot;
use url::Url;
use zeroize::Zeroizing;

use crate::{
    CancellationToken,
    credentials::{ApiKey, CredentialError, CredentialStore, OsCredentials},
    runtime::{Runtime, receive},
};

use self::types::{MAX_OUTPUT_TOKENS, MAX_RESPONSE_BYTES};

/// Atomically publish the whole non-secret profile list. Called off the UI thread.
/// A failed publication must leave the previous settings intact.
pub type PublishProfiles =
    Box<dyn FnOnce(&[ConnectionProfile]) -> Result<(), SettingsPublishError> + Send>;

/// Atomically publish the validated native Codex path without changing the profile list.
pub type PublishCodexExecutable = Box<dyn FnOnce(&Path) -> Result<(), SettingsPublishError> + Send>;

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("could not publish connection settings")]
pub struct SettingsPublishError;

/// The only way to obtain the authorization URL is an explicit browser handoff.
pub struct BrowserAuthorization(Zeroizing<String>);

impl BrowserAuthorization {
    pub fn url(&self) -> &str {
        self.0.as_str()
    }

    fn from_url(url: Url) -> Self {
        Self(Zeroizing::new(url.into()))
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
    browser: Option<BrowserAuthorization>,
    result: oneshot::Receiver<Result<(), ProviderError>>,
    cancellation: CancellationToken,
}

impl LoginAttempt {
    /// The profile ID, including the fresh ID chosen when replacing a PKCE connection.
    pub fn connection_id(&self) -> ConnectionId {
        self.connection
    }

    /// `None` means the installed Codex CLI was already signed in with ChatGPT.
    pub fn browser(&self) -> Option<&BrowserAuthorization> {
        self.browser.as_ref()
    }
    pub fn cancel(&self) {
        self.cancellation.cancel();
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
    credentials: Arc<dyn CredentialStore>,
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

#[derive(Clone)]
struct Lease {
    profile: ConnectionProfile,
    generation: ConnectionGeneration,
}

impl ProviderRegistry {
    pub fn new(
        profiles: Vec<ConnectionProfile>,
        options: RegistryOptions,
    ) -> Result<Self, ProviderError> {
        Self::with_credentials(profiles, options, Arc::new(OsCredentials))
    }

    pub fn with_credentials(
        profiles: Vec<ConnectionProfile>,
        options: RegistryOptions,
        credentials: Arc<dyn CredentialStore>,
    ) -> Result<Self, ProviderError> {
        Self::build(
            profiles,
            http::Http::new()?,
            codex::Codex::new(options),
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
            credentials,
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

    /// Add a connection that does not use a Foil-managed key. For key profiles use
    /// `store_api_key` or `start_openrouter_login` to avoid publishing a half-connection.
    pub async fn add_connection(
        &self,
        mut profile: ConnectionProfile,
        publish: PublishProfiles,
    ) -> Result<(), ProviderError> {
        validate(&mut profile)?;
        let p = profile.provider;
        if profile.auth_method.stores_key() {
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
                core.renew(old);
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
            core.commit_key(profile, previous, key, publish, &worker_token)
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

    /// Remove local access (not a remote key revocation or a shared Codex logout).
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
                (index, profiles, profile.auth_method.stores_key())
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
                return core.codex_result(core.codex.status(&token).await);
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

    /// Resolve the configured native executable, or search PATH, without launching
    /// it. Call on a blocking worker: resolution reads filesystem metadata.
    pub fn codex_executable(&self) -> Result<PathBuf, ProviderError> {
        self.0.core.codex.resolve_executable(None)
    }

    /// On a blocking worker, validate a user-selected absolute path without launching
    /// it. Existing Codex connections use it only after settings publication succeeds.
    pub fn set_codex_executable(
        &self,
        path: PathBuf,
        publish: PublishCodexExecutable,
    ) -> Result<PathBuf, ProviderError> {
        let p = ProviderId::Codex;
        let core = &self.0.core;
        let _mutation = core
            .mutations
            .try_lock()
            .map_err(|_| ProviderError::new(p, Action::Busy))?;
        let _configuration = core.codex.lock_configuration()?;
        let resolved = core.codex.resolve_executable(Some(path))?;
        publish(&resolved).map_err(|_| ProviderError::new(p, Action::SaveSettings))?;
        core.codex.set_executable(resolved.clone());
        core.invalidate_codex()?;
        Ok(resolved)
    }

    pub async fn start_codex_login(
        &self,
        id: ConnectionId,
        change: CodexAccountChange,
    ) -> Result<LoginAttempt, ProviderError> {
        let lease = self.0.core.lease(id)?;
        let p = lease.profile.provider;
        if p != ProviderId::Codex {
            return Err(ProviderError::new(p, Action::InvalidProfile));
        }
        self.start_login(
            p,
            id,
            lease.generation.0.child_token(),
            move |core, token, ready| async move {
                if core.codex_result(core.codex.login(change, &token, ready).await)? {
                    core.invalidate_codex()?;
                }
                Ok(())
            },
        )
        .await
    }

    /// Authenticate a new Codex profile without persisting it on a cancelled
    /// or failed login. The CLI account itself remains shared with Codex.
    pub async fn start_codex_connection(
        &self,
        mut profile: ConnectionProfile,
        change: CodexAccountChange,
        publish: PublishProfiles,
    ) -> Result<LoginAttempt, ProviderError> {
        validate(&mut profile)?;
        let p = profile.provider;
        if p != ProviderId::Codex {
            return Err(ProviderError::new(p, Action::InvalidProfile));
        }
        self.start_login(
            p,
            profile.id,
            self.0.core.lifetime.child_token(),
            move |core, token, ready| async move {
                core.validate_install(&profile, None)?;
                if core.codex_result(core.codex.login(change, &token, ready).await)? {
                    core.invalidate_codex()?;
                }
                let _lock = core.mutations.lock().await;
                check(p, &token)?;
                let mut profiles = {
                    let state = core.state()?;
                    require_fresh(&state, &profile)?;
                    state.profiles()
                };
                profiles.push(profile.clone());
                publish_on_worker(p, publish, profiles).await?;
                core.state()?.connections.push(core.connection(profile));
                Ok(())
            },
        )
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
                .send(Ok(Some(browser)))
                .map_err(|_| ProviderError::new(p, Action::Cancelled))?;
            let callback = flow.accept(&token).await?;
            let result = async {
                let key = cancellable(p, &token, callback.exchange(&core.http)).await?;
                validate_key(p, &key)?;
                core.commit_key(profile, previous, key, publish, &token)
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
        F: FnOnce(
                Arc<Core>,
                CancellationToken,
                oneshot::Sender<Result<Option<BrowserAuthorization>, ProviderError>>,
            ) -> Fut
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
            Ok(browser) => browser?,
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
        self.complete_before(request, generation, cancel, None)
            .await
    }

    pub(crate) async fn complete_before(
        &self,
        request: ModelRequest,
        generation: &ConnectionGeneration,
        cancel: CancellationToken,
        deadline: Option<std::time::Instant>,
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
                if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
                    return Err(ProviderError::new(p, Action::TimedOut));
                }
                let profile = lease.profile;
                if profile.model.as_deref() != Some(request.model.as_str())
                    || !valid_model_id(&request.model)
                    || !selectable(p, &request.model)
                    || request.text.trim().is_empty()
                    || request.text.len() > MAX_RESPONSE_BYTES
                    || !(1..=MAX_OUTPUT_TOKENS).contains(&request.max_output_tokens)
                    || request
                        .output_schema
                        .as_ref()
                        .is_some_and(|schema| !schema.is_object() || schema["type"] != "object")
                {
                    return Err(ProviderError::new(p, Action::InvalidRequest));
                }
                if request.output_schema.is_some()
                    && core.cached_unsupported(&profile, &request.model)?
                {
                    return Err(ProviderError::new(p, Action::SchemaUnsupported));
                }
                let work = async {
                    if p == ProviderId::Codex {
                        return core.codex_result(core.codex.complete(request, &token).await);
                    }
                    cancellable(p, &token, async {
                        let key = core.key(&profile).await?;
                        core.http.complete(&profile, key.as_ref(), request).await
                    })
                    .await
                };
                let Some(deadline) = deadline else {
                    return work.await;
                };
                let mut work = std::pin::pin!(work);
                tokio::select! {
                    biased;
                    _ = tokio::time::sleep_until(deadline.into()) => {
                        token.cancel();
                        // Give the transport time to interrupt and reap Codex.
                        match work.await {
                            Err(error) if error.action != Action::Cancelled => Err(error),
                            _ => Err(ProviderError::new(p, Action::TimedOut)),
                        }
                    }
                    result = &mut work => result,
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
                // Wait for the app-server interrupt/reap protocol rather than dropping its task.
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
        Connection {
            lease: Lease {
                profile,
                generation: ConnectionGeneration(Arc::new(self.lifetime.child_token())),
            },
            models: Vec::new(),
        }
    }

    fn renew(&self, connection: &mut Connection) {
        connection.lease.generation.0.cancel();
        connection.lease.generation = ConnectionGeneration(Arc::new(self.lifetime.child_token()));
        connection.models.clear();
    }

    fn invalidate_codex(&self) -> Result<(), ProviderError> {
        for connection in &mut self.state()?.connections {
            if connection.lease.profile.provider == ProviderId::Codex
                && connection.lease.generation.is_current()
            {
                self.renew(connection);
            }
        }
        Ok(())
    }

    fn codex_result<T>(&self, result: Result<T, ProviderError>) -> Result<T, ProviderError> {
        if result.as_ref().is_err_and(|error| {
            matches!(
                error.action,
                Action::Reconnect | Action::Retry | Action::SharedCodexAccount
            )
        }) {
            self.invalidate_codex()?;
        }
        result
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
        let store = self.credentials.clone();
        tokio::task::spawn_blocking(move || store.get(id))
            .await
            .map_err(|_| ProviderError::new(p, Action::CredentialStore))?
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
                    .complete(profile, Some(key), probe_request(profile)?)
                    .await?;
                probe_result(p, reply).map(|_| ())
            }
        }
    }

    async fn commit_key(
        &self,
        profile: ConnectionProfile,
        previous: Option<ConnectionId>,
        key: ApiKey,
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
        tokio::task::spawn_blocking(move || store.set(id, &key))
            .await
            .map_err(|_| ProviderError::new(p, Action::CredentialStore))?
            .map_err(|_| ProviderError::new(p, Action::CredentialStore))?;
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
        let failed = || ProviderError::new(p, Action::DeleteCredential);
        tokio::task::spawn_blocking(move || store.delete(id))
            .await
            .map_err(|_| failed())?
            .map_err(|_| failed())?;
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
            self.codex_result(self.codex.models(cursor, token).await)?
        } else {
            cancellable(p, token, self.http.models(profile, key, cursor)).await?
        };
        for model in &mut models {
            if let Some(pricing) = profile
                .pricing
                .filter(|_| profile.model.as_deref() == Some(model.id.as_str()))
            {
                model.pricing = Some(pricing);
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

    fn cached_unsupported(
        &self,
        profile: &ConnectionProfile,
        model: &str,
    ) -> Result<bool, ProviderError> {
        let state = self.state()?;
        let connection = &state.connections[state.index(profile.id)?];
        Ok(connection
            .models
            .iter()
            .any(|m| m.id == model && m.structured_output == Support::Unsupported))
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
    let valid = match p {
        ProviderId::Codex => auth == AuthMethod::CodexLogin,
        ProviderId::Ollama => auth == AuthMethod::Local,
        ProviderId::OpenRouter => matches!(auth, AuthMethod::OpenRouterPkce | AuthMethod::ApiKey),
        ProviderId::OpenAiCompatible => matches!(auth, AuthMethod::ApiKey | AuthMethod::Local),
        _ => auth == AuthMethod::ApiKey,
    };
    if !valid
        || profile.label.trim().is_empty()
        || profile.label.chars().any(char::is_control)
        || profile
            .model
            .as_deref()
            .is_some_and(|m| !valid_model_id(m) || !selectable(p, m))
        || profile.pricing.is_some_and(|pricing| !pricing.valid())
        || (p == ProviderId::OpenAiCompatible) != profile.base_url.is_some()
    {
        return Err(ProviderError::new(p, Action::InvalidProfile));
    }
    if p == ProviderId::OpenAiCompatible {
        profile.base_url = Some(http::compatible_base(profile)?.into());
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
    if p == ProviderId::OpenAi
        && [
            "dall-e-",
            "gpt-image-",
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

fn probe_request(profile: &ConnectionProfile) -> Result<ModelRequest, ProviderError> {
    let model = profile
        .model
        .clone()
        .filter(|id| selectable(profile.provider, id))
        .ok_or_else(|| ProviderError::new(profile.provider, Action::InvalidRequest))?;
    Ok(ModelRequest {
        connection: profile.id,
        model,
        text: "Return only the JSON object {\"ok\":true}.".into(),
        max_output_tokens: 128,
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
