use super::*;
use crate::messages::import as import_messages;

async fn reopen_missing(cx: &mut TestAppContext, h: AnyWindowHandle, file: &Path) {
    act(cx, h, |w, cx| {
        w.press(NEW, cx);
        w.press(OPEN, cx);
    });
    choose_open_path(cx, file);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("missing-media-dialog").is_some()
    })
    .await;
}

#[gpui_kit::test]
async fn missing_clip_is_silent_until_located_and_relink_can_be_undone(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Lead.wav", 48_000, 96_000)).await;
    let audition = |cx: &mut TestAppContext, output: &mut ManualOutput| {
        act(cx, h, |w, cx| {
            seek_ruler(w, cx, 0.);
            w.click("play", cx);
        });
        let sample = render(output, 4096);
        act(cx, h, |w, cx| w.click("stop", cx));
        sample
    };
    let lead = audition(cx, &mut output);
    assert!(lead.abs() > 0.01);
    let bass = signal_wav(dir.path(), "Bass.wav", 48_000, 96_000, Some(4096));
    act(cx, h, |w, cx| {
        drop_files(w, cx, ruler_at(w, 0.), vec![bass.clone()])
    });
    wait_for_clips(cx, h, &view, 2).await;
    let both = audition(cx, &mut output);
    assert!(both > lead);
    let media = cx.update(|cx| view.read(cx).session.media_sources()[1].id());
    let locate = format!("missing-locate-{}", media.get());
    let file = save_untitled(cx, h, dir.path()).await;
    let moved = dir.path().join("Moved.wav");
    fs::rename(&bass, &moved).unwrap();
    reopen_missing(cx, h, &file).await;

    act(cx, h, |w, cx| {
        assert!(w.find("missing-media-dialog").visible());
        assert!(w.find_all("waveform-state").iter().any(|state| {
            state.label()
                == Some(import_messages::UNAVAILABLE.in_locale(crate::messages::Locale::En))
        }));
        w.press("tab", cx);
        assert_eq!(w.find(locate.clone()).focused(), Some(true));
        w.press("escape", cx);
        assert!(w.try_find("missing-media-dialog").is_none());
    });
    assert_eq!(audition(cx, &mut output), lead);
    cx.update(|cx| {
        assert_ne!(
            view.read(cx).audio.as_ref().unwrap().status.state,
            PlaybackState::Fault
        )
    });
    let previous = act(cx, h, |w, cx| {
        w.click("play", cx);
        let previous = w.focused(cx).unwrap();
        w.dispatch_action(Box::new(crate::document::LocateMissingMedia), cx);
        previous
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.find("missing-media-dialog").visible());
        w.press("escape", cx);
        assert!(w.focused(cx).is_some_and(|focus| focus == previous));
        w.click("stop", cx);
    });
    project_menu(
        cx,
        h,
        m::LOCATE_MISSING.in_locale(crate::messages::Locale::En),
    );
    cx.run_until_parked();
    let wrong = wav(dir.path(), "Wrong.wav", 48_000, 48_000);
    act(cx, h, |w, cx| w.click(locate.clone(), cx));
    choose_open_path(cx, &wrong);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("missing-media-error").is_some_and(|error| {
            error
                .label()
                .is_some_and(|label| label.contains("different length"))
        })
    })
    .await;
    cx.update(|cx| assert!(view.read(cx).session.media(media).unwrap().is_offline()));
    act(cx, h, |w, cx| w.click(locate, cx));
    choose_open_path(cx, &moved);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("missing-media-dialog").is_none()
    })
    .await;
    let mut visual = VisualTestContext::from_window(h, cx);
    assert_eq!(visual.window_title().as_deref(), Some("My Song · Unsaved"));
    assert_eq!(audition(cx, &mut output), both);
    act(cx, h, |w, cx| w.press(UNDO, cx));
    assert_eq!(audition(cx, &mut output), lead);
    act(cx, h, |w, cx| w.press(REDO, cx));
    assert_eq!(audition(cx, &mut output), both);
}

#[gpui_kit::test]
async fn search_folder_relinks_matching_files_in_one_undo_step(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let first = wav(dir.path(), "First.wav", 48_000, 96_000);
    let second = wav(dir.path(), "Second.wav", 44_100, 88_200);
    import_at_start(cx, h, &view, first.clone()).await;
    act(cx, h, |w, cx| {
        drop_files(w, cx, ruler_at(w, 0.), vec![second.clone()])
    });
    wait_for_clips(cx, h, &view, 2).await;
    let file = save_untitled(cx, h, dir.path()).await;
    let folder = dir.path().join("Moved");
    let nested = folder.join("Nested");
    fs::create_dir_all(&nested).unwrap();
    fs::rename(&first, nested.join("First.wav")).unwrap();
    fs::rename(&second, folder.join("Second.wav")).unwrap();
    let wrong_folder = dir.path().join("Wrong");
    fs::create_dir(&wrong_folder).unwrap();
    wav(&wrong_folder, "First.wav", 48_000, 48_000);
    let too_deep = wrong_folder.join("a/b/c/d/e/f/g");
    fs::create_dir_all(&too_deep).unwrap();
    fs::copy(nested.join("First.wav"), too_deep.join("First.wav")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&folder, wrong_folder.join("Linked")).unwrap();
    reopen_missing(cx, h, &file).await;

    let search = |cx: &mut TestAppContext, path: &Path| {
        act(cx, h, |w, cx| w.click("missing-search-folder", cx));
        assert!(cx.did_prompt_for_paths());
        assert!(act(cx, h, |w, _| w
            .try_find("missing-media-progress")
            .is_none()));
        cx.simulate_path_prompt_response(|options| {
            assert!(!options.files && options.directories && !options.multiple);
            Some(vec![path.to_path_buf()])
        });
    };
    search(cx, &wrong_folder);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("missing-media-error").is_some_and(|error| {
            error.label() == Some(m::NONE_FOUND.in_locale(crate::messages::Locale::En))
        })
    })
    .await;
    search(cx, &folder);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("missing-media-dialog").is_none()
    })
    .await;
    cx.update(|cx| {
        assert!(
            view.read(cx)
                .session
                .media_sources()
                .iter()
                .all(|source| !source.is_offline())
        )
    });
    act(cx, h, |w, cx| w.press(UNDO, cx));
    cx.update(|cx| {
        assert!(
            view.read(cx)
                .session
                .media_sources()
                .iter()
                .all(|source| source.is_offline())
        )
    });
}
