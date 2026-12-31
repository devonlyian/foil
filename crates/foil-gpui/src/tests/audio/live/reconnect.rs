//! Devices that go away and come back: what keeps sounding, and what waits for the user.

use super::*;

impl Rig {
    fn output_label(&self, cx: &mut TestAppContext) -> String {
        self.read(cx, |app, _| {
            let catalog = &app.audio.as_ref().unwrap().status.catalog;
            catalog.label(&catalog.devices[0].id).unwrap()
        })
    }

    /// Mic on again after the devices were set up once: toolbar button, then consent.
    fn confirm_mic(&mut self, cx: &mut TestAppContext) {
        self.click(cx, "live-mic");
        self.click(cx, "live-mic-confirm");
        self.run(cx, 8);
    }

    fn starts(&self) -> (usize, usize) {
        (self.output.output_starts(), self.output.input_starts())
    }
}

/// Loses the output while playing, by a stream error or only by the refreshed device list.
async fn lose_output_and_pick_again(cx: &mut TestAppContext, stream_error: bool) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, _) = rig.two_songs(cx, dir.path()).await;
    rig.mic_on(cx);
    rig.cue(cx, a);
    // A transient scene, quieter than the saved one.
    let mut scene = rig.read(cx, |app, _| app.live.active.as_ref().unwrap().scene.clone());
    scene.mic_db = -12.;
    let view = rig.view.clone();
    act(cx, rig.h, |w, cx| {
        view.update(cx, |app, cx| app.live_set_scene(scene, w, cx));
    });
    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_A + VOICE_TALK);
    let output = rig.output_label(cx);
    let starts = rig.starts();

    if stream_error {
        rig.output.disconnect_output();
    } else {
        rig.output.set_output_plugged(false);
        rig.click(cx, "live-devices");
        rig.click(cx, "live-devices-refresh");
        rig.click(cx, "live-devices-close");
    }
    rig.hears(cx, 0.);
    assert!(rig.read(cx, |app, cx| {
        app.live.port.is_none()
            && !app.live.playing()
            && !app.live.mic_on()
            && app.live_play_blocked(cx).is_some()
    }));
    assert_eq!(rig.active(cx), Some(a));

    // The same device coming back is not used until it is picked.
    rig.output.set_output_plugged(true);
    rig.click(cx, "live-devices");
    rig.click(cx, "live-devices-refresh");
    rig.click(cx, "live-devices-close");
    rig.click(cx, "live-play");
    rig.key(cx, "space");
    rig.hears(cx, 0.);
    assert_eq!(rig.starts(), starts);

    rig.click(cx, "live-devices");
    choose(cx, rig.h, "live-output-device", &output);
    rig.click(cx, "live-devices-close");
    rig.wait_cued(cx, a);
    rig.hears(cx, 0.);
    assert_eq!(rig.starts(), starts, "picking a device starts nothing");

    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_A);
    rig.confirm_mic(cx);
    rig.hears(cx, BACKING_A + VOICE_TALK);
    assert_eq!(rig.starts(), (starts.0 + 1, starts.1 + 1));
}

#[gpui_kit::test]
async fn live_failed_output_keeps_song_and_scene_and_waits_for_a_new_pick(cx: &mut TestAppContext) {
    lose_output_and_pick_again(cx, true).await;
}

#[gpui_kit::test]
async fn live_unlisted_output_keeps_song_and_scene_and_waits_for_a_new_pick(
    cx: &mut TestAppContext,
) {
    lose_output_and_pick_again(cx, false).await;
}

#[gpui_kit::test]
async fn live_lost_microphone_keeps_the_backing_until_the_mic_is_turned_on_again(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, _) = rig.two_songs(cx, dir.path()).await;
    rig.mic_on(cx);
    rig.cue(cx, a);
    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_A + VOICE_A);
    let starts = rig.starts();

    rig.output.disconnect_input();
    rig.hears(cx, BACKING_A);
    assert!(rig.read(cx, |app, _| {
        app.live.playing() && !app.live.mic_on() && !app.live_needs_output()
    }));
    act(cx, rig.h, |w, _| {
        assert!(label(w, "live-notice").contains("backing track is not affected"));
    });
    // Check every sample through Talk, leaving time to reconnect before the two-second EOF.
    rig.click(cx, "live-talk");
    assert!(
        rig.run(cx, 32)
            .iter()
            .all(|s| (s - BACKING_A).abs() < 0.002)
    );
    rig.click(cx, "live-talk");
    assert_eq!(rig.starts(), starts);

    rig.confirm_mic(cx);
    rig.hears(cx, BACKING_A + VOICE_A);
    assert_eq!(rig.starts(), (starts.0, starts.1 + 1));
}

#[gpui_kit::test]
async fn live_permission_answered_after_output_loss_opens_nothing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, _) = rig.two_songs(cx, dir.path()).await;
    rig.mic_on(cx);
    rig.click(cx, "live-mic");
    rig.cue(cx, a);
    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_A);
    let starts = rig.starts();

    let (send, receive) = async_channel::bounded(1);
    cx.update(|cx| {
        rig.view.update(cx, |app, _| {
            app.live.devices.access = Some(Box::new(move || receive.clone()));
        })
    });
    rig.confirm_mic(cx);
    rig.output.disconnect_output();
    rig.hears(cx, 0.);
    send.try_send(Ok(InputAccess::Ready)).ok();
    rig.hears(cx, 0.);
    assert_eq!(rig.starts(), starts);
    assert!(rig.read(cx, |app, _| !app.live.mic_on()));
}

#[gpui_kit::test]
async fn live_panic_and_leaving_do_not_count_as_a_lost_output(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, _) = rig.two_songs(cx, dir.path()).await;
    rig.cue(cx, a);
    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_A);
    rig.key(cx, "ctrl-shift-.");
    rig.hears(cx, 0.);
    assert!(rig.read(cx, |app, _| !app.live_needs_output()));
    rig.click(cx, "resume-output");

    rig.click(cx, "workspace-arrange");
    rig.click(cx, "workspace-live");
    rig.settle(cx);
    assert!(rig.read(cx, |app, _| app.live.visible && !app.live_needs_output()));
}
