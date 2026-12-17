use std::{
    future::{Future, poll_fn},
    pin::{Pin, pin},
    sync::{Arc, Mutex, OnceLock},
    task::Poll,
};

use foil_ai::{
    CancellationToken,
    credentials::{ApiKey, KeychainWait},
    provider::{
        Action, CodexLoginMethod, CodexRiskAcknowledgement, ConnectionGeneration, ConnectionId,
        ConnectionProfile, ConnectionStatus, KeyVerification, LocalDiscovery, ModelCursor,
        ModelInfo, ModelPage, ProviderError, ProviderId, ProviderRegistry, PublishProfiles,
    },
};
use gpui_kit::{App, SharedString};

use crate::preferences::SettingsWriter;

type Work<T> = Pin<Box<dyn Future<Output = Result<T, ProviderError>> + 'static>>;
type LoginHandoff = Box<dyn FnOnce(&mut App) -> Work<ConnectionId>>;

pub(super) enum LoginPrompt {
    Browser,
    Device {
        url: SharedString,
        code: SharedString,
    },
}

pub(super) struct Login {
    pub prompt: LoginPrompt,
    pub cancel: CancellationToken,
    pub start: LoginHandoff,
}

pub(super) enum Request {
    AddLocal(ConnectionProfile, PublishProfiles),
    StoreKey {
        profile: ConnectionProfile,
        replacing: bool,
        key: ApiKey,
        verify: KeyVerification,
        publish: PublishProfiles,
    },
    Codex {
        profile: ConnectionProfile,
        previous: Option<ConnectionId>,
        method: CodexLoginMethod,
        risk: CodexRiskAcknowledgement,
        publish: PublishProfiles,
    },
    OpenRouter(ConnectionProfile, Option<ConnectionId>, PublishProfiles),
    Status(ConnectionId),
    Account(ConnectionId),
    DiscoverLocal,
    Probe(ConnectionId, Option<ConnectionGeneration>),
    Models(ConnectionId, Option<PageCursor>),
    Select(ConnectionProfile, PublishProfiles),
    Remove(ConnectionId, PublishProfiles),
    RetryDelete(ConnectionId),
}

impl Request {
    pub fn read_target(&self) -> Option<ConnectionId> {
        match self {
            Self::Status(id) | Self::Account(id) | Self::Probe(id, _) | Self::Models(id, _) => {
                Some(*id)
            }
            _ => None,
        }
    }
}

pub(super) enum Reply {
    Saved(ConnectionId),
    Login(Login),
    Status(ConnectionStatus),
    AccountPlan(Option<String>),
    LocalEngines(Vec<LocalDiscovery>),
    ProbePassed,
    Models(CatalogPage),
    Selected,
    Removed,
    Deleted,
}

#[derive(Clone)]
pub(super) enum PageCursor {
    Provider(ModelCursor),
    #[cfg(test)]
    Fixture(u8),
}

pub(super) struct CatalogPage {
    pub models: Vec<ModelInfo>,
    pub next: Option<PageCursor>,
}

pub(super) struct Profile {
    pub value: ConnectionProfile,
    pub available: bool,
}

pub(super) trait Backend: Send + Sync {
    fn profiles(&self) -> Result<Vec<Profile>, ProviderError>;
    fn cached_models(&self, id: ConnectionId) -> Result<Vec<ModelInfo>, ProviderError>;
    fn generation(&self, id: ConnectionId) -> Result<Option<ConnectionGeneration>, ProviderError>;
    fn pending_deletions(&self) -> Result<Vec<(ConnectionId, ProviderId)>, ProviderError>;
    fn revoke(&self, id: ConnectionId) -> Result<(), ProviderError>;
    fn keychain_wait(&self) -> Option<KeychainWait> {
        None
    }
    fn run(&self, request: Request, cancel: CancellationToken) -> Work<Reply>;
}

#[derive(Clone, Default)]
pub(crate) struct ConnectionService {
    registry: Arc<OnceLock<Result<ProviderRegistry, ProviderError>>>,
    selected: Arc<Mutex<Option<ConnectionId>>>,
    writer: SettingsWriter,
    #[cfg(test)]
    backend_override: Option<Arc<dyn Backend>>,
}

impl ConnectionService {
    pub(crate) fn new(
        profiles: Vec<ConnectionProfile>,
        selected: Option<ConnectionId>,
        writer: SettingsWriter,
    ) -> Self {
        let service = Self {
            writer,
            selected: Arc::new(Mutex::new(selected)),
            ..Self::default()
        };
        service
            .registry
            .get_or_init(|| ProviderRegistry::new(profiles));
        service
    }

    /// The Assistant uses this same registry for scoped requests and generation leases.
    pub(crate) fn registry(&self) -> Result<&ProviderRegistry, ProviderError> {
        self.registry
            .get_or_init(|| ProviderRegistry::new(Vec::new()))
            .as_ref()
            .map_err(Clone::clone)
    }

    pub(super) fn backend(&self) -> Result<&dyn Backend, ProviderError> {
        #[cfg(test)]
        if let Some(backend) = &self.backend_override {
            return Ok(backend.as_ref());
        }
        self.registry().map(|registry| registry as &dyn Backend)
    }

    /// Selection is not authorization. Resolve the model and current lease in the registry.
    pub(crate) fn selected(&self) -> Option<ConnectionId> {
        *self
            .selected
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub(super) fn publish(
        &self,
        select: Option<ConnectionId>,
        replace: Option<ConnectionId>,
    ) -> PublishProfiles {
        self.writer
            .connections(self.selected.clone(), select, replace)
    }

    #[cfg(test)]
    pub(super) fn inject(&mut self, backend: Arc<dyn Backend>) {
        self.backend_override = Some(backend);
    }
}

impl Backend for ProviderRegistry {
    fn keychain_wait(&self) -> Option<KeychainWait> {
        ProviderRegistry::keychain_wait(self)
    }

    fn profiles(&self) -> Result<Vec<Profile>, ProviderError> {
        Ok(self
            .connections()?
            .into_iter()
            .map(|value| Profile {
                available: self.connection_generation(value.id).is_ok(),
                value,
            })
            .collect())
    }

    fn cached_models(&self, id: ConnectionId) -> Result<Vec<ModelInfo>, ProviderError> {
        ProviderRegistry::cached_models(self, id)
    }

    fn generation(&self, id: ConnectionId) -> Result<Option<ConnectionGeneration>, ProviderError> {
        self.connection_generation(id).map(Some)
    }

    fn pending_deletions(&self) -> Result<Vec<(ConnectionId, ProviderId)>, ProviderError> {
        self.pending_credential_deletions()
    }

    fn revoke(&self, id: ConnectionId) -> Result<(), ProviderError> {
        self.revoke_connection_access(id)
    }

    fn run(&self, request: Request, cancel: CancellationToken) -> Work<Reply> {
        let registry = self.clone();
        Box::pin(async move {
            match request {
                Request::AddLocal(profile, publish) => {
                    let id = profile.id;
                    registry.add_connection(profile, publish).await?;
                    Ok(Reply::Saved(id))
                }
                Request::StoreKey {
                    profile,
                    replacing,
                    key,
                    verify,
                    publish,
                } => {
                    let id = if replacing {
                        registry
                            .replace_api_key(profile.id, key, verify, cancel, publish)
                            .await?
                    } else {
                        registry
                            .store_api_key(profile, key, verify, cancel, publish)
                            .await?
                    };
                    Ok(Reply::Saved(id))
                }
                Request::Codex {
                    profile,
                    previous,
                    method,
                    risk,
                    publish,
                } => {
                    let attempt = until_cancelled(
                        ProviderId::Codex,
                        &cancel,
                        registry.start_codex_connection(profile, previous, method, risk, publish),
                    )
                    .await?;
                    Ok(Reply::Login(login(attempt)))
                }
                Request::OpenRouter(profile, previous, publish) => {
                    let attempt = until_cancelled(
                        ProviderId::OpenRouter,
                        &cancel,
                        registry.start_openrouter_login(profile, previous, publish),
                    )
                    .await?;
                    Ok(Reply::Login(login(attempt)))
                }
                Request::Status(id) => Ok(Reply::Status(registry.check_status(id, cancel).await?)),
                Request::Account(id) => {
                    let account = registry.codex_account(id, cancel).await?;
                    Ok(Reply::AccountPlan(account.plan_type().map(str::to_owned)))
                }
                Request::DiscoverLocal => Ok(Reply::LocalEngines(
                    registry.discover_local_with_cancel(cancel).await?,
                )),
                Request::Probe(id, generation) => {
                    let generation =
                        generation.ok_or_else(|| ProviderError::general(Action::Cancelled))?;
                    registry
                        .probe_structured_output_in_generation(id, &generation, cancel)
                        .await?;
                    Ok(Reply::ProbePassed)
                }
                Request::Models(id, cursor) => {
                    let cursor = cursor.map(|cursor| match cursor {
                        PageCursor::Provider(cursor) => cursor,
                        #[cfg(test)]
                        PageCursor::Fixture(_) => {
                            unreachable!("fixture cursor cannot reach the provider")
                        }
                    });
                    let ModelPage { models, next } =
                        registry.model_page(id, cursor, cancel).await?;
                    Ok(Reply::Models(CatalogPage {
                        models,
                        next: next.map(PageCursor::Provider),
                    }))
                }
                Request::Select(profile, publish) => {
                    registry.update_connection(profile, publish).await?;
                    Ok(Reply::Selected)
                }
                Request::Remove(id, publish) => {
                    registry.remove_connection(id, publish).await?;
                    Ok(Reply::Removed)
                }
                Request::RetryDelete(id) => {
                    registry.retry_credential_deletion(id).await?;
                    Ok(Reply::Deleted)
                }
            }
        })
    }
}

pub(super) async fn track_keychain<T>(
    work: Work<T>,
    keychain: &mut Option<KeychainWait>,
    mut changed: impl FnMut(),
) -> Result<T, ProviderError> {
    let Some(keychain) = keychain else {
        return work.await;
    };
    let mut work = pin!(work);
    loop {
        let mut update = pin!(keychain.changed());
        match poll_fn(|cx| {
            if let Poll::Ready(result) = work.as_mut().poll(cx) {
                Poll::Ready(Ok(result))
            } else {
                update.as_mut().poll(cx).map(Err)
            }
        })
        .await
        {
            Ok(result) => return result,
            Err(Some(_)) => changed(),
            Err(None) => return work.await,
        }
    }
}

fn login(attempt: foil_ai::provider::LoginAttempt) -> Login {
    let authorization = attempt.browser();
    let prompt = match authorization.device_code() {
        Some(code) => LoginPrompt::Device {
            url: authorization.url().to_owned().into(),
            code: code.to_owned().into(),
        },
        None => LoginPrompt::Browser,
    };
    let open_browser = matches!(prompt, LoginPrompt::Browser);
    Login {
        prompt,
        cancel: attempt.cancellation_token(),
        start: Box::new(move |cx| {
            // Unlike the public device verification link, the browser authorization
            // URL contains OAuth state and must not enter the view.
            if open_browser {
                cx.open_url(attempt.browser().url());
            }
            let id = attempt.connection_id();
            Box::pin(async move {
                attempt.wait().await?;
                Ok(id)
            })
        }),
    }
}

pub(super) async fn until_cancelled<T>(
    provider: ProviderId,
    cancel: &CancellationToken,
    future: impl Future<Output = Result<T, ProviderError>>,
) -> Result<T, ProviderError> {
    let mut cancel = pin!(cancel.cancelled());
    let mut future = pin!(future);
    poll_fn(|cx| {
        if cancel.as_mut().poll(cx).is_ready() {
            Poll::Ready(Err(ProviderError::new(provider, Action::Cancelled)))
        } else {
            future.as_mut().poll(cx)
        }
    })
    .await
}
