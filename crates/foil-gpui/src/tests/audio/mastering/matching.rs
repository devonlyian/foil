use foil_project::session::Session;

use super::{
    super::{
        analysis::{analyze, import_tracks},
        effects::{add_insert, add_track, editor_event},
        recording::{apply_setup, menu_item},
        reference::loud,
    },
    *,
};
use crate::messages::recording;

/// The address of the limiter's gain below zero.
const INPUT: u64 = 4;

/// Opens the panel of a song at −23 LUFS with mastering on.
async fn open_loud(
    cx: &mut TestAppContext,
    dir: &Path,
) -> (AnyWindowHandle, Entity<FoilApp>, ManualOutput) {
    let (h, view, output) = open_manual(cx).await;
    import_tracks(cx, h, &view, &[loud(dir, "Loud.wav")]);
    act(cx, h, |w, cx| {
        w.click("mastering", cx);
        w.click(ON, cx);
    });
    cx.run_until_parked();
    (h, view, output)
}

/// The gain above and below zero.
fn gains(cx: &mut TestAppContext, view: &Entity<FoilApp>) -> (f32, f32) {
    (
        value(cx, view, limiter(GAIN)),
        value(cx, view, limiter(INPUT)),
    )
}

async fn assert_measured(cx: &mut TestAppContext, h: AnyWindowHandle, loudness: &str) {
    act(cx, h, |w, cx| w.click("analysis", cx));
    analyze(cx, h).await;
    act(cx, h, |w, cx| {
        let row = w.find(("analysis-row", 0_usize));
        let row = row.label().unwrap();
        let expected = format!("Mastering, {loudness} LUFS");
        assert!(row.starts_with(&expected), "{row}");
        w.click("mastering", cx);
    });
}

/// Nothing runs and nothing is reported.
fn assert_idle(cx: &mut TestAppContext, h: AnyWindowHandle) {
    act(cx, h, |w, _| {
        assert!(w.find(MATCH).visible());
        for id in [
            "mastering-cancel",
            "mastering-progress",
            "mastering-result",
            "mastering-error",
        ] {
            assert!(w.try_find(id).is_none(), "{id}");
        }
    });
}

#[gpui_kit::test]
async fn matching_turns_a_boost_down_and_up_again_and_undo_restores_both_controls(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_loud(cx, dir.path()).await;
    set(cx, h, &view, limiter(GAIN), 10.);
    set(cx, h, &view, Param::MasteringTarget, -30.);
    let before = edits(cx, &view);
    match_target(cx, h).await;
    assert_eq!(edits(cx, &view), before + 1);
    let turned_down = gains(cx, &view);
    assert_eq!(turned_down.0, 0.);
    assert!((turned_down.1 + 7.).abs() <= 0.15, "{turned_down:?}");
    assert_measured(cx, h, "−30.0").await;

    act(cx, h, |w, cx| w.press(UNDO, cx));
    assert_eq!(gains(cx, &view), (10., 0.));
    act(cx, h, |w, cx| w.press(REDO, cx));
    assert_eq!(gains(cx, &view), turned_down);

    set(cx, h, &view, Param::MasteringTarget, -14.);
    match_target(cx, h).await;
    let turned_up = gains(cx, &view);
    assert!((turned_up.0 - 9.).abs() <= 0.15, "{turned_up:?}");
    assert_eq!(turned_up.1, 0.);
    assert_measured(cx, h, "−14.0").await;
    act(cx, h, |w, cx| w.press(UNDO, cx));
    assert_eq!(gains(cx, &view), turned_down);
}

#[gpui_kit::test]
async fn a_song_already_on_target_gets_no_gain(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_loud(cx, dir.path()).await;
    set(cx, h, &view, limiter(GAIN), 5.);
    set(cx, h, &view, limiter(INPUT), -3.);
    set(cx, h, &view, Param::MasteringTarget, -23.);
    match_target(cx, h).await;
    assert_eq!(gains(cx, &view), (0., 0.));
    assert_measured(cx, h, "−23.0").await;
}

#[gpui_kit::test]
async fn matching_stays_under_a_changed_ceiling(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_loud(cx, dir.path()).await;
    set(cx, h, &view, limiter(CEILING), -12.);
    set(cx, h, &view, Param::MasteringTarget, -6.);
    match_target(cx, h).await;
    act(cx, h, |w, cx| {
        assert!(w.find("mastering-shortfall").visible());
        w.click("play", cx);
    });
    let heard = 20. * peak(&mut output).log10();
    assert!((-12.5..=-11.99).contains(&heard), "{heard}");
}

#[gpui_kit::test]
async fn a_cancelled_match_starts_again_from_the_edited_song(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_loud(cx, dir.path()).await;
    set(cx, h, &view, Param::MasteringTarget, -14.);
    act(cx, h, |w, cx| w.click(MATCH, cx));
    act(cx, h, |w, cx| w.click("mastering-cancel", cx));
    set(cx, h, &view, Param::MasteringTarget, -30.);
    let before = edits(cx, &view);
    match_target(cx, h).await;
    cx.run_until_parked();
    assert_eq!(edits(cx, &view), before + 1);
    let (gain, input) = gains(cx, &view);
    assert_eq!(gain, 0.);
    assert!((input + 7.).abs() <= 0.15, "{input}");
}

/// A track with a bypassed plug-in, whose editor can report edits without being hosted.
pub(in crate::tests::audio) fn add_editor(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
) -> (ChannelId, DeviceId) {
    let track = add_track(cx, h, view);
    let device = add_insert(cx, h, view, track, "Editor filter");
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.execute(Command::Bypass(track, device), w, cx)
        });
    });
    (track, device)
}

fn flush_pending(cx: &mut TestAppContext, view: &Entity<FoilApp>) -> bool {
    cx.update(|cx| {
        let audio = view.read(cx).audio.as_ref().unwrap();
        audio.plugin_flush_pending()
    })
}

/// Clicks Match while an open plug-in editor has not answered yet.
fn request_behind_flush(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    device: DeviceId,
) {
    editor_event(cx, h, view, device, b"before");
    act(cx, h, |w, cx| w.click(MATCH, cx));
    assert!(flush_pending(cx, view));
    act(cx, h, |w, _| {
        assert!(w.find("mastering-cancel").visible());
        assert!(w.find("mastering-progress").visible());
        assert!(w.try_find(MATCH).is_none());
    });
}

/// Lets the plug-in host answer, then waits for what follows.
pub(in crate::tests::audio) async fn answer_flush(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    output: &mut ManualOutput,
) {
    for _ in 0..4 {
        pump(output);
        act(cx, h, |w, cx| {
            view.update(cx, |app, cx| app.audio_update(w, cx));
        });
    }
    assert!(!flush_pending(cx, view));
    cx.run_until_parked();
}

async fn interrupt_capture(cx: &mut TestAppContext, interrupt: impl FnOnce(&mut Window, &mut App)) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_loud(cx, dir.path()).await;
    let (_, device) = add_editor(cx, h, &view);
    editor_event(cx, h, &view, device, b"pending");
    act(cx, h, |w, cx| {
        w.click("mastering-listen", cx);
        assert_eq!(label(w, "mastering-listen"), "Cancel");
        assert!(view.read(cx).audio.as_ref().unwrap().plugin_flush_pending());
        view.read(cx).focus.clone().focus(w, cx);
        interrupt(w, cx);
        assert!(w.try_find("mastering-preparing").is_none());
    });
    answer_flush(cx, h, &view, &mut output).await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert!(!app.audition_playing() && !app.transport.playing);
        assert!(w.try_find("mastering-loudness-match").is_none());
        assert!(w.try_find("mastering-listen-error").is_none());
    });
}

#[gpui_kit::test]
async fn space_during_capture_does_not_start_the_song_or_the_audition(cx: &mut TestAppContext) {
    interrupt_capture(cx, |w, cx| w.press("space", cx)).await;
}

#[gpui_kit::test]
async fn stop_during_capture_prevents_a_late_audition(cx: &mut TestAppContext) {
    interrupt_capture(cx, |w, cx| w.click("stop", cx)).await;
}

#[gpui_kit::test]
async fn panic_during_capture_does_not_play_on_resume(cx: &mut TestAppContext) {
    interrupt_capture(cx, |w, cx| {
        w.press("ctrl-shift-.", cx);
        w.click("resume-output", cx);
    })
    .await;
}

#[gpui_kit::test]
async fn cancel_during_capture_prevents_a_late_audition(cx: &mut TestAppContext) {
    interrupt_capture(cx, |w, cx| w.click("mastering-listen", cx)).await;
}

#[gpui_kit::test]
async fn switching_comparisons_while_capturing_only_plays_the_last_request(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_loud(cx, dir.path()).await;
    let (_, device) = add_editor(cx, h, &view);
    act(cx, h, |w, cx| w.click("analysis", cx));
    add_reference(cx, h, &loud(dir.path(), "Reference.wav"));
    editor_event(cx, h, &view, device, b"capture");
    act(cx, h, |w, cx| {
        w.click("reference-listen", cx);
        assert!(w.find("reference-preparing").visible());
        w.click("mastering", cx);
        w.click("mastering-listen", cx);
        assert!(w.find("mastering-preparing").visible());
    });
    answer_flush(cx, h, &view, &mut output).await;
    act(cx, h, |w, cx| {
        assert_eq!(label(w, "mastering-listen"), "Stop");
        w.click("analysis", cx);
        assert_eq!(label(w, "reference-listen"), "Listen");
        assert!(w.try_find("reference-match").is_none());
    });
}

#[gpui_kit::test]
async fn a_match_cancelled_before_the_plug_ins_answer_does_nothing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_loud(cx, dir.path()).await;
    let (_, device) = add_editor(cx, h, &view);
    request_behind_flush(cx, h, &view, device);
    let before = edits(cx, &view);
    act(cx, h, |w, cx| w.click("mastering-cancel", cx));
    assert_idle(cx, h);
    answer_flush(cx, h, &view, &mut output).await;
    assert_idle(cx, h);
    assert_eq!(edits(cx, &view), before);
}

#[gpui_kit::test]
async fn a_restarted_match_replaces_the_one_waiting_for_the_plug_ins(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_loud(cx, dir.path()).await;
    let (_, device) = add_editor(cx, h, &view);
    request_behind_flush(cx, h, &view, device);
    act(cx, h, |w, cx| w.click("mastering-cancel", cx));
    set(cx, h, &view, Param::MasteringTarget, -30.);
    act(cx, h, |w, cx| w.click(MATCH, cx));
    let before = edits(cx, &view);
    answer_flush(cx, h, &view, &mut output).await;
    wait_for_match(cx, h).await;
    act(cx, h, |w, _| {
        let result = label(w, "mastering-result");
        assert!(result.starts_with("−30.0 LUFS"), "{result}");
        assert!(w.try_find("mastering-error").is_none());
    });
    assert_eq!(edits(cx, &view), before + 1);
}

#[gpui_kit::test]
async fn edits_from_a_plug_in_do_not_stop_a_waiting_match(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_loud(cx, dir.path()).await;
    let (_, device) = add_editor(cx, h, &view);
    set(cx, h, &view, Param::MasteringTarget, -30.);
    request_behind_flush(cx, h, &view, device);
    // A flush delivers the captured settings before the UI processes its acknowledgement.
    pump(&mut output);
    editor_event(cx, h, &view, device, b"while waiting");
    answer_flush(cx, h, &view, &mut output).await;
    wait_for_match(cx, h).await;
    act(cx, h, |w, _| {
        assert!(w.find("mastering-result").visible());
        assert!(w.try_find("mastering-error").is_none());
        assert!(w.try_find("mastering-stale").is_none());
    });
    cx.update(|cx| {
        let state = view.read(cx).session.plugin_state(device).unwrap();
        assert_eq!(state.state().as_ref(), b"while waiting");
    });
    assert!((gains(cx, &view).1 + 7.).abs() <= 0.15);
}

#[gpui_kit::test]
async fn an_edit_while_the_plug_ins_answer_stops_the_match(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_loud(cx, dir.path()).await;
    let (_, device) = add_editor(cx, h, &view);
    request_behind_flush(cx, h, &view, device);
    set(cx, h, &view, Param::Gain(ChannelId::Master), -3.);
    let before = edits(cx, &view);
    answer_flush(cx, h, &view, &mut output).await;
    act(cx, h, |w, _| {
        assert!(w.find(MATCH).visible());
        assert!(w.find("mastering-error").visible());
        assert!(w.try_find("mastering-result").is_none());
    });
    assert_eq!(edits(cx, &view), before);
}

fn replace_song(cx: &mut TestAppContext, h: AnyWindowHandle, view: &Entity<FoilApp>) {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.replace_session(Session::empty(), None, w, cx)
        });
    });
}

/// The song that replaced the matched one shows nothing of the request.
fn assert_untouched(cx: &mut TestAppContext, h: AnyWindowHandle, view: &Entity<FoilApp>) {
    act(cx, h, |w, cx| {
        assert!(view.read(cx).session.mastering().is_none());
        if w.try_find(ON).is_none() {
            w.click("mastering", cx);
        }
        w.click(ON, cx);
    });
    assert_idle(cx, h);
    assert_eq!(gains(cx, view), (0., 0.));
}

#[gpui_kit::test]
async fn replacing_the_song_drops_a_match_waiting_for_the_plug_ins(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_loud(cx, dir.path()).await;
    let (_, device) = add_editor(cx, h, &view);
    request_behind_flush(cx, h, &view, device);
    replace_song(cx, h, &view);
    answer_flush(cx, h, &view, &mut output).await;
    assert_untouched(cx, h, &view);
}

#[gpui_kit::test]
async fn replacing_the_song_drops_a_running_match(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_loud(cx, dir.path()).await;
    act(cx, h, |w, cx| w.click(MATCH, cx));
    replace_song(cx, h, &view);
    cx.run_until_parked();
    assert_untouched(cx, h, &view);
}

#[gpui_kit::test]
async fn a_match_of_one_branch_is_not_shown_on_another(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, _) = open_mastered(cx, dir.path()).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    set(cx, h, &view, Param::MasteringTarget, -24.);
    branch_from_original(cx, h, &view).await;
    act(cx, h, |w, cx| w.click("mastering", cx));
    match_target(cx, h).await;
    act(cx, h, |w, cx| {
        assert!(w.find("mastering-result").visible());
        w.click("history", cx);
    });
    switch_branch(cx, h, "main").await;
    act(cx, h, |w, cx| w.click("mastering", cx));
    act(cx, h, |w, _| {
        for id in [
            "mastering-result",
            "mastering-stale",
            "mastering-error",
            "mastering-cancel",
        ] {
            assert!(w.try_find(id).is_none(), "{id}");
        }
    });
    assert_eq!(gains(cx, &view), (0., 0.));
}

#[gpui_kit::test]
async fn switching_branches_during_a_match_cannot_apply_it_to_either_song(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, _) = open_mastered(cx, dir.path()).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    branch_from_original(cx, h, &view).await;
    act(cx, h, |w, cx| {
        w.click("mastering", cx);
        w.click(MATCH, cx);
        assert!(w.find("mastering-cancel").visible());
        w.click("history", cx);
        super::super::history::pick_branch(w, cx, "main");
        w.click("history-switch", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("active-branch").label() == Some("main")
    })
    .await;
    cx.run_until_parked();
    assert_eq!(gains(cx, &view), (0., 0.));
    switch_branch(cx, h, "Quiet").await;
    assert_eq!(gains(cx, &view), (0., 0.));
}

#[gpui_kit::test]
async fn a_match_does_not_start_during_recording(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_manual(cx).await;
    cx.update(|cx| {
        cx.set_global(RecoveryDir(Some(dir.path().into())));
        view.update(cx, |app, _| {
            app.recording.access = Some(Box::new(|| {
                let (send, result) = async_channel::bounded(1);
                send.try_send(Ok(foil_audio::InputAccess::Ready)).unwrap();
                result
            }));
        });
    });
    let track = import_tracks(cx, h, &view, &[loud(dir.path(), "Loud.wav")])[0];
    let arm = format!("header-arm-{track:?}");
    act(cx, h, |w, cx| w.click(arm.clone(), cx));
    act(cx, h, |w, cx| {
        menu_item(w, cx, "input-device", "Manual input (1, 1 ch)")
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| menu_item(w, cx, "input-route", "Mono 1"));
    cx.run_until_parked();
    apply_setup(cx, h);
    act(cx, h, |w, cx| w.click(arm.clone(), cx));
    act(cx, h, |w, cx| {
        w.click("mastering", cx);
        w.click(ON, cx);
    });
    let before = edits(cx, &view);
    act(cx, h, |w, cx| {
        w.click(MATCH, cx);
        assert!(w.find("mastering-cancel").visible());
        w.click("record", cx);
        assert!(view.read(cx).recording_permission_pending());
    });
    cx.run_until_parked();
    assert!(cx.update(|cx| view.read(cx).recording_busy()));
    act(cx, h, |w, _| {
        assert_eq!(
            label(w, "mastering-error"),
            recording::STOP_FIRST.in_locale(Locale::En)
        );
    });
    assert_eq!(gains(cx, &view), (0., 0.));
    assert_eq!(edits(cx, &view), before);
    act(cx, h, |w, cx| w.click(MATCH, cx));
    act(cx, h, |w, _| {
        assert_eq!(
            label(w, "arrange-status"),
            recording::STOP_FIRST.in_locale(Locale::En)
        );
        assert!(w.try_find("mastering-result").is_none());
        assert!(w.try_find("mastering-cancel").is_none());
    });
    assert_eq!(edits(cx, &view), before);
}
