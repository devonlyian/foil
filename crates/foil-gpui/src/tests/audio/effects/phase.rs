use super::compressor::{add_effect, readout, slider};
use super::window::{drive, open_editor};
use super::*;
use uuid::Uuid;

const PHASE: u64 = 1;
/// The gain of the first band.
const BAND_GAIN: u64 = 32 + 3;
/// 16384 taps: half of them plus one 512 frame partition, at 48 kHz.
const LINEAR: &str = "181.3 ms";
const ZERO: &str = "0.0 ms";

fn parameter(device: Uuid) -> Param {
    Param::Effect {
        device,
        parameter: BuiltInEffect::Equalizer.parameter(PHASE).unwrap(),
    }
}

fn phase(cx: &mut TestAppContext, view: &Entity<FoilApp>, device: Uuid) -> f32 {
    cx.update(|cx| view.read(cx).session.value(parameter(device)).unwrap())
}

fn latency(cx: &mut TestAppContext, editor: AnyWindowHandle) -> String {
    let mut text = String::new();
    act(cx, editor, |w, _| {
        text = w.find("eq-latency").value().unwrap().to_owned();
    });
    text
}

async fn editor(
    cx: &mut TestAppContext,
    system_tag: &'static str,
) -> (Entity<FoilApp>, Uuid, AnyWindowHandle) {
    cx.update(|cx| {
        cx.set_global(crate::preferences::Preferences::load(
            None,
            Some(system_tag),
        ));
    });
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let (device, uuid) = add_effect(cx, h, &view, track, BuiltInEffect::Equalizer);
    let editor = open_editor(cx, h, &view, track, device);
    (view, uuid, editor)
}

#[gpui_kit::test]
async fn the_phase_switch_shows_its_delay_and_is_one_undo_step(cx: &mut TestAppContext) {
    let (view, device, editor) = editor(cx, "en-US").await;
    assert_eq!(latency(cx, editor), ZERO);
    let edits = history_len(cx, &view);

    // Choosing the current mode edits nothing.
    drive(cx, editor, |w, cx| w.click("eq-phase-zero", cx));
    assert_eq!(history_len(cx, &view), edits);

    drive(cx, editor, |w, cx| w.click("eq-phase-linear", cx));
    assert_eq!(phase(cx, &view, device), 1.);
    assert_eq!(latency(cx, editor), LINEAR);
    assert_eq!(history_len(cx, &view), edits + 1);
    // A mode is a choice, not a control to drag or type into.
    act(cx, editor, |w, _| {
        assert!(w.try_find(slider(device, PHASE)).is_none());
        assert!(w.try_find(readout(device, PHASE)).is_none());
    });

    drive(cx, editor, |w, cx| {
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-z"
            } else {
                "ctrl-z"
            },
            cx,
        )
    });
    assert_eq!(phase(cx, &view, device), 0.);
    assert_eq!(latency(cx, editor), ZERO);
    assert_eq!(history_len(cx, &view), edits);

    drive(cx, editor, |w, cx| {
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-shift-z"
            } else {
                "ctrl-shift-z"
            },
            cx,
        )
    });
    assert_eq!(phase(cx, &view, device), 1.);
    assert_eq!(latency(cx, editor), LINEAR);
}

async fn phase_at_the_smallest_editor(cx: &mut TestAppContext, system_tag: &'static str) {
    let (view, device, editor) = editor(cx, system_tag).await;
    // A selected bell shows the tallest band controls.
    drive(cx, editor, |w, cx| w.click("eq-add-band", cx));
    cx.simulate_window_resize(editor, size(px(640.), px(420.)));
    drive(cx, editor, |w, cx| w.click("eq-phase-linear", cx));
    assert_eq!(phase(cx, &view, device), 1.);
    act(cx, editor, |w, _| {
        for id in ["eq-phase-zero", "eq-phase-linear", "eq-latency", "eq-graph"] {
            assert_on_screen(w, id);
        }
        assert_on_screen(w, readout(device, BAND_GAIN));
        assert!(w.find("eq-graph").bounds().size.height >= px(120.));
    });
    assert_eq!(latency(cx, editor), LINEAR);
}

#[gpui_kit::test]
async fn the_phase_switch_fits_the_smallest_editor_in_english(cx: &mut TestAppContext) {
    phase_at_the_smallest_editor(cx, "en-US").await;
}

#[gpui_kit::test]
async fn the_phase_switch_fits_the_smallest_editor_in_korean(cx: &mut TestAppContext) {
    phase_at_the_smallest_editor(cx, "ko-KR").await;
}
