//! The microphone consent: always on screen and under the keyboard when it locks the tabs, and
//! never answered for a setup the user has already left.

use super::*;

const TABS: [&str; 3] = [
    "live-device-setup",
    "live-device-check",
    "live-device-performance",
];

/// Picks the microphone without asking to turn it on. The panel stays open.
fn pick_input(rig: &mut Rig, cx: &mut TestAppContext) {
    rig.click(cx, "live-devices");
    rig.settle(cx);
    let input = rig.read(cx, |app, _| {
        let catalog = &app.audio.as_ref().unwrap().status.input_catalog;
        catalog.label(&catalog.devices[0].id).unwrap()
    });
    choose(cx, rig.h, "live-input-device", &input);
    choose(cx, rig.h, "live-input-channel", "Mono 1");
}

#[track_caller]
fn assert_tabs(rig: &Rig, cx: &mut TestAppContext, locked: bool) {
    act(cx, rig.h, |w, _| {
        for tab in TABS {
            assert_eq!(w.find(tab).disabled() == Some(true), locked, "{tab}");
        }
    });
}

#[gpui_kit::test]
async fn live_consent_from_a_scrolled_page_is_on_screen_and_answered_by_keyboard(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    rig.create_set(cx, dir.path().join("Speech")).await;
    pick_input(&mut rig, cx);
    cx.simulate_window_resize(rig.h, size(px(640.), px(480.)));
    cx.run_until_parked();

    for (tab, scroll) in [
        ("live-device-check", "live-check-scroll"),
        ("live-device-performance", "live-performance-scroll"),
    ] {
        rig.click(cx, tab);
        act(cx, rig.h, |w, cx| {
            w.scroll(scroll, ScrollDelta::Pixels(point(px(0.), px(-4000.))), cx);
        });
        assert_tabs(&rig, cx, false);
        rig.click(cx, "live-mic");
        assert_tabs(&rig, cx, true);
        act(cx, rig.h, |w, cx| {
            let viewport = w.find("live-consent-scroll").bounds();
            for id in ["live-mic-cancel", "live-mic-confirm"] {
                assert_inside(w, id);
                let bounds = w.find(id).bounds();
                assert!(
                    bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom(),
                    "{id} is scrolled out of the panel: {bounds:?} in {viewport:?}"
                );
            }
            assert_eq!(w.find("live-mic-consent").focused(), Some(true));
            // Enter on the freshly opened consent is the safe answer.
            w.press("enter", cx);
        });
        assert_tabs(&rig, cx, false);
        act(cx, rig.h, |w, _| {
            assert!(w.try_find("live-mic-consent").is_none());
        });
        rig.run(cx, 8);
        assert_eq!(rig.output.input_starts(), 0);
    }

    rig.click(cx, "live-mic");
    act(cx, rig.h, |w, cx| {
        w.press("tab", cx);
        assert_eq!(w.find("live-mic-cancel").focused(), Some(true));
        w.press("tab", cx);
        assert_eq!(w.find("live-mic-confirm").focused(), Some(true));
        w.press("enter", cx);
    });
    rig.run(cx, 8);
    assert_eq!(rig.output.input_starts(), 1);
    assert!(rig.read(cx, |app, _| app.live.mic_on()));
    assert_tabs(&rig, cx, false);
}

#[gpui_kit::test]
async fn live_consent_for_a_vanished_microphone_is_dropped_instead_of_locking_the_panel(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    rig.create_set(cx, dir.path().join("Speech")).await;
    pick_input(&mut rig, cx);
    rig.click(cx, "live-mic");
    assert_tabs(&rig, cx, true);

    rig.output.set_inputs_plugged(false);
    rig.click(cx, "live-devices-refresh");
    rig.settle(cx);
    assert_tabs(&rig, cx, false);
    act(cx, rig.h, |w, _| {
        assert!(w.try_find("live-mic-consent").is_none());
        assert!(label(w, "live-notice").contains("Select a microphone"));
    });

    // The returning device needs a new question, asked by the same button.
    rig.output.set_inputs_plugged(true);
    rig.click(cx, "live-devices-refresh");
    rig.settle(cx);
    act(cx, rig.h, |w, _| {
        assert!(w.try_find("live-mic-consent").is_none());
    });
    rig.click(cx, "live-mic");
    act(cx, rig.h, |w, cx| {
        assert_eq!(w.find("live-mic-consent").focused(), Some(true));
        w.press("escape", cx);
        assert!(w.try_find("live-mic-consent").is_none());
    });
    rig.run(cx, 8);
    assert_eq!(rig.output.input_starts(), 0);
}

#[gpui_kit::test]
async fn live_permission_answered_after_a_trip_to_arrange_opens_nothing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    rig.create_set(cx, dir.path().join("Speech")).await;
    let (send, receive) = async_channel::bounded(1);
    cx.update(|cx| {
        rig.view.update(cx, |app, _| {
            app.live.devices.access = Some(Box::new(move || receive.clone()));
        })
    });
    pick_input(&mut rig, cx);
    rig.click(cx, "live-mic");
    rig.click(cx, "live-mic-confirm");

    // Back in Live the document and devices are unchanged, so only leaving can retire it.
    rig.click(cx, "workspace-arrange");
    rig.click(cx, "workspace-live");
    assert!(rig.read(cx, |app, _| app.live.visible));
    send.try_send(Ok(InputAccess::Ready)).ok();
    rig.run(cx, 8);
    assert_eq!(rig.output.input_starts(), 0);
    assert_eq!(rig.output.output_starts(), 0);
    assert!(!rig.read(cx, |app, _| app.live.mic_on()));
}
