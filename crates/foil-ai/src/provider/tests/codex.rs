use std::{env, fs, io::Read as _, path::PathBuf};

use super::*;

fn fixture(
    mode: &str,
) -> (
    tempfile::TempDir,
    PathBuf,
    ConnectionProfile,
    ProviderRegistry,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(mode);
    let trace = dir.path().join(format!("{mode}.trace"));
    fs::write(&path, include_bytes!("codex_fixture.py")).unwrap();
    if mode == "live-0.172.0" {
        fs::write(
            dir.path().join("codex_0_172_handshake.jsonl"),
            include_bytes!("codex_0_172_handshake.jsonl"),
        )
        .unwrap();
    }
    let executable = if cfg!(windows) {
        "python.exe"
    } else {
        "python3"
    };
    let python = env::split_paths(&env::var_os("PATH").unwrap())
        .map(|dir| dir.join(executable))
        .find(|candidate| candidate.is_absolute() && candidate.is_file())
        .expect("Python 3 is required for the deterministic app-server fixture");
    let mut adapter = super::super::codex::Codex::new(RegistryOptions::default());
    adapter.fixture(python, path);
    let p = profile(ProviderId::Codex, AuthMethod::CodexLogin, "selected-model");
    let registry = ProviderRegistry::build(
        vec![p.clone()],
        http::Http::new().unwrap(),
        adapter,
        Arc::new(Store::default()),
    )
    .unwrap();
    (dir, trace, p, registry)
}

#[tokio::test]
async fn provider_codex_reuses_chatgpt_login_and_pages_catalog() {
    let (_dir, trace, p, registry) = fixture("ready");
    assert_eq!(
        registry
            .check_status(p.id, CancellationToken::new())
            .await
            .unwrap(),
        ConnectionStatus::Ready
    );
    let attempt = registry
        .start_codex_login(p.id, CodexAccountChange::Keep)
        .await
        .unwrap();
    assert!(attempt.browser().is_none());
    attempt.wait().await.unwrap();
    let models = registry.models(p.id).await.unwrap();
    assert_eq!(
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["selected-model", "older-model"]
    );
    assert!(models[0].is_default);
    let transcript = fs::read_to_string(trace).unwrap();
    assert_eq!(
        transcript
            .lines()
            .filter(|line| *line == "model/list")
            .count(),
        2
    );
    assert!(!transcript.contains("account/login/start"));
}

#[tokio::test]
async fn provider_codex_0_172_startup_routing_notice_is_not_a_credential_change() {
    let (_dir, trace, p, registry) = fixture("live-0.172.0");
    let generation = registry.connection_generation(p.id).unwrap();
    assert_eq!(
        registry
            .check_status(p.id, CancellationToken::new())
            .await
            .unwrap(),
        ConnectionStatus::Ready
    );
    let attempt = registry
        .start_codex_login(p.id, CodexAccountChange::Keep)
        .await
        .unwrap();
    assert!(attempt.browser().is_none());
    attempt.wait().await.unwrap();
    assert_eq!(registry.models(p.id).await.unwrap()[0].id, "selected-model");
    assert!(generation.is_current());

    let error = registry
        .complete(request(&p), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.action, Action::CodexIsolationUnavailable);
    let transcript = fs::read_to_string(trace).unwrap();
    assert!(transcript.contains("thread/start"));
    assert!(!transcript.contains("turn/start"));
    assert!(!transcript.contains("account/login/start"));
}

#[tokio::test]
async fn provider_codex_login_confirms_exact_id_rechecks_account_and_can_cancel() {
    for (mode, cancel) in [("login", false), ("cancel-login", true)] {
        let (_dir, trace, p, registry) = fixture(mode);
        assert_eq!(
            registry
                .check_status(p.id, CancellationToken::new())
                .await
                .unwrap(),
            ConnectionStatus::LoginRequired
        );
        let attempt = registry
            .start_codex_login(p.id, CodexAccountChange::Keep)
            .await
            .unwrap();
        let browser = attempt.browser().unwrap();
        assert!(browser.url().contains(SECRET));
        assert!(!format!("{browser:?}").contains(SECRET));
        if cancel {
            attempt.cancel();
            let error = attempt.wait().await.unwrap_err();
            assert_eq!(error.action, Action::Cancelled);
            assert!(!format!("{error:?} {error}").contains(SECRET));
        } else {
            attempt.wait().await.unwrap();
        }
        let transcript = fs::read_to_string(trace).unwrap();
        assert_eq!(
            transcript
                .lines()
                .filter(|line| *line == "account/read")
                .count(),
            if cancel { 2 } else { 3 }
        );
        assert_eq!(transcript.contains("account/login/cancel"), cancel);
    }
    let (_dir, trace, p, registry) = fixture("shared");
    let error = registry
        .start_codex_login(p.id, CodexAccountChange::Keep)
        .await
        .err()
        .unwrap();
    assert_eq!(error.action, Action::SharedCodexAccount);
    assert!(
        !fs::read_to_string(trace)
            .unwrap()
            .contains("account/login/start")
    );
}

#[tokio::test]
async fn provider_codex_executable_changes_only_after_validation_and_publication() {
    let (dir, _, p, registry) = fixture("existing");
    let native = dir.path().join("codex-native");
    let script = dir.path().join("codex-shim");
    let mut magic = [0; 4];
    fs::File::open(env::current_exe().unwrap())
        .unwrap()
        .read_exact(&mut magic)
        .unwrap();
    fs::write(&native, magic).unwrap();
    fs::write(&script, "#!/usr/bin/env node\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for path in [&native, &script] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    let old = registry.connection_generation(p.id).unwrap();
    assert_eq!(
        registry
            .set_codex_executable(script, Box::new(|_| panic!("published invalid script")))
            .unwrap_err()
            .action,
        Action::CodexUnavailable,
    );
    assert_eq!(
        registry
            .set_codex_executable(native.clone(), Box::new(|_| Err(SettingsPublishError)))
            .unwrap_err()
            .action,
        Action::SaveSettings,
    );
    assert!(old.is_current());
    let canonical = native.canonicalize().unwrap();
    let (publish, published) = oneshot::channel();
    registry
        .set_codex_executable(
            native,
            Box::new(move |path| {
                publish
                    .send(path.to_owned())
                    .map_err(|_| SettingsPublishError)
            }),
        )
        .unwrap();
    assert_eq!(published.await.unwrap(), canonical);
    assert_eq!(registry.codex_executable().unwrap(), canonical);
    assert!(!old.is_current());
    assert!(registry.connection_generation(p.id).unwrap().is_current());
}

#[tokio::test]
async fn provider_codex_new_profile_is_published_only_after_successful_sign_in() {
    for (mode, cancel) in [("login", false), ("cancel-login", true)] {
        let (_dir, trace, mut candidate, registry) = fixture(mode);
        candidate.id = ConnectionId::new();
        let id = candidate.id;
        let (published, profiles) = oneshot::channel();
        let attempt = registry
            .start_codex_connection(
                candidate,
                CodexAccountChange::Keep,
                Box::new(move |profiles| {
                    published
                        .send(profiles.to_vec())
                        .map_err(|_| SettingsPublishError)
                }),
            )
            .await
            .unwrap();
        assert_eq!(attempt.connection_id(), id);
        if cancel {
            attempt.cancel();
            assert_eq!(attempt.wait().await.unwrap_err().action, Action::Cancelled);
            assert!(profiles.await.is_err());
        } else {
            attempt.wait().await.unwrap();
            assert!(
                profiles
                    .await
                    .unwrap()
                    .iter()
                    .any(|profile| profile.id == id)
            );
        }
        assert_eq!(registry.connection_generation(id).is_ok(), !cancel);
        assert_eq!(
            fs::read_to_string(trace)
                .unwrap()
                .contains("account/login/cancel"),
            cancel
        );
    }
}

#[tokio::test]
async fn provider_codex_must_attest_isolation_before_sending_any_request_text() {
    for (mode, action) in [
        ("missing-isolation", Action::CodexIsolationUnavailable),
        ("exit", Action::Retry),
    ] {
        let (_dir, trace, p, registry) = fixture(mode);
        let generation = registry.connection_generation(p.id).unwrap();
        let error = registry
            .complete(request(&p), CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(error.action, action);
        if mode == "exit" {
            assert!(!generation.is_current());
        }
        let transcript = fs::read_to_string(trace).unwrap();
        assert!(transcript.contains("thread/start"));
        assert!(!transcript.contains("turn/start"));
    }
}

#[tokio::test]
async fn provider_codex_ignores_other_turns_rejects_tools_and_drops_reply_after_account_change() {
    let (_dir, _, p, registry) = fixture("ready");
    let reply = registry
        .complete(request(&p), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(reply.text, "{\"answer\":42}");
    assert_eq!(reply.usage.input_tokens, Some(17));
    for (mode, action) in [
        ("tool", Action::CodexToolDenied),
        ("account-changed", Action::Reconnect),
    ] {
        let (_dir, _, p, registry) = fixture(mode);
        let generation = registry.connection_generation(p.id).unwrap();
        let error = registry
            .complete(request(&p), CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(error.action, action);
        if mode == "account-changed" {
            assert!(!generation.is_current());
        }
    }
}

#[tokio::test]
async fn provider_codex_abort_interrupts_the_turn_and_reaps_the_child() {
    use std::time::Instant;

    let (_dir, trace, p, registry) = fixture("cancel-turn");
    let cancel = CancellationToken::new();
    let pending = {
        let token = cancel.clone();
        tokio::spawn(async move { registry.complete(request(&p), token).await })
    };
    // Wait for the fixture handshake, not a guessed process startup delay.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if fs::read_to_string(&trace).is_ok_and(|trace| trace.contains("turn/start\n")) {
            break;
        }
        assert!(Instant::now() < deadline, "fixture did not start a turn");
        tokio::task::yield_now().await;
    }
    cancel.cancel();
    let error = timeout(Duration::from_secs(3), pending)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(error.action, Action::Cancelled);
    assert!(
        fs::read_to_string(trace)
            .unwrap()
            .contains("turn/interrupt\n")
    );
}
