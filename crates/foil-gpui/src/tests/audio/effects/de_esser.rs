use super::compressor::{add_effect, readout, slider};
use super::limiter::press_control;
use super::sidechain::speak;
use super::window::{drive, open_editor};
use super::*;

/// The addresses of the parameters that have a slider.
const SLIDERS: std::ops::Range<u64> = 0..3;
const SHAPE: u64 = 3;
const WIDE: &str = "de-esser-wide";
const NARROW: &str = "de-esser-narrow";
const LISTEN: &str = "dynamics-listen";

async fn the_de_esser_window_fits_and_switches_its_shape(
    cx: &mut TestAppContext,
    system_tag: &'static str,
    names: [&str; 5],
) {
    speak(cx, system_tag);
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let (device, uuid) = add_effect(cx, h, &view, track, BuiltInEffect::DeEsser);
    let editor = open_editor(cx, h, &view, track, device);
    act(cx, editor, |w, _| {
        assert_eq!(w.viewport_size(), gpui_kit::size(px(480.), px(360.)));
        for id in ["dynamics-bypass", WIDE, NARROW, LISTEN] {
            assert_on_screen(w, id);
        }
        for id in ["dynamics-curve", "dynamics-meter"] {
            assert_on_screen(w, id);
        }
        for address in SLIDERS {
            assert_on_screen(w, slider(uuid, address));
            assert_on_screen(w, readout(uuid, address));
        }
        assert!(w.try_find(slider(uuid, SHAPE)).is_none());
        assert!(w.try_find("dynamics-sidechain").is_none());
        let [curve, wide, narrow, listen, range] = names;
        for (id, name) in [
            ("dynamics-curve", curve),
            (WIDE, wide),
            (NARROW, narrow),
            (LISTEN, listen),
        ] {
            assert_eq!(w.find(id).label(), Some(name));
        }
        assert_eq!(w.find(readout(uuid, 2)).label(), Some(range));
    });

    let param = Param::Effect {
        device: uuid,
        parameter: BuiltInEffect::DeEsser.parameter(SHAPE).unwrap(),
    };
    let shape = |cx: &mut TestAppContext| cx.update(|cx| view.read(cx).session.value(param));
    assert_eq!(shape(cx), Some(1.));
    let edits = history_len(cx, &view);
    press_control(cx, editor, WIDE);
    assert_eq!(shape(cx), Some(0.));
    assert_eq!(history_len(cx, &view), edits + 1);
    drive(cx, editor, |w, cx| w.press(UNDO, cx));
    assert_eq!(shape(cx), Some(1.));
}

#[gpui_kit::test]
async fn the_de_esser_window_fits_and_switches_its_shape_in_english(cx: &mut TestAppContext) {
    let names = [
        "De-essing curve",
        "Wide",
        "Narrow",
        "Listen",
        "Edit De-Esser · Range: −12.0 dB…",
    ];
    the_de_esser_window_fits_and_switches_its_shape(cx, "en-US", names).await;
}

#[gpui_kit::test]
async fn the_de_esser_window_fits_and_switches_its_shape_in_korean(cx: &mut TestAppContext) {
    let names = [
        "디에싱 곡선",
        "넓게",
        "좁게",
        "감지음 듣기",
        "De-Esser · 범위 편집: −12.0 dB…",
    ];
    the_de_esser_window_fits_and_switches_its_shape(cx, "ko-KR", names).await;
}

#[gpui_kit::test]
async fn listening_to_a_de_esser_ends_with_its_window(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_manual(cx).await;
    let track = import_at_start(cx, h, &view, wav(dir.path(), "Level.wav", 48_000, 96_000)).await;
    let (device, _) = add_effect(cx, h, &view, track, BuiltInEffect::DeEsser);
    let editor = open_editor(cx, h, &view, track, device);
    let monitor = cx.update(|cx| {
        view.update(cx, |app, _| {
            let engine = app.audio.as_mut().unwrap().engine.as_mut().unwrap();
            engine.monitor_effect(device, true).unwrap()
        })
    });
    let edits = history_len(cx, &view);
    drive(cx, editor, |w, cx| w.click(LISTEN, cx));
    assert!(monitor.listening());
    assert_eq!(history_len(cx, &view), edits);

    // A bypassed effect plays its input, so there is nothing to listen to.
    drive(cx, editor, |w, cx| w.click("dynamics-bypass", cx));
    act(cx, editor, |w, _| {
        assert_eq!(w.find(LISTEN).disabled(), Some(true));
    });
    drive(cx, editor, |w, cx| w.press("escape", cx));
    assert!(!monitor.listening());
}
