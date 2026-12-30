use std::{
    io::Write as _,
    path::{Path, PathBuf},
    time::Duration,
};

use foil_audio::AudioEngine;
use foil_extensions::policy::{Capability, Rule, Scope};
use gpui_kit::{
    AnyWindowHandle, App, ElementInputHandler, Entity, Focusable, TestAppContext, Window,
    WindowAppearance,
    prelude::*,
    px, rgb, size,
    test::{TestAppContextExt, TestInput, TestWindowExt},
};

use super::{
    Language, Locale, PackLanguage, Preferences, Problem, Settings, SettingsWriter, ThemeMode,
    VERSION, read_settings,
};
use crate::{
    FoilApp, SessionMode, initialize,
    messages::{display_path, output},
    tests::open_mode,
    theme,
};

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
                    theme: ThemeMode::Light,
                    ..Settings::default()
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
            ..Settings::default()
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
            theme: ThemeMode::Light,
            ..Settings::default()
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
            ..Settings::default()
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

struct PackFile<'a> {
    id: &'a str,
    version: &'a str,
    french: Option<&'a str>,
    dark: Option<&'a str>,
    light: Option<&'a str>,
}

impl Default for PackFile<'_> {
    fn default() -> Self {
        Self {
            id: "studio.colors",
            version: "1.0.0",
            french: None,
            dark: None,
            light: None,
        }
    }
}

impl PackFile<'_> {
    fn write(&self, dir: &Path) -> PathBuf {
        let mut languages = Vec::new();
        let mut themes = Vec::new();
        let mut files = Vec::new();
        if let Some(text) = self.french {
            languages.push(serde_json::json!({"locale": "fr", "path": "messages/fr.json"}));
            files.push(("messages/fr.json", text.to_owned()));
        }
        for (base, colors, path) in [
            ("dark", self.dark, "themes/slate.json"),
            ("light", self.light, "themes/paper.json"),
        ] {
            if let Some(colors) = colors {
                let id = if base == "dark" { "slate" } else { "paper" };
                let label = if base == "dark" { "Slate" } else { "Paper" };
                themes.push(serde_json::json!({"id": id, "label": label, "path": path}));
                files.push((path, format!(r#"{{"base":"{base}","colors":{colors}}}"#)));
            }
        }
        let manifest = serde_json::json!({
            "id": self.id,
            "name": "Studio Colors",
            "version": self.version,
            "apiVersion": 1,
            "contributes": { "languages": languages, "themes": themes },
        });
        files.push(("foil-extension.json", manifest.to_string()));
        let path = dir.join(format!("{}-{}.foil-ext", self.id, self.version));
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for (name, text) in files {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        path
    }
}

struct PackApp {
    dir: tempfile::TempDir,
    handle: AnyWindowHandle,
    view: Entity<FoilApp>,
    _output: foil_audio::ManualOutput,
}

const TIMEOUT: Duration = Duration::from_secs(5);

impl PackApp {
    async fn open(cx: &mut TestAppContext) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let preferences = Self::load(dir.path());
        cx.update(|cx| {
            cx.set_global(preferences);
            initialize(cx).unwrap();
        });
        let (engine, output) = AudioEngine::with_manual_output(48_000).unwrap();
        let (handle, view) =
            open_mode(cx, 1280., 800., SessionMode::ManualAudio(Box::new(engine))).await;
        Self {
            dir,
            handle,
            view,
            _output: output,
        }
    }

    fn load(dir: &Path) -> Preferences {
        Preferences::load(Some(dir.join("settings.json")), Some("en-US"))
            .with_packs(Some(dir.join("extensions")))
    }

    fn act<R>(&self, cx: &mut TestAppContext, act: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        let result = cx
            .update_window(self.handle, |_, window, cx| {
                window.render_frame(cx);
                act(window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        result
    }

    /// Chooses a file on the open Extensions page and waits for its details or a problem.
    async fn choose(&self, cx: &mut TestAppContext, path: PathBuf) {
        self.act(cx, |window, cx| window.click("extensions-install", cx));
        cx.simulate_path_prompt_response(|options| {
            assert!(options.files && !options.directories && !options.multiple);
            Some(vec![path])
        });
        cx.wait_for(self.handle, TIMEOUT, |window, _| {
            window.try_find("extensions-confirm").is_some()
                || window.try_find("extensions-problem").is_some()
        })
        .await;
    }

    async fn install(&self, cx: &mut TestAppContext, path: PathBuf, id: &str) {
        self.choose(cx, path).await;
        self.act(cx, |window, cx| window.click("extensions-confirm", cx));
        let row = format!("extension-{id}");
        cx.wait_for(self.handle, TIMEOUT, |window, _| {
            window.try_find(row.clone()).is_some()
        })
        .await;
    }

    fn open_extensions(&self, cx: &mut TestAppContext) {
        menu(cx, self.handle, "view", "Settings…");
        self.act(cx, |window, cx| window.click("settings-extensions", cx));
    }

    async fn apply(&self, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| window.click("settings-confirm", cx));
        cx.wait_for(self.handle, TIMEOUT, |window, _| {
            window.try_find("settings-dialog").is_none()
        })
        .await;
    }

    fn installed(&self) -> bool {
        self.dir
            .path()
            .join("extensions/studio.colors.foil-ext")
            .exists()
    }
}

#[test]
fn preferences_read_older_versions_and_keep_pack_choices() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    std::fs::write(
        &path,
        r#"{"version":3,"language":"ko","theme":"system","light":"light","dark":"dark"}"#,
    )
    .unwrap();
    let loaded = Preferences::load(Some(path.clone()), Some("en"));
    assert!(loaded.problem.is_none());
    let chosen = Settings {
        language: Language::Pack(PackLanguage {
            pack: "studio.colors".into(),
            locale: "fr".into(),
        }),
        light: Some("studio.colors/paper".into()),
        ..loaded.saved
    };
    write_settings(&path, chosen.clone()).unwrap();
    assert_eq!(
        Preferences::load(Some(path.clone()), Some("en")).saved,
        chosen
    );
    // An older version could not have written a pack choice.
    let older = std::fs::read_to_string(&path)
        .unwrap()
        .replace(&format!("\"version\":{VERSION}"), "\"version\":3");
    std::fs::write(&path, older).unwrap();
    assert!(matches!(read_settings(&path), Err(Problem::Invalid)));
}

#[gpui_kit::test]
async fn preferences_partial_language_pack_falls_back_and_keeps_input(cx: &mut TestAppContext) {
    let app = PackApp::open(cx).await;
    let pack = PackFile {
        french: Some(
            r#"{"transport.play":"Lire","output.muted":"Tout va bien","transport.edit_tempo":"Tempo {bpm}","unknown.key":"?"}"#,
        ),
        ..PackFile::default()
    }
    .write(app.dir.path());
    app.open_extensions(cx);
    app.choose(cx, pack.clone()).await;
    app.act(cx, |window, _| {
        assert_eq!(
            window.find("extensions-source").value(),
            Some("Not verified")
        );
        assert_eq!(window.find("extensions-permissions").value(), Some("None"));
        assert_eq!(
            window.find("extensions-contents").value(),
            Some("1 language")
        );
        assert!(window.try_find("extensions-replaces").is_none());
    });
    // The decision stays in view in the smallest window.
    cx.simulate_window_resize(app.handle, size(px(640.), px(480.)));
    app.act(cx, |window, cx| {
        let install = window.find("extensions-confirm");
        assert!(install.visible() && install.focused() == Some(true));
        window.press("escape", cx);
        assert!(window.try_find("extensions-confirm").is_none());
        assert_eq!(window.find("extensions-install").focused(), Some(true));
    });
    cx.simulate_window_resize(app.handle, size(px(1280.), px(800.)));
    assert!(!app.installed());
    app.install(cx, pack, "studio.colors").await;
    app.act(cx, |window, cx| {
        assert_eq!(window.find("extensions-install").focused(), Some(true));
        // Installing changes nothing by itself.
        assert_eq!(window.find("play").label(), Some("Play"));
        window.click("connections-back", cx);
        assert_eq!(window.find("settings-extensions").focused(), Some(true));
    });
    menu(cx, app.handle, "settings-language", "fr · Studio Colors");
    app.apply(cx).await;
    let input = app.act(cx, |window, cx| {
        assert_eq!(window.find("play").label(), Some("Lire"));
        assert_eq!(window.find("stop").label(), Some("Stop"));
        assert_eq!(window.find("tempo").label(), Some("Tempo 120"));
        window.click("browser-tab-instruments", cx);
        window.click("browser-search", cx);
        window.input("Track", cx);
        let input = app.view.read(cx).browser.input.clone();
        let bounds = window.find("search").bounds();
        TestInput::new(ElementInputHandler::new(bounds, input.clone()), window).compose_text(
            None,
            "한",
            Some(1..1),
            cx,
        );
        window.press("ctrl-shift-.", cx);
        input
    });
    app.act(cx, |window, cx| {
        // Safety copy never comes from a pack.
        assert_eq!(
            output::MUTED.in_locale(Locale::get(cx)),
            output::MUTED.in_locale(Locale::En)
        );
        let back = Settings::default();
        Preferences::request(back, cx);
        window.render_frame(cx);
        assert_eq!(window.find("play").label(), Some("Play"));
        assert!(input.read(cx).is_composing());
        assert_eq!(input.read(cx).value().as_ref(), "Track한");
        assert!(input.focus_handle(cx).is_focused(window));
    });
}

#[gpui_kit::test]
async fn preferences_reload_keeps_the_pack_language(cx: &mut TestAppContext) {
    let app = PackApp::open(cx).await;
    let pack = PackFile {
        french: Some(r#"{"transport.play":"Lire"}"#),
        ..PackFile::default()
    }
    .write(app.dir.path());
    app.open_extensions(cx);
    app.install(cx, pack, "studio.colors").await;
    app.act(cx, |window, cx| window.click("connections-back", cx));
    menu(cx, app.handle, "settings-language", "fr · Studio Colors");
    app.apply(cx).await;
    let reloaded = PackApp::load(app.dir.path());
    assert_eq!(
        crate::messages::transport::PLAY.in_locale(reloaded.resolved_locale()),
        "Lire"
    );
}

#[gpui_kit::test]
async fn preferences_refuse_packs_that_break_text_or_contrast(cx: &mut TestAppContext) {
    let app = PackApp::open(cx).await;
    app.open_extensions(cx);
    let before = app.act(cx, |_, cx| theme::palette(cx).panel);
    for (pack, file, field) in [
        (
            PackFile {
                french: Some(r#"{"transport.edit_tempo":"Tempo {beats}"}"#),
                ..PackFile::default()
            },
            "messages/fr.json",
            "transport.edit_tempo",
        ),
        (
            PackFile {
                version: "1.0.1",
                dark: Some(r##"{"--panel":"#A5A6A7"}"##),
                ..PackFile::default()
            },
            "themes/slate.json",
            "--panel",
        ),
    ] {
        app.choose(cx, pack.write(app.dir.path())).await;
        app.act(cx, |window, cx| {
            let problem = window.find("extensions-problem");
            let label = problem.label().unwrap();
            assert!(label.contains(file) && label.contains(field), "{label}");
            assert!(window.try_find("extensions-confirm").is_none());
            assert_eq!(theme::palette(cx).panel, before);
        });
        assert!(!app.installed());
    }
}

#[gpui_kit::test]
async fn preferences_system_uses_the_theme_assigned_to_each_family(cx: &mut TestAppContext) {
    let app = PackApp::open(cx).await;
    let write = |version| {
        PackFile {
            version,
            dark: Some(r##"{"--bg":"#15171C"}"##),
            light: Some(r##"{"--bg":"#FFFDF7"}"##),
            ..PackFile::default()
        }
        .write(app.dir.path())
    };
    let shows = |cx: &mut TestAppContext, color: u32| {
        app.act(cx, |_, cx| theme::palette(cx).bg == rgb(color).into())
    };
    app.act(cx, |_, cx| {
        Preferences::appearance_changed(WindowAppearance::Dark, cx)
    });
    app.open_extensions(cx);
    app.install(cx, write("1.0.0"), "studio.colors").await;
    app.act(cx, |window, cx| {
        window.click("connections-back", cx);
        window.click("settings-display", cx);
    });
    menu(cx, app.handle, "settings-theme", "System");
    menu(
        cx,
        app.handle,
        "settings-theme-dark",
        "Slate · Studio Colors",
    );
    menu(
        cx,
        app.handle,
        "settings-theme-light",
        "Paper · Studio Colors",
    );
    assert!(shows(cx, 0x15171C));
    app.apply(cx).await;
    app.act(cx, |_, cx| {
        Preferences::appearance_changed(WindowAppearance::Light, cx)
    });
    assert!(shows(cx, 0xFFFDF7));
    app.act(cx, |_, cx| {
        Preferences::appearance_changed(WindowAppearance::Dark, cx)
    });
    assert!(shows(cx, 0x15171C));

    // Removing the pack in use falls back without touching the saved choice, focus or Panic.
    app.act(cx, |window, cx| window.press("ctrl-shift-.", cx));
    let saved = std::fs::read(app.dir.path().join("settings.json")).unwrap();
    app.open_extensions(cx);
    app.act(cx, |window, cx| {
        window.click("extension-remove-studio.colors", cx)
    });
    cx.wait_for(app.handle, TIMEOUT, |window, _| {
        window.try_find("settings-pack-notice").is_some()
    })
    .await;
    assert!(!app.installed());
    app.act(cx, |window, cx| {
        assert_eq!(
            window.find("settings-pack-notice").label(),
            Some("“studio.colors” can’t be used. Foil is using its built-in theme.")
        );
        assert_eq!(window.find("extensions-install").focused(), Some(true));
        assert!(theme::dark(cx) && theme::palette(cx).bg != rgb(0x15171C).into());
        assert!(
            app.view
                .read(cx)
                .audio
                .as_ref()
                .unwrap()
                .status
                .panic_latched
        );
    });
    assert_eq!(
        std::fs::read(app.dir.path().join("settings.json")).unwrap(),
        saved
    );
    app.install(cx, write("1.1.0"), "studio.colors").await;
    assert!(shows(cx, 0x15171C));
    app.act(cx, |window, _| {
        assert!(window.try_find("settings-pack-notice").is_none());
    });
}

fn write_tool(dir: &Path, id: &str) -> PathBuf {
    let manifest = serde_json::json!({
        "id": id,
        "name": "Transpose",
        "version": "1.0.0",
        "apiVersion": 1,
        "main": "main.js",
        "permissions": ["selection.notes.read", "edits.propose"],
        "contributes": { "commands": [{"id": "upOctave", "titleKey": "up"}] },
    });
    let path = dir.join(format!("{id}-tool.foil-ext"));
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    for (name, text) in [
        ("foil-extension.json", manifest.to_string()),
        ("main.js", "export function activate() {}".to_owned()),
        ("l10n/en.json", r#"{"up":"Up an octave"}"#.to_owned()),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    path
}

#[gpui_kit::test]
async fn preferences_extension_tool_consent_leaves_one_step_at_a_time(cx: &mut TestAppContext) {
    let app = PackApp::open(cx).await;
    app.open_extensions(cx);
    app.choose(cx, write_tool(app.dir.path(), "studio.transpose"))
        .await;
    app.act(cx, |window, cx| {
        assert_eq!(
            window.find("extensions-commands").value(),
            Some("Up an octave (studio.transpose/upOctave)")
        );
        assert_eq!(
            window.find("extensions-added-permissions").value(),
            Some("Read selected note IDs\nPropose edits")
        );
        assert!(window.try_find("extensions-allow-existing").is_none());
        // This window can't run tools, so it can't add one.
        assert_eq!(window.find("extensions-confirm").disabled(), Some(true));
        assert_eq!(window.find("extensions-cancel").focused(), Some(true));
        window.click("connections-back", cx);
        assert!(window.try_find("extensions-confirm").is_none());
        assert_eq!(window.find("extensions-install").focused(), Some(true));
        assert_eq!(window.find("extensions-open-folder").disabled(), Some(true));
        window.click("connections-back", cx);
        assert_eq!(window.find("settings-extensions").focused(), Some(true));
    });
}

#[gpui_kit::test]
async fn preferences_extension_tool_shows_what_rules_already_allow(cx: &mut TestAppContext) {
    let app = PackApp::open(cx).await;
    app.view.update(cx, |app, _| {
        app.extensions
            .policy
            .set(&Scope::All, Capability::ReadNotes, Some(Rule::Allow));
    });
    app.open_extensions(cx);
    app.choose(cx, write_tool(app.dir.path(), "studio.transpose"))
        .await;
    app.act(cx, |window, _| {
        assert_eq!(
            window.find("extensions-allowed").value(),
            Some("Up an octave — Read selected note IDs")
        );
        assert!(window.try_find("extensions-allow-existing").is_some());
        assert_eq!(window.find("extensions-confirm").disabled(), Some(true));
    });
}

#[gpui_kit::test]
async fn preferences_extension_tool_cannot_take_a_pack_id(cx: &mut TestAppContext) {
    let app = PackApp::open(cx).await;
    app.open_extensions(cx);
    let pack = PackFile {
        french: Some(r#"{"transport.play":"Lire"}"#),
        ..PackFile::default()
    }
    .write(app.dir.path());
    app.install(cx, pack, "studio.colors").await;
    app.choose(cx, write_tool(app.dir.path(), "studio.colors"))
        .await;
    app.act(cx, |window, _| {
        assert_eq!(
            window.find("extensions-problem").label(),
            Some("Another extension or pack already uses this ID.")
        );
        assert!(window.try_find("extensions-confirm").is_none());
    });
    assert!(app.installed());
}
