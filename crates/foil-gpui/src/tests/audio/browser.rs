use super::*;
use foil_audio::PreviewPhase;
use foil_project::time::Time;
use std::fs;

const ADD: &str = if cfg!(target_os = "macos") {
    "cmd-enter"
} else {
    "ctrl-enter"
};
const MIDI: &[u8] = b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk\0\0\0\x13\0\xff\x51\x03\x09\xeb\x10\0\x90\x3c\x60\x30\x80\x3c\0\0\xff\x2f\0";

fn label(path: &Path) -> String {
    crate::messages::display_path(&path.canonicalize().unwrap()).to_string()
}

fn select_file(w: &mut Window, cx: &mut App, label: &str) {
    let at = w.find_by_label(label).bounds().center();
    w.pointer_down(at, MouseButton::Left, cx);
    w.pointer_up(at, MouseButton::Left, cx);
}

async fn browse(cx: &mut TestAppContext, h: AnyWindowHandle, root: &Path, first: &str) {
    act(cx, h, |w, cx| {
        w.press("f9", cx);
        assert!(w.try_find("search").is_none());
        assert_eq!(w.find("browser-search").focused(), Some(true));
        let choose = w.find("browser-choose-folder").bounds();
        let search = w.find("browser-search").bounds();
        assert_eq!(choose.center().y, search.center().y);
        assert!(choose.right() <= search.left());
        w.click("browser-choose-folder", cx);
    });
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files && !options.multiple);
        Some(vec![root.to_path_buf()])
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find_by_label(first).is_some())
        .await;
}

#[gpui_kit::test]
async fn browser_home_keyboard_opens_instruments_and_inserts_once(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    assert!(!cx.did_prompt_for_paths());
    act(cx, h, |w, cx| {
        assert!(w.find("browser-home-instruments").visible());
        assert!(w.try_find("browser-foil-piano").is_none());
        let before = &view.read(cx).session;
        let channel_count = before.channels().len();
        let revision = before.revision();

        w.press("f5", cx);
        w.press("f5", cx);
        assert_eq!(w.find("browser-home-instruments").focused(), Some(true));
        w.press("enter", cx);
        assert!(w.find("browser-foil-piano").visible());
        assert_eq!(view.read(cx).session.revision(), revision);

        for _ in 0..8 {
            if w.find("browser-foil-piano").focused() == Some(true) {
                break;
            }
            w.press("tab", cx);
        }
        assert_eq!(w.find("browser-foil-piano").focused(), Some(true));
        assert_eq!(view.read(cx).session.revision(), revision);
        w.press("enter", cx);
        let app = view.read(cx);
        assert_eq!(app.session.channels().len(), channel_count + 1);
        assert_eq!(app.session.revision(), revision + 1);
        assert!(
            app.session
                .channel(app.selected)
                .unwrap()
                .instrument()
                .is_some()
        );
    });
}

#[gpui_kit::test]
async fn browser_home_file_search_waits_for_a_folder_and_restores_search(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let wanted = label(&wav(dir.path(), "한글.wav", 48_000, 960));
    let other = label(&wav(dir.path(), "Other.wav", 48_000, 960));
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        w.click("browser-home-search", cx);
        let files = crate::messages::browser::FILES.text(cx);
        crate::tests::responsive::select_menu_item(w, cx, files);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("browser-choose-folder")
            .is_some_and(|choose| choose.focused() == Some(true))
    })
    .await;
    assert!(!cx.did_prompt_for_paths());
    act(cx, h, |w, cx| {
        assert!(w.try_find("search").is_none());
        w.press("enter", cx);
    });
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(view.read(cx).browser_root().is_none());
        assert!(w.try_find("search").is_none());
        assert_eq!(w.find("browser-choose-folder").focused(), Some(true));
        w.press("enter", cx);
    });
    cx.simulate_path_prompt_response(|_| Some(vec![dir.path().to_path_buf()]));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("search")
            .is_some_and(|search| search.focused() == Some(true))
            && w.try_find_by_label(&other).is_some()
    })
    .await;
    act(cx, h, |w, cx| w.input("한글", cx));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find_by_label(&wanted).is_some() && w.try_find_by_label(&other).is_none()
    })
    .await;
    act(cx, h, |w, cx| {
        w.press("f5", cx);
        w.press("f5", cx);
        assert_eq!(w.find("search").value(), Some("한글"));
        assert_eq!(w.find("search").focused(), Some(true));
    });
}

#[gpui_kit::test]
async fn browser_local_search_keeps_path_identity_and_preview_is_explicit(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("소리");
    fs::create_dir(&nested).unwrap();
    let first = label(&signal_wav(dir.path(), "한글.WAV", 44_100, 882, Some(8192)));
    let second = label(&signal_wav(&nested, "한글.WAV", 48_000, 960, Some(-8192)));
    let bad = dir.path().join("Bad.wav");
    fs::write(&bad, b"not a wav file").unwrap();
    let bad = label(&bad);
    let deleted = signal_wav(dir.path(), "Deleted.wav", 48_000, 960, Some(8192));
    let deleted_label = label(&deleted);
    #[cfg(unix)]
    let link = {
        let outside = tempfile::tempdir().unwrap();
        let path = signal_wav(outside.path(), "한글.wav", 48_000, 960, Some(8192));
        std::os::unix::fs::symlink(path, dir.path().join("한글-link.wav")).unwrap();
        outside
    };
    let (h, view, mut output) = open_manual(cx).await;
    browse(cx, h, dir.path(), &first).await;
    act(cx, h, |w, cx| {
        assert!(w.try_find_by_label(&second).is_none());
        select_file(w, cx, &label(&nested));
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find_by_label(&second).is_some())
        .await;
    act(cx, h, |w, cx| {
        w.click(
            format!(
                "browser-crumb-{}",
                dir.path().canonicalize().unwrap().display()
            ),
            cx,
        );
        focus_browser_search(w, cx);
        w.input("한글.wav", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find_by_label(&second).is_some() && w.try_find_by_label(&bad).is_none()
    })
    .await;
    act(cx, h, |w, cx| {
        assert!(w.find_by_label(&first).visible());
        assert!(w.find_by_label(&second).visible());
        select_file(w, cx, &first);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("browser-play-preview").is_some()
    })
    .await;
    output.pump();
    let mut pcm = [0.; 256];
    output.render(&mut pcm, 2);
    assert_eq!(pcm, [0.; 256], "selection must not audition");
    act(cx, h, |w, cx| w.click("browser-play-preview", cx));
    output.pump();
    output.render(&mut pcm, 2);
    assert!(
        pcm[128..]
            .iter()
            .all(|&sample| (sample - 0.25).abs() < 0.004)
    );
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.audio_update(w, cx);
            let status = &app.audio.as_ref().unwrap().status;
            let preview = status.preview.as_ref().unwrap();
            assert_eq!(preview.phase, PreviewPhase::Playing);
            assert_eq!(preview.total_frames, 960);
            assert_eq!(status.position(), Time::ZERO);
        })
    });
    act(cx, h, |w, cx| w.press("f5", cx));
    output.render(&mut pcm, 2);
    assert_eq!(pcm, [0.; 256]);
    act(cx, h, |w, cx| w.press("f5", cx));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find_by_label(&second).is_some())
        .await;
    cx.update(|cx| {
        assert_eq!(
            view.read(cx).browser.input.read(cx).value().as_str(),
            "한글.wav"
        )
    });
    act(cx, h, |w, cx| w.click("browser-choose-folder", cx));
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.find_by_label(&first).visible());
        w.click("search", cx);
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-a"
            } else {
                "ctrl-a"
            },
            cx,
        );
        w.press("backspace", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find_by_label(&bad).is_some())
        .await;
    act(cx, h, |w, cx| {
        assert!(w.try_find("search").is_none());
        assert_eq!(w.find("browser-search").focused(), Some(true));
        select_file(w, cx, &bad);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("browser-file-error").is_some()
    })
    .await;
    fs::remove_file(deleted).unwrap();
    act(cx, h, |w, cx| select_file(w, cx, &deleted_label));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("browser-file-error")
            .and_then(|error| error.label().map(str::to_owned))
            .is_some_and(|error| error.contains("Deleted.wav"))
    })
    .await;
    #[cfg(unix)]
    {
        let root = dir.path().canonicalize().unwrap();
        let symlink = crate::messages::display_path(&root.join("한글-link.wav")).to_string();
        act(cx, h, |w, _| {
            assert!(w.try_find_by_label(&symlink).is_none())
        });
        drop(link);
    }
    cx.update(|cx| assert!(view.read(cx).session.history().past().is_empty()));
}

#[gpui_kit::test]
async fn browser_keyboard_and_drop_validate_one_project_edit(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let original = wav(dir.path(), "First.wav", 48_000, 2_000);
    let second = wav(dir.path(), "Second.wav", 48_000, 2_000);
    let midi = dir.path().join("선율.mid");
    fs::write(&midi, MIDI).unwrap();
    let second_label = label(&second);
    let midi_label = label(&midi);
    let (h, view, _) = open_manual(cx).await;
    let track = import_at_start(cx, h, &view, original.clone()).await;
    browse(cx, h, dir.path(), &second_label).await;
    act(cx, h, |w, cx| {
        select_file(w, cx, &second_label);
        w.press(ADD, cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("import-status").is_some_and(|status| {
            status
                .label()
                .is_some_and(|label| label.contains("Second.wav"))
        })
    })
    .await;
    cx.update(|cx| {
        let project = &view.read(cx).session;
        assert_eq!(project.clips().len(), 1);
        assert_eq!(project.history().past().len(), 1);
    });
    act(cx, h, |w, cx| {
        let beat = ruler_at(w, 0.2);
        let lane = w.find(format!("timeline-lane-{track:?}")).bounds();
        let from = w.find_by_label(&second_label).bounds().center();
        w.drag(from, point(beat.x, lane.center().y), cx);
    });
    wait_for_clips(cx, h, &view, 2).await;
    cx.update(|cx| assert_eq!(view.read(cx).session.clips()[1].channel(), track));
    act(cx, h, |w, cx| {
        select_file(w, cx, &midi_label);
        w.press(ADD, cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("confirm-midi-import").is_some()
    })
    .await;
    act(cx, h, |w, cx| {
        let at = ruler_at(w, 0.6);
        drop_files(w, cx, at, vec![original]);
        assert!(w.try_find("import-drop-preview").is_none());
        w.click("confirm-midi-import", cx);
    });
    cx.update(|cx| {
        let project = &view.read(cx).session;
        assert_eq!(project.history().past().len(), 3);
        assert!(project.clips().iter().any(|clip| clip.channel() != track && matches!(clip.material(), Material::Midi(_))));
    });
    act(cx, h, |w, cx| w.press(UNDO, cx));
    cx.update(|cx| {
        let project = &view.read(cx).session;
        assert_eq!(project.clips().len(), 2);
        assert!(project.clips().iter().all(|clip| clip.channel() == track));
    });
}
