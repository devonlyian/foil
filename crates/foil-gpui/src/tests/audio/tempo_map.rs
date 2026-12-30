use foil_project::{
    history::Edit,
    session::timing::{Marker, MarkerBase, MarkerTrack, TimingChange, TimingEdit},
    time::{MIDI_PPQ, TempoMap, TempoPoint, TempoRate, Transition},
};
use uuid::Uuid;

use super::{
    recording::{apply_setup, arm, menu_item, open_recording, pump_record, select_input_and_route},
    *,
};
use crate::tests::responsive::select_menu_item;

mod performance;

#[gpui_kit::test]
async fn tempo_map_marker_edit_and_undo_leave_the_playing_arrangement_installed(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Bed.wav", 48_000, 240_000)).await;

    act(cx, h, |w, cx| w.click("play", cx));
    let heard = render(&mut output, 24_000);
    assert!(heard > 0.);
    awaiting_playback(cx, h, &view, 1.).await;
    let installed = cx.update(|cx| {
        let app = view.read(cx);
        (
            app.session.structure_revision(),
            app.audio.as_ref().unwrap().status.structure,
        )
    });

    act(cx, h, |window, cx| {
        view.update(cx, |app, cx| {
            let marker = Marker::new(Uuid::from_u128(1), "Chorus".into(), 3840).unwrap();
            let markers = MarkerTrack::new(MarkerBase::Musical, vec![marker]).unwrap();
            let edit = TimingEdit::new(&app.session, TimingChange::Markers(markers)).unwrap();
            app.execute(Command::Timing(Box::new(edit)), window, cx);
        });
    });
    cx.run_until_parked();

    let assert_uninterrupted = |cx: &mut TestAppContext, markers: usize| {
        cx.update(|cx| {
            let app = view.read(cx);
            assert_eq!(app.session.markers().items().len(), markers);
            assert!(app.transport.playing);
            let status = &app.audio.as_ref().unwrap().status;
            assert_eq!(status.state, PlaybackState::Playing);
            assert_eq!(
                (app.session.structure_revision(), status.structure),
                installed
            );
        });
    };
    assert_uninterrupted(cx, 1);
    assert!(matches!(
        cx.update(|cx| view.read(cx).session.history().past().last().cloned()),
        Some(Edit::Markers(_))
    ));
    assert_eq!(render(&mut output, 24_000), heard);
    awaiting_playback(cx, h, &view, 2.).await;

    act(cx, h, |w, cx| w.press(UNDO, cx));
    cx.run_until_parked();
    assert_uninterrupted(cx, 0);
    assert_eq!(render(&mut output, 24_000), heard);
    awaiting_playback(cx, h, &view, 3.).await;
}

const BAR: u64 = 4 * MIDI_PPQ;

pub(super) async fn choose_timebase(cx: &mut TestAppContext, h: AnyWindowHandle, item: &str) {
    act(cx, h, |w, cx| w.click("arrange-timebase", cx));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| select_menu_item(w, cx, item));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
}

/// Wide headers have one toggle per lane; narrower ones fold them into a menu.
fn toggle_lane(cx: &mut TestAppContext, h: AnyWindowHandle, toggle: &'static str, item: &str) {
    let toggled = act(cx, h, |w, cx| {
        let available = w.try_find(toggle).is_some_and(|t| t.visible());
        if available {
            w.click(toggle, cx);
        }
        available
    });
    if !toggled {
        choose(cx, h, "global-tracks", item);
    }
}

fn show_lane(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    lane: &'static str,
    toggle: &'static str,
    item: &str,
) {
    act(cx, h, |w, _| w.activate_window());
    cx.run_until_parked();
    if act(cx, h, |w, _| w.try_find(lane).is_none()) {
        toggle_lane(cx, h, toggle, item);
    }
    act(cx, h, |w, _| assert!(w.find(lane).visible()));
}

fn show_tempo(cx: &mut TestAppContext, h: AnyWindowHandle) {
    show_lane(cx, h, "tempo-lane", "global-toggle-tempo", "Tempo");
}

fn show_signature(cx: &mut TestAppContext, h: AnyWindowHandle) {
    show_lane(
        cx,
        h,
        "signature-lane",
        "global-toggle-signature",
        "Time signature",
    );
}

fn show_markers(cx: &mut TestAppContext, h: AnyWindowHandle) {
    show_lane(cx, h, "marker-lane", "global-toggle-markers", "Markers");
}

fn tempo_point(pulse: u64) -> (&'static str, u64) {
    ("tempo-point", pulse)
}

fn signature_point(bar: u64) -> (&'static str, u64) {
    ("signature-point", bar)
}

fn marker_id(id: Uuid) -> SharedString {
    id.to_string().into()
}

/// Position of `beat` on a global lane, `below` of its height from the top.
fn lane_at(
    w: &Window,
    view: &Entity<FoilApp>,
    cx: &App,
    lane: &'static str,
    beat: f64,
    below: f32,
) -> Point<Pixels> {
    let bounds = w.find(lane).bounds();
    point(
        bounds.left() + bounds.size.width * beat_fraction(view, cx, beat),
        bounds.top() + bounds.size.height * below,
    )
}

/// The tempo lane draws the visible range inset by a twelfth of its height.
fn tempo_at(w: &Window, view: &Entity<FoilApp>, cx: &App, beat: f64, bpm: f32) -> Point<Pixels> {
    let (min, max) = view.read(cx).session.tempo_view();
    let fraction = (f32::from(max) - bpm) / f32::from(max - min);
    lane_at(
        w,
        view,
        cx,
        "tempo-lane",
        beat,
        1. / 12. + fraction * 10. / 12.,
    )
}

fn click_on(w: &mut Window, cx: &mut App, lane: &'static str, at: Point<Pixels>) {
    let origin = w.find(lane).bounds().origin;
    w.click_at(lane, at - origin, cx);
}

fn rate(bpm: f64) -> TempoRate {
    TempoRate::from_bpm(bpm).unwrap()
}

fn hold(pulse: u64, bpm: f64) -> TempoPoint {
    TempoPoint::new(pulse, rate(bpm), Transition::Hold)
}

fn install_map(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    points: Vec<TempoPoint>,
) {
    act(cx, h, |window, cx| {
        view.update(cx, |app, cx| {
            let map = TempoMap::new(points, app.session.tempo().meters().to_vec()).unwrap();
            let edit = TimingEdit::new(&app.session, TimingChange::Map(map)).unwrap();
            app.execute(Command::Timing(Box::new(edit)), window, cx);
        });
    });
    cx.run_until_parked();
}

fn history(view: &Entity<FoilApp>, cx: &App) -> usize {
    view.read(cx).session.history().past().len()
}

fn points(view: &Entity<FoilApp>, cx: &App) -> Vec<(u64, f64)> {
    view.read(cx)
        .session
        .tempo()
        .points()
        .iter()
        .map(|p| (p.pulse(), p.rate().bpm()))
        .collect()
}

fn meters(view: &Entity<FoilApp>, cx: &App) -> Vec<(u64, u8, u8)> {
    view.read(cx)
        .session
        .tempo()
        .meters()
        .iter()
        .map(|m| (m.bar(), m.numerator(), m.denominator()))
        .collect()
}

fn markers(view: &Entity<FoilApp>, cx: &App) -> Vec<(u64, String)> {
    view.read(cx)
        .session
        .markers()
        .items()
        .iter()
        .map(|m| (m.at(), m.name().to_owned()))
        .collect()
}

fn replace_field(w: &mut Window, cx: &mut App, id: &'static str, text: &str) {
    w.click(id, cx);
    w.press("secondary-a", cx);
    w.input(text, cx);
}

fn assert_near(actual: f64, expected: f64) {
    // One pixel of the 96-unit lane is a little over two BPM.
    assert!(
        (actual - expected).abs() <= 3.,
        "{actual} BPM is not near {expected}"
    );
}

#[gpui_kit::test]
async fn tempo_map_pointer_adds_moves_and_cancels_tempo_points(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Bed.wav", 48_000, 240_000)).await;
    show_tempo(cx, h);
    let before = cx.update(|cx| history(&view, cx));

    act(cx, h, |w, cx| {
        let at = tempo_at(w, &view, cx, 8., 90.);
        click_on(w, cx, "tempo-lane", at);
    });
    cx.run_until_parked();
    act(cx, h, |_, cx| {
        let points = points(&view, cx);
        assert_eq!(points.len(), 2);
        assert_eq!(points[1].0, 2 * BAR);
        assert_near(points[1].1, 90.);
        // Appending turns the previous hold into a ramp to the new point.
        assert!(matches!(
            view.read(cx).session.tempo().points()[0].transition(),
            Transition::Ramp { bend: 0, end: None }
        ));
        assert_eq!(history(&view, cx), before + 1);
    });
    let added = cx.update(|cx| points(&view, cx));

    let drag_to = |w: &mut Window, cx: &mut App| {
        let from = w.find(tempo_point(2 * BAR)).bounds().center();
        let to = tempo_at(w, &view, cx, 12., 150.);
        w.pointer_down(from, MouseButton::Left, cx);
        w.pointer_move(to, Some(MouseButton::Left), cx);
        // The draft never reaches the song before release.
        assert_eq!(history(&view, cx), before + 1);
        assert!(view.read(cx).time.globals.busy());
        to
    };
    for cancel in ["escape", "tab"] {
        act(cx, h, |w, cx| {
            let to = drag_to(w, cx);
            w.press(cancel, cx);
            w.pointer_up(to, MouseButton::Left, cx);
        });
        cx.run_until_parked();
        act(cx, h, |_, cx| {
            assert!(!view.read(cx).time.globals.busy(), "{cancel}");
            assert_eq!(points(&view, cx), added, "{cancel}");
            assert_eq!(history(&view, cx), before + 1, "{cancel}");
        });
    }

    act(cx, h, |w, cx| {
        let to = drag_to(w, cx);
        w.pointer_up(to, MouseButton::Left, cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        let moved = points(&view, cx);
        assert_eq!(moved.len(), 2);
        assert_eq!(moved[1].0, 3 * BAR);
        assert_near(moved[1].1, 150.);
        assert_eq!(history(&view, cx), before + 2);
        w.press(UNDO, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(points(&view, cx), added));
}

#[gpui_kit::test]
async fn tempo_map_review_clicking_a_curve_preserves_its_timing(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    install_map(
        cx,
        h,
        &view,
        vec![
            TempoPoint::new(
                0,
                rate(120.),
                Transition::Ramp {
                    bend: 45,
                    end: Some(rate(180.)),
                },
            ),
            hold(2 * BAR, 100.),
        ],
    );
    show_tempo(cx, h);
    let before = cx.update(|cx| view.read(cx).session.tempo().clone());
    act(cx, h, |w, cx| {
        let bpm = before.bpm_at_pulse(BAR / 2);
        let at = tempo_at(w, &view, cx, 2., bpm as f32);
        click_on(w, cx, "tempo-lane", at);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        let map = view.read(cx).session.tempo();
        assert_eq!(map.points()[1].pulse(), BAR / 2);
        for pulse in (0..=3 * BAR).step_by(MIDI_PPQ as usize / 4) {
            assert_eq!(map.time_at_pulse(pulse), before.time_at_pulse(pulse));
        }
        w.press(UNDO, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(view.read(cx).session.tempo(), &before));
}

#[gpui_kit::test]
async fn tempo_map_review_curve_selection_and_sideways_drag(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    install_map(
        cx,
        h,
        &view,
        vec![
            TempoPoint::new(0, rate(120.), Transition::Ramp { bend: 0, end: None }),
            hold(2 * BAR, 180.),
        ],
    );
    show_tempo(cx, h);
    act(cx, h, |w, cx| {
        w.click(tempo_point(0), cx);
        w.press("enter", cx);
        w.click("global-form-curve", cx);
        w.click("global-form-apply", cx);
    });
    cx.run_until_parked();
    let split = cx.update(|cx| {
        let map = view.read(cx).session.tempo();
        assert!(map.bpm_at_pulse(BAR) > 150.);
        map.split_at_pulse(BAR).unwrap()
    });
    install_map(cx, h, &view, split.points().to_vec());
    act(cx, h, |w, cx| {
        w.click(tempo_point(0), cx);
        let handle = w.find("tempo-handle").bounds().center();
        w.drag(handle, handle + point(px(16.), px(0.)), cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(view.read(cx).session.tempo(), &split));
}

#[gpui_kit::test]
async fn tempo_map_curve_handle_and_keyboard_edit_selected_points(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    install_map(
        cx,
        h,
        &view,
        vec![
            TempoPoint::new(0, rate(120.), Transition::Ramp { bend: 0, end: None }),
            hold(2 * BAR, 180.),
        ],
    );
    show_tempo(cx, h);
    let before = cx.update(|cx| history(&view, cx));
    let straight = cx.update(|cx| view.read(cx).session.tempo().bpm_at_pulse(BAR));

    act(cx, h, |w, cx| {
        w.click(tempo_point(0), cx);
        let from = w.find("tempo-handle").bounds().center();
        w.drag(from, from - point(px(0.), px(20.)), cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        let map = view.read(cx).session.tempo();
        assert!(matches!(
            map.points()[0].transition(),
            Transition::Ramp { bend, .. } if bend > 0
        ));
        // Raising the handle raises the middle of a rising ramp.
        assert!(map.bpm_at_pulse(BAR) > straight);
        assert_eq!(history(&view, cx), before + 1);

        // The origin stays; the last point is deletable from the keyboard.
        w.click(tempo_point(0), cx);
        w.press("delete", cx);
        assert_eq!(points(&view, cx).len(), 2);
        w.press("end", cx);
        w.press("enter", cx);
        assert!(w.find("global-form").visible());
        replace_field(w, cx, "global-form-bpm", "99.125");
        w.press("enter", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("global-form").is_none());
        assert_eq!(points(&view, cx)[1], (2 * BAR, 99.125));
        assert!(
            w.find(tempo_point(2 * BAR))
                .label()
                .unwrap()
                .contains("99.125")
        );

        w.press("enter", cx);
        replace_field(w, cx, "global-form-bpm", "0");
        w.press("enter", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        // Invalid input keeps the form and the song.
        assert!(w.find("global-form-error").visible());
        assert_eq!(points(&view, cx)[1], (2 * BAR, 99.125));
        w.press("escape", cx);
        assert!(w.try_find("global-form").is_none());

        w.press("home", cx);
        w.press("right", cx);
        w.press("delete", cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(points(&view, cx), [(0, 120.)]));
}

#[gpui_kit::test]
async fn tempo_map_signature_changes_insert_move_to_barlines_and_delete(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Bed.wav", 48_000, 240_000)).await;
    show_signature(cx, h);
    let before = cx.update(|cx| history(&view, cx));

    act(cx, h, |w, cx| {
        seek_ruler_beat(w, cx, &view, 8.);
        w.click(signature_point(1), cx);
        w.press("insert", cx);
        replace_field(w, cx, "global-form-numerator", "3");
        replace_field(w, cx, "global-form-denominator", "3");
        w.click("global-form-apply", cx);
        assert!(w.find("global-form-error").visible());
        assert_eq!(meters(&view, cx), [(1, 4, 4)]);
        replace_field(w, cx, "global-form-denominator", "4");
        w.click("global-form-apply", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(meters(&view, cx), [(1, 4, 4), (3, 3, 4)]);
        assert_eq!(history(&view, cx), before + 1);
        assert!(w.find(signature_point(3)).label().unwrap().contains("3/4"));

        let from = w.find(signature_point(3)).bounds().center();
        // Point drags are relative: move by the distance from bar 3 to bar 4.
        let delta = lane_at(w, &view, cx, "signature-lane", 12., 0.5).x
            - lane_at(w, &view, cx, "signature-lane", 8., 0.5).x;
        w.drag(from, from + point(delta, px(0.)), cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(meters(&view, cx), [(1, 4, 4), (4, 3, 4)]);
        assert_eq!(history(&view, cx), before + 2);

        // Bar 1 cannot be removed; a later change can.
        w.click(signature_point(1), cx);
        w.press("backspace", cx);
        assert_eq!(meters(&view, cx).len(), 2);
        w.click(signature_point(4), cx);
        assert!(w.find(signature_point(4)).selected().unwrap_or_default());
        w.press("delete", cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(meters(&view, cx), [(1, 4, 4)]));
}

#[gpui_kit::test]
async fn tempo_map_markers_are_added_named_navigated_and_moved_from_keys_and_pointer(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Bed.wav", 48_000, 480_000)).await;
    show_markers(cx, h);
    act(cx, h, |w, cx| w.click("play", cx));
    assert!(render(&mut output, 4096) > 0.);
    act(cx, h, |w, cx| w.click("stop", cx));
    let before = cx.update(|cx| history(&view, cx));

    act(cx, h, |w, cx| {
        seek_ruler_beat(w, cx, &view, 0.);
        w.press("y", cx);
        w.press("y", cx);
        assert_eq!(markers(&view, cx), [(0, "1".to_owned())]);
        assert_eq!(history(&view, cx), before + 1);

        seek_ruler_beat(w, cx, &view, 8.);
        w.press("shift-y", cx);
        w.click("global-form-name", cx);
        w.press("secondary-a", cx);
        // Typing Y into the name never adds a marker.
        w.press("y", cx);
        assert_eq!(markers(&view, cx).len(), 1);

        let bounds = w.find("global-form-name").bounds();
        let input = view.read(cx).time.globals.name_input().unwrap().clone();
        TestInput::new(ElementInputHandler::new(bounds, input.clone()), w).compose_text(
            None,
            "후",
            Some(1..1),
            cx,
        );
        assert!(input.read(cx).is_composing());
        // Panic works over the composing modal form and leaves it alone.
        w.press("ctrl-shift-.", cx);
        assert!(view.read(cx).audio.as_ref().unwrap().status.panic_latched);
        assert!(input.read(cx).is_composing());
        // The first Esc only cancels the composition.
        w.press("escape", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.find("global-form").visible());
        assert!(!view.read(cx).time.globals.composing(cx));
        assert_eq!(markers(&view, cx).len(), 1);
        replace_field(w, cx, "global-form-name", "후렴");
        w.press("enter", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("global-form").is_none());
        assert_eq!(
            markers(&view, cx),
            [(0, "1".to_owned()), (2 * BAR, "후렴".to_owned())]
        );
        w.click("resume-output", cx);
        seek_ruler_beat(w, cx, &view, 8.);
        w.press("shift-b", cx);
        assert_eq!(view.read(cx).transport.beat, 0.);
        w.press("shift-b", cx);
        assert_eq!(view.read(cx).transport.beat, 0.);
        w.press("shift-n", cx);
        assert_eq!(view.read(cx).transport.beat, 8.);
        w.press("shift-n", cx);
        assert_eq!(view.read(cx).transport.beat, 8.);

        let id = view.read(cx).session.markers().items()[1].id();
        w.double_click(marker_id(id), cx);
        replace_field(w, cx, "global-form-name", "Chorus");
        w.press("enter", cx);
    });
    cx.run_until_parked();
    let edited = cx.update(|cx| history(&view, cx));
    act(cx, h, |w, cx| {
        assert_eq!(markers(&view, cx)[1], (2 * BAR, "Chorus".to_owned()));
        let id = view.read(cx).session.markers().items()[1].id();
        let from = w.find(marker_id(id)).bounds().center();
        let delta = lane_at(w, &view, cx, "marker-lane", 12., 0.5).x
            - lane_at(w, &view, cx, "marker-lane", 8., 0.5).x;
        w.drag(from, from + point(delta, px(0.)), cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(markers(&view, cx)[1], (3 * BAR, "Chorus".to_owned()));
        assert_eq!(history(&view, cx), edited + 1);
        w.press(UNDO, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(markers(&view, cx)[1].0, 2 * BAR));
}

#[gpui_kit::test]
async fn tempo_map_lanes_edit_during_playback_and_collapse_without_losing_data(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Bed.wav", 48_000, 480_000)).await;
    show_tempo(cx, h);
    show_markers(cx, h);
    act(cx, h, |w, cx| w.click("play", cx));
    assert!(render(&mut output, 24_000) > 0.);
    awaiting_playback(cx, h, &view, 1.).await;

    act(cx, h, |w, cx| {
        let at = tempo_at(w, &view, cx, 8., 120.);
        click_on(w, cx, "tempo-lane", at);
        w.press("y", cx);
    });
    cx.run_until_parked();
    act(cx, h, |_, cx| {
        assert_eq!(points(&view, cx).len(), 2);
        assert_eq!(markers(&view, cx).len(), 1);
        assert!(view.read(cx).transport.playing);
    });
    assert!(render(&mut output, 4096) > 0.);
    let (added, marked) = cx.update(|cx| (points(&view, cx), markers(&view, cx)));
    let before = cx.update(|cx| history(&view, cx));

    toggle_lane(cx, h, "global-toggle-tempo", "Tempo");
    toggle_lane(cx, h, "global-toggle-markers", "Markers");
    act(cx, h, |w, cx| {
        assert!(w.try_find("tempo-lane").is_none());
        assert!(w.try_find("marker-lane").is_none());
        let app = view.read(cx);
        assert!(app.transport.playing);
        assert_eq!(history(&view, cx), before);
    });
    assert!(render(&mut output, 4096) > 0.);
    show_tempo(cx, h);
    show_markers(cx, h);
    cx.update(|cx| {
        assert_eq!(points(&view, cx), added);
        assert_eq!(markers(&view, cx), marked);
    });
}

#[gpui_kit::test]
async fn tempo_map_signature_on_empty_ruler_preserves_elapsed_cursor(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    show_signature(cx, h);
    act(cx, h, |w, cx| {
        seek_ruler_beat(w, cx, &view, 4.);
        w.click("signature-add", cx);
        replace_field(w, cx, "global-form-numerator", "6");
        replace_field(w, cx, "global-form-denominator", "8");
        w.press("enter", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).transport.beat, 4.);
        assert!(w.find("meter").label().unwrap().contains("6/8"));
        assert_eq!(
            view.read(cx).session.end_time(),
            foil_project::time::Time::ZERO
        );
    });
}

#[gpui_kit::test]
async fn tempo_map_time_linear_axis_spaces_points_by_seconds(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    cx.run_until_parked();
    // Equal four-beat sections lasting two and four seconds.
    install_map(
        cx,
        h,
        &view,
        vec![hold(0, 120.), hold(BAR, 60.), hold(2 * BAR, 120.)],
    );
    show_tempo(cx, h);
    let widths = |cx: &mut TestAppContext| {
        act(cx, h, |w, _| {
            let x = |pulse| w.find(tempo_point(pulse)).bounds().center().x;
            (f32::from(x(BAR) - x(0)), f32::from(x(2 * BAR) - x(BAR)))
        })
    };
    let (first, second) = widths(cx);
    assert!((second - first).abs() <= 1., "{first} {second}");

    choose_timebase(cx, h, "Time-linear").await;
    let (first, second) = widths(cx);
    assert!((second - 2. * first).abs() <= 2., "{first} {second}");

    choose_timebase(cx, h, "Beat-linear").await;
    let (first, second) = widths(cx);
    assert!((second - first).abs() <= 1., "{first} {second}");
}

#[gpui_kit::test]
async fn tempo_map_marker_key_yields_to_musical_typing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_recording(cx, dir.path()).await;
    act(cx, h, |w, cx| {
        show_browser(w, cx);
        w.click("browser-tab-instruments", cx);
        w.click("browser-foil-piano", cx);
        w.press("enter", cx);
        w.press("f2", cx);
        w.press("r", cx);
    });
    act(cx, h, |w, cx| {
        menu_item(w, cx, "midi-source", "Computer keyboard")
    });
    cx.run_until_parked();
    apply_setup(cx, h);
    act(cx, h, |w, cx| {
        w.press("r", cx);
        w.click("piano-performance", cx);
        assert!(view.read(cx).keyboard_performance());
        assert_eq!(w.find("piano-grid").focused(), Some(true));
        let before = history(&view, cx);
        w.press("y", cx);
        w.press("shift-y", cx);
        assert!(markers(&view, cx).is_empty());
        assert!(w.try_find("global-form").is_none());
        assert_eq!(history(&view, cx), before);
    });
}

#[gpui_kit::test]
async fn tempo_map_demo_refuses_marker_keys(cx: &mut TestAppContext) {
    cx.update(crate::initialize).unwrap();
    let (h, view) = open_mode(cx, 1280., 800., SessionMode::Demo).await;
    act(cx, h, |w, cx| {
        let before = history(&view, cx);
        view.update(cx, |app, cx| app.time.focus_ruler(w, cx));
        w.press("y", cx);
        w.press("shift-y", cx);
        assert!(markers(&view, cx).is_empty());
        assert!(w.try_find("global-form").is_none());
        assert_eq!(history(&view, cx), before);
    });
}

#[gpui_kit::test]
async fn tempo_map_recording_refuses_marker_keys(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    act(cx, h, |w, cx| w.click("add-audio-track", cx));
    let track = cx.update(|cx| view.read(cx).selected);
    act(cx, h, |w, cx| w.press("r", cx));
    select_input_and_route(cx, h);
    apply_setup(cx, h);
    arm(cx, h, track);
    act(cx, h, |w, cx| w.click("record", cx));
    cx.run_until_parked();
    pump_record(&mut output);
    let before = cx.update(|cx| history(&view, cx));
    act(cx, h, |w, cx| {
        assert!(view.read(cx).recording_busy());
        view.update(cx, |app, cx| app.time.focus_ruler(w, cx));
        w.press("y", cx);
        w.press("shift-y", cx);
        assert!(markers(&view, cx).is_empty());
        assert!(w.try_find("global-form").is_none());
        assert_eq!(history(&view, cx), before);
        w.click("stop", cx);
    });
    pump_record(&mut output);
    cx.wait_for(h, TIMEOUT, |_, cx| !view.read(cx).recording_busy())
        .await;
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.time.focus_ruler(w, cx));
        w.press("y", cx);
        assert_eq!(markers(&view, cx).len(), 1);
    });
}

#[gpui_kit::test]
async fn tempo_map_play_overlaps_switch_keeps_layered_clips_and_undoes_once(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let bed = wav(dir.path(), "Bed.wav", 48_000, 240_000);
    let track = import_at_start(cx, h, &view, bed).await;
    let top = wav(dir.path(), "Top.wav", 48_000, 48_000);
    let lane = format!("timeline-lane-{track:?}");
    act(cx, h, |w, cx| {
        let bounds = w.find(lane.clone()).bounds();
        drop_files(
            w,
            cx,
            point(bounds.left() + px(1.), bounds.center().y),
            vec![top],
        );
    });
    wait_for_clips(cx, h, &view, 2).await;

    let covered = format!("covered-{:?}", (track, 0_u64));
    let overlaps = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let app = view.read(cx);
            assert_eq!(app.session.clips().len(), 2);
            app.session.channel(track).unwrap().play_overlaps()
        })
    };
    let before = cx.update(|cx| history(&view, cx));
    assert!(!overlaps(cx));
    act(cx, h, |w, cx| {
        assert!(w.try_find(covered.clone()).is_some());
        w.press("f4", cx);
    });
    act(cx, h, |w, cx| w.click("play-overlaps", cx));
    cx.run_until_parked();
    assert!(overlaps(cx));
    act(cx, h, |w, cx| {
        assert!(w.try_find(covered.clone()).is_none());
        assert_eq!(history(&view, cx), before + 1);
        view.update(cx, |app, cx| app.time.focus_ruler(w, cx));
        w.press(UNDO, cx);
    });
    cx.run_until_parked();
    assert!(!overlaps(cx));
    act(cx, h, |w, _| assert!(w.try_find(covered.clone()).is_some()));
}

/// The `(start, length)` of each clip in seconds, in clip ID order.
fn clip_spans(view: &Entity<FoilApp>, cx: &App) -> Vec<(f64, f64)> {
    view.read(cx)
        .session
        .clips()
        .iter()
        .map(|clip| {
            let time = clip.time_range().unwrap();
            let start = time.start.seconds();
            (start, time.end.seconds() - start)
        })
        .collect()
}

fn assert_span(actual: (f64, f64), expected: (f64, f64)) {
    assert!(
        (actual.0 - expected.0).abs() < 1e-3 && (actual.1 - expected.1).abs() < 1e-3,
        "{actual:?} is not {expected:?}"
    );
}

fn tempo_mode(
    view: &Entity<FoilApp>,
    cx: &App,
    track: ChannelId,
) -> foil_project::session::timing::AudioTempo {
    view.read(cx).session.channel(track).unwrap().tempo_mode()
}

#[gpui_kit::test]
async fn tempo_map_track_modes_and_file_tempo_move_and_stretch_clips(cx: &mut TestAppContext) {
    use foil_project::session::timing::AudioTempo;

    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let track = import_at_start(cx, h, &view, wav(dir.path(), "Bed.wav", 48_000, 96_000)).await;
    let lane = format!("timeline-lane-{track:?}");
    let later = wav(dir.path(), "Later.wav", 48_000, 96_000);
    act(cx, h, |w, cx| {
        let bounds = w.find(lane.clone()).bounds();
        let x = bounds.left() + bounds.size.width * beat_fraction(&view, cx, 8.);
        drop_files(w, cx, point(x, bounds.center().y), vec![later]);
    });
    wait_for_clips(cx, h, &view, 2).await;
    let placed = cx.update(|cx| {
        assert_eq!(tempo_mode(&view, cx, track), AudioTempo::Follow);
        clip_spans(&view, cx)[1]
    });
    assert!(placed.0 > 0.);

    // Follow keeps the quarter position of the start and the length in seconds.
    install_map(cx, h, &view, vec![hold(0, 150.)]);
    let followed = (placed.0 * 120. / 150., 2.);
    cx.update(|cx| assert_span(clip_spans(&view, cx)[1], followed));

    let before = cx.update(|cx| history(&view, cx));
    act(cx, h, |w, cx| w.press("f4", cx));
    choose(cx, h, "track-tempo", "Timestretch");
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(tempo_mode(&view, cx, track), AudioTempo::Stretch);
        // Without a file tempo only the start can follow.
        assert_span(clip_spans(&view, cx)[1], followed);
        assert!(w.find("inspector-no-file-tempo").visible());
        assert_eq!(history(&view, cx), before + 1);
        w.click("file-tempo", cx);
        assert!(w.find("timing-form-impact").visible());
        w.input("120", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("timing-form").is_none());
        assert!(w.try_find("inspector-no-file-tempo").is_none());
        assert_span(clip_spans(&view, cx)[1], (followed.0, 1.6));
        assert_eq!(history(&view, cx), before + 2);
    });

    choose(cx, h, "track-tempo", "Don’t follow");
    cx.run_until_parked();
    act(cx, h, |_, cx| {
        assert_eq!(tempo_mode(&view, cx, track), AudioTempo::Fixed);
        assert_span(clip_spans(&view, cx)[1], followed);
    });
    install_map(cx, h, &view, vec![hold(0, 100.)]);
    cx.update(|cx| assert_span(clip_spans(&view, cx)[1], followed));
}

#[gpui_kit::test]
async fn tempo_map_speed_and_file_tempo_entries_work_from_the_keyboard(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Bed.wav", 48_000, 96_000)).await;
    let before = cx.update(|cx| history(&view, cx));
    let open_entry = |cx: &mut TestAppContext, item: &str| {
        act(cx, h, |w, cx| w.click("clip-actions", cx));
        cx.run_until_parked();
        act(cx, h, |w, cx| select_menu_item(w, cx, item));
        cx.run_until_parked();
    };

    open_entry(cx, "Speedup…");
    act(cx, h, |w, cx| {
        assert!(w.find("timing-form").visible());
        w.press("secondary-a", cx);
        w.input("9", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.find("timing-form-error").visible());
        assert_eq!(history(&view, cx), before);
        w.click("timing-form-value", cx);
        w.press("secondary-a", cx);
        w.input("2", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("timing-form").is_none());
        assert_span(clip_spans(&view, cx)[0], (0., 1.));
        assert_eq!(history(&view, cx), before + 1);
    });

    open_entry(cx, "File tempo…");
    act(cx, h, |w, cx| {
        w.input("90", cx);
        w.press("escape", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("timing-form").is_none());
        assert_eq!(history(&view, cx), before + 1);
        view.update(cx, |app, cx| app.time.focus_ruler(w, cx));
        w.press(UNDO, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_span(clip_spans(&view, cx)[0], (0., 2.)));
}

#[gpui_kit::test]
async fn tempo_map_stretch_new_tracks_option_applies_to_later_imports(cx: &mut TestAppContext) {
    use foil_project::session::timing::AudioTempo;

    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let first = import_at_start(cx, h, &view, wav(dir.path(), "One.wav", 48_000, 48_000)).await;
    choose(
        cx,
        h,
        "arrange-track-options",
        "Stretch audio files to song tempo",
    );
    cx.run_until_parked();
    cx.update(|cx| assert!(view.read(cx).session.stretch_new_tracks()));
    let file = wav(dir.path(), "Two.wav", 48_000, 48_000);
    act(cx, h, |w, cx| {
        let position = ruler_at(w, 0.);
        drop_files(w, cx, position, vec![file]);
    });
    wait_for_clips(cx, h, &view, 2).await;
    cx.update(|cx| {
        let second = view.read(cx).selected;
        assert_eq!(tempo_mode(&view, cx, first), AudioTempo::Follow);
        assert_eq!(tempo_mode(&view, cx, second), AudioTempo::Stretch);
    });
}
