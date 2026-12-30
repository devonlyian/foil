use std::fs;

use foil_project::session::{
    Session, storage,
    versions::{CheckpointId, VersionOp},
};

use super::*;
use crate::document::RecoveryDir;

async fn open_history(
    cx: &mut TestAppContext,
    recovery: &Path,
) -> (AnyWindowHandle, Entity<FoilApp>, ManualOutput) {
    let (h, view, output) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(recovery.to_owned()))));
    choose_view(cx, h, "History").await;
    (h, view, output)
}

pub(super) async fn checkpoint(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    name: &str,
) -> CheckpointId {
    act(cx, h, |w, cx| {
        w.click("history-new-checkpoint", cx);
        w.click("history-name", cx);
        w.input(name, cx);
        w.press("enter", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("history-dialog").is_none())
        .await;
    act(cx, h, |w, cx| {
        assert_eq!(w.find("history-new-checkpoint").focused(), Some(true));
        let checkpoint = view
            .read(cx)
            .session
            .versions()
            .checkpoints()
            .next_back()
            .unwrap();
        assert_eq!(checkpoint.label(), name);
        checkpoint.id()
    })
}

#[gpui_kit::test]
async fn responsive_history_virtualizes_checkpoints_and_scrolls_keyboard_selection(
    cx: &mut TestAppContext,
) {
    use foil_project::session::versions::VersionReason;

    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_history(cx, dir.path()).await;
    let (oldest, newest) = cx.update(|cx| {
        view.update(cx, |app, cx| {
            for ix in 1..=24 {
                let checkpoint = app
                    .session
                    .prepare_version(VersionOp::Checkpoint {
                        label: format!("Version {ix}"),
                        reason: VersionReason::Manual,
                    })
                    .unwrap();
                app.session.commit_version(checkpoint).unwrap();
            }
            cx.notify();
            let book = app.session.versions();
            (
                book.checkpoints().next().unwrap().id(),
                book.checkpoints().next_back().unwrap().id(),
            )
        })
    });
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    act(cx, h, |w, cx| {
        assert!(w.find("history-new-checkpoint").visible());
        assert!(w.find("history-new-branch").visible());
        assert!(w.find("position").visible());
        assert!(w.find(("history-checkpoint-row", newest.get())).visible());
        assert!(
            w.try_find(("history-checkpoint-row", oldest.get()))
                .is_none()
        );
        tab_to(w, cx, "history-checkpoints");
        w.press("end", cx);
        assert!(w.find(("history-checkpoint-row", oldest.get())).visible());
        w.press("enter", cx);
        w.press("escape", cx);
        assert_eq!(w.find("history-checkpoints").focused(), Some(true));
        w.press("home", cx);
        let main = view.read(cx).session.versions().active_branch();
        let row = w.find(("history-branch-row", main.get()));
        assert!(row.visible());
        assert_eq!(row.selected(), Some(true));
        assert!(w.find(("history-checkpoint-row", newest.get())).visible());
    });
}

#[gpui_kit::test]
async fn history_tree_switches_the_branch_chosen_by_keyboard(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_history(cx, dir.path()).await;
    let original = checkpoint(cx, h, &view, "Original").await;
    act(cx, h, |w, cx| {
        w.click(("history-checkpoint-row", original.get()), cx);
        w.click("history-new-branch", cx);
        w.click("history-from-checkpoint", cx);
        w.click("history-name", cx);
        w.input("Alternate", cx);
        w.press("enter", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("history-dialog").is_none())
        .await;
    act(cx, h, |w, cx| {
        assert!(w.try_find("history-merge").is_none());
        tab_to(w, cx, "history-checkpoints");
        w.press("home", cx);
        let alternate = view
            .read(cx)
            .session
            .versions()
            .branches()
            .next_back()
            .unwrap()
            .id();
        let row = w.find(("history-branch-row", alternate.get()));
        assert_eq!(row.selected(), Some(true));
        assert_eq!(row.label(), Some("Alternate · Working copy"));
        assert_eq!(w.find("history-restore").disabled(), Some(true));
        assert!(w.find("history-merge").visible());
        w.press("enter", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("active-branch").label() == Some("Alternate")
    })
    .await;
    act(cx, h, |w, cx| {
        assert_eq!(w.find("history-checkpoints").focused(), Some(true));
        let active = view.read(cx).session.versions().active_branch();
        assert_eq!(
            w.find(("history-branch-row", active.get())).label(),
            Some("Alternate · Working copy · Active")
        );
    });
}

pub(super) fn pick_branch(w: &mut Window, cx: &mut App, name: &str) {
    w.click("history-branch", cx);
    let mut menu = w.within("popup-menu");
    let item = menu.find_by_label(name).path().last().unwrap().clone();
    menu.click(item, cx);
}

fn published(root: &Path) -> Session {
    let file = storage::read_project(&root.join("untitled.foil-recovery")).unwrap();
    Session::from_project_file(file, None, Vec::new()).unwrap()
}

#[gpui_kit::test]
async fn history_checkpoint_branch_switch_restores_view_and_preserves_draft(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_history(cx, dir.path()).await;
    let track = import_at_start(cx, h, &view, wav(dir.path(), "Verse.wav", 48_000, 96_000)).await;
    // An edited song with no checkpoint yet has nothing to be "changed since".
    act(cx, h, |w, _| {
        assert_eq!(
            w.find("history-checkpoint-status").label(),
            Some("No checkpoints yet.")
        );
    });
    let original = checkpoint(cx, h, &view, "Original").await;
    act(cx, h, |w, _| {
        assert_eq!(
            w.find("history-checkpoint-status").label(),
            Some("Matches checkpoint")
        );
    });
    let (main_origin, viewport, loop_region, clip) = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let channel_gain = Param::Gain(track);
            app.execute(Command::Set(channel_gain, -6.), w, cx);
            let clip = app.session.clips()[0].id();
            app.select_clip(clip, w, cx);
            app.time.locate(0., 4.);
            app.seek(1., cx);
            app.set_audio_loop_beats(0., 2., cx);
            app.assistant
                .draft()
                .update(cx, |draft, cx| draft.set_value("Keep the ending", w, cx));
            (
                app.session.origin(),
                app.time.viewport(),
                app.loop_region(),
                clip,
            )
        })
    });
    act(cx, h, |w, cx| {
        w.click("loop", cx);
        w.click(("history-checkpoint-row", original.get()), cx);
        w.click("history-new-branch", cx);
        w.click("history-from-checkpoint", cx);
        w.click("history-name", cx);
        w.input("Quiet", cx);
        w.press("enter", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("history-dialog").is_none())
        .await;
    cx.update(|cx| {
        let app = view.read(cx);
        let branch = app
            .session
            .versions()
            .branches()
            .find(|branch| branch.name() == "Quiet")
            .unwrap();
        assert_eq!(branch.base(), Some(original));
        assert_eq!(app.session.versions().current().name(), "main");
        assert_eq!(app.session.value(Param::Gain(track)), Some(-6.));
    });

    act(cx, h, |w, cx| w.click("play", cx));
    pump(&mut output);
    advance_meter(cx);
    assert!(cx.update(|cx| view.read(cx).transport.playing));
    act(cx, h, |w, cx| pick_branch(w, cx, "Quiet"));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(w.find("active-branch").label(), Some("main"));
        w.click("history-switch", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("active-branch").label() == Some("Quiet")
    })
    .await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert!(!app.transport.playing && !app.transport.looping);
        assert_eq!(app.transport.beat, 0.);
        assert_ne!(app.session.origin(), main_origin);
        assert_eq!(app.selected, track);
        assert_eq!(app.session.value(Param::Gain(track)), Some(0.));
        assert_eq!(
            app.assistant.draft().read(cx).value().as_ref(),
            "Keep the ending"
        );
        w.press("ctrl-shift-.", cx);
        pick_branch(w, cx, "main");
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| w.click("history-switch", cx));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("active-branch").label() == Some("main")
    })
    .await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert_eq!(app.clip_id(), Some(clip));
        assert_eq!(app.time.viewport(), viewport);
        assert_eq!(app.loop_region(), loop_region);
        assert!(app.transport.looping && !app.transport.playing);
        assert!((app.transport.beat - 1.).abs() < 0.01);
        assert!(app.audio.as_ref().unwrap().status.panic_latched);
        w.click("history-undo", cx);
        assert_eq!(view.read(cx).session.value(Param::Gain(track)), Some(0.));
    });
}

#[gpui_kit::test]
async fn automation_branch_switch_restores_the_lane_and_selected_point(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_history(cx, dir.path()).await;
    let track = import_at_start(cx, h, &view, wav(dir.path(), "Lead.wav", 48_000, 96_000)).await;
    let param = Param::Gain(track);
    let lane = format!("automation-lane-{track:?}");
    let original = checkpoint(cx, h, &view, "Unautomated").await;
    act(cx, h, |w, cx| {
        w.click(("history-checkpoint-row", original.get()), cx);
        w.click("history-new-branch", cx);
        w.click("history-from-checkpoint", cx);
        w.click("history-name", cx);
        w.input("Alternate", cx);
        w.press("enter", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("history-dialog").is_none())
        .await;
    act(cx, h, |w, cx| w.click("arrange-automation", cx));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find(lane.clone())
            .is_some_and(|element| element.focused() == Some(true))
    })
    .await;
    act(cx, h, |w, cx| {
        w.press("enter", cx);
        w.press("down", cx);
        assert_eq!(view.read(cx).session.effective_value(param, 0.), Some(-1.));
        pick_branch(w, cx, "Alternate");
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| w.click("history-switch", cx));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("active-branch").label() == Some("Alternate")
    })
    .await;
    act(cx, h, |w, cx| {
        assert!(w.try_find(lane.clone()).is_none());
        assert!(view.read(cx).session.envelope(param).is_none());
        pick_branch(w, cx, "main");
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| w.click("history-switch", cx));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("active-branch").label() == Some("main")
    })
    .await;
    act(cx, h, |w, cx| {
        assert!(w.find(lane.clone()).visible());
        let app = view.read(cx);
        let location = app.time.automation_location().unwrap();
        assert_eq!((location.param, location.selected), (param, Some(0)));
        assert_eq!(app.session.effective_value(param, 0.), Some(-1.));
        tab_to(w, cx, &lane);
        w.press("down", cx);
        assert_eq!(view.read(cx).session.effective_value(param, 0.), Some(-2.));
        assert_eq!(view.read(cx).session.value(param), Some(0.));
    });
}

#[gpui_kit::test]
async fn history_restore_confirms_whole_song_and_has_one_undo(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_history(cx, dir.path()).await;
    let original = checkpoint(cx, h, &view, "Original").await;
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.execute(Command::SetTempo(96), w, cx));
        tab_to(w, cx, "history-checkpoints");
        w.press("home", cx);
        w.press("down", cx);
        w.press("enter", cx);
        assert!(
            w.find("history-dialog")
                .label()
                .unwrap()
                .contains("whole song")
        );
        w.press("escape", cx);
        assert!(w.try_find("history-dialog").is_none());
        assert_eq!(w.find("history-checkpoints").focused(), Some(true));
        assert_eq!(
            view.read(cx).session.tempo().initial_rate().bpm().round() as u16,
            96
        );
        w.press("enter", cx);
        w.click("history-dialog-confirm", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("history-dialog").is_none())
        .await;
    act(cx, h, |w, cx| {
        assert_eq!(
            view.read(cx).session.tempo().initial_rate().bpm().round() as u16,
            120
        );
        assert_eq!(
            view.read(cx).session.versions().current().head(),
            Some(original)
        );
        assert_eq!(
            published(dir.path()).tempo().initial_rate().bpm().round() as u16,
            120
        );
        w.click("history-undo", cx);
        assert_eq!(
            view.read(cx).session.tempo().initial_rate().bpm().round() as u16,
            96
        );
        w.click("history-redo", cx);
        assert_eq!(
            view.read(cx).session.tempo().initial_rate().bpm().round() as u16,
            120
        );
    });
}

#[gpui_kit::test]
async fn history_recovery_write_failure_keeps_current_branch(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_history(cx, dir.path()).await;
    act(cx, h, |w, cx| {
        w.click("history-new-branch", cx);
        w.click("history-name", cx);
        w.input("Alternate", cx);
        w.click("history-dialog-confirm", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("history-dialog").is_none())
        .await;
    let recovery = dir.path().join("untitled.foil-recovery");
    let before = fs::read(&recovery).unwrap();
    let blocked = dir.path().join("not-a-folder");
    fs::write(&blocked, "untouched").unwrap();
    cx.update(|cx| cx.set_global(RecoveryDir(Some(blocked.clone()))));
    act(cx, h, |w, cx| pick_branch(w, cx, "Alternate"));
    cx.run_until_parked();
    act(cx, h, |w, cx| w.click("history-switch", cx));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("project-status").is_some_and(|status| {
            status
                .label()
                .is_some_and(|text| text.contains("version recovery copy"))
        })
    })
    .await;
    assert_eq!(
        cx.update(|cx| view.read(cx).session.versions().current().name().to_owned()),
        "main"
    );
    assert_eq!(fs::read(&recovery).unwrap(), before);
    assert_eq!(fs::read_to_string(blocked).unwrap(), "untouched");
}

#[gpui_kit::test]
async fn history_discards_stale_completion_and_repairs_published_candidate(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_history(cx, dir.path()).await;
    let original = checkpoint(cx, h, &view, "Original").await;
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.execute(Command::SetTempo(96), w, cx);
            app.request_version(VersionOp::Restore(original), w, cx)
                .ok()
                .unwrap();
            // Boundary fault injection: simulate an outside model mutation after a
            // recovery snapshot was queued, before its window callback can run.
            app.execute(Command::SetTempo(88), w, cx);
            assert_eq!(app.session.tempo().initial_rate().bpm().round() as u16, 96);
            app.session.execute(Command::SetTempo(72)).unwrap();
        });
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("project-status").is_some_and(|status| {
            status
                .label()
                .is_some_and(|text| text.contains("The project changed"))
        })
    })
    .await;
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| view.read(cx).session.tempo().initial_rate().bpm().round() as u16),
        72
    );
    let recovered = published(dir.path());
    assert_eq!(recovered.tempo().initial_rate().bpm().round() as u16, 72);
    assert_eq!(recovered.versions().checkpoints().len(), 1);
}
