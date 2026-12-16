use foil_project::{
    session::{
        Session,
        midi::{MidiClipInput, MidiEdit, MidiOp},
        versions::{VersionOp, VersionReason},
    },
    time::MIDI_PPQ,
};

use super::*;
use crate::{document::RecoveryDir, messages::Locale};

fn advance_autosave(cx: &mut TestAppContext) {
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
}

fn offer_recovery(cx: &mut TestAppContext, h: AnyWindowHandle, file: &Path) {
    act(cx, h, |w, cx| w.press(OPEN, cx));
    assert!(act(cx, h, |w, _| w.try_find("project-progress").is_none()));
    choose_open_path(cx, file);
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    assert!(act(cx, h, |w, _| w.try_find("project-progress").is_none()));
}

#[gpui_kit::test]
async fn autosave_keeps_the_committed_file_and_save_cleans_recovery(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let file = save_untitled(cx, h, dir.path()).await;
    let recovery = storage::recovery_path(&file);
    let saved = fs::read(&file).unwrap();
    act(cx, h, |w, cx| w.click("mix-mute-Master", cx));
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(900));
    cx.run_until_parked();
    assert!(!recovery.exists());
    cx.executor().advance_clock(Duration::from_millis(100));
    cx.run_until_parked();
    assert!(recovery.is_file());
    assert_eq!(fs::read(&file).unwrap(), saved);
    act(cx, h, |w, cx| w.press(SAVE, cx));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("project-progress").is_none())
        .await;
    assert!(!recovery.exists());
    assert_ne!(fs::read(&file).unwrap(), saved);
    cx.update(|cx| assert!(!view.read(cx).session.dirty()));
}

#[gpui_kit::test]
async fn project_recovery_can_be_canceled_recovered_discarded_or_ignored(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let file = save_untitled(cx, h, dir.path()).await;
    let recovery = storage::recovery_path(&file);
    let saved = fs::read(&file).unwrap();
    act(cx, h, |w, cx| w.click("mix-mute-Master", cx));
    advance_autosave(cx);
    let backup = fs::read(&recovery).unwrap();
    act(cx, h, |w, cx| w.press(NEW, cx));
    cx.simulate_prompt_answer(m::DONT_SAVE.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    assert!(!recovery.exists());
    fs::write(&recovery, &backup).unwrap();
    let origin = cx.update(|cx| view.read(cx).session.origin());

    offer_recovery(cx, h, &file);
    cx.simulate_prompt_answer(m::CANCEL.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| view.read(cx).session.origin()), origin);
    assert_eq!(fs::read(&recovery).unwrap(), backup);

    offer_recovery(cx, h, &file);
    cx.simulate_prompt_answer(m::RECOVER.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    let mut visual = VisualTestContext::from_window(h, cx);
    assert_eq!(visual.window_title().as_deref(), Some("My Song · Unsaved"));
    cx.update(|cx| assert!(view.read(cx).session.muted(ChannelId::Master)));
    assert_eq!(fs::read(&file).unwrap(), saved);

    act(cx, h, |w, cx| w.press(NEW, cx));
    cx.simulate_prompt_answer(m::DONT_SAVE.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    assert!(!recovery.exists());
    fs::write(&recovery, backup).unwrap();
    offer_recovery(cx, h, &file);
    cx.simulate_prompt_answer(m::DISCARD.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    assert!(!recovery.exists());
    assert_eq!(visual.window_title().as_deref(), Some("My Song"));
    cx.update(|cx| assert!(!view.read(cx).session.muted(ChannelId::Master)));

    fs::write(&recovery, b"{").unwrap();
    let bad = recovery.with_extension("foil-recovery.bad");
    fs::write(&bad, b"previous damaged recovery").unwrap();
    offer_recovery(cx, h, &file);
    cx.simulate_prompt_answer(m::RECOVER.in_locale(crate::messages::Locale::En));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("project-status").is_some_and(|status| {
            status.label()
                == Some(m::recovery_damaged(crate::messages::Locale::En, "My Song").as_str())
        })
    })
    .await;
    assert_eq!(fs::read(&bad).unwrap(), b"{");
    assert!(!recovery.exists());
    assert_eq!(visual.window_title().as_deref(), Some("My Song"));
    assert!(!cx.update(|cx| view.read(cx).session.dirty()));
    act(cx, h, |w, cx| w.click("mix-mute-Master", cx));
    advance_autosave(cx);
    assert!(storage::read_project(&recovery).is_ok());
    assert_eq!(fs::read(&bad).unwrap(), b"{");
}

#[gpui_kit::test]
async fn damaged_recovery_is_protected_when_it_cannot_be_moved(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, _) = open(cx).await;
    let file = save_untitled(cx, h, dir.path()).await;
    let recovery = storage::recovery_path(&file);
    fs::write(&recovery, b"{").unwrap();
    fs::create_dir(recovery.with_extension("foil-recovery.bad")).unwrap();

    offer_recovery(cx, h, &file);
    cx.simulate_prompt_answer(m::RECOVER.in_locale(crate::messages::Locale::En));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("project-status").is_some_and(|status| {
            status
                .label()
                .is_some_and(|label| label.contains("Could not move the recovery file aside"))
        })
    })
    .await;
    act(cx, h, |w, cx| w.click("mix-mute-Master", cx));
    advance_autosave(cx);
    assert_eq!(fs::read(&recovery).unwrap(), b"{");
    act(cx, h, |w, cx| w.press(UNDO, cx));
    advance_autosave(cx);
    assert_eq!(fs::read(&recovery).unwrap(), b"{");
}

#[gpui_kit::test]
async fn canceled_open_keeps_the_current_recovery_continuously(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let file = save_untitled(cx, h, dir.path()).await;
    let recovery = storage::recovery_path(&file);
    act(cx, h, |w, cx| w.click("mix-mute-Master", cx));
    advance_autosave(cx);
    let old_recovery = fs::read(&recovery).unwrap();

    act(cx, h, |w, cx| w.press(OPEN, cx));
    cx.simulate_prompt_answer(m::DONT_SAVE.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    assert!(cx.did_prompt_for_paths());
    assert_eq!(fs::read(&recovery).unwrap(), old_recovery);
    cx.simulate_path_prompt_response(|_| None);
    advance_autosave(cx);
    assert_eq!(fs::read(&recovery).unwrap(), old_recovery);
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert!(session.dirty() && session.muted(ChannelId::Master));
    });

    act(cx, h, |w, cx| w.press(OPEN, cx));
    cx.simulate_prompt_answer(m::DONT_SAVE.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    choose_open_path(cx, &file);
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert!(!recovery.exists());
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert!(!session.dirty() && !session.muted(ChannelId::Master));
    });
}

#[gpui_kit::test]
async fn discard_still_opens_the_saved_project_if_recovery_deletion_fails(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let file = save_untitled(cx, h, dir.path()).await;
    let recovery = storage::recovery_path(&file);
    fs::write(&recovery, b"recovery").unwrap();
    act(cx, h, |w, cx| w.press(NEW, cx));

    offer_recovery(cx, h, &file);
    fs::remove_file(&recovery).unwrap();
    fs::create_dir(&recovery).unwrap();
    cx.simulate_prompt_answer(m::DISCARD.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).project_name(), "My Song");
        let status = w.find("project-status");
        assert!(
            status
                .label()
                .unwrap()
                .starts_with("Could not discard the recovery file:")
        );
    });
}

#[gpui_kit::test]
async fn save_as_cleans_stale_recovery_at_the_destination(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, _) = open(cx).await;
    let destination = save_untitled(cx, h, dir.path()).await;
    let stale = storage::recovery_path(&destination);
    let source = storage::save_project(
        storage::read_project(&destination).unwrap(),
        storage::SaveTarget::New(dir.path().join("Source")),
    )
    .unwrap();
    act(cx, h, |w, cx| w.press(OPEN, cx));
    choose_open_path(cx, &source);
    cx.run_until_parked();

    act(cx, h, |w, cx| w.click("mix-mute-Master", cx));
    advance_autosave(cx);
    let current = storage::recovery_path(&source);
    assert!(current.exists());
    fs::write(&stale, b"stale destination recovery").unwrap();
    project_menu(cx, h, m::SAVE_AS.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    choose_save_path(cx, destination.parent().unwrap());
    cx.wait_for(h, TIMEOUT, |w, _| {
        !current.exists() && !stale.exists() && w.try_find("project-progress").is_none()
    })
    .await;
    let mut visual = VisualTestContext::from_window(h, cx);
    assert_eq!(visual.window_title().as_deref(), Some("My Song"));
}

#[gpui_kit::test]
async fn untitled_recovery_restores_an_unsaved_project_and_save_as_cleans_it(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().to_path_buf()))));
    let recovery = dir.path().join("untitled.foil-recovery");
    act(cx, h, |w, cx| w.click("mix-mute-Master", cx));
    advance_autosave(cx);
    let backup = fs::read(&recovery).unwrap();
    act(cx, h, |w, cx| w.press(NEW, cx));
    cx.simulate_prompt_answer(m::DONT_SAVE.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    assert!(!recovery.exists());
    fs::write(&recovery, backup).unwrap();
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.offer_startup_recovery(w, cx))
    });
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    assert!(act(cx, h, |w, _| w.try_find("project-progress").is_none()));
    cx.simulate_prompt_answer(m::RECOVER.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    let mut visual = VisualTestContext::from_window(h, cx);
    assert_eq!(visual.window_title().as_deref(), Some("Untitled · Unsaved"));
    cx.update(|cx| assert!(view.read(cx).session.muted(ChannelId::Master)));
    save_untitled(cx, h, dir.path()).await;
    assert!(!recovery.exists());
}

#[gpui_kit::test]
async fn untitled_recovery_repaints_the_inactive_window_without_input(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let edit = MidiEdit::new(
        &session,
        vec![MidiOp::AddTrack {
            name: "Recovered piano".into(),
            clips: vec![MidiClipInput::new(
                "Recovered clip",
                0,
                4 * MIDI_PPQ,
                Vec::new(),
                Vec::new(),
            )],
        }],
    );
    session.execute(Command::Midi(edit)).unwrap();
    let checkpoint = session
        .prepare_version(VersionOp::Checkpoint {
            label: "Original".into(),
            reason: VersionReason::Manual,
        })
        .unwrap();
    session.commit_version(checkpoint).unwrap();
    let clip = &session.clips()[0];
    let header = format!("header-name-{:?}", clip.channel());
    let clip = format!("timeline-clip-{:?}", clip.id());
    storage::write_recovery(
        session.to_project_file().unwrap(),
        &dir.path().join("untitled.foil-recovery"),
        None,
    )
    .unwrap();

    let (h, view) = open(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().to_path_buf()))));
    let mut visual = VisualTestContext::from_window(h, cx);
    visual.deactivate_window();
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.offer_startup_recovery(w, cx))
    });
    cx.run_until_parked();
    assert_eq!(
        cx.pending_prompt()
            .as_ref()
            .map(|(title, _)| title.as_str()),
        Some(m::RECOVER_UNTITLED.in_locale(Locale::En))
    );
    assert_eq!(visual.window_title().as_deref(), Some("Untitled"));
    cx.update_window(h, |_, w, _| {
        assert!(!w.is_window_active());
        assert!(w.try_find(header.clone()).is_none());
        assert!(w.try_find(clip.clone()).is_none());
    })
    .unwrap();

    cx.simulate_prompt_answer(m::RECOVER.in_locale(Locale::En));
    cx.run_until_parked();

    // Inspect the frame already produced by recovery; act() would force a redraw.
    cx.update_window(h, |_, w, _| {
        assert!(!w.is_window_active());
        let header = w.find(header);
        assert!(header.visible());
        assert_eq!(header.label(), Some("Recovered piano"));
        let clip = w.find(clip);
        assert!(clip.visible());
        assert_eq!(clip.label(), Some("Recovered clip"));
    })
    .unwrap();
    assert_eq!(visual.window_title().as_deref(), Some("Untitled · Unsaved"));
}

#[gpui_kit::test]
async fn dont_save_new_proceeds_if_the_recovery_directory_is_a_file(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let not_a_folder = dir.path().join("recovery");
    fs::write(&not_a_folder, b"keep me").unwrap();
    cx.update(|cx| cx.set_global(RecoveryDir(Some(not_a_folder.clone()))));
    act(cx, h, |w, cx| w.click("mix-mute-Master", cx));
    advance_autosave(cx);
    act(cx, h, |w, cx| w.press(NEW, cx));
    cx.simulate_prompt_answer(m::DONT_SAVE.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();

    let mut visual = VisualTestContext::from_window(h, cx);
    assert_eq!(visual.window_title().as_deref(), Some("Untitled"));
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert!(!session.dirty());
        assert!(session.clips().is_empty());
        assert!(!session.muted(ChannelId::Master));
    });
    assert_eq!(fs::read(not_a_folder).unwrap(), b"keep me");
}

#[gpui_kit::test]
async fn autosave_failure_reports_without_losing_edits_and_demo_never_writes(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let not_a_folder = dir.path().join("recovery");
    fs::write(&not_a_folder, b"keep me").unwrap();
    cx.update(|cx| cx.set_global(RecoveryDir(Some(not_a_folder.clone()))));
    act(cx, h, |w, cx| w.click("mix-mute-Master", cx));
    advance_autosave(cx);
    let status = act(cx, h, |w, _| {
        w.find("project-status").label().unwrap().to_owned()
    });
    assert!(status.starts_with("Autosave failed"));
    act(cx, h, |w, cx| w.click("mix-mute-Master", cx));
    advance_autosave(cx);
    act(cx, h, |w, cx| {
        assert_eq!(w.find("project-status").label(), Some(status.as_str()));
        let session = &view.read(cx).session;
        assert!(session.dirty());
        assert!(!session.muted(ChannelId::Master));
    });
    assert_eq!(fs::read(not_a_folder).unwrap(), b"keep me");

    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().to_path_buf()))));
    let (demo, _) = open_mode(cx, 1280., 800., SessionMode::Demo).await;
    act(cx, demo, |w, cx| w.click("mix-mute-Master", cx));
    advance_autosave(cx);
    assert!(!dir.path().join("untitled.foil-recovery").exists());
}
