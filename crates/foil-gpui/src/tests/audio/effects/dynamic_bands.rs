use super::compressor::{add_effect, readout, slider};
use super::window::{drive, open_editor};
use super::*;
use uuid::Uuid;

/// Offsets of the dynamics parameters from a band's first address, with a new band's values.
const DYNAMICS: [(u64, f32); 4] = [(7, 0.), (8, -30.), (9, 10.), (10, 100.)];
const SHAPE: u64 = 1;
const LOW_CUT: f32 = 3.;

/// The address of an item of the first band.
const fn address(item: u64) -> u64 {
    32 + item
}

fn parameter(device: Uuid, item: u64) -> Param {
    Param::Effect {
        device,
        parameter: BuiltInEffect::Equalizer.parameter(address(item)).unwrap(),
    }
}

async fn editor_with_band(
    cx: &mut TestAppContext,
    system_tag: &'static str,
) -> (AnyWindowHandle, Entity<FoilApp>, Uuid, AnyWindowHandle) {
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
    drive(cx, editor, |w, cx| w.click("eq-add-band", cx));
    (h, view, uuid, editor)
}

#[gpui_kit::test]
async fn a_new_bell_starts_static_and_its_dynamics_are_editable(cx: &mut TestAppContext) {
    let (h, view, device, editor) = editor_with_band(cx, "en-US").await;
    for (item, value) in DYNAMICS {
        assert_eq!(
            cx.update(|cx| view.read(cx).session.value(parameter(device, item))),
            Some(value)
        );
    }

    drive(cx, editor, |w, cx| w.click(readout(device, address(7)), cx));
    drive(cx, editor, |w, cx| {
        w.input("-6", cx);
        w.press("enter", cx);
    });
    assert_eq!(
        cx.update(|cx| view.read(cx).session.value(parameter(device, 7))),
        Some(-6.)
    );

    // A cut has no gain to move.
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.execute(Command::Set(parameter(device, SHAPE), LOW_CUT), w, cx)
        })
    });
    cx.run_until_parked();
    act(cx, editor, |w, _| {
        for (item, _) in DYNAMICS {
            assert!(w.try_find(slider(device, address(item))).is_none());
        }
    });
}

async fn dynamics_fit_the_smallest_editor(cx: &mut TestAppContext, system_tag: &'static str) {
    let (_, _, device, editor) = editor_with_band(cx, system_tag).await;
    cx.simulate_window_resize(editor, size(px(640.), px(420.)));
    act(cx, editor, |w, _| {
        for (item, _) in DYNAMICS {
            assert_on_screen(w, slider(device, address(item)));
            assert_on_screen(w, readout(device, address(item)));
        }
        assert!(w.find("eq-graph").bounds().size.height >= px(120.));
    });
}

#[gpui_kit::test]
async fn band_dynamics_fit_the_smallest_editor_in_english(cx: &mut TestAppContext) {
    dynamics_fit_the_smallest_editor(cx, "en-US").await;
}

#[gpui_kit::test]
async fn band_dynamics_fit_the_smallest_editor_in_korean(cx: &mut TestAppContext) {
    dynamics_fit_the_smallest_editor(cx, "ko-KR").await;
}
