use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read as _,
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use foil_ai::{
    CancellationToken,
    credentials::ApiKey,
    provider::{
        Action, CodexAccountChange, ConnectionGeneration, ConnectionId, ConnectionProfile,
        ConnectionStatus, ModelInfo, ProviderError, ProviderId, SettingsPublishError, Support,
    },
};
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Role, TestAppContext, Window,
    test::{TestAppContextExt as _, TestWindowExt as _},
};

use super::service::{Backend, CatalogPage, Login, PageCursor, Profile, Reply, Request};
use crate::{SessionMode, initialize, preferences::Preferences, tests::open_mode};

const OLD_KEY: &str = "fixture-never-persist-first";
const NEW_KEY: &str = "fixture-never-persist-replacement";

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
    shared_codex: bool,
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
                    profile,
                    existing,
                    change,
                    publish,
                } => {
                    if state.shared_codex && change != CodexAccountChange::AllowReplacement {
                        return Err(error(Action::SharedCodexAccount));
                    }
                    let hold = state.hold_login.take();
                    state.login_token = Some(cancel);
                    drop(state);
                    Ok(Reply::Login(Login {
                        has_browser: true,
                        start: Box::new(move |cx| {
                            cx.open_url("https://example.test/codex-login");
                            Box::pin(async move {
                                if let Some(hold) = hold {
                                    hold.recv().await.unwrap();
                                }
                                if !existing {
                                    let mut state = fixture.lock().unwrap();
                                    let mut profiles = state.profiles.clone();
                                    profiles.push(profile.clone());
                                    publish_changes(publish, &profiles)?;
                                    state.profiles = profiles;
                                }
                                Ok(profile.id)
                            })
                        }),
                    }))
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
    open_with(cx, path, Some(fixture)).await
}

async fn open_with(
    cx: &mut TestAppContext,
    path: &Path,
    fixture: Option<Arc<Mutex<Fixture>>>,
) -> AnyWindowHandle {
    cx.update(|cx| {
        let mut prefs = Preferences::load(Some(path.to_owned()), Some("en-US"));
        if let Some(fixture) = fixture {
            prefs.override_connections(|service| service.inject(Arc::new(fixture)));
        }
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
async fn connections_codex_warns_before_shared_login_and_cancel_does_not_publish(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let (finish, hold) = async_channel::bounded(1);
    let fixture = Arc::new(Mutex::new(Fixture {
        shared_codex: true,
        hold_login: Some(hold),
        ..Default::default()
    }));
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
    click(cx, handle, "connection-submit");
    assert!(fixture.lock().unwrap().login_token.is_none());
    click(cx, handle, "connection-change-codex");
    ui(cx, handle, |window, _| {
        assert_eq!(
            window.find("connection-progress").label(),
            Some("Waiting for browser sign-in")
        );
    });
    click(cx, handle, "connection-stop");
    assert!(
        fixture
            .lock()
            .unwrap()
            .login_token
            .as_ref()
            .unwrap()
            .is_cancelled()
    );
    assert!(finish.try_send(()).is_err());
    assert!(!path.exists());

    click(cx, handle, "connection-add");
    click(cx, handle, "codex");
    click(cx, handle, "connection-submit");
    click(cx, handle, "connection-change-codex");
    assert_eq!(
        fixture.lock().unwrap().profiles[0].provider,
        ProviderId::Codex
    );
    assert!(path.exists());
}

#[gpui_kit::test]
async fn connections_codex_picker_validates_saves_and_restores_native_path(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings.json");
    fs::write(&settings, br#"{"version":2,"language":"en","theme":"dark","light":"light","dark":"dark","connections":{"profiles":[],"selected":null}}"#).unwrap();
    let native = dir.path().join("codex-native");
    let script = dir.path().join("codex-shim");
    // The existing resolver reads a platform magic number, not the whole binary.
    // This fixture deliberately cannot be executed.
    let mut magic = [0; 4];
    fs::File::open(std::env::current_exe().unwrap())
        .unwrap()
        .read_exact(&mut magic)
        .unwrap();
    fs::write(&native, magic).unwrap();
    fs::write(&script, "#!/usr/bin/env node\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for file in [&native, &script] {
            fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    let wanted = native.canonicalize().unwrap();
    let shows_native = |label: Option<&str>| {
        label.is_some_and(|path| {
            !path.starts_with(r"\\?\") && Path::new(path).canonicalize().is_ok_and(|p| p == wanted)
        })
    };
    let handle = open_with(cx, &settings, None).await;
    click(cx, handle, "connection-add");
    click(cx, handle, "codex");
    let pick = |cx: &mut TestAppContext, path: &Path| {
        click(cx, handle, "connection-choose-codex");
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(|options| {
            assert!(options.files && !options.directories && !options.multiple);
            Some(vec![path.to_owned()])
        });
    };

    pick(cx, &native);
    cx.wait_for(handle, Duration::from_secs(2), |window, _| {
        window
            .try_find("connection-codex-path")
            .is_some_and(|path| shows_native(path.label()))
    })
    .await;
    let saved = fs::read(&settings).unwrap();
    let file: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(file["codex_executable"].as_str(), wanted.to_str());

    pick(cx, &script);
    cx.wait_for(handle, Duration::from_secs(2), |window, _| {
        window
            .try_find("connection-feedback")
            .and_then(|item| item.label().map(str::to_owned))
            .is_some_and(|label| label.contains("npm startup script"))
    })
    .await;
    ui(cx, handle, |window, _| {
        assert!(shows_native(window.find("connection-codex-path").label()));
        assert!(window.find("connection-choose-codex").visible());
    });
    assert_eq!(fs::read(&settings).unwrap(), saved);

    click(cx, handle, "settings-cancel");
    let new_handle = open_with(cx, &settings, None).await;
    click(cx, new_handle, "connection-add");
    click(cx, new_handle, "codex");
    cx.wait_for(new_handle, Duration::from_secs(2), |window, _| {
        window
            .try_find("connection-codex-path")
            .is_some_and(|path| shows_native(path.label()))
    })
    .await;
}
