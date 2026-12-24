use super::compressor::{add_effect, readout, slider};
use super::limiter::press_control;
use super::sidechain::{route, speak};
use super::window::{drive, open_editor};
use super::*;

/// The addresses of the parameters that have a slider.
const SLIDERS: std::ops::Range<u64> = 0..7;
const THRESHOLD: u64 = 0;
const LOOK_AHEAD_PARAMETER: u64 = 7;
const SIDECHAIN: &str = "dynamics-sidechain";
const LOOK_AHEAD: &str = "gate-look-ahead";
const LISTEN: &str = "dynamics-listen";
const HEADER: [&str; 4] = ["dynamics-bypass", SIDECHAIN, LOOK_AHEAD, LISTEN];

async fn the_gate_window_fits_its_controls(
    cx: &mut TestAppContext,
    system_tag: &'static str,
    [curve, hold, listen]: [&str; 3],
) {
    speak(cx, system_tag);
    let (h, view) = unavailable_audio(cx).await;
    let drums = add_track(cx, h, &view);
    let own = add_track(cx, h, &view);
    let operation = RoutingOp::AddGroup {
        name: "Every drum and percussion microphone".into(),
        members: vec![drums],
    };
    route(cx, h, &view, operation);
    let (device, uuid) = add_effect(cx, h, &view, own, BuiltInEffect::Gate);
    let editor = open_editor(cx, h, &view, own, device);
    let fits = |w: &Window| {
        assert_eq!(w.viewport_size(), gpui_kit::size(px(480.), px(420.)));
        for id in HEADER
            .into_iter()
            .chain(["dynamics-curve", "dynamics-meter"])
        {
            assert_on_screen(w, id);
        }
        for address in SLIDERS {
            assert_on_screen(w, slider(uuid, address));
            assert_on_screen(w, readout(uuid, address));
        }
        for pair in HEADER.windows(2) {
            let [left, right] = [pair[0], pair[1]].map(|id| w.find(id).bounds());
            assert!(left.right() <= right.left(), "{pair:?} overlap");
        }
    };
    act(cx, editor, |w, _| {
        fits(w);
        assert!(w.try_find(slider(uuid, LOOK_AHEAD_PARAMETER)).is_none());
        assert_eq!(w.find("dynamics-curve").label(), Some(curve));
        assert_eq!(w.find(readout(uuid, 3)).label(), Some(hold));
        assert_eq!(w.find(LISTEN).label(), Some(listen));
    });

    // The longest name of a source is shortened, and its label still has all of it.
    drive(cx, editor, |w, cx| {
        choose(w, cx, SIDECHAIN, "Every drum and percussion microphone")
    });
    act(cx, editor, |w, _| {
        fits(w);
        let sidechain = w.find(SIDECHAIN);
        let label = sidechain.label().unwrap();
        assert!(label.ends_with("Every drum and percussion microphone"));
    });
}

#[gpui_kit::test]
async fn the_gate_window_fits_its_controls_in_english(cx: &mut TestAppContext) {
    let names = ["Gate curve", "Edit Gate · Hold: 50 ms…", "Listen"];
    the_gate_window_fits_its_controls(cx, "en-US", names).await;
}

#[gpui_kit::test]
async fn the_gate_window_fits_its_controls_in_korean(cx: &mut TestAppContext) {
    let names = ["게이트 곡선", "Gate · 홀드 편집: 50 ms…", "감지음 듣기"];
    the_gate_window_fits_its_controls(cx, "ko-KR", names).await;
}

#[gpui_kit::test]
async fn the_look_ahead_switches_from_the_keyboard_and_undoes(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let (device, uuid) = add_effect(cx, h, &view, track, BuiltInEffect::Gate);
    let editor = open_editor(cx, h, &view, track, device);
    let param = Param::Effect {
        device: uuid,
        parameter: BuiltInEffect::Gate.parameter(LOOK_AHEAD_PARAMETER).unwrap(),
    };
    let value = |cx: &mut TestAppContext| cx.update(|cx| view.read(cx).session.value(param));
    assert_eq!(value(cx), Some(1.));
    let edits = history_len(cx, &view);

    press_control(cx, editor, LOOK_AHEAD);
    assert_eq!(value(cx), Some(0.));
    assert_eq!(history_len(cx, &view), edits + 1);
    drive(cx, editor, |w, cx| w.press(UNDO, cx));
    assert_eq!(value(cx), Some(1.));
    assert_eq!(history_len(cx, &view), edits);
}

#[gpui_kit::test]
async fn listening_is_no_edit_and_ends_with_the_window(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_manual(cx).await;
    let track = import_at_start(cx, h, &view, wav(dir.path(), "Level.wav", 48_000, 96_000)).await;
    let (device, _) = add_effect(cx, h, &view, track, BuiltInEffect::Gate);
    let editor = open_editor(cx, h, &view, track, device);
    let monitor = cx.update(|cx| {
        view.update(cx, |app, _| {
            let engine = app.audio.as_mut().unwrap().engine.as_mut().unwrap();
            engine.monitor_effect(device, true).unwrap()
        })
    });
    let edits = history_len(cx, &view);

    // Without a running clock, the button alone has to reach the engine.
    press_control(cx, editor, LISTEN);
    assert!(monitor.listening());
    drive(cx, editor, |w, cx| w.click(LISTEN, cx));
    assert!(!monitor.listening());
    drive(cx, editor, |w, cx| w.click(LISTEN, cx));
    assert!(monitor.listening());
    assert_eq!(history_len(cx, &view), edits);

    drive(cx, editor, |w, cx| w.press("escape", cx));
    assert!(!monitor.listening() && !monitor.enabled());
}

#[gpui_kit::test]
async fn the_gate_meter_shows_the_current_reduction(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    // A steady -12 dBFS, above the default threshold.
    let track = import_at_start(cx, h, &view, wav(dir.path(), "Level.wav", 48_000, 96_000)).await;
    let (device, uuid) = add_effect(cx, h, &view, track, BuiltInEffect::Gate);
    let editor = open_editor(cx, h, &view, track, device);
    let mut meter = |cx: &mut TestAppContext, expected: f32| {
        for _ in 0..4 {
            render(&mut output, 4096);
            advance_meter(cx);
        }
        // A tick without new audio is not an open gate.
        advance_meter(cx);
        act(cx, editor, |w, _| {
            // The dot is as far below the diagonal as the gate turns the input down.
            let dot = w.find("dynamics-input").bounds().center();
            let curve = w.find("dynamics-curve").bounds();
            let share = |along: Pixels, length: Pixels| (along - px(8.)) / (length - px(16.));
            let input = share(dot.x - curve.left(), curve.size.width);
            let output = share(curve.bottom() - dot.y, curve.size.height);
            let drop = 60. * (input - output);
            assert!((drop - expected).abs() < 1., "{input} in, {output} out");
            w.find("dynamics-meter").value().unwrap().to_owned()
        })
    };

    drive(cx, editor, |w, cx| w.press("space", cx));
    assert_eq!(meter(cx, 0.), "0.0 dB");

    drive(cx, editor, |w, cx| w.click(readout(uuid, THRESHOLD), cx));
    drive(cx, editor, |w, cx| {
        w.input("0", cx);
        w.press("enter", cx);
    });
    assert_eq!(meter(cx, 40.), "−40.0 dB");
}
