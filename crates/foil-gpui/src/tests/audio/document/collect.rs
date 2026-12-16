use super::*;
use crate::import::check_file;

#[gpui_kit::test]
async fn collection_keeps_originals_and_makes_the_project_portable(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    let lead = wav(dir.path(), "Lead.wav", 48_000, 96_000);
    let bass = signal_wav(dir.path(), "Bass.wav", 44_100, 88_200, Some(4096));
    import_at_start(cx, h, &view, lead.clone()).await;
    for (index, path) in [&lead, &bass].into_iter().enumerate() {
        act(cx, h, |w, cx| {
            drop_files(w, cx, ruler_at(w, 0.), vec![path.clone()])
        });
        wait_for_clips(cx, h, &view, 2 + index).await;
    }
    let expected = play_from_start(cx, h, &mut output);
    assert!(expected.iter().any(|sample| sample.abs() > 0.01));
    act(cx, h, |w, cx| w.click("stop", cx));
    let originals = [&lead, &bass].map(|path| fs::read(path).unwrap());
    let saved = save_untitled(cx, h, dir.path()).await;
    let project_dir = saved.parent().unwrap();
    let media_dir = project_dir.join(storage::MEDIA_DIR);
    project_menu(cx, h, m::COLLECT.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    assert!(act(cx, h, |w, _| w.try_find("project-progress").is_none()));
    let mut copies = fs::read_dir(&media_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    copies.sort();
    assert_eq!(copies.len(), 2);
    for (name, stem) in copies.iter().zip(["Bass-", "Lead-"]) {
        let hash = name
            .strip_prefix(stem)
            .unwrap()
            .strip_suffix(".wav")
            .unwrap();
        assert_eq!(hash.len(), 8);
        assert!(hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
    assert_eq!(
        [&lead, &bass].map(|path| fs::read(path).unwrap()),
        originals
    );
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert!(!session.dirty());
        assert!(
            session
                .media_sources()
                .iter()
                .all(|source| storage::is_collected(
                    &project_dir.canonicalize().unwrap(),
                    source.fingerprint().path()
                ))
        );
    });

    act(cx, h, |w, cx| w.press(UNDO, cx));
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert!(session.dirty());
        for (source, path) in session.media_sources().iter().zip([&lead, &bass]) {
            assert_eq!(source.fingerprint().path(), path.canonicalize().unwrap());
        }
    });
    assert_eq!(fs::read_dir(&media_dir).unwrap().count(), 2);
    act(cx, h, |w, cx| w.press(NEW, cx));
    cx.simulate_prompt_answer(m::DONT_SAVE.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    let moved = dir.path().join("Relocated");
    fs::rename(project_dir, &moved).unwrap();
    fs::remove_file(lead).unwrap();
    fs::remove_file(bass).unwrap();
    let reopened = moved.join(saved.file_name().unwrap());
    let project = storage::read_project(&reopened).unwrap();
    let resolved = project.resolve_media(Some(&moved), |path| {
        assert!(path.starts_with(moved.join(storage::MEDIA_DIR)));
        check_file(path).ok()
    });
    assert_eq!(resolved.into_iter().flatten().count(), 2);
    act(cx, h, |w, cx| w.press(OPEN, cx));
    choose_open_path(cx, &reopened);
    wait_for_clips(cx, h, &view, 3).await;
    assert!(act(cx, h, |w, _| w
        .try_find("missing-media-dialog")
        .is_none()));
    assert_eq!(play_from_start(cx, h, &mut output), expected);
}

#[gpui_kit::test]
async fn failed_collection_leaves_the_links_history_and_committed_file_alone(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let path = wav(dir.path(), "Lead.wav", 48_000, 96_000);
    import_at_start(cx, h, &view, path.clone()).await;
    let file = save_untitled(cx, h, dir.path()).await;
    let before = fs::read(&file).unwrap();
    let media = file.parent().unwrap().join(storage::MEDIA_DIR);
    fs::write(&media, b"keep me").unwrap();
    project_menu(cx, h, m::COLLECT.in_locale(crate::messages::Locale::En));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("project-status").is_some_and(|status| {
            status
                .label()
                .is_some_and(|label| label.starts_with("Could not collect Lead.wav:"))
        })
    })
    .await;
    assert_eq!(fs::read(&media).unwrap(), b"keep me");
    assert_eq!(fs::read(&file).unwrap(), before);
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_eq!(session.history().past().len(), 1);
        assert_eq!(
            session.media_sources()[0].fingerprint().path(),
            path.canonicalize().unwrap()
        );
        assert!(!session.dirty());
    });
}

#[gpui_kit::test]
async fn collection_does_not_relink_or_save_after_concurrent_edit(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let path = wav(dir.path(), "Lead.wav", 48_000, 96_000);
    import_at_start(cx, h, &view, path.clone()).await;
    let file = save_untitled(cx, h, dir.path()).await;
    let before = fs::read(&file).unwrap();
    act(cx, h, |w, cx| {
        // GPUI cannot apply the copy result before this foreground update ends.
        view.update(cx, |app, cx| app.collect_media(w, cx));
        w.click("mix-mute-Master", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("project-status").is_some_and(|status| {
            status
                .label()
                .is_some_and(|label| label.contains("The project changed"))
        })
    })
    .await;
    assert_eq!(fs::read(&file).unwrap(), before);
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_eq!(
            session.media_sources()[0].fingerprint().path(),
            path.canonicalize().unwrap()
        );
        assert!(session.dirty() && session.muted(ChannelId::Master));
    });
}
