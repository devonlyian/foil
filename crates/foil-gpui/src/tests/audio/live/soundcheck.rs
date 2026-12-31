//! The soundcheck of the device panel: it only watches running audio, and a run that could not
//! measure everything or outlived its setup never reads as a pass.

use super::*;

const QUICK: &str = "live-soundcheck-quick";
const ENDURANCE: &str = "live-soundcheck-endurance";
const CANCEL: &str = "live-soundcheck-cancel";

/// Tall enough that the whole report is on screen.
fn open_panel(rig: &mut Rig, cx: &mut TestAppContext) {
    cx.simulate_window_resize(rig.h, size(px(1280.), px(2000.)));
    cx.run_until_parked();
    rig.click(cx, "live-devices");
    rig.settle(cx);
    rig.click(cx, "live-device-check");
}

fn disabled(rig: &Rig, cx: &mut TestAppContext, id: &'static str) -> bool {
    act(cx, rig.h, |w, _| w.find(id).disabled() == Some(true))
}

fn shown(rig: &Rig, cx: &mut TestAppContext, id: &'static str) -> bool {
    act(cx, rig.h, |w, _| w.try_find(id).is_some())
}

fn text(rig: &Rig, cx: &mut TestAppContext, id: &str) -> String {
    act(cx, rig.h, |w, _| label(w, id))
}

/// A playing song with the mic on and the panel open.
async fn performing(rig: &mut Rig, cx: &mut TestAppContext, dir: &Path) {
    let (a, _) = rig.two_songs(cx, dir).await;
    rig.mic_on(cx);
    rig.cue(cx, a);
    rig.click(cx, "live-play");
    rig.run(cx, 16);
    open_panel(rig, cx);
}

/// Ten seconds of performance, with control turns often enough to keep the backing fed.
fn perform_ten_seconds(rig: &mut Rig, cx: &mut TestAppContext) {
    let mut out = [0.; BLOCK * 2];
    let blocks = 10 * RATE as usize / BLOCK + 64;
    for block in 0..blocks {
        let capture_ns = rig.captured * 1_000_000_000 / u64::from(RATE);
        rig.output.capture_at(&[MIC; BLOCK], 1, capture_ns);
        rig.captured += BLOCK as u64;
        rig.output.render(&mut out, 2);
        if block % 8 == 7 {
            rig.settle(cx);
        }
    }
    rig.settle(cx);
}

#[gpui_kit::test]
async fn live_soundcheck_needs_a_song_and_mic_and_opens_no_device(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, _) = rig.two_songs(cx, dir.path()).await;
    open_panel(&mut rig, cx);

    for prepared in [false, true] {
        if prepared {
            rig.cue(cx, a);
        }
        let reason = text(&rig, cx, "live-soundcheck-blocked");
        assert!(
            reason.contains(if prepared { "mic on" } else { "song" }),
            "{reason}"
        );
        for id in [QUICK, ENDURANCE] {
            assert!(disabled(&rig, cx, id));
            rig.click(cx, id);
        }
        rig.run(cx, 8);
        assert!(!shown(&rig, cx, "live-soundcheck-state"));
    }
    assert_eq!(
        (rig.output.output_starts(), rig.output.input_starts()),
        (0, 0)
    );
}

#[gpui_kit::test]
async fn live_soundcheck_cancels_and_never_passes_unmeasured_timing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    performing(&mut rig, cx, dir.path()).await;

    rig.click(cx, QUICK);
    rig.run(cx, 8);
    assert!(shown(&rig, cx, "live-soundcheck-progress"));
    assert!(disabled(&rig, cx, QUICK));
    assert!(disabled(&rig, cx, ENDURANCE));
    rig.click(cx, CANCEL);
    rig.run(cx, 8);
    for id in ["live-soundcheck-state", "live-soundcheck-progress", CANCEL] {
        assert!(!shown(&rig, cx, id), "{id} outlived the cancelled check");
    }

    // The manual callbacks carry no timestamps, so the round trip stays unmeasured.
    rig.click(cx, QUICK);
    perform_ten_seconds(&mut rig, cx);
    assert!(!shown(&rig, cx, CANCEL));
    assert!(
        !disabled(&rig, cx, QUICK),
        "a finished check can be repeated"
    );
    let verdict = text(&rig, cx, "live-soundcheck-state");
    assert!(verdict.starts_with("Problems found"), "{verdict}");
    assert!(shown(&rig, cx, "live-soundcheck-issue-timing"));
    assert!(shown(&rig, cx, "live-soundcheck-issue-backing-gap"));
    assert!(!shown(&rig, cx, "live-soundcheck-issue-voice-gap"));
    assert!(!shown(&rig, cx, "live-soundcheck-issue-output-gap"));
    for heard in ["mic-quiet", "backing-silent", "output-silent"] {
        let id = SharedString::from(format!("live-soundcheck-issue-{heard}"));
        act(cx, rig.h, |w, _| {
            assert!(w.try_find(id).is_none(), "{heard}")
        });
    }
}

#[gpui_kit::test]
async fn live_soundcheck_hears_a_loud_mic_but_almost_no_processed_vocal(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (id, _) = rig.two_songs(cx, dir.path()).await;
    let song = rig.read(cx, |app, _| {
        app.live.set().unwrap().song(id).unwrap().clone()
    });
    let preset = song.preset();
    let mut scene = Scene::new("Quiet return").unwrap();
    scene.mic_db = -48.;
    let quiet = SongPreset::new(
        Vec::new(),
        preset.reverb().clone(),
        preset.delay().clone(),
        scene.id,
        vec![scene],
    )
    .unwrap();
    rig.change(cx, LiveChange::ReplaceSong(song.with_preset(quiet)));
    rig.mic_on(cx);
    rig.cue(cx, id);
    rig.click(cx, "live-play");
    rig.run(cx, SETTLE);
    open_panel(&mut rig, cx);
    rig.click(cx, QUICK);
    perform_ten_seconds(&mut rig, cx);
    assert!(shown(&rig, cx, "live-soundcheck-issue-voice-silent"));
    assert!(!shown(&rig, cx, "live-soundcheck-issue-mic-quiet"));
    assert!(!shown(&rig, cx, "live-soundcheck-issue-backing-silent"));
    assert!(shown(&rig, cx, "live-soundcheck-issue-output-gap"));
}

#[gpui_kit::test]
async fn live_performance_readings_and_safety_stay_available_at_minimum_size(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    performing(&mut rig, cx, dir.path()).await;
    rig.run(cx, 100);
    rig.click(cx, "live-device-performance");
    act(cx, rig.h, |w, _| {
        assert!(label(w, "live-health").contains("%"));
        assert_eq!(w.find("live-round-trip").value(), Some("Not measured"));
        assert!(w.find("live-audio-load").value().unwrap().contains("%"));
        assert_eq!(w.find("live-monitor-gaps").value(), Some("0 / 0"));
    });
    cx.simulate_window_resize(rig.h, size(px(640.), px(480.)));
    cx.run_until_parked();
    for page in [
        "live-device-check",
        "live-device-performance",
        "live-device-setup",
    ] {
        rig.click(cx, page);
        act(cx, rig.h, |w, cx| {
            for id in [
                page,
                "live-devices-close",
                "live-stop",
                "live-mic",
                "live-talk",
                "live-panic",
            ] {
                assert_inside(w, id);
            }
            tab_to(w, cx, "live-talk");
            assert_eq!(w.find("live-talk").focused(), Some(true));
        });
    }
    rig.key(cx, "ctrl-shift-.");
    assert!(rig.run(cx, 1).iter().all(|&s| s == 0.));
    assert!(rig.read(cx, |app, _| {
        app.audio.as_ref().unwrap().status.panic_latched
    }));
}

#[gpui_kit::test]
async fn live_soundcheck_stops_for_talk_and_does_not_resume(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    performing(&mut rig, cx, dir.path()).await;
    rig.click(cx, QUICK);
    rig.run(cx, 8);

    rig.click(cx, "live-talk");
    rig.run(cx, 8);
    let verdict = text(&rig, cx, "live-soundcheck-state");
    assert!(verdict.starts_with("Check stopped"), "{verdict}");
    assert!(disabled(&rig, cx, QUICK));
    assert!(text(&rig, cx, "live-soundcheck-blocked").contains("Talk off"));

    rig.click(cx, "live-talk");
    rig.run(cx, 8);
    assert!(!disabled(&rig, cx, QUICK));
    assert_eq!(text(&rig, cx, "live-soundcheck-state"), verdict);
    assert!(!shown(&rig, cx, CANCEL));
}
