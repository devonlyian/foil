use super::{
    compressor::{readout, slider},
    *,
};
use foil_project::session::effects::EffectParameter;
use gpui_kit::ScrollDelta;

/// Offsets of an EQ band's parameters from the band's first address.
const STATE: u64 = 0;
const FREQUENCY: u64 = 2;
const GAIN: u64 = 3;
const RANGE: u64 = 7;

const ON: f32 = 1.;
const NONE: f32 = 0.;

fn band_parameter(band: u64, offset: u64) -> EffectParameter {
    BuiltInEffect::Equalizer
        .parameter(32 * (band + 1) + offset)
        .unwrap()
}

/// A band's saved value. Bands count from zero.
fn setting(
    cx: &mut TestAppContext,
    view: &Entity<FoilApp>,
    device: DeviceId,
    band: u64,
    offset: u64,
) -> f32 {
    let DeviceId::Plugin(uuid) = device else {
        panic!("a built-in effect");
    };
    let param = Param::Effect {
        device: uuid,
        parameter: band_parameter(band, offset),
    };
    cx.update(|cx| view.read(cx).session.value(param).unwrap())
}

fn add_eq(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    id: ChannelId,
) -> DeviceId {
    let device = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let index = app.session.channel(id).unwrap().inserts().len();
            app.routing_edit(
                RoutingOp::Insert {
                    channel: id,
                    index,
                    unit: BuiltInEffect::Equalizer.unit(),
                },
                w,
                cx,
            );
            app.session.channel(id).unwrap().inserts()[index]
        })
    });
    cx.run_until_parked();
    device
}

fn windows(cx: &mut TestAppContext, view: &Entity<FoilApp>) -> Vec<(DeviceId, AnyWindowHandle)> {
    cx.update(|cx| {
        view.read(cx)
            .effect_windows
            .iter()
            .map(|open| (open.device, open.handle))
            .collect()
    })
}

fn slot_commands(track: ChannelId, device: DeviceId) -> String {
    format!("slots-insert-commands-{track:?}-{device:?}")
}

/// Opens the editor the way a keyboard user does: F11 on the insert's slot.
pub(super) fn open_editor(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    track: ChannelId,
    device: DeviceId,
) -> AnyWindowHandle {
    act(cx, h, |w, cx| {
        if w.try_find("mixer-overlay-close").is_none() {
            open_inserts(w, cx, track);
        }
        tab_to(w, cx, &slot_commands(track, device));
        w.press("f11", cx);
    });
    cx.run_until_parked();
    let (_, editor) = windows(cx, view)
        .into_iter()
        .find(|(open, _)| *open == device)
        .expect("an effect window for the device");
    assert_ne!(editor, h);
    editor
}

pub(super) fn is_open(cx: &mut TestAppContext, window: AnyWindowHandle) -> bool {
    cx.update_window(window, |_, _, _| ()).is_ok()
}

/// Input in an effect window, followed by the edit it forwards to the main window.
pub(super) fn drive(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    action: impl FnOnce(&mut Window, &mut App),
) {
    act(cx, window, action);
    cx.run_until_parked();
}

/// A track with one EQ, its editor open and one band added.
async fn editor_with_band(
    cx: &mut TestAppContext,
) -> (
    AnyWindowHandle,
    Entity<FoilApp>,
    ChannelId,
    DeviceId,
    AnyWindowHandle,
) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let device = add_eq(cx, h, &view, track);
    let editor = open_editor(cx, h, &view, track, device);
    drive(cx, editor, |w, cx| w.click("eq-add-band", cx));
    assert_eq!(setting(cx, &view, device, 0, STATE), ON);
    drive(cx, editor, |w, _| {
        assert!(w.find("eq-delete-band").visible())
    });
    (h, view, track, device, editor)
}

#[gpui_kit::test]
async fn each_effect_has_one_window_and_closing_it_returns_focus_to_its_slot(
    cx: &mut TestAppContext,
) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let first = add_eq(cx, h, &view, track);
    let second = add_eq(cx, h, &view, track);

    let editor = open_editor(cx, h, &view, track, first);
    assert_eq!(open_editor(cx, h, &view, track, first), editor);
    assert_eq!(windows(cx, &view), [(first, editor)]);

    let other = open_editor(cx, h, &view, track, second);
    assert_ne!(other, editor);
    assert_eq!(windows(cx, &view), [(first, editor), (second, other)]);

    // Escape in one window leaves the other effect's window alone.
    drive(cx, other, |w, cx| w.press("escape", cx));
    assert!(!is_open(cx, other));
    assert_eq!(windows(cx, &view), [(first, editor)]);
    act(cx, h, |w, _| {
        assert_eq!(w.find(slot_commands(track, second)).focused(), Some(true));
    });

    // The platform's close button takes the same path back.
    assert_eq!(open_editor(cx, h, &view, track, first), editor);
    drive(cx, editor, |w, _| w.remove_window());
    assert!(windows(cx, &view).is_empty());
    act(cx, h, |w, _| {
        assert_eq!(w.find(slot_commands(track, first)).focused(), Some(true));
    });

    let reopened = open_editor(cx, h, &view, track, first);
    assert!(is_open(cx, reopened));
}

#[gpui_kit::test]
async fn closing_an_effect_window_stops_its_monitor(cx: &mut TestAppContext) {
    let (h, view, _output) = open_manual(cx).await;
    let track = add_track(cx, h, &view);
    let device = add_eq(cx, h, &view, track);
    let editor = open_editor(cx, h, &view, track, device);
    let monitor = cx.update(|cx| {
        let open = &view.read(cx).effect_windows[0];
        open.view.read(cx).spectrum.monitor().cloned()
    });
    let monitor = monitor.expect("an open editor monitors its effect");
    assert!(monitor.enabled());

    drive(cx, editor, |w, _| w.remove_window());
    assert!(!monitor.enabled());
}

#[gpui_kit::test]
async fn dragging_a_point_previews_then_commits_one_undo_step(cx: &mut TestAppContext) {
    let (_, view, _, device, editor) = editor_with_band(cx).await;
    let frequency = setting(cx, &view, device, 0, FREQUENCY);
    let gain = setting(cx, &view, device, 0, GAIN);
    let edits = history_len(cx, &view);
    let effect = cx.update(|cx| view.read(cx).effect_windows[0].view.clone());

    let (start, end) = act(cx, editor, |w, cx| {
        let start = w.find("eq-band-1").bounds().center();
        let end = start + point(px(48.), px(-32.));
        w.pointer_down(start, MouseButton::Left, cx);
        w.pointer_move(end, Some(MouseButton::Left), cx);
        (start, end)
    });
    cx.run_until_parked();
    // The drag is audible and visible, but the project has not changed yet.
    cx.update(|cx| {
        let effect = effect.read(cx);
        let previewed = |offset| effect.preview_value(band_parameter(0, offset)).unwrap();
        assert!(previewed(FREQUENCY) > frequency);
        assert!(previewed(GAIN) > gain);
    });
    assert_eq!(setting(cx, &view, device, 0, FREQUENCY), frequency);
    assert_eq!(history_len(cx, &view), edits);
    act(cx, editor, |w, _| {
        assert!(w.find("eq-band-1").bounds().center().x > start.x);
    });

    drive(cx, editor, |w, cx| w.pointer_up(end, MouseButton::Left, cx));
    assert!(setting(cx, &view, device, 0, FREQUENCY) > frequency);
    assert!(setting(cx, &view, device, 0, GAIN) > gain);
    assert_eq!(history_len(cx, &view), edits + 1);
    cx.update(|cx| {
        assert_eq!(
            effect.read(cx).preview_value(band_parameter(0, FREQUENCY)),
            None
        );
    });

    drive(cx, editor, |w, cx| w.press(UNDO, cx));
    assert_eq!(setting(cx, &view, device, 0, FREQUENCY), frequency);
    assert_eq!(setting(cx, &view, device, 0, GAIN), gain);
    assert_eq!(setting(cx, &view, device, 0, STATE), ON);
    assert_eq!(history_len(cx, &view), edits);
    act(cx, editor, |w, _| {
        assert_eq!(w.find("eq-band-1").bounds().center(), start);
    });
}

#[gpui_kit::test]
async fn dragging_the_range_handle_previews_then_commits_one_undo_step(cx: &mut TestAppContext) {
    let (_, view, _, device, editor) = editor_with_band(cx).await;
    let gain = setting(cx, &view, device, 0, GAIN);
    let edits = history_len(cx, &view);
    let effect = cx.update(|cx| view.read(cx).effect_windows[0].view.clone());

    let end = act(cx, editor, |w, cx| {
        let start = w.find("eq-band-1-range").bounds().center();
        let end = start + point(px(0.), px(32.));
        w.pointer_down(start, MouseButton::Left, cx);
        w.pointer_move(end, Some(MouseButton::Left), cx);
        end
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let previewed = effect.read(cx).preview_value(band_parameter(0, RANGE));
        assert!(previewed.unwrap() < 0.);
    });
    assert_eq!(setting(cx, &view, device, 0, RANGE), 0.);
    assert_eq!(history_len(cx, &view), edits);

    drive(cx, editor, |w, cx| w.pointer_up(end, MouseButton::Left, cx));
    assert!(setting(cx, &view, device, 0, RANGE) < 0.);
    assert_eq!(setting(cx, &view, device, 0, GAIN), gain);
    assert_eq!(history_len(cx, &view), edits + 1);

    drive(cx, editor, |w, cx| w.press(UNDO, cx));
    assert_eq!(setting(cx, &view, device, 0, RANGE), 0.);
}

#[gpui_kit::test]
async fn escape_cancels_a_point_drag_before_it_closes_the_window(cx: &mut TestAppContext) {
    let (_, view, _, device, editor) = editor_with_band(cx).await;
    let frequency = setting(cx, &view, device, 0, FREQUENCY);
    let gain = setting(cx, &view, device, 0, GAIN);
    let edits = history_len(cx, &view);

    drive(cx, editor, |w, cx| {
        let start = w.find("eq-band-1").bounds().center();
        let end = start + point(px(48.), px(-32.));
        w.pointer_down(start, MouseButton::Left, cx);
        w.pointer_move(end, Some(MouseButton::Left), cx);
        w.press("escape", cx);
        // Neither a later move nor the release may revive the cancelled drag.
        w.pointer_move(end + point(px(24.), px(0.)), Some(MouseButton::Left), cx);
        w.pointer_up(end, MouseButton::Left, cx);
        assert_eq!(w.find("eq-band-1").bounds().center(), start);
    });
    assert!(is_open(cx, editor));
    assert_eq!(setting(cx, &view, device, 0, FREQUENCY), frequency);
    assert_eq!(setting(cx, &view, device, 0, GAIN), gain);
    assert_eq!(history_len(cx, &view), edits);

    drive(cx, editor, |w, cx| w.press("escape", cx));
    assert!(!is_open(cx, editor));
}

#[gpui_kit::test]
async fn a_band_is_added_moved_typed_and_deleted_with_the_keyboard(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let device = add_eq(cx, h, &view, track);
    let editor = open_editor(cx, h, &view, track, device);
    let edits = history_len(cx, &view);

    drive(cx, editor, |w, cx| {
        tab_to(w, cx, "eq-add-band");
        w.press("enter", cx);
    });
    assert_eq!(setting(cx, &view, device, 0, STATE), ON);
    assert_eq!(history_len(cx, &view), edits + 1);

    let frequency = setting(cx, &view, device, 0, FREQUENCY);
    let gain = setting(cx, &view, device, 0, GAIN);
    drive(cx, editor, |w, cx| {
        tab_to(w, cx, "eq-band-1");
        w.press("right", cx);
    });
    let higher = setting(cx, &view, device, 0, FREQUENCY);
    assert!(higher > frequency);
    drive(cx, editor, |w, cx| w.press("up", cx));
    assert!(setting(cx, &view, device, 0, GAIN) > gain);
    assert_eq!(history_len(cx, &view), edits + 3);
    drive(cx, editor, |w, cx| w.press("left", cx));
    assert!(setting(cx, &view, device, 0, FREQUENCY) < higher);
    drive(cx, editor, |w, cx| w.press("down", cx));
    assert_eq!(setting(cx, &view, device, 0, GAIN), gain);

    drive(cx, editor, |w, cx| w.press("enter", cx));
    act(cx, h, |w, _| {
        assert!(w.try_find("adjustment-input").is_none());
    });
    drive(cx, editor, |w, cx| {
        assert!(w.find("adjustment-input").visible());
        w.input("2k", cx);
        w.press("enter", cx);
    });
    assert_eq!(setting(cx, &view, device, 0, FREQUENCY), 2000.);

    let edits = history_len(cx, &view);
    drive(cx, editor, |w, cx| {
        tab_to(w, cx, "eq-band-1");
        w.press("delete", cx);
    });
    assert_eq!(setting(cx, &view, device, 0, STATE), NONE);
    assert_eq!(history_len(cx, &view), edits + 1);
    act(cx, editor, |w, _| {
        assert!(w.try_find("eq-band-1").is_none())
    });

    drive(cx, editor, |w, cx| w.press(UNDO, cx));
    assert_eq!(setting(cx, &view, device, 0, STATE), ON);
    assert_eq!(setting(cx, &view, device, 0, FREQUENCY), 2000.);
    act(cx, editor, |w, _| assert!(w.find("eq-band-1").visible()));
    drive(cx, editor, |w, cx| w.press(REDO, cx));
    assert_eq!(setting(cx, &view, device, 0, STATE), NONE);
    assert!(is_open(cx, editor));
}

#[gpui_kit::test]
async fn space_and_panic_work_from_the_effect_window(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    let track = import_at_start(cx, h, &view, wav(dir.path(), "Tone.wav", 48_000, 96_000)).await;
    let device = add_eq(cx, h, &view, track);
    let editor = open_editor(cx, h, &view, track, device);
    drive(cx, editor, |w, cx| w.click("eq-add-band", cx));

    drive(cx, editor, |w, cx| w.press("space", cx));
    assert!(render(&mut output, 4096) > 0.);
    cx.update(|cx| assert!(view.read(cx).transport.playing));
    drive(cx, editor, |w, cx| w.press("space", cx));
    render(&mut output, 2048);
    advance_meter(cx);
    cx.update(|cx| assert!(!view.read(cx).transport.playing));

    // Space belongs to the number being typed, and Panic still cuts through it.
    drive(cx, editor, |w, cx| w.press("space", cx));
    assert!(render(&mut output, 4096) > 0.);
    drive(cx, editor, |w, cx| {
        tab_to(w, cx, "eq-band-1");
        w.press("enter", cx);
    });
    drive(cx, editor, |w, cx| {
        assert!(w.find("adjustment-input").visible());
        w.press("space", cx);
    });
    cx.update(|cx| assert!(view.read(cx).transport.playing));
    drive(cx, editor, |w, cx| w.press("ctrl-shift-.", cx));
    cx.update(|cx| {
        let audio = view.read(cx).audio.as_ref().unwrap();
        assert!(audio.status.panic_latched);
    });
    let mut samples = [f32::NAN; 512];
    output.render(&mut samples, 2);
    assert!(samples.into_iter().all(|sample| sample == 0.));

    // Escape cancels the number first and only then closes the window.
    drive(cx, editor, |w, cx| {
        w.press("escape", cx);
        assert!(w.try_find("adjustment-input").is_none());
    });
    assert!(is_open(cx, editor));
    drive(cx, editor, |w, cx| w.press("space", cx));
    assert_eq!(render(&mut output, 1024), 0.);
    drive(cx, editor, |w, cx| w.press("escape", cx));
    assert!(!is_open(cx, editor));
}

#[gpui_kit::test]
async fn removing_the_effect_closes_its_window_and_history_does_not_reopen_it(
    cx: &mut TestAppContext,
) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let device = add_eq(cx, h, &view, track);
    let other = add_eq(cx, h, &view, track);

    // Removed from the rack.
    let editor = open_editor(cx, h, &view, track, device);
    let kept = open_editor(cx, h, &view, track, other);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.routing_edit(
                RoutingOp::Remove {
                    channel: track,
                    device,
                },
                w,
                cx,
            )
        })
    });
    cx.run_until_parked();
    assert!(!is_open(cx, editor));
    assert_eq!(windows(cx, &view), [(other, kept)]);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.execute(Command::Undo, w, cx))
    });
    cx.run_until_parked();
    assert_eq!(inserts(cx, &view, track), [device, other]);
    assert_eq!(windows(cx, &view), [(other, kept)]);

    // Its own Undo takes the insert, and then the track, away from under it.
    for _ in 0..3 {
        drive(cx, kept, |w, cx| w.press(UNDO, cx));
        if !is_open(cx, kept) {
            break;
        }
    }
    assert!(!is_open(cx, kept));
    assert!(windows(cx, &view).is_empty());
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.execute(Command::Redo, w, cx))
    });
    cx.run_until_parked();
    assert_eq!(inserts(cx, &view, track), [device, other]);
    assert!(windows(cx, &view).is_empty());
}

#[gpui_kit::test]
async fn an_open_editor_follows_language_and_theme_changes(cx: &mut TestAppContext) {
    let (_, _, _, _, editor) = editor_with_band(cx).await;
    let names = |w: &mut Window| {
        (
            w.find("eq-add-band").label().unwrap().to_owned(),
            w.find("eq-band-1").label().unwrap().to_owned(),
        )
    };
    let english = act(cx, editor, |w, _| names(w));

    cx.update(|cx| {
        cx.set_global(crate::preferences::Preferences::load(None, Some("ko-KR")));
        // Loaded settings take effect only once the app initializes from them.
        crate::preferences::Preferences::initialize(cx);
        cx.refresh_windows();
    });
    cx.run_until_parked();
    let korean = act(cx, editor, |w, _| names(w));
    assert_ne!(korean.0, english.0);
    assert_ne!(korean.1, english.1);

    for dark in [false, true] {
        cx.update(|cx| crate::theme::change(dark, None, cx));
        cx.run_until_parked();
        act(cx, editor, |w, _| {
            assert_eq!(names(w), korean);
            assert_on_screen(w, "eq-graph");
            assert_on_screen(w, "eq-band-1");
        });
    }
}

async fn editor_at_its_smallest(cx: &mut TestAppContext, system_tag: &'static str) {
    cx.update(|cx| {
        cx.set_global(crate::preferences::Preferences::load(
            None,
            Some(system_tag),
        ));
    });
    let (_, view, _, device, editor) = editor_with_band(cx).await;
    cx.simulate_window_resize(editor, size(px(640.), px(420.)));
    act(cx, editor, |w, _| {
        for id in ["eq-bypass", "eq-add-band", "eq-graph", "eq-band-1"] {
            assert_on_screen(w, id);
        }
        assert!(w.find("eq-graph").bounds().size.height >= px(120.));
    });

    // The controls still work where they moved to.
    drive(cx, editor, |w, cx| w.click("eq-add-band", cx));
    assert_eq!(setting(cx, &view, device, 1, STATE), ON);
    act(cx, editor, |w, _| assert_on_screen(w, "eq-band-2"));
}

#[gpui_kit::test]
async fn the_editor_fits_its_smallest_size_in_english(cx: &mut TestAppContext) {
    editor_at_its_smallest(cx, "en-US").await;
}

#[gpui_kit::test]
async fn the_editor_fits_its_smallest_size_in_korean(cx: &mut TestAppContext) {
    editor_at_its_smallest(cx, "ko-KR").await;
}

#[gpui_kit::test]
async fn a_drag_shows_in_the_band_controls_and_escape_reverts_them(cx: &mut TestAppContext) {
    let (_, _, _, device, editor) = editor_with_band(cx).await;
    let DeviceId::Plugin(uuid) = device else {
        panic!("a built-in effect");
    };
    let shown = |w: &mut Window| {
        [FREQUENCY, GAIN].map(|offset| {
            let address = band_parameter(0, offset).address();
            let readout = w.find(readout(uuid, address)).label().unwrap().to_owned();
            let width = w.find(slider(uuid, address)).bounds().size.width;
            let thumb = w
                .within(slider(uuid, address))
                .find(("slider-thumb", 0_u32))
                .bounds()
                .center();
            (readout, thumb, width)
        })
    };
    let before = act(cx, editor, |w, _| shown(w));

    let end = act(cx, editor, |w, cx| {
        let start = w.find("eq-band-1").bounds().center();
        let end = start + point(px(48.), px(-32.));
        w.pointer_down(start, MouseButton::Left, cx);
        w.pointer_move(end, Some(MouseButton::Left), cx);
        end
    });
    cx.run_until_parked();
    act(cx, editor, |w, _| {
        for (during, before) in shown(w).iter().zip(&before) {
            assert_ne!(during.0, before.0);
            assert!(during.1.x > before.1.x);
            assert_eq!(during.2, before.2, "the slider keeps its width");
        }
    });

    drive(cx, editor, |w, cx| {
        w.press("escape", cx);
        w.pointer_up(end, MouseButton::Left, cx);
    });
    act(cx, editor, |w, _| assert_eq!(shown(w), before));
}

#[gpui_kit::test]
async fn the_wheel_moves_keyboard_focus_to_the_band_it_selects(cx: &mut TestAppContext) {
    let (_, view, _, device, editor) = editor_with_band(cx).await;
    // The second band lands on top of the first.
    drive(cx, editor, |w, cx| w.click("eq-add-band", cx));
    drive(cx, editor, |w, cx| tab_to(w, cx, "eq-band-1"));
    drive(cx, editor, |w, cx| {
        w.scroll("eq-band-2", ScrollDelta::Pixels(point(px(0.), px(40.))), cx);
    });
    drive(cx, editor, |w, cx| w.press("delete", cx));
    assert_eq!(setting(cx, &view, device, 1, STATE), NONE);
    assert_eq!(setting(cx, &view, device, 0, STATE), ON);
}
