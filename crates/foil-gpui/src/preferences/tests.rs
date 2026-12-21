use std::time::Duration;

use foil_audio::AudioEngine;
use gpui_kit::{
    AnyWindowHandle, App, ElementInputHandler, Focusable, TestAppContext, Window, WindowAppearance,
    prelude::*,
    test::{TestAppContextExt, TestInput, TestWindowExt},
};

use super::{
    Language, Locale, Preferences, Problem, Settings, SettingsWriter, ThemeMode, VERSION,
    read_settings,
};
use crate::{SessionMode, initialize, messages::display_path, tests::open_mode, theme};

fn write_settings(path: &std::path::Path, settings: Settings) -> Result<(), Problem> {
    SettingsWriter {
        path: Some(path.into()),
        ..SettingsWriter::default()
    }
    .appearance(settings)
}

#[test]
fn preferences_system_languages() {
    assert_eq!(Locale::system(Some("ko-KR")), Locale::Ko);
    assert_eq!(Locale::system(Some("KO_kr")), Locale::Ko);
    assert_eq!(Locale::system(Some("en-US")), Locale::En);
    assert_eq!(Locale::system(Some("fr-CA")), Locale::En);
    assert_eq!(Locale::system(None), Locale::En);
}

#[test]
fn preferences_corrupt_and_newer_files_are_not_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    for bytes in [
        b"{".as_slice(),
        format!(
            r#"{{"version":{},"language":"ko","theme":"light","light":"light","dark":"dark"}}"#,
            VERSION + 1
        )
        .as_bytes(),
    ] {
        std::fs::write(&path, bytes).unwrap();
        let loaded = Preferences::load(Some(path.clone()), Some("ko-KR"));
        assert!(matches!(loaded.problem, Some(Problem::Invalid)));
        assert_eq!(loaded.saved, Settings::default());
        assert!(matches!(
            write_settings(
                &path,
                Settings {
                    language: Language::En,
                    theme: ThemeMode::Light
                }
            ),
            Err(Problem::Invalid)
        ));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn preferences_load_legacy_codex_path_without_writing_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let profile = foil_ai::provider::ConnectionProfile::new(
        foil_ai::provider::ProviderId::Codex,
        "My Codex".into(),
        foil_ai::provider::AuthMethod::CodexLogin,
    );
    let input = serde_json::json!({
        "version": 2,
        "language": "ko",
        "theme": "light",
        "light": "light",
        "dark": "dark",
        "codex_executable": "old/codex",
        "connections": { "profiles": [profile], "selected": profile.id }
    });
    std::fs::write(&path, input.to_string()).unwrap();
    let loaded = Preferences::load(Some(path.clone()), Some("en"));
    assert!(loaded.problem.is_none());
    assert_eq!(loaded.saved.language, Language::Ko);
    assert_eq!(loaded.connections.selected(), Some(profile.id));

    write_settings(
        &path,
        Settings {
            language: Language::Ko,
            theme: ThemeMode::Dark,
        },
    )
    .unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(saved["connections"], input["connections"]);
    assert_eq!(saved["theme"], "dark");
    assert!(saved.get("codex_executable").is_none());
}

fn click_menu(window: &mut Window, cx: &mut App, trigger: &'static str, option: &str) {
    window.click(trigger, cx);
    let mut popup = window.within("popup-menu");
    let item = popup.find_by_label(option).path().last().unwrap().clone();
    popup.click(item, cx);
}

fn menu(cx: &mut TestAppContext, handle: AnyWindowHandle, trigger: &'static str, option: &str) {
    cx.update_window(handle, |_, window, cx| {
        click_menu(window, cx, trigger, option)
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
async fn preferences_preview_cancel_apply_and_reload(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Foil/settings.json");
    std::fs::create_dir(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        br#"{"version":1,"language":"system","theme":"dark","light":"light","dark":"dark"}"#,
    )
    .unwrap();
    cx.update(|cx| {
        cx.set_global(Preferences::load(Some(path.clone()), Some("en-US")));
        initialize(cx).unwrap();
    });
    let (handle, _) = open_mode(cx, 640., 480., SessionMode::Demo).await;
    menu(cx, handle, "view", "Settings…");
    menu(cx, handle, "settings-language", "한국어");
    cx.update_window(handle, |_, window, cx| window.click("settings-display", cx))
        .unwrap();
    menu(cx, handle, "settings-theme", "밝게");
    cx.update_window(handle, |_, window, cx| {
        assert_eq!(window.find("settings-dialog").label(), Some("환경설정"));
        assert_eq!(window.find("settings-display").selected(), Some(true));
        assert!(!theme::dark(cx));
        window.click("settings-general-main", cx);
        window.click("settings-language", cx);
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("popup-menu").is_none());
        assert!(window.try_find("settings-dialog").is_some());
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("settings-dialog").is_none());
        assert_eq!(window.find("view").label(), Some("View"));
        assert_eq!(window.find("view").focused(), Some(true));
        assert!(theme::dark(cx));
        assert_eq!(read_settings(&path).unwrap().version, 1);
    })
    .unwrap();
    menu(cx, handle, "view", "Settings…");
    menu(cx, handle, "settings-language", "한국어");
    cx.update_window(handle, |_, window, cx| window.click("settings-display", cx))
        .unwrap();
    menu(cx, handle, "settings-theme", "밝게");
    cx.update_window(handle, |_, window, cx| window.click("settings-apply", cx))
        .unwrap();
    cx.wait_for(handle, Duration::from_secs(1), |_, cx| {
        cx.global::<Preferences>().saved.theme == ThemeMode::Light
    })
    .await;
    cx.update_window(handle, |_, window, cx| {
        assert!(window.find("settings-dialog").visible());
        window.click("settings-cancel", cx);
        assert!(window.try_find("settings-dialog").is_none());
        assert!(!theme::dark(cx));
    })
    .unwrap();
    let reloaded = Preferences::load(Some(path.clone()), Some("en-US"));
    assert_eq!(
        reloaded.saved,
        Settings {
            language: Language::Ko,
            theme: ThemeMode::Light
        }
    );
    assert_eq!(read_settings(&path).unwrap().version, VERSION);
    menu(cx, handle, "view", "설정…");
    cx.update_window(handle, |_, window, cx| {
        assert_eq!(window.find("settings-general-main").selected(), Some(true));
        window.click("settings-display", cx);
        assert_eq!(window.find("settings-theme").label(), Some("테마: 밝게"));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn preferences_save_failure_preserves_draft_and_saved_settings(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    write_settings(&path, Settings::default()).unwrap();
    cx.update(|cx| {
        cx.set_global(Preferences::load(Some(path.clone()), Some("en-US")));
        initialize(cx).unwrap();
    });
    let (handle, _) = open_mode(cx, 640., 480., SessionMode::Demo).await;
    let original = std::fs::read(&path).unwrap();
    let permissions = std::fs::metadata(&path).unwrap().permissions();
    let mut readonly = permissions.clone();
    readonly.set_readonly(true);
    std::fs::set_permissions(&path, readonly).unwrap();
    menu(cx, handle, "view", "Settings…");
    cx.update_window(handle, |_, window, cx| window.click("settings-display", cx))
        .unwrap();
    menu(cx, handle, "settings-theme", "Light");
    cx.update_window(handle, |_, window, cx| {
        assert!(!theme::dark(cx));
        window.click("settings-apply", cx);
    })
    .unwrap();
    cx.wait_for(handle, Duration::from_secs(1), |window, _| {
        window.try_find("settings-problem").is_some()
    })
    .await;
    cx.update_window(handle, |_, window, cx| {
        assert!(theme::dark(cx));
        assert_eq!(window.find("settings-theme").label(), Some("Theme: Light"));
        assert!(
            window
                .find("settings-problem")
                .label()
                .unwrap()
                .contains(&display_path(&path).to_string())
        );
        window.click("settings-general-main", cx);
        assert!(window.find("settings-problem").visible());
        window.click("settings-display", cx);
        assert_eq!(window.find("settings-theme").label(), Some("Theme: Light"));
    })
    .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), original);
    std::fs::set_permissions(&path, permissions).unwrap();
    cx.update_window(handle, |_, window, cx| window.click("settings-confirm", cx))
        .unwrap();
    cx.wait_for(handle, Duration::from_secs(1), |window, _| {
        window.try_find("settings-dialog").is_none()
    })
    .await;
    assert_eq!(read_settings(&path).unwrap().theme, ThemeMode::Light);
}

#[gpui_kit::test]
async fn preferences_quick_theme_saves_the_latest_choice(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    cx.update(|cx| {
        cx.set_global(Preferences::load(Some(path.clone()), Some("en-US")));
        initialize(cx).unwrap();
    });
    let (handle, view) = open_mode(cx, 640., 480., SessionMode::Demo).await;
    menu(cx, handle, "view", "Light theme");
    cx.wait_for(handle, Duration::from_secs(1), |_, cx| !theme::dark(cx))
        .await;
    cx.update_window(handle, |_, _, cx| {
        view.update(cx, |app, cx| {
            app.quick_theme(cx);
            app.quick_theme(cx);
            app.quick_theme(cx);
            assert!(theme::dark(cx));
        });
    })
    .unwrap();
    cx.wait_for(handle, Duration::from_secs(1), |_, cx| {
        let prefs = cx.global::<Preferences>();
        assert!(
            theme::dark(cx),
            "a superseded write changed the displayed theme"
        );
        prefs.writing.is_none()
    })
    .await;
    assert_eq!(read_settings(&path).unwrap().theme, ThemeMode::Dark);
}

#[gpui_kit::test]
async fn preferences_system_appearance_keeps_input_and_panic(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    write_settings(
        &path,
        Settings {
            language: Language::System,
            theme: ThemeMode::System,
        },
    )
    .unwrap();
    cx.update(|cx| {
        cx.set_global(Preferences::load(Some(path), Some("ko-KR")));
        initialize(cx).unwrap();
        Preferences::appearance_changed(WindowAppearance::Light, cx);
    });
    let (engine, mut output) = AudioEngine::with_manual_output(48_000).unwrap();
    let (handle, view) =
        open_mode(cx, 1280., 800., SessionMode::ManualAudio(Box::new(engine))).await;
    let input = cx
        .update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("browser-tab-instruments", cx);
            window.click("browser-search", cx);
            window.input("Track", cx);
            let input = view.read(cx).browser.input.clone();
            let bounds = window.find("search").bounds();
            TestInput::new(ElementInputHandler::new(bounds, input.clone()), window).compose_text(
                None,
                "한",
                Some(1..1),
                cx,
            );
            window.press("ctrl-shift-.", cx);
            assert!(input.read(cx).is_composing());
            assert!(view.read(cx).audio.as_ref().unwrap().status.panic_latched);
            input
        })
        .unwrap();
    cx.update(|cx| Preferences::appearance_changed(WindowAppearance::VibrantDark, cx));
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(theme::dark(cx));
        assert!(input.focus_handle(cx).is_focused(window));
        assert_eq!(input.read(cx).value().as_ref(), "Track한");
        assert!(input.read(cx).is_composing());
        assert!(view.read(cx).audio.as_ref().unwrap().status.panic_latched);
    })
    .unwrap();
    let mut samples = [f32::NAN; 128];
    output.render(&mut samples, 2);
    assert!(samples.iter().all(|&sample| sample == 0.));
}
