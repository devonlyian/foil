use super::*;
use crate::messages::effects as m;

async fn spectrum_button_cycles_in_the_smallest_editor(
    cx: &mut TestAppContext,
    system_tag: &'static str,
) {
    cx.update(|cx| {
        cx.set_global(crate::preferences::Preferences::load(
            None,
            Some(system_tag),
        ));
    });
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.routing_edit(
                RoutingOp::Insert {
                    channel: track,
                    index: 0,
                    unit: BuiltInEffect::Equalizer.unit(),
                },
                w,
                cx,
            );
        });
    });
    cx.run_until_parked();
    let device = inserts(cx, &view, track)[0];
    act(cx, h, |_, cx| {
        view.update(cx, |app, cx| app.open_effect_window(device, cx));
    });
    cx.run_until_parked();
    let editor = cx.update(|cx| view.read(cx).effect_windows[0].handle);
    cx.simulate_window_resize(editor, size(px(640.), px(420.)));

    // Both is the default; the button then goes through off and post back to it.
    for (step, message) in [
        m::SPECTRUM_BOTH,
        m::SPECTRUM_OFF,
        m::SPECTRUM_OUTPUT,
        m::SPECTRUM_BOTH,
    ]
    .into_iter()
    .enumerate()
    {
        act(cx, editor, |w, cx| {
            if step > 0 {
                w.click("eq-spectrum", cx);
            }
        });
        cx.run_until_parked();
        act(cx, editor, |w, cx| {
            assert_on_screen(w, "eq-spectrum");
            assert_eq!(w.find("eq-spectrum").label(), Some(message.text(cx)));
        });
    }
}

#[gpui_kit::test]
async fn spectrum_button_cycles_in_english(cx: &mut TestAppContext) {
    spectrum_button_cycles_in_the_smallest_editor(cx, "en-US").await;
}

#[gpui_kit::test]
async fn spectrum_button_cycles_in_korean(cx: &mut TestAppContext) {
    spectrum_button_cycles_in_the_smallest_editor(cx, "ko-KR").await;
}
