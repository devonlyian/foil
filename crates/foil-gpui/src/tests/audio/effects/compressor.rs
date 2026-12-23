use super::window::{drive, is_open, open_editor};
use super::*;
use uuid::Uuid;

/// Parameter addresses.
const THRESHOLD: u64 = 0;
const RATIO: u64 = 1;
const PARAMETERS: u64 = 8;

pub(super) fn add_effect(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    id: ChannelId,
    effect: BuiltInEffect,
) -> (DeviceId, Uuid) {
    let device = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let index = app.session.channel(id).unwrap().inserts().len();
            app.routing_edit(
                RoutingOp::Insert {
                    channel: id,
                    index,
                    unit: effect.unit(),
                },
                w,
                cx,
            );
            app.session.channel(id).unwrap().inserts()[index]
        })
    });
    cx.run_until_parked();
    let DeviceId::Plugin(uuid) = device else {
        panic!("a built-in effect");
    };
    (device, uuid)
}

fn value(cx: &mut TestAppContext, view: &Entity<FoilApp>, device: Uuid, address: u64) -> f32 {
    let param = Param::Effect {
        device,
        parameter: BuiltInEffect::Compressor.parameter(address).unwrap(),
    };
    cx.update(|cx| view.read(cx).session.value(param).unwrap())
}

pub(super) fn slider(device: Uuid, address: u64) -> String {
    format!("slider-effect-effect-{device}-{address}")
}

pub(super) fn readout(device: Uuid, address: u64) -> String {
    format!("readout-effect-effect-{device}-{address}")
}

#[gpui_kit::test]
async fn the_compressor_window_shows_its_controls_and_bypasses(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let (device, uuid) = add_effect(cx, h, &view, track, BuiltInEffect::Compressor);
    let editor = open_editor(cx, h, &view, track, device);

    act(cx, editor, |w, _| {
        for id in ["dynamics-bypass", "dynamics-curve", "dynamics-meter"] {
            assert_on_screen(w, id);
        }
        for address in 0..PARAMETERS {
            assert_on_screen(w, slider(uuid, address));
            assert_on_screen(w, readout(uuid, address));
        }
        assert!(
            w.within(slider(uuid, THRESHOLD))
                .find_all_by_role(gpui_kit::Role::Slider)
                .iter()
                .any(|slider| slider.label() == Some("Compressor · Threshold"))
        );
        assert_eq!(w.find("dynamics-curve").label(), Some("Compression curve"));
        let meter = w.find("dynamics-meter");
        assert_eq!(meter.label(), Some("Gain reduction"));
        assert_eq!(meter.value(), Some("0.0 dB"));
        assert_eq!(w.find("dynamics-bypass").label(), Some("Bypass"));
    });

    let edits = history_len(cx, &view);
    drive(cx, editor, |w, cx| w.click("dynamics-bypass", cx));
    cx.update(|cx| assert!(view.read(cx).session.bypassed(track, device)));
    assert_eq!(history_len(cx, &view), edits + 1);
    act(cx, editor, |w, _| {
        assert_eq!(w.find("dynamics-bypass").label(), Some("Bypassed"));
    });
    drive(cx, editor, |w, cx| w.press(UNDO, cx));
    cx.update(|cx| assert!(!view.read(cx).session.bypassed(track, device)));
}

#[gpui_kit::test]
async fn compressor_settings_are_typed_in_their_own_window(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let (device, uuid) = add_effect(cx, h, &view, track, BuiltInEffect::Compressor);
    let editor = open_editor(cx, h, &view, track, device);
    let edits = history_len(cx, &view);

    drive(cx, editor, |w, cx| w.click(readout(uuid, THRESHOLD), cx));
    act(cx, h, |w, _| {
        assert!(w.try_find("adjustment-input").is_none());
    });
    drive(cx, editor, |w, cx| {
        assert!(w.find("adjustment-input").visible());
        w.input("-30", cx);
        w.press("enter", cx);
    });
    assert_eq!(value(cx, &view, uuid, THRESHOLD), -30.);
    assert_eq!(history_len(cx, &view), edits + 1);

    drive(cx, editor, |w, cx| w.click(readout(uuid, RATIO), cx));
    drive(cx, editor, |w, cx| {
        w.input("8", cx);
        w.press("enter", cx);
    });
    assert_eq!(value(cx, &view, uuid, RATIO), 8.);
    assert_eq!(history_len(cx, &view), edits + 2);

    drive(cx, editor, |w, cx| w.press(UNDO, cx));
    drive(cx, editor, |w, cx| w.press(UNDO, cx));
    assert_eq!(value(cx, &view, uuid, RATIO), 3.);
    assert_eq!(value(cx, &view, uuid, THRESHOLD), -18.);

    // Escape cancels the number and only then closes the window.
    drive(cx, editor, |w, cx| w.click(readout(uuid, THRESHOLD), cx));
    drive(cx, editor, |w, cx| {
        w.input("-40", cx);
        w.press("escape", cx);
    });
    assert!(is_open(cx, editor));
    assert_eq!(value(cx, &view, uuid, THRESHOLD), -18.);
    assert_eq!(history_len(cx, &view), edits);
    drive(cx, editor, |w, cx| {
        assert!(w.try_find("adjustment-input").is_none());
        w.press("escape", cx);
    });
    assert!(!is_open(cx, editor));
}

#[gpui_kit::test]
async fn the_compressor_meter_moves_while_playing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    // A steady -12 dBFS, above the default threshold.
    let track = import_at_start(cx, h, &view, wav(dir.path(), "Level.wav", 48_000, 96_000)).await;
    let (device, _) = add_effect(cx, h, &view, track, BuiltInEffect::Compressor);
    let editor = open_editor(cx, h, &view, track, device);

    drive(cx, editor, |w, cx| w.press("space", cx));
    for _ in 0..4 {
        render(&mut output, 4096);
        advance_meter(cx);
    }
    act(cx, editor, |w, _| {
        assert!(w.find("dynamics-input").visible());
        let held = w.find("dynamics-meter").value().unwrap().to_owned();
        assert!(held.starts_with('−') && held.ends_with(" dB"), "{held}");
    });
}
