use super::compressor::{add_effect, readout, slider};
use super::window::{drive, open_editor};
use super::*;

const BYPASS: &str = "spatial-bypass";
/// The addresses of the reverb's parameters.
const REVERB: std::ops::Range<u64> = 0..8;
const DECAY: u64 = 1;
const REVERB_MIX: u64 = 7;

fn speak(cx: &mut TestAppContext, system_tag: &'static str) {
    cx.update(|cx| {
        cx.set_global(crate::preferences::Preferences::load(
            None,
            Some(system_tag),
        ));
    });
}

/// The value of a parameter of the only insert on `channel`.
fn inserted_value(app: &FoilApp, channel: ChannelId, effect: BuiltInEffect, address: u64) -> f32 {
    let [DeviceId::Plugin(device)] = app.session.channel(channel).unwrap().inserts() else {
        panic!("one effect on {channel:?}");
    };
    let param = Param::Effect {
        device: *device,
        parameter: effect.parameter(address).unwrap(),
    };
    app.session.value(param).unwrap()
}

async fn the_reverb_window_fits_and_bypasses(
    cx: &mut TestAppContext,
    system_tag: &'static str,
    decay: &str,
) {
    speak(cx, system_tag);
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let (device, uuid) = add_effect(cx, h, &view, track, BuiltInEffect::Reverb);
    let editor = open_editor(cx, h, &view, track, device);

    act(cx, editor, |w, _| {
        assert_eq!(w.viewport_size(), gpui_kit::size(px(480.), px(200.)));
        assert_on_screen(w, BYPASS);
        for address in REVERB {
            assert_on_screen(w, slider(uuid, address));
            assert_on_screen(w, readout(uuid, address));
        }
        assert_eq!(w.find(readout(uuid, DECAY)).label(), Some(decay));
    });

    drive(cx, editor, |w, cx| w.click(BYPASS, cx));
    cx.update(|cx| assert!(view.read(cx).session.bypassed(track, device)));
    drive(cx, editor, |w, cx| w.press(UNDO, cx));
    cx.update(|cx| assert!(!view.read(cx).session.bypassed(track, device)));
}

#[gpui_kit::test]
async fn the_reverb_window_fits_and_bypasses_in_english(cx: &mut TestAppContext) {
    the_reverb_window_fits_and_bypasses(cx, "en-US", "Edit Reverb · Decay: 2 s…").await;
}

#[gpui_kit::test]
async fn the_reverb_window_fits_and_bypasses_in_korean(cx: &mut TestAppContext) {
    the_reverb_window_fits_and_bypasses(cx, "ko-KR", "Reverb · 디케이 편집: 2 s…").await;
}

/// Chosen from a channel's menus, an insert starts mostly dry and a return has no dry sound.
async fn starts_with_the_mix_of_its_place(
    cx: &mut TestAppContext,
    effect: BuiltInEffect,
    mix: u64,
) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let choice = format!("{} · Foil", effect.name());
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        choose(w, cx, format!("overview-add-insert-{track:?}"), &choice);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        choose(w, cx, format!("overview-add-send-{track:?}"), &choice);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let app = view.read(cx);
        assert_eq!(inserted_value(app, track, effect, mix), 25.);
        let bus = app
            .session
            .channels()
            .iter()
            .map(|channel| channel.id())
            .find(|id| matches!(id, ChannelId::Fx(_)))
            .unwrap();
        assert_eq!(inserted_value(app, bus, effect, mix), 100.);
    });
}

#[gpui_kit::test]
async fn a_reverb_starts_with_the_mix_of_its_place(cx: &mut TestAppContext) {
    starts_with_the_mix_of_its_place(cx, BuiltInEffect::Reverb, REVERB_MIX).await;
}
