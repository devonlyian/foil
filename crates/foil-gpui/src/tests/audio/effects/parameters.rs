use super::*;
use crate::tests::responsive::select_menu_item;
use foil_audio::{EffectSlotState, EffectSlotStatus, plugin::ParameterInfo};
use foil_project::session::automation::AutomationPoint;

const CUTOFF: u64 = 11;
const MODE: u64 = 12;

fn parameter(address: u64, name: &str, group: &str) -> ParameterInfo {
    ParameterInfo {
        address,
        name: name.into(),
        group: group.into(),
        unit: String::new(),
        unit_id: 0,
        minimum: 0.,
        maximum: 1.,
        step: None,
        writable: true,
        automatable: true,
        value: Some(0.25),
    }
}

/// A filter with a continuous and a stepped parameter, as its host would answer.
fn filter() -> Vec<ParameterInfo> {
    vec![
        ParameterInfo {
            unit: "Hz".into(),
            minimum: 20.,
            maximum: 20_020.,
            value: Some(5_020.),
            ..parameter(CUTOFF, "Cutoff", "Filter")
        },
        ParameterInfo {
            maximum: 3.,
            step: Some(1.),
            value: Some(1.),
            ..parameter(MODE, "Mode", "Filter")
        },
        ParameterInfo {
            automatable: false,
            ..parameter(13, "Oversampling", "Setup")
        },
    ]
}

fn param(device: DeviceId, address: u64) -> Param {
    let DeviceId::Plugin(device) = device else {
        panic!("not a plug-in");
    };
    Param::Plugin { device, address }
}

fn control(prefix: &str, track: ChannelId) -> String {
    format!("automation-{prefix}-{track:?}")
}

fn points(app: &FoilApp, param: Param) -> Vec<AutomationPoint> {
    app.session
        .envelope(param)
        .map_or_else(Vec::new, |curve| curve.points().to_vec())
}

async fn open_picker(cx: &mut TestAppContext, h: AnyWindowHandle, track: ChannelId) {
    act(cx, h, |w, cx| w.click(control("param", track), cx));
    act(cx, h, |w, cx| {
        select_menu_item(w, cx, "Plug-in parameters…")
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("parameter-picker").is_some())
        .await;
}

fn answer(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    device: DeviceId,
    list: Vec<ParameterInfo>,
) {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.list_parameters(device, Ok(list), w, cx))
    });
}

#[gpui_kit::test]
async fn a_picked_plugin_parameter_is_drawn_in_its_own_units(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let first = add_insert(cx, h, &view, track, "Low pass");
    let second = add_insert(cx, h, &view, track, "Big synth");
    act(cx, h, |w, cx| w.click("arrange-automation", cx));
    cx.run_until_parked();
    open_picker(cx, h, track).await;
    act(cx, h, |w, _| {
        assert_eq!(w.find("parameter-search").focused(), Some(true));
        assert!(
            w.try_find_by_label("Low pass · Choose an audio output to see its parameters.")
                .is_some()
        );
    });
    answer(cx, h, &view, first, filter());
    let many = (0..2_554)
        .map(|ix| parameter(ix, &format!("Partial {ix}"), "Harmonics"))
        .collect();
    answer(cx, h, &view, second, many);

    // The keys step over plug-ins and find a group's parameters from any word.
    act(cx, h, |w, cx| {
        assert!(
            w.try_find_by_label("Low pass · Oversampling · Setup")
                .is_none()
        );
        assert!(w.find_by_label("Low pass · Cutoff · Filter").selected() == Some(true));
        w.press("down", cx);
        w.press("down", cx);
        assert!(
            w.find_by_label("Big synth · Partial 0 · Harmonics")
                .selected()
                == Some(true)
        );
        w.press("up", cx);
        assert!(w.find_by_label("Low pass · Mode · Filter").selected() == Some(true));
        w.input("harmonics 2553", cx);
    });
    act(cx, h, |w, cx| {
        let found = w.find_by_label("Big synth · Partial 2553 · Harmonics");
        assert!(found.visible() && found.selected() == Some(true));
        w.press("escape", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("parameter-picker").is_none());
        assert_eq!(w.find(control("lane", track)).focused(), Some(true));
        assert_eq!(
            view.read(cx).time.automation_location().unwrap().param,
            Param::Gain(track)
        );
    });

    open_picker(cx, h, track).await;
    answer(cx, h, &view, first, filter());
    act(cx, h, |w, cx| {
        w.input("mode", cx);
        w.press("enter", cx);
    });
    let mode = param(first, MODE);
    act(cx, h, |w, cx| {
        let lane = w.find(control("lane", track));
        assert_eq!(lane.focused(), Some(true));
        assert!(lane.label().unwrap().ends_with("Low pass: Mode automation"));
        assert!(lane.value().unwrap().ends_with("Base · 1"));
        assert!(w.try_find(control("shape", track)).is_none());
        w.press("enter", cx);
        w.press("up", cx);
        assert_eq!(points(view.read(cx), mode)[0].value(), 2. / 3.);
        // A whole step past the end stays at the end.
        w.press("shift-up", cx);
        w.press("up", cx);
        assert_eq!(points(view.read(cx), mode)[0].value(), 1.);
        w.press("delete", cx);
    });
    act(cx, h, |w, cx| {
        // The song no longer describes the parameter, but the lane still does.
        assert!(view.read(cx).session.envelope(mode).is_none());
        w.press("enter", cx);
        assert_eq!(points(view.read(cx), mode)[0].value(), 1. / 3.);
    });

    open_picker(cx, h, track).await;
    answer(cx, h, &view, first, filter());
    act(cx, h, |w, cx| {
        assert!(
            w.try_find_by_label("Low pass · Mode · Filter · Has automation")
                .is_some()
        );
        w.input("cut", cx);
        w.press("enter", cx);
    });
    let cutoff = param(first, CUTOFF);
    act(cx, h, |w, cx| {
        assert!(w.find(control("shape", track)).visible());
        w.press("enter", cx);
        w.press("up", cx);
        w.press("shift-down", cx);
        let value = points(view.read(cx), cutoff)[0].value();
        assert!((value - 0.259).abs() < 1e-6, "{value}");
        let lane = w.find(control("lane", track));
        assert!(lane.value().unwrap().contains("5200 Hz"), "{lane:?}");
    });
    // A long name leaves room for the close button in the narrowest window.
    act(cx, h, |w, cx| w.click(control("param", track), cx));
    act(cx, h, |w, cx| {
        select_menu_item(w, cx, "Plug-in parameters…")
    });
    cx.run_until_parked();
    let long = "Oscillator Three Harmonic Distortion Amount";
    answer(cx, h, &view, first, vec![parameter(14, long, "")]);
    act(cx, h, |w, cx| w.press("enter", cx));
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    act(cx, h, |w, _| {
        let lane = w.find(control("lane", track)).bounds();
        for id in ["param", "close"] {
            let target = w.find(control(id, track));
            assert!(
                target.visible() && target.bounds().right() <= lane.left(),
                "{id}"
            );
        }
        let label = w.find(control("param", track)).label().unwrap().to_owned();
        assert!(label.ends_with(long), "{label}");
    });
    cx.simulate_window_resize(h, size(px(1280.), px(800.)));
    // Curves reopen without asking the plug-in.
    act(cx, h, |w, cx| w.click(control("param", track), cx));
    act(cx, h, |w, cx| select_menu_item(w, cx, "Low pass · Mode"));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(
            view.read(cx).time.automation_location().unwrap().param,
            mode
        );
        assert!(w.try_find(control("shape", track)).is_none());
    });
}

#[gpui_kit::test]
async fn a_lane_survives_only_while_its_plugin_does(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let device = add_insert(cx, h, &view, track, "Low pass");
    act(cx, h, |w, cx| w.click("arrange-automation", cx));
    cx.run_until_parked();
    open_picker(cx, h, track).await;
    answer(cx, h, &view, device, filter());
    act(cx, h, |w, cx| w.press("enter", cx));
    act(cx, h, |w, cx| w.press("enter", cx));
    let cutoff = param(device, CUTOFF);
    act(cx, h, |_, cx| {
        assert_eq!(points(view.read(cx), cutoff).len(), 1);
        view.update(cx, |app, cx| {
            app.audio.as_mut().unwrap().status.effect_slots = Arc::from([EffectSlotStatus {
                device,
                state: EffectSlotState::Prepared,
                editor_open: false,
                failure: None,
                reason: None,
                dropouts: 0,
                turnaround: None,
                installed_version: None,
                missing_parameters: Arc::from([CUTOFF]),
                sidechain: false,
            }]);
            cx.notify();
        });
    });
    act(cx, h, |w, cx| {
        let lane = w.find(control("lane", track));
        assert!(lane.value().unwrap().contains("Not in plug-in"));
        // The curve can still be edited.
        w.press("up", cx);
        assert!(points(view.read(cx), cutoff)[0].value() > 0.255);
    });

    open_picker(cx, h, track).await;
    let revision = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.routing_edit(
                RoutingOp::Remove {
                    channel: track,
                    device,
                },
                w,
                cx,
            )
        });
        view.read(cx).session.revision()
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("parameter-picker").is_none());
        assert!(w.try_find(control("lane", track)).is_none());
        assert!(view.read(cx).session.envelope(cutoff).is_none());
        assert_eq!(w.find("timeline-ruler").focused(), Some(true));
        w.press(UNDO, cx);
        assert!(view.read(cx).session.revision() > revision);
        assert_eq!(points(view.read(cx), cutoff).len(), 1);
    });
}

#[gpui_kit::test]
async fn composing_a_search_keeps_the_picker_and_a_bypassed_plugin_says_so(
    cx: &mut TestAppContext,
) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let device = add_insert(cx, h, &view, track, "Low pass");
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.execute(Command::Bypass(track, device), w, cx)
        });
        w.click("arrange-automation", cx);
    });
    cx.run_until_parked();
    open_picker(cx, h, track).await;
    act(cx, h, |w, cx| {
        assert!(
            w.try_find_by_label(
                "Low pass · Bypassed. Turn it on in the mixer to see its parameters."
            )
            .is_some()
        );
        // Nothing to take yet.
        w.press("enter", cx);
        assert!(w.try_find("parameter-picker").is_some());
        let revision = view.read(cx).session.revision();
        w.press(UNDO, cx);
        assert_eq!(view.read(cx).session.revision(), revision);

        let input = view.read(cx).test_parameter_search().unwrap();
        let bounds = w.find("parameter-search").bounds();
        TestInput::new(ElementInputHandler::new(bounds, input.clone()), w).compose_text(
            None,
            "컷",
            Some(1..1),
            cx,
        );
        w.press("escape", cx);
        assert!(w.try_find("parameter-picker").is_some());
        assert_eq!(input.read(cx).value(), "");
        w.press("escape", cx);
        assert!(w.try_find("parameter-picker").is_none());
    });
}
