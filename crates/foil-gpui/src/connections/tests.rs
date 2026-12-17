use std::{
    collections::{HashMap, HashSet},
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex},
};

use foil_ai::{
    CancellationToken,
    credentials::ApiKey,
    provider::{
        Action, AuthMethod, CodexLoginMethod, CodexRiskAcknowledgement, ConnectionGeneration,
        ConnectionId, ConnectionProfile, ConnectionStatus, LocalDiscovery, ModelInfo,
        ProviderError, ProviderId, SettingsPublishError, Support,
    },
};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Role, TestAppContext, Window, test::TestWindowExt as _,
};

use super::service::{
    Backend, CatalogPage, Login, LoginPrompt, PageCursor, Profile, Reply, Request, until_cancelled,
};
use crate::{SessionMode, initialize, preferences::Preferences, tests::open_mode};

const OLD_KEY: &str = "fixture-never-persist-first";
const NEW_KEY: &str = "fixture-never-persist-replacement";
const BROWSER_URL: &str = "https://example.test/codex-login";
const DEVICE_URL: &str = "https://example.test/codex-device";
const DEVICE_CODE: &str = "FIXTURE-CODE";
const CODEX_TOKENS: &str = "fixture-token-secret";

#[derive(Default)]
struct Fixture {
    profiles: Vec<ConnectionProfile>,
    credentials: HashMap<ConnectionId, ApiKey>,
    revoked: HashSet<ConnectionId>,
    pending: Vec<(ConnectionId, ProviderId)>,
    fail_store: bool,
    fail_delete: bool,
    page_requests: Vec<u8>,
    rev: u8,
    probe_count: usize,
    hold_status: Option<async_channel::Receiver<()>>,
    status_token: Option<CancellationToken>,
    hold_login: Option<async_channel::Receiver<()>>,
    login_token: Option<CancellationToken>,
    login_methods: Vec<CodexLoginMethod>,
    discovery_count: usize,
}

fn error(action: Action) -> ProviderError {
    ProviderError {
        provider: None,
        status: None,
        action,
    }
}

fn publish_changes(
    publish: foil_ai::provider::PublishProfiles,
    profiles: &[ConnectionProfile],
) -> Result<(), ProviderError> {
    publish(profiles).map_err(|SettingsPublishError| error(Action::SaveSettings))
}

fn model(name: String) -> ModelInfo {
    ModelInfo {
        provider: ProviderId::OpenAi,
        display_name: name.clone(),
        id: name,
        structured_output: Support::Unknown,
        native_tools: Support::Unknown,
        pricing: None,
        max_input_tokens: None,
        max_output_tokens: None,
        local: false,
        is_default: false,
    }
}

impl Backend for Arc<Mutex<Fixture>> {
    fn profiles(&self) -> Result<Vec<Profile>, ProviderError> {
        let state = self.lock().unwrap();
        Ok(state
            .profiles
            .iter()
            .cloned()
            .map(|value| Profile {
                available: !state.revoked.contains(&value.id),
                value,
            })
            .collect())
    }

    fn cached_models(&self, _: ConnectionId) -> Result<Vec<ModelInfo>, ProviderError> {
        Ok(vec![])
    }

    fn generation(&self, _: ConnectionId) -> Result<Option<ConnectionGeneration>, ProviderError> {
        Ok(None)
    }

    fn pending_deletions(&self) -> Result<Vec<(ConnectionId, ProviderId)>, ProviderError> {
        Ok(self.lock().unwrap().pending.clone())
    }

    fn revoke(&self, id: ConnectionId) -> Result<(), ProviderError> {
        let mut fixture = self.lock().unwrap();
        fixture.revoked.insert(id);
        if let Some(token) = &fixture.status_token {
            token.cancel();
        }
        Ok(())
    }

    fn run(
        &self,
        request: Request,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<Reply, ProviderError>>>> {
        let fixture = self.clone();
        Box::pin(async move {
            if let Request::Status(id) = request {
                let hold = {
                    let mut state = fixture.lock().unwrap();
                    if state.revoked.contains(&id) {
                        return Err(error(Action::Disconnected));
                    }
                    state.status_token = Some(cancel.clone());
                    state.hold_status.take()
                };
                if let Some(hold) = hold {
                    // Deliberately finish despite cancellation: only the original
                    // UI generation may apply this reply.
                    hold.recv().await.unwrap();
                }
                return Ok(Reply::Status(ConnectionStatus::Ready));
            }
            let mut state = fixture.lock().unwrap();
            match request {
                Request::StoreKey {
                    mut profile,
                    replacing,
                    key,
                    publish,
                    ..
                } => {
                    if state.fail_store {
                        return Err(error(Action::CredentialStore));
                    }
                    let mut profiles = state.profiles.clone();
                    let retired = replacing.then_some(profile.id);
                    if let Some(id) = retired {
                        let ix = profiles.iter().position(|old| old.id == id).unwrap();
                        profile.id = ConnectionId::new();
                        profiles[ix] = profile.clone();
                    } else {
                        profiles.push(profile.clone());
                    }
                    publish_changes(publish, &profiles)?;
                    if let Some(id) = retired {
                        state.credentials.remove(&id);
                    }
                    state.credentials.insert(profile.id, key);
                    state.profiles = profiles;
                    Ok(Reply::Saved(profile.id))
                }
                Request::Models(id, cursor) => {
                    assert!(!state.revoked.contains(&id));
                    let page = match cursor {
                        None => 1,
                        Some(PageCursor::Fixture(page)) => page,
                        Some(PageCursor::Provider(_)) => panic!("unexpected provider cursor"),
                    };
                    state.page_requests.push(page);
                    let name = format!("model-{}-{page}", state.rev);
                    Ok(Reply::Models(CatalogPage {
                        models: vec![model(name)],
                        next: (page == 1).then_some(PageCursor::Fixture(2)),
                    }))
                }
                Request::Probe(id, _) => {
                    assert!(!state.revoked.contains(&id));
                    assert!(
                        state
                            .profiles
                            .iter()
                            .any(|p| p.id == id && p.model.is_some())
                    );
                    state.probe_count += 1;
                    Ok(Reply::ProbePassed)
                }
                Request::Select(profile, publish) => {
                    let mut profiles = state.profiles.clone();
                    let old = profiles.iter_mut().find(|p| p.id == profile.id).unwrap();
                    *old = profile;
                    publish_changes(publish, &profiles)?;
                    state.profiles = profiles;
                    Ok(Reply::Selected)
                }
                Request::Remove(id, publish) => {
                    assert!(state.revoked.contains(&id));
                    let mut profiles = state.profiles.clone();
                    let index = profiles.iter().position(|p| p.id == id).unwrap();
                    let profile = profiles.remove(index);
                    publish_changes(publish, &profiles)?;
                    state.profiles = profiles;
                    if state.fail_delete {
                        state.pending.push((id, profile.provider));
                        return Err(error(Action::DeleteCredential));
                    }
                    state.credentials.remove(&id);
                    Ok(Reply::Removed)
                }
                Request::RetryDelete(id) => {
                    state.pending.retain(|(candidate, _)| *candidate != id);
                    state.credentials.remove(&id);
                    Ok(Reply::Deleted)
                }
                Request::Codex {
                    mut profile,
                    previous,
                    method,
                    risk,
                    publish,
                } => {
                    assert_eq!(risk, CodexRiskAcknowledgement::Acknowledged);
                    let hold = state.hold_login.take();
                    let cancel = CancellationToken::new();
                    state.login_token = Some(cancel.clone());
                    state.login_methods.push(method);
                    drop(state);
                    let prompt = match method {
                        CodexLoginMethod::Browser => LoginPrompt::Browser,
                        CodexLoginMethod::DeviceCode => LoginPrompt::Device {
                            url: DEVICE_URL.into(),
                            code: DEVICE_CODE.into(),
                        },
                    };
                    Ok(Reply::Login(Login {
                        prompt,
                        cancel: cancel.clone(),
                        start: Box::new(move |cx| {
                            if method == CodexLoginMethod::Browser {
                                cx.open_url(BROWSER_URL);
                            }
                            Box::pin(async move {
                                if let Some(hold) = hold {
                                    until_cancelled(ProviderId::Codex, &cancel, async {
                                        hold.recv().await.unwrap();
                                        Ok(())
                                    })
                                    .await?;
                                }
                                let mut state = fixture.lock().unwrap();
                                let mut profiles = state.profiles.clone();
                                if let Some(previous) = previous {
                                    profile.id = ConnectionId::new();
                                    *profiles.iter_mut().find(|p| p.id == previous).unwrap() =
                                        profile.clone();
                                } else {
                                    profiles.push(profile.clone());
                                }
                                publish_changes(publish, &profiles)?;
                                if let Some(previous) = previous {
                                    state.credentials.remove(&previous);
                                }
                                state
                                    .credentials
                                    .insert(profile.id, ApiKey::new(CODEX_TOKENS.into()));
                                state.profiles = profiles;
                                Ok(profile.id)
                            })
                        }),
                    }))
                }
                Request::Account(id) => {
                    assert!(state.credentials.contains_key(&id));
                    Ok(Reply::AccountPlan(Some("plus".into())))
                }
                Request::DiscoverLocal => {
                    state.discovery_count += 1;
                    Ok(Reply::LocalEngines(vec![LocalDiscovery {
                        provider: ProviderId::LmStudio,
                        base_url: ProviderId::LmStudio.default_local_url().unwrap(),
                        models: vec![],
                    }]))
                }
                Request::AddLocal(profile, publish) => {
                    let id = profile.id;
                    let mut profiles = state.profiles.clone();
                    profiles.push(profile);
                    publish_changes(publish, &profiles)?;
                    state.profiles = profiles;
                    Ok(Reply::Saved(id))
                }
                _ => panic!("unexpected registry request"),
            }
        })
    }
}

async fn open(
    cx: &mut TestAppContext,
    path: &Path,
    fixture: Arc<Mutex<Fixture>>,
) -> AnyWindowHandle {
    cx.update(|cx| {
        let mut prefs = Preferences::load(Some(path.to_owned()), Some("en-US"));
        prefs.override_connections(|service| service.inject(Arc::new(fixture)));
        cx.set_global(prefs);
        initialize(cx).unwrap();
    });
    let (handle, _) = open_mode(cx, 640., 480., SessionMode::Demo).await;
    ui(cx, handle, |window, cx| {
        window.click("view", cx);
        let mut menu = window.within("popup-menu");
        let item = menu
            .find_by_label("Settings…")
            .path()
            .last()
            .unwrap()
            .clone();
        menu.click(item, cx);
    });
    click(cx, handle, "settings-connections");
    handle
}

fn ui(cx: &mut TestAppContext, handle: AnyWindowHandle, step: impl FnOnce(&mut Window, &mut App)) {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        step(window, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

fn click(cx: &mut TestAppContext, handle: AnyWindowHandle, id: &'static str) {
    ui(cx, handle, |window, cx| window.click(id, cx));
}

fn model_selected(path: &Path) -> (ConnectionId, String) {
    let file: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let selected = &file["connections"]["selected"];
    let profile = file["connections"]["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| &p["id"] == selected)
        .unwrap();
    (
        serde_json::from_value(selected.clone()).unwrap(),
        profile["model"].as_str().unwrap().to_owned(),
    )
}

fn enter_secret(cx: &mut TestAppContext, handle: AnyWindowHandle, value: &'static str) {
    ui(cx, handle, |window, cx| {
        window.click("connection-key", cx);
        window.input(value, cx);
        let key = window.find("connection-key");
        assert_eq!(key.role(), Some(Role::PasswordInput));
        assert_eq!(key.value(), None);
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("unchanged".into()));
        window.press("secondary-a", cx);
        window.press("secondary-c", cx);
        window.press("secondary-x", cx);
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("unchanged")
        );
        window.press("enter", cx);
    });
}

fn add_key(cx: &mut TestAppContext, handle: AnyWindowHandle) {
    click(cx, handle, "connection-add");
    click(cx, handle, "openai");
    enter_secret(cx, handle, OLD_KEY);
}

#[gpui_kit::test]
async fn connections_key_replacement_is_atomic_and_never_persists_secrets(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let fixture = Arc::new(Mutex::new(Fixture::default()));
    let handle = open(cx, &path, fixture.clone()).await;
    add_key(cx, handle);
    let original = fixture.lock().unwrap().profiles[0].id;
    assert_eq!(
        fixture.lock().unwrap().credentials[&original].expose(),
        OLD_KEY
    );
    click(cx, handle, "connection-refresh");
    click(cx, handle, "connection-model:model-0-1");
    assert_eq!(model_selected(&path), (original, "model-0-1".into()));
    let bytes = std::fs::read(&path).unwrap();

    fixture.lock().unwrap().fail_store = true;
    click(cx, handle, "connection-reauthenticate");
    enter_secret(cx, handle, NEW_KEY);
    ui(cx, handle, |window, _| {
        assert!(window.try_find("connection-key").is_none());
        assert!(
            window
                .find("connection-feedback")
                .label()
                .unwrap()
                .contains("credential store")
        );
    });
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(
        fixture.lock().unwrap().credentials[&original].expose(),
        OLD_KEY
    );

    fixture.lock().unwrap().fail_store = false;
    click(cx, handle, "connection-reauthenticate");
    enter_secret(cx, handle, NEW_KEY);
    let (current, model) = model_selected(&path);
    assert_ne!(current, original);
    assert_eq!(model, "model-0-1");
    let state = fixture.lock().unwrap();
    assert!(!state.credentials.contains_key(&original));
    assert_eq!(state.credentials[&current].expose(), NEW_KEY);
    drop(state);
    for key in [OLD_KEY, NEW_KEY] {
        assert!(
            !std::fs::read(&path)
                .unwrap()
                .windows(key.len())
                .any(|bytes| bytes == key.as_bytes())
        );
    }
    let loaded = Preferences::load(Some(path), Some("en-US"));
    cx.update(|cx| {
        cx.set_global(loaded);
        assert_eq!(Preferences::connections(cx).selected(), Some(current));
    });
}

#[gpui_kit::test]
async fn connections_model_pagination_search_and_refresh_do_not_fallback(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let fixture = Arc::new(Mutex::new(Fixture::default()));
    let handle = open(cx, &path, fixture.clone()).await;
    add_key(cx, handle);
    click(cx, handle, "connection-refresh");
    click(cx, handle, "connection-model-more");
    assert_eq!(fixture.lock().unwrap().page_requests, [1, 2]);
    ui(cx, handle, |window, cx| {
        window.click("connection-model-search", cx);
        window.input("0-2", cx);
    });
    ui(cx, handle, |window, cx| {
        assert!(window.try_find("connection-model:model-0-1").is_none());
        window.click("connection-model:model-0-2", cx);
    });
    let selected = model_selected(&path);
    assert_eq!(selected.1, "model-0-2");
    fixture.lock().unwrap().rev = 1;
    click(cx, handle, "connection-refresh");
    ui(cx, handle, |window, cx| {
        assert!(window.try_find("connection-model:model-0-2").is_none());
        window.click("connection-model-search", cx);
        window.press("secondary-a", cx);
        window.press("backspace", cx);
    });
    ui(cx, handle, |window, _| {
        assert!(window.find("connection-model:model-1-1").visible())
    });
    assert_eq!(model_selected(&path), selected);
    click(cx, handle, "connection-check");
    assert_eq!(fixture.lock().unwrap().probe_count, 0);
    click(cx, handle, "connection-probe-confirm");
    assert_eq!(fixture.lock().unwrap().probe_count, 1);
}

#[gpui_kit::test]
async fn connections_disconnect_cancels_in_flight_and_drops_late_result(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let (finish, hold) = async_channel::bounded(1);
    let fixture = Arc::new(Mutex::new(Fixture {
        hold_status: Some(hold),
        fail_delete: true,
        ..Default::default()
    }));
    let handle = open(cx, &path, fixture.clone()).await;
    add_key(cx, handle);
    let id = fixture.lock().unwrap().profiles[0].id;
    click(cx, handle, "connection-status");
    let cancel = fixture.lock().unwrap().status_token.clone().unwrap();
    assert!(!cancel.is_cancelled());
    click(cx, handle, "connection-disconnect");
    click(cx, handle, "connection-disconnect-confirm");
    assert!(cancel.is_cancelled());
    assert!(fixture.lock().unwrap().revoked.contains(&id));
    finish.try_send(()).unwrap();
    cx.run_until_parked();
    ui(cx, handle, |window, _| {
        assert!(window.try_find("connection-status").is_none());
        assert!(
            window
                .find("connection-feedback")
                .label()
                .unwrap()
                .contains("Retry local credential deletion")
        );
    });
    click(cx, handle, "connection-retry-deletion");
    assert!(!fixture.lock().unwrap().credentials.contains_key(&id));
}

#[gpui_kit::test]
async fn connections_codex_requires_acknowledgement_signs_in_and_disconnects(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let fixture = Arc::new(Mutex::new(Fixture::default()));
    let handle = open(cx, &path, fixture.clone()).await;
    ui(cx, handle, |window, cx| {
        window.click("assistant-model-selector", cx);
        let mut menu = window.within("popup-menu");
        let item = menu
            .find_by_label("Add connection…")
            .path()
            .last()
            .unwrap()
            .clone();
        menu.click(item, cx);
    });
    click(cx, handle, "codex");
    ui(cx, handle, |window, cx| {
        assert!(
            window
                .find(foil_ai::provider::CODEX_LOGIN_RISK_WARNING_KEY)
                .label()
                .unwrap()
                .contains("unofficial")
        );
        assert_eq!(window.find("connection-submit").disabled(), Some(true));
        assert_eq!(
            window.find("connection-codex-device").disabled(),
            Some(true)
        );
        window.click("connection-submit", cx);
    });
    assert!(fixture.lock().unwrap().login_methods.is_empty());
    assert!(!path.exists());

    click(cx, handle, "connection-codex-risk");
    click(cx, handle, "connection-submit");
    assert_eq!(cx.opened_url().as_deref(), Some(BROWSER_URL));
    let first = fixture.lock().unwrap().profiles[0].id;
    ui(cx, handle, |window, _| {
        assert_eq!(
            window.find("connection-codex-plan").label(),
            Some("Codex plan (reported by the token): plus")
        );
    });

    click(cx, handle, "connection-reauthenticate");
    ui(cx, handle, |window, _| {
        assert_eq!(window.find("connection-submit").disabled(), Some(true));
    });
    click(cx, handle, "connection-codex-risk");
    click(cx, handle, "connection-submit");
    let replacement = {
        let state = fixture.lock().unwrap();
        assert_eq!(state.profiles.len(), 1);
        assert_ne!(state.profiles[0].id, first);
        assert!(!state.credentials.contains_key(&first));
        assert_eq!(
            state.credentials[&state.profiles[0].id].expose(),
            CODEX_TOKENS
        );
        state.profiles[0].id
    };
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains(CODEX_TOKENS)
    );
    click(cx, handle, "connection-disconnect");
    click(cx, handle, "connection-disconnect-confirm");
    assert!(
        !fixture
            .lock()
            .unwrap()
            .credentials
            .contains_key(&replacement)
    );
    let settings: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(settings["connections"]["profiles"], serde_json::json!([]));
}

#[gpui_kit::test]
async fn connections_codex_device_code_can_be_copied_and_cancelled(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let (finish, hold) = async_channel::bounded(1);
    let fixture = Arc::new(Mutex::new(Fixture {
        hold_login: Some(hold),
        ..Fixture::default()
    }));
    let handle = open(cx, &path, fixture.clone()).await;
    click(cx, handle, "connection-add");
    click(cx, handle, "codex");
    click(cx, handle, "connection-codex-risk");
    click(cx, handle, "connection-codex-device");
    ui(cx, handle, |window, cx| {
        assert_eq!(
            window.find("connection-progress").label(),
            Some("Waiting for device verification")
        );
        assert_eq!(
            window.find("connection-device-code").label(),
            Some(DEVICE_CODE)
        );
        assert_eq!(
            window.find("connection-device-url").label(),
            Some(DEVICE_URL)
        );
        window.click("connection-copy-code", cx);
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some(DEVICE_CODE)
        );
        window.click("connection-copy-url", cx);
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some(DEVICE_URL)
        );
    });
    assert_eq!(cx.opened_url(), None);
    click(cx, handle, "connection-stop");
    let state = fixture.lock().unwrap();
    assert_eq!(state.login_methods, [CodexLoginMethod::DeviceCode]);
    assert!(state.login_token.as_ref().unwrap().is_cancelled());
    assert!(finish.try_send(()).is_err());
    assert!(state.profiles.is_empty() && state.credentials.is_empty());
    assert!(!path.exists());
}

#[gpui_kit::test]
async fn connections_discovery_only_offers_responding_keyless_engines(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let fixture = Arc::new(Mutex::new(Fixture::default()));
    let handle = open(cx, &path, fixture.clone()).await;
    click(cx, handle, "connection-add");
    assert_eq!(fixture.lock().unwrap().discovery_count, 0);
    click(cx, handle, "connection-find-local");
    ui(cx, handle, |window, cx| {
        assert!(window.try_find("connection-discovered-ollama").is_none());
        assert!(window.try_find("connection-discovered-llama-cpp").is_none());
        assert!(window.find("connection-discovered-lm-studio").visible());
        window.click("connection-discovered-lm-studio", cx);
    });
    let state = fixture.lock().unwrap();
    assert_eq!(state.discovery_count, 1);
    assert_eq!(state.profiles.len(), 1);
    assert_eq!(state.profiles[0].provider, ProviderId::LmStudio);
    assert_eq!(state.profiles[0].auth_method, AuthMethod::Local);
    assert!(state.credentials.is_empty());
}
