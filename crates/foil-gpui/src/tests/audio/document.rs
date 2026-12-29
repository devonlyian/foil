use std::fs;

use foil_project::session::storage;

use super::*;
use crate::messages::project as m;

mod collect;
mod export;
mod midi_file;
mod missing;
mod recording_recovery;
mod recordings;
mod recovery;

pub(super) const NEW: &str = if cfg!(target_os = "macos") {
    "cmd-n"
} else {
    "ctrl-n"
};
pub(super) const OPEN: &str = if cfg!(target_os = "macos") {
    "cmd-o"
} else {
    "ctrl-o"
};
pub(super) const SAVE: &str = if cfg!(target_os = "macos") {
    "cmd-s"
} else {
    "ctrl-s"
};

pub(super) fn choose_save_path(cx: &mut TestAppContext, path: &Path) {
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| Some(path.to_path_buf()));
}

pub(super) fn choose_open_path(cx: &mut TestAppContext, path: &Path) {
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && !options.directories && !options.multiple);
        Some(vec![path.to_path_buf()])
    });
}

pub(super) async fn save_untitled(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    dir: &Path,
) -> PathBuf {
    act(cx, h, |w, cx| w.press(SAVE, cx));
    assert!(act(cx, h, |w, _| w.try_find("project-progress").is_none()));
    choose_save_path(cx, &dir.join("My Song"));
    let file = dir.join("My Song/My Song.foil");
    cx.wait_for(h, TIMEOUT, |w, _| {
        file.is_file() && w.try_find("project-progress").is_none()
    })
    .await;
    file
}

pub(super) fn project_menu(cx: &mut TestAppContext, h: AnyWindowHandle, label: &str) {
    act(cx, h, |w, cx| {
        w.click("project-menu", cx);
        let mut menu = w.within("popup-menu");
        let item = menu.find_by_label(label);
        menu.click(item.path().last().unwrap().clone(), cx);
    });
}

fn play_from_start(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    output: &mut ManualOutput,
) -> Vec<f32> {
    act(cx, h, |w, cx| {
        seek_ruler(w, cx, 0.);
        w.click("play", cx);
    });
    let mut samples = vec![0.; 2 * 108_000];
    for block in samples.chunks_mut(2048) {
        pump(output);
        output.render(block, 2);
    }
    samples
}

#[gpui_kit::test]
async fn save_new_and_open_restore_edits_and_audio_in_the_same_window(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    let track = import_at_start(cx, h, &view, wav(dir.path(), "Lead.wav", 44_100, 88_200)).await;
    act(cx, h, |w, cx| {
        drop_files(
            w,
            cx,
            ruler_at(w, 0.),
            vec![signal_wav(
                dir.path(),
                "Bass.wav",
                48_000,
                96_000,
                Some(4096),
            )],
        );
    });
    wait_for_clips(cx, h, &view, 2).await;
    let lead = cx.update(|cx| view.read(cx).session.clips()[0].id());
    act(cx, h, |w, cx| {
        w.click(format!("timeline-clip-{lead:?}"), cx);
        seek_ruler_beat(w, cx, &view, 2.);
        w.press("alt-x", cx);
        w.simulate_next_frame(cx);
        w.press("alt-right", cx);
        show_mix(w, cx);
        w.click("slider-strip-master-gain", cx);
        w.press("down", cx);
    });
    let master = ChannelId::Master;
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_eq!(session.channels().len(), 3);
        assert_eq!(session.clips().len(), 3);
        let right = session
            .clips()
            .iter()
            .find(|clip| {
                clip.channel() == track && clip.source_time_range().unwrap().start.seconds() == 1.
            })
            .unwrap();
        assert_eq!(right.time_range().unwrap().start.seconds(), 1.125);
        assert_ne!(session.value(Param::Gain(master)), Some(0.));
    });
    let before = play_from_start(cx, h, &mut output);
    assert!(before.iter().any(|sample| sample.abs() > 0.01));
    act(cx, h, |w, cx| {
        w.click("stop", cx);
        mute_master(w, cx);
        assert!(view.read(cx).session.muted(master));
    });
    let expected = cx.update(|cx| view.read(cx).session.to_project_file().unwrap());

    let file = save_untitled(cx, h, dir.path()).await;
    let mut visual = VisualTestContext::from_window(h, cx);
    assert_eq!(visual.window_title().as_deref(), Some("My Song"));
    cx.update(|cx| assert!(!view.read(cx).session.dirty()));
    act(cx, h, |w, cx| w.press(NEW, cx));
    assert!(!cx.has_pending_prompt());
    assert_eq!(visual.window_title().as_deref(), Some("Untitled"));
    cx.update(|cx| {
        let app = view.read(cx);
        assert_eq!(app.session.channels().len(), 1);
        assert!(app.session.clips().is_empty());
        assert!(!app.transport.playing && !app.transport.looping);
    });

    act(cx, h, |w, cx| w.press(OPEN, cx));
    choose_open_path(cx, &file);
    wait_for_clips(cx, h, &view, 3).await;
    assert_eq!(visual.window_title().as_deref(), Some("My Song"));
    cx.update(|cx| {
        let app = view.read(cx);
        assert_eq!(app.session.to_project_file().unwrap(), expected);
        assert!(!app.session.dirty());
        assert!(app.session.history().past().is_empty());
        assert!(app.session.history().future().is_empty());
        assert_eq!(app.selected, track);
        assert_eq!(app.transport.beat, 0.);
        assert!(app.session.muted(master));
    });
    act(cx, h, mute_master);
    let after = play_from_start(cx, h, &mut output);
    assert_eq!(before, after);
}

#[gpui_kit::test]
async fn new_can_cancel_or_discard_and_close_can_save(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let origin = act(cx, h, |w, cx| {
        mute_master(w, cx);
        w.press(NEW, cx);
        view.read(cx).session.origin()
    });
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer(m::CANCEL.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_eq!(session.origin(), origin);
        assert!(session.muted(ChannelId::Master));
    });
    act(cx, h, |w, cx| w.press(NEW, cx));
    cx.simulate_prompt_answer(m::DONT_SAVE.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_ne!(session.origin(), origin);
        assert!(!session.dirty());
        assert!(!session.muted(ChannelId::Master));
    });

    act(cx, h, mute_master);
    let mut visual = VisualTestContext::from_window(h, cx);
    assert!(!visual.simulate_close());
    cx.simulate_prompt_answer(m::SAVE.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    choose_save_path(cx, &dir.path().join("Closing"));
    cx.run_until_parked();
    assert!(dir.path().join("Closing/Closing.foil").is_file());
    assert!(cx.update_window(h, |_, _, _| ()).is_err());
}

#[gpui_kit::test]
async fn save_as_occupied_folder_keeps_existing_document_and_edits(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let occupied = dir.path().join("Other");
    fs::create_dir(&occupied).unwrap();
    fs::write(occupied.join("unrelated.txt"), b"keep me").unwrap();
    let (h, view) = open(cx).await;
    let file = save_untitled(cx, h, dir.path()).await;
    let saved = fs::read(&file).unwrap();
    act(cx, h, mute_master);
    project_menu(cx, h, m::SAVE_AS.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    choose_save_path(cx, &occupied);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("project-status").is_some_and(|status| {
            status
                .label()
                .is_some_and(|label| label.starts_with("Could not save"))
        })
    })
    .await;
    let mut visual = VisualTestContext::from_window(h, cx);
    assert_eq!(visual.window_title().as_deref(), Some("My Song · Unsaved"));
    cx.update(|cx| assert!(view.read(cx).session.dirty()));
    assert!(!occupied.join("Other.foil").exists());
    assert_eq!(fs::read(&file).unwrap(), saved);
}

#[gpui_kit::test]
async fn edits_after_save_snapshot_stay_unsaved(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let file = save_untitled(cx, h, dir.path()).await;
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        w.click("slider-strip-master-gain", cx);
        w.press("down", cx);
        w.press(SAVE, cx);
        assert_eq!(
            w.find("project-progress").label(),
            Some(m::SAVING.in_locale(crate::messages::Locale::En))
        );
        // The save command snapshots synchronously. Keep this edit in the same
        // foreground update so completion cannot run before it.
        mute_master(w, cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("project-progress").is_none())
        .await;
    let saved = foil_project::session::Session::from_project_file(
        storage::read_project(&file).unwrap(),
        file.parent(),
        vec![],
    )
    .unwrap();
    let mut visual = VisualTestContext::from_window(h, cx);
    assert_eq!(visual.window_title().as_deref(), Some("My Song · Unsaved"));
    cx.update(|cx| {
        let master = ChannelId::Master;
        let session = &view.read(cx).session;
        assert!(session.dirty() && session.muted(master));
        assert!(!saved.muted(master));
        assert_eq!(
            saved.value(Param::Gain(master)),
            session.value(Param::Gain(master))
        );
        assert_ne!(saved.value(Param::Gain(master)), Some(0.));
    });
    act(cx, h, |w, cx| w.press(UNDO, cx));
    assert_eq!(visual.window_title().as_deref(), Some("My Song"));
}

#[gpui_kit::test]
async fn bad_project_files_leave_the_current_project_open(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let origin = act(cx, h, |w, cx| {
        mute_master(w, cx);
        view.read(cx).session.origin()
    });
    for (name, content, message) in [
        (
            "notes.txt",
            "",
            m::NOT_PROJECT.in_locale(crate::messages::Locale::En),
        ),
        ("broken.foil", "{", "The project file is damaged"),
        (
            "future.foil",
            r#"{"format":"foil-project","format_version":4294967295}"#,
            "This project needs a newer version of Foil (project format 4294967295)",
        ),
    ] {
        let path = dir.path().join(name);
        fs::write(&path, content).unwrap();
        act(cx, h, |w, cx| w.press(OPEN, cx));
        cx.simulate_prompt_answer(m::DONT_SAVE.in_locale(crate::messages::Locale::En));
        cx.run_until_parked();
        choose_open_path(cx, &path);
        cx.wait_for(h, TIMEOUT, |w, _| {
            w.try_find("project-status")
                .is_some_and(|status| status.label().is_some_and(|label| label.contains(message)))
        })
        .await;
        cx.update(|cx| {
            let session = &view.read(cx).session;
            assert_eq!(session.origin(), origin);
            assert!(session.dirty() && session.muted(ChannelId::Master));
        });
    }
}

#[gpui_kit::test]
async fn save_shortcut_does_not_interrupt_browser_ime(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        show_browser(w, cx);
        w.click("browser-tab-instruments", cx);
        focus_browser_search(w, cx);
        let input = view.read(cx).browser.input.clone();
        let bounds = w.find("search").bounds();
        TestInput::new(ElementInputHandler::new(bounds, input.clone()), w).compose_text(
            None,
            "한",
            Some(1..1),
            cx,
        );
        assert!(input.read(cx).is_composing());
        w.press(SAVE, cx);
        assert!(w.try_find("project-progress").is_none());
        w.press("escape", cx);
        assert!(!input.read(cx).is_composing());
        assert_eq!(w.find("search").focused(), Some(true));
        w.press("escape", cx);
        assert!(w.try_find("search").is_none());
        assert_eq!(w.find("browser-search").focused(), Some(true));
    });
    assert!(!cx.did_prompt_for_new_path());
}

#[gpui_kit::test]
async fn narrow_audio_toolbar_keeps_document_import_and_history_controls_visible(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    cx.update(crate::initialize).unwrap();
    let (engine, _output) = AudioEngine::with_manual_output(48_000).unwrap();
    let (h, view) = open_mode(cx, 640., 480., SessionMode::ManualAudio(Box::new(engine))).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Lead.wav", 48_000, 48_000)).await;
    act(cx, h, |w, _| {
        let size = w.viewport_size();
        for id in ["project-menu", "import-wav", "undo", "redo"] {
            let control = w.find(id);
            let bounds = control.bounds();
            assert!(control.visible(), "{id} is not visible");
            assert!(
                bounds.left() >= px(0.) && bounds.right() <= size.width,
                "{id} is outside the window: {bounds:?}"
            );
            assert!(
                bounds.top() >= px(0.) && bounds.bottom() <= size.height,
                "{id} is outside the window: {bounds:?}"
            );
        }
    });
}
