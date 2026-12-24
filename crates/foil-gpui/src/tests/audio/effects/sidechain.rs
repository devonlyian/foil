use super::compressor::{add_effect, readout, slider};
use super::window::{drive, open_editor};
use super::*;

fn name(cx: &mut TestAppContext, view: &Entity<FoilApp>, id: ChannelId) -> String {
    cx.update(|cx| view.read(cx).session.channel(id).unwrap().name().to_owned())
}

fn source(cx: &mut TestAppContext, view: &Entity<FoilApp>, device: DeviceId) -> Option<ChannelId> {
    cx.update(|cx| {
        view.read(cx)
            .session
            .plugin_state(device)
            .unwrap()
            .sidechain()
    })
}

pub(super) fn speak(cx: &mut TestAppContext, system_tag: &'static str) {
    cx.update(|cx| {
        cx.set_global(crate::preferences::Preferences::load(
            None,
            Some(system_tag),
        ));
    });
}

pub(super) fn route(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    operation: RoutingOp,
) {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.routing_edit(operation, w, cx))
    });
    cx.run_until_parked();
}

/// Chooses the other track, which is stored in one edit, and undoes it.
fn chooses_and_undoes(
    cx: &mut TestAppContext,
    view: &Entity<FoilApp>,
    editor: AnyWindowHandle,
    menu: &'static str,
    device: DeviceId,
    other: ChannelId,
) {
    let edits = history_len(cx, view);
    let label = name(cx, view, other);
    drive(cx, editor, |w, cx| choose(w, cx, menu, &label));
    assert_eq!(source(cx, view, device), Some(other));
    assert_eq!(history_len(cx, view), edits + 1);
    act(cx, editor, |w, _| {
        assert!(w.find(menu).label().unwrap().ends_with(&label));
        assert_on_screen(w, menu);
    });
    drive(cx, editor, |w, cx| w.press(UNDO, cx));
    assert_eq!(source(cx, view, device), None);
    assert_eq!(history_len(cx, view), edits);
}

async fn compressor_sidechain(cx: &mut TestAppContext, system_tag: &'static str, none: &str) {
    speak(cx, system_tag);
    let (h, view) = unavailable_audio(cx).await;
    let other = add_track(cx, h, &view);
    let own = add_track(cx, h, &view);
    let (device, uuid) = add_effect(cx, h, &view, own, BuiltInEffect::Compressor);
    let editor = open_editor(cx, h, &view, own, device);
    let parameters = BuiltInEffect::Compressor.parameters().count() as u64;
    act(cx, editor, |w, _| {
        assert_eq!(w.viewport_size(), gpui_kit::size(px(480.), px(420.)));
        assert_eq!(w.find("dynamics-sidechain").label(), Some(none));
        for id in ["dynamics-bypass", "dynamics-sidechain", "dynamics-meter"] {
            assert_on_screen(w, id);
        }
        for address in 0..parameters {
            assert_on_screen(w, slider(uuid, address));
            assert_on_screen(w, readout(uuid, address));
        }
    });
    chooses_and_undoes(cx, &view, editor, "dynamics-sidechain", device, other);
}

#[gpui_kit::test]
async fn the_compressor_sidechain_fits_and_undoes_in_english(cx: &mut TestAppContext) {
    compressor_sidechain(cx, "en-US", "Sidechain: None").await;
}

#[gpui_kit::test]
async fn the_compressor_sidechain_fits_and_undoes_in_korean(cx: &mut TestAppContext) {
    compressor_sidechain(cx, "ko-KR", "사이드체인: 없음").await;
}

async fn eq_sidechain_at_the_smallest_size(cx: &mut TestAppContext, system_tag: &'static str) {
    speak(cx, system_tag);
    let (h, view) = unavailable_audio(cx).await;
    let other = add_track(cx, h, &view);
    let own = add_track(cx, h, &view);
    let (device, _) = add_effect(cx, h, &view, own, BuiltInEffect::Equalizer);
    let editor = open_editor(cx, h, &view, own, device);
    drive(cx, editor, |w, cx| w.click("eq-add-band", cx));
    cx.simulate_window_resize(editor, size(px(640.), px(420.)));
    act(cx, editor, |w, _| {
        for id in ["eq-sidechain", "eq-compare", "eq-graph", "eq-band-1"] {
            assert_on_screen(w, id);
        }
        assert!(w.find("eq-graph").bounds().size.height >= px(120.));
    });
    chooses_and_undoes(cx, &view, editor, "eq-sidechain", device, other);
}

#[gpui_kit::test]
async fn the_eq_sidechain_fits_the_smallest_editor_in_english(cx: &mut TestAppContext) {
    eq_sidechain_at_the_smallest_size(cx, "en-US").await;
}

#[gpui_kit::test]
async fn the_eq_sidechain_fits_the_smallest_editor_in_korean(cx: &mut TestAppContext) {
    eq_sidechain_at_the_smallest_size(cx, "ko-KR").await;
}

#[gpui_kit::test]
async fn a_removed_sidechain_source_reads_as_missing(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let own = add_track(cx, h, &view);
    let (device, _) = add_effect(cx, h, &view, own, BuiltInEffect::Compressor);
    let operation = RoutingOp::AddReturn {
        source: None,
        unit: BuiltInEffect::Equalizer.unit(),
    };
    route(cx, h, &view, operation);
    let bus = fx_returns(cx, &view)[0];
    let operation = RoutingOp::SetSidechain {
        channel: own,
        device,
        source: Some(bus),
    };
    route(cx, h, &view, operation);
    let editor = open_editor(cx, h, &view, own, device);
    route(cx, h, &view, RoutingOp::RemoveReturn(bus));
    assert_eq!(source(cx, &view, device), Some(bus));
    act(cx, editor, |w, _| {
        assert_eq!(
            w.find("dynamics-sidechain").label(),
            Some("Sidechain: Missing source")
        );
    });
    drive(cx, editor, |w, cx| {
        choose(w, cx, "dynamics-sidechain", "None")
    });
    assert_eq!(source(cx, &view, device), None);
}

#[gpui_kit::test]
async fn the_sidechain_menu_omits_its_own_channel_and_loops(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let other = add_track(cx, h, &view);
    let own = add_track(cx, h, &view);
    let (device, _) = add_effect(cx, h, &view, own, BuiltInEffect::Compressor);
    let operation = RoutingOp::AddGroup {
        name: "Heard by nobody".into(),
        members: vec![own],
    };
    route(cx, h, &view, operation);
    let (own_name, other_name) = (name(cx, &view, own), name(cx, &view, other));
    let editor = open_editor(cx, h, &view, own, device);
    drive(cx, editor, |w, cx| {
        w.click("dynamics-sidechain", cx);
        let menu = w.within("popup-menu");
        assert!(menu.try_find_by_label("None").is_some());
        assert!(menu.try_find_by_label(&other_name).is_some());
        for omitted in [own_name.as_str(), "Heard by nobody", "Master"] {
            assert!(menu.try_find_by_label(omitted).is_none(), "{omitted}");
        }
    });
}

#[gpui_kit::test]
async fn an_external_insert_with_a_sidechain_offers_it_in_its_slot_menu(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let other = add_track(cx, h, &view);
    let own = add_track(cx, h, &view);
    let device = add_insert(cx, h, &view, own, "Low pass");
    let commands = format!("slots-insert-commands-{own:?}-{device:?}");
    act(cx, h, |w, cx| {
        open_inserts(w, cx, own);
        w.click(commands.clone(), cx);
        // Nothing says that this plug-in has a sidechain input.
        let menu = w.within("popup-menu");
        assert!(menu.try_find_by_label("Sidechain").is_none());
        w.press("escape", cx);
    });

    let operation = RoutingOp::SetSidechain {
        channel: own,
        device,
        source: Some(other),
    };
    route(cx, h, &view, operation);
    let edits = history_len(cx, &view);
    act(cx, h, |w, cx| choose(w, cx, commands, "Sidechain"));
    act(cx, h, |w, cx| {
        let none = w.find_by_label("None").bounds().center();
        w.pointer_down(none, MouseButton::Left, cx);
        w.pointer_up(none, MouseButton::Left, cx);
    });
    cx.run_until_parked();
    assert_eq!(source(cx, &view, device), None);
    assert_eq!(history_len(cx, &view), edits + 1);
}
