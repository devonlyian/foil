mod playback;

use super::super::*;
use super::surface::{choose_arrange_option, zoom_before_adaptive_eighth};
use super::{COPY, PASTE, clip_target, header_target, next_frame, ruler_at_beat, seek_beat};
use crate::tests::responsive::select_menu_item;
use foil_audio::AudioError;
use foil_project::{
    session::{
        DeviceId,
        automation::{AutomationPoint, Interpolation},
        effects::BuiltInEffect,
        routing::RoutingOp,
    },
    time::MIDI_PPQ,
};
use gpui_kit::{Bounds, Modifiers, component::Theme, test::ClickOptions};

async fn open_active(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<FoilApp>, ManualOutput) {
    let (h, view, output) = open_manual(cx).await;
    act(cx, h, |w, _| w.activate_window());
    cx.run_until_parked();
    (h, view, output)
}

fn control(prefix: &str, track: ChannelId) -> String {
    format!("automation-{prefix}-{track:?}")
}

fn row(w: &Window, track: ChannelId) -> Bounds<Pixels> {
    w.find(format!("timeline-lane-{track:?}")).bounds()
}

fn points(app: &FoilApp, param: Param) -> &[AutomationPoint] {
    app.session
        .envelope(param)
        .map_or(&[], |curve| curve.points())
}

fn selected(app: &FoilApp) -> Option<u64> {
    app.time.automation_location().unwrap().selected
}

fn position(
    w: &Window,
    app: &FoilApp,
    param: Param,
    track: ChannelId,
    beat: f64,
    value: f32,
) -> Point<Pixels> {
    let bounds = w.find(control("lane", track)).bounds();
    let inset = w.rem_size() * (6. / 16.);
    let (low, high) = param.bounds();
    point(
        ruler_at_beat(w, app, beat).x,
        bounds.top() + inset + (bounds.size.height - inset * 2.) * ((high - value) / (high - low)),
    )
}

fn click_point(
    w: &mut Window,
    cx: &mut App,
    track: ChannelId,
    at: Point<Pixels>,
    options: ClickOptions,
) {
    let lane = control("lane", track);
    let offset = at - w.find(lane.clone()).bounds().origin;
    w.click_with_options(lane, options.with_offset(offset), cx);
}

async fn menu(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    id: impl Into<gpui_kit::ElementId>,
    label: &str,
) {
    act(cx, h, |w, cx| w.click(id, cx));
    choose_open_menu(cx, h, label).await;
}

async fn choose_open_menu(cx: &mut TestAppContext, h: AnyWindowHandle, label: &str) {
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| select_menu_item(w, cx, label));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
    cx.run_until_parked();
}

fn scroll(w: &mut Window, cx: &mut App, dy: Pixels) {
    w.scroll(
        "timeline-scroll",
        ScrollDelta::Pixels(point(px(0.), dy)),
        cx,
    );
    next_frame(w, cx);
}

#[gpui_kit::test]
async fn a_built_in_band_is_picked_and_drawn_without_an_engine(cx: &mut TestAppContext) {
    cx.update(crate::initialize).unwrap();
    let (retry, _) = AudioEngine::with_manual_output(48_000).unwrap();
    let (h, view) = open_mode(
        cx,
        1280.,
        800.,
        SessionMode::ManualAudioRecovery {
            initial: AudioError::Plan("Test output disconnected"),
            retry: Box::new(retry),
        },
    )
    .await;
    act(cx, h, |w, _| w.activate_window());
    let (track, device) = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.execute(Command::AddAudioTrack, w, cx);
            let channel = app.selected;
            app.routing_edit(
                RoutingOp::Insert {
                    channel,
                    index: 0,
                    unit: BuiltInEffect::Equalizer.unit(),
                },
                w,
                cx,
            );
            let device = app.session.channel(channel).unwrap().inserts()[0];
            // Band 1 exists; the other 23 stay out of the list.
            let state = BuiltInEffect::Equalizer.parameter(32).unwrap();
            app.execute(
                Command::SetEffect {
                    device,
                    values: vec![(state, 1.)],
                },
                w,
                cx,
            );
            (channel, device)
        })
    });
    let DeviceId::Plugin(device) = device else {
        panic!("a built-in effect is a plug-in device");
    };
    act(cx, h, |w, cx| w.click("arrange-automation", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| w.click(control("param", track), cx));
    choose_open_menu(cx, h, "Plug-in parameters…").await;
    act(cx, h, |w, cx| {
        assert!(w.try_find_by_label("EQ · Output gain").is_some());
        assert!(
            w.try_find_by_label("EQ · Band 1 frequency · Band 1")
                .is_some()
        );
        assert!(
            w.try_find_by_label("EQ · Band 2 frequency · Band 2")
                .is_none()
        );
        w.press("down", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    let frequency = Param::Plugin {
        device,
        address: 34,
    };
    let parameter = BuiltInEffect::Equalizer.parameter(34).unwrap();
    let description = parameter.description().unwrap();
    // Enter takes the song's own value, 1 kHz.
    act(cx, h, |w, cx| w.press("enter", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert_eq!(
            points(app, frequency),
            [AutomationPoint::new(
                0,
                description.normalized(1_000.),
                Interpolation::Linear
            )]
        );
        assert_eq!(app.value(Param::Effect { device, parameter }), Some(1_000.));
        let at = position(w, app, frequency, track, 1., 0.25);
        click_point(w, cx, track, at, ClickOptions::new().with_count(2));
        let app = view.read(cx);
        let points = points(app, frequency);
        assert_eq!(points.len(), 2);
        assert!((points[1].value() - 0.25).abs() < 0.01);
        let curve = app
            .session
            .envelope(frequency)
            .unwrap()
            .parameter()
            .unwrap();
        assert_eq!(curve.name(), "Band 1 frequency");
        assert!(curve.is_logarithmic());
    });
}

#[gpui_kit::test]
async fn an_open_picker_follows_bands_added_and_deleted(cx: &mut TestAppContext) {
    let (h, view, _output) = open_active(cx).await;
    let band_state = |band: u64| BuiltInEffect::Equalizer.parameter(32 * (band + 1)).unwrap();
    let (track, device) = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.execute(Command::AddAudioTrack, w, cx);
            let channel = app.selected;
            app.routing_edit(
                RoutingOp::Insert {
                    channel,
                    index: 0,
                    unit: BuiltInEffect::Equalizer.unit(),
                },
                w,
                cx,
            );
            let device = app.session.channel(channel).unwrap().inserts()[0];
            app.execute(
                Command::SetEffect {
                    device,
                    values: vec![(band_state(0), 1.)],
                },
                w,
                cx,
            );
            (channel, device)
        })
    });
    let set_band = |cx: &mut TestAppContext, band: u64, state: f32| {
        act(cx, h, |w, cx| {
            view.update(cx, |app, cx| {
                app.execute(
                    Command::SetEffect {
                        device,
                        values: vec![(band_state(band), state)],
                    },
                    w,
                    cx,
                );
            })
        });
        cx.run_until_parked();
    };
    act(cx, h, |w, cx| w.click("arrange-automation", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| w.click(control("param", track), cx));
    choose_open_menu(cx, h, "Plug-in parameters…").await;
    act(cx, h, |w, cx| w.press("down", cx));

    set_band(cx, 1, 1.);
    act(cx, h, |w, _| {
        assert!(
            w.try_find_by_label("EQ · Band 2 frequency · Band 2")
                .is_some()
        );
        let kept = w.find_by_label("EQ · Band 1 frequency · Band 1");
        assert!(kept.selected() == Some(true));
    });

    set_band(cx, 0, 0.);
    act(cx, h, |w, cx| {
        assert!(
            w.try_find_by_label("EQ · Band 1 frequency · Band 1")
                .is_none()
        );
        assert!(w.find_by_label("EQ · Output gain").selected() == Some(true));
        w.press("enter", cx);
    });
    cx.run_until_parked();
    let DeviceId::Plugin(device) = device else {
        panic!("a built-in effect is a plug-in device");
    };
    act(cx, h, |_, cx| {
        assert_eq!(
            view.read(cx).time.automation_location().unwrap().param,
            Param::Plugin { device, address: 0 }
        );
    });
}

#[gpui_kit::test]
async fn automation_expands_one_row_and_rejects_wav_drops_across_its_width(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_active(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    let first = import_at_start(cx, h, &view, wav(dir.path(), "First.wav", 48_000, 48_000)).await;
    let file = wav(dir.path(), "Below.wav", 48_000, 24_000);
    let (middle, lower, rows, bottom, revision, channels) = act(cx, h, |w, cx| {
        w.click("add-audio-track", cx);
        let middle = view.read(cx).selected;
        w.click("add-audio-track", cx);
        let lower = view.read(cx).selected;
        w.click(header_target(middle), cx);
        let app = view.read(cx);
        (
            middle,
            lower,
            [row(w, first), row(w, middle), row(w, lower)],
            w.find("add-lane").bounds().bottom(),
            app.session.revision(),
            app.session.channels().len(),
        )
    });
    act(cx, h, |w, cx| w.click("arrange-automation", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        let lane = w.find(control("lane", middle));
        assert_eq!(lane.focused(), Some(true));
        let bounds = lane.bounds();
        let delta = w.rem_size() * 6.;
        let ruler = w.find("timeline-ruler").bounds();
        assert_eq!(
            (bounds.left(), bounds.right()),
            (ruler.left(), ruler.right())
        );
        assert_eq!(bounds.size.height, delta);
        assert_eq!(row(w, first), rows[0]);
        assert_eq!(row(w, middle), rows[1]);
        assert_eq!(row(w, lower).size, rows[2].size);
        assert_eq!(row(w, lower).top() - rows[2].top(), delta);
        assert_eq!(w.find("add-lane").bounds().bottom() - bottom, delta);
        assert_eq!(view.read(cx).session.revision(), revision);

        // Both the canvas and its control column must reject a drop, including the
        // part left of the ruler that would otherwise create a new source.
        let header_x = w.find(control("read", middle)).bounds().center().x;
        let canvas_x = ruler_at_beat(w, view.read(cx), 4.).x;
        for x in [header_x, canvas_x] {
            let at = point(x, bounds.center().y);
            enter_drop(w, cx, at, vec![file.clone()]);
            assert!(w.try_find("import-drop-preview").is_none());
            drop_event(w, cx, FileDropEvent::Submit { position: at });
            drop_event(w, cx, FileDropEvent::Ended);
        }
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        let project = &view.read(cx).session;
        assert_eq!(project.revision(), revision);
        assert_eq!(project.channels().len(), channels);
        assert_eq!(project.clips().len(), 1);
        let at = point(
            ruler_at_beat(w, view.read(cx), 4.).x,
            row(w, lower).center().y,
        );
        drop_files(w, cx, at, vec![file]);
    });
    wait_for_clips(cx, h, &view, 2).await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        let clip = app
            .session
            .clips()
            .iter()
            .find(|clip| clip.channel() == lower)
            .unwrap();
        assert_eq!(clip.beat_range(app.session.tempo()), 4. ..5.);
        assert_eq!(app.session.channels().len(), channels);
        assert_eq!(
            app.time.automation_location().unwrap().param,
            Param::Gain(middle)
        );
        assert!(w.find(control("lane", middle)).visible());
        assert!(w.try_find(control("lane", lower)).is_none());
        w.click(control("close", middle), cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, _| {
        assert_eq!(row(w, lower), rows[2]);
        assert_eq!(w.find("add-lane").bounds().bottom(), bottom);
        assert_eq!(w.find("arrange-automation").focused(), Some(true));
    });
}

#[gpui_kit::test]
async fn automation_scroll_spacers_keep_clip_gestures_on_their_source_rows(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let file = wav(dir.path(), "Stack.wav", 48_000, 24_000);
    let (h, view, _) = open_active(cx).await;
    // Keep the expanded parent outside both the viewport and its one-row overscan at EOF.
    const ROWS: usize = 20;
    act(cx, h, |w, cx| {
        drop_files(w, cx, ruler_at(w, 0.), vec![file.clone(); ROWS])
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| w.click("confirm-import", cx));
    wait_for_clips(cx, h, &view, ROWS).await;
    let tracks = cx.update(|cx| {
        view.read(cx)
            .session
            .clips()
            .iter()
            .map(|clip| (clip.channel(), clip.id()))
            .collect::<Vec<_>>()
    });
    let (middle, parent_clip) = tracks[2];
    let (below, below_clip) = tracks[3];
    act(cx, h, |w, cx| {
        scroll(w, cx, px(5000.));
        w.click(clip_target(parent_clip), cx);
        w.click("arrange-automation", cx);
    });
    cx.run_until_parked();
    let (distance, normal) = act(cx, h, |w, cx| {
        let lane = w.find(control("lane", middle)).bounds();
        let viewport = w.find("timeline-scroll").bounds();
        scroll(w, cx, viewport.top() - lane.top() - px(16.));
        let lane = w.find(control("lane", middle)).bounds();
        assert!(lane.top() < viewport.top() && lane.bottom() > viewport.top());
        (viewport.top() - lane.top(), row(w, below).size.height)
    });
    act(cx, h, |w, cx| w.press("shift-e", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        let viewport = w.find("timeline-scroll").bounds();
        assert_eq!(
            viewport.top() - w.find(control("lane", middle)).bounds().top(),
            distance
        );
        assert!(row(w, below).size.height > normal);
        w.press("shift-w", cx);
        assert_eq!(
            viewport.top() - w.find(control("lane", middle)).bounds().top(),
            distance
        );
        assert_eq!(row(w, below).size.height, normal);
        scroll(w, cx, px(-5000.));
        assert!(w.try_find(control("lane", middle)).is_none());
        assert!(w.try_find(clip_target(tracks[0].1)).is_none());
        let add = w.find("add-lane");
        assert!(add.visible());
        assert!((viewport.bottom() - add.bounds().bottom()).abs() <= px(1.));
        let at = point(
            ruler_at_beat(w, view.read(cx), 4.).x,
            add.bounds().center().y,
        );
        drop_files(w, cx, at, vec![file]);
    });
    wait_for_clips(cx, h, &view, ROWS + 1).await;
    act(cx, h, |w, cx| {
        scroll(w, cx, px(5000.));
        let from = w.find(clip_target(below_clip)).bounds().center();
        let to = point(
            ruler_at_beat(w, view.read(cx), 3.5).x,
            row(w, below).center().y,
        );
        w.drag(from, to, cx);
        let app = view.read(cx);
        let moved = app.session.clip(below_clip).unwrap();
        assert_eq!(moved.channel(), below);
        assert_eq!(moved.beat_range(app.session.tempo()), 3. ..4.);
        let from = w.find(clip_target(below_clip)).bounds().center();
        let lane = w.find(control("lane", middle)).bounds();
        w.press("4", cx);
        w.drag(point(from.x, lane.center().y), from, cx);
        assert!(
            view.read(cx).session.clip(below_clip).is_some(),
            "a sweep started in automation"
        );
        // Ending in the sublane must not treat it as an entire source row.
        let end = point(ruler_at_beat(w, view.read(cx), 0.5).x, lane.center().y);
        w.drag(from, end, cx);
        assert!(view.read(cx).session.clip(below_clip).is_none());
        assert!(view.read(cx).session.clip(parent_clip).is_some());
        assert!(view.read(cx).session.clip(tracks[0].1).is_some());
    });
}

#[gpui_kit::test]
async fn automation_pointer_uses_one_grid_and_one_edit_per_drag(cx: &mut TestAppContext) {
    let (h, view, _) = open_active(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    let track = act(cx, h, |w, cx| {
        w.click("add-audio-track", cx);
        w.click("arrange-automation", cx);
        view.read(cx).selected
    });
    cx.run_until_parked();
    choose_arrange_option(cx, h, "arrange-grid", "1/16").await;
    let gain = Param::Gain(track);
    act(cx, h, |w, cx| {
        let at = position(w, view.read(cx), gain, track, 0.61, -12.);
        click_point(w, cx, track, at, ClickOptions::new());
        assert!(points(view.read(cx), gain).is_empty());
        let revision = view.read(cx).session.revision();
        click_point(w, cx, track, at, ClickOptions::new().with_count(2));
        assert_eq!(
            points(view.read(cx), gain),
            [AutomationPoint::new(480, -12., Interpolation::Linear)]
        );
        assert_eq!(view.read(cx).session.revision(), revision + 1);
        let at = position(w, view.read(cx), gain, track, 0.5, -12.);
        click_point(w, cx, track, at, ClickOptions::new().with_count(2));
        assert_eq!(view.read(cx).session.revision(), revision + 1);

        w.press("5", cx);
        let at = position(w, view.read(cx), gain, track, 1.63, -24.);
        w.pointer_down(at, MouseButton::Left, cx);
        assert_eq!(view.read(cx).session.revision(), revision + 1);
        w.pointer_up(at, MouseButton::Left, cx);
        assert_eq!(
            points(view.read(cx), gain)[1],
            AutomationPoint::new(1680, -24., Interpolation::Linear)
        );
        w.press("1", cx);
        let from = position(w, view.read(cx), gain, track, 0.5, -12.);
        let to = position(w, view.read(cx), gain, track, 1.12, -9.);
        w.pointer_down(from, MouseButton::Left, cx);
        w.pointer_move(to, Some(MouseButton::Left), cx);
        assert!(view.read(cx).time.gesturing());
        assert_eq!(points(view.read(cx), gain)[0].pulse(), 480);
        assert_eq!(view.read(cx).session.revision(), revision + 2);
        w.pointer_up(to, MouseButton::Left, cx);
        assert_eq!(
            points(view.read(cx), gain)[0],
            AutomationPoint::new(960, -9., Interpolation::Linear)
        );
        assert_eq!(selected(view.read(cx)), Some(960));
        assert_eq!(view.read(cx).session.revision(), revision + 3);
        w.press(UNDO, cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(
            points(view.read(cx), gain)[0],
            AutomationPoint::new(480, -12., Interpolation::Linear)
        );
        let at = position(w, view.read(cx), gain, track, 1092. / 960., -15.);
        click_point(
            w,
            cx,
            track,
            at,
            ClickOptions::new().with_count(2).with_modifiers(Modifiers {
                alt: true,
                ..Default::default()
            }),
        );
        assert_eq!(
            points(view.read(cx), gain)[1],
            AutomationPoint::new(1092, -15., Interpolation::Linear)
        );
        let from = at + point(px(2.), px(2.));
        let to = position(w, view.read(cx), gain, track, 1092. / 960., -6.) + point(px(2.), px(2.));
        w.drag(from, to, cx);
        assert_eq!(
            points(view.read(cx), gain)[1],
            AutomationPoint::new(1092, -6., Interpolation::Linear)
        );
        let from = position(w, view.read(cx), gain, track, 1092. / 960., -6.);
        w.press("n", cx);
        w.press("alt-right", cx);
        assert_eq!(selected(view.read(cx)), Some(1093));
        w.press("n", cx);
        // Hit testing uses the actual y-value, not just the point's time.
        w.press("4", cx);
        click_point(
            w,
            cx,
            track,
            from + point(px(0.), px(14.)),
            ClickOptions::new(),
        );
        assert_eq!(points(view.read(cx), gain).len(), 3);
        let revision = view.read(cx).session.revision();
        w.pointer_down(from, MouseButton::Left, cx);
        assert_eq!(view.read(cx).session.revision(), revision);
        w.pointer_up(from, MouseButton::Left, cx);
        assert_eq!(
            points(view.read(cx), gain)
                .iter()
                .map(AutomationPoint::pulse)
                .collect::<Vec<_>>(),
            [480, 1680]
        );
        w.press("1", cx);
        w.press("n", cx);
        let at = position(w, view.read(cx), gain, track, 1397. / 960., -8.);
        click_point(w, cx, track, at, ClickOptions::new().with_count(2));
        assert_eq!(selected(view.read(cx)), Some(1397));
        w.press("backspace", cx);
        assert_eq!(points(view.read(cx), gain).len(), 2);
        w.press("n", cx);
    });
    choose_arrange_option(cx, h, "arrange-snap-mode", "Adaptive").await;
    act(cx, h, |w, cx| {
        zoom_before_adaptive_eighth(w, cx, &view);
        w.press("w", cx);
        let at = position(w, view.read(cx), gain, track, 2.18, -18.);
        click_point(w, cx, track, at, ClickOptions::new().with_count(2));
        assert_eq!(points(view.read(cx), gain)[2].pulse(), 1920);
        w.press("alt-right", cx);
        assert_eq!(selected(view.read(cx)), Some(2400));
    });
}

#[gpui_kit::test]
async fn automation_keyboard_and_context_menu_preserve_clip_selection(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_active(cx).await;
    let track = import_at_start(cx, h, &view, wav(dir.path(), "Keep.wav", 48_000, 96_000)).await;
    let gain = Param::Gain(track);
    let clip = act(cx, h, |w, cx| {
        let clip = view.read(cx).session.clips()[0].id();
        seek_beat(w, cx, &view, 1.);
        w.click(clip_target(clip), cx);
        w.press(COPY, cx);
        w.click("arrange-automation", cx);
        clip
    });
    cx.run_until_parked();
    let first = act(cx, h, |w, cx| {
        let app = view.read(cx);
        let base = app.session.value(gain).unwrap();
        let beat = app.transport.beat;
        let pulse = (beat * MIDI_PPQ as f64).round() as u64;
        assert_eq!(w.find(control("read", track)).disabled(), Some(true));
        w.press("enter", cx);
        assert_eq!(
            points(view.read(cx), gain),
            [AutomationPoint::new(pulse, base, Interpolation::Linear)]
        );
        assert_eq!(w.find(control("shape", track)).disabled(), Some(true));
        let before = view.read(cx).session.revision();
        w.press("enter", cx);
        assert_eq!(view.read(cx).session.revision(), before);
        let at = position(w, view.read(cx), gain, track, 3., -12.);
        click_point(
            w,
            cx,
            track,
            at,
            ClickOptions::new().with_button(MouseButton::Right),
        );
        pulse
    });
    choose_open_menu(cx, h, "Add point").await;
    act(cx, h, |w, cx| {
        assert_eq!(points(view.read(cx), gain)[1].pulse(), 2880);
        let empty = position(w, view.read(cx), gain, track, 2., 0.);
        click_point(w, cx, track, empty, ClickOptions::new());
        assert_eq!(selected(view.read(cx)), None);
        w.press("left", cx);
        assert_eq!(selected(view.read(cx)), Some(2880));
        w.press("right", cx);
        assert_eq!(selected(view.read(cx)), Some(2880));
        w.press("home", cx);
        assert_eq!(selected(view.read(cx)), Some(first));
        w.press("end", cx);
        assert_eq!(selected(view.read(cx)), Some(2880));
        w.press("left", cx);
        assert_eq!(selected(view.read(cx)), Some(first));
        assert_eq!(
            (view.read(cx).transport.beat * MIDI_PPQ as f64).round() as u64,
            first
        );
        let old = points(view.read(cx), gain)[0].value();
        w.press("up", cx);
        w.press("shift-down", cx);
        assert!((points(view.read(cx), gain)[0].value() - (old + 0.9)).abs() < 1e-5);
        let at = position(
            w,
            view.read(cx),
            gain,
            track,
            first as f64 / MIDI_PPQ as f64,
            old + 0.9,
        );
        click_point(
            w,
            cx,
            track,
            at,
            ClickOptions::new().with_button(MouseButton::Right),
        );
    });
    choose_open_menu(cx, h, "Smooth").await;
    act(cx, h, |w, cx| {
        assert_eq!(
            points(view.read(cx), gain)[0].interpolation(),
            Interpolation::Smooth
        );
        let at = position(w, view.read(cx), gain, track, 3., -12.);
        click_point(
            w,
            cx,
            track,
            at,
            ClickOptions::new().with_button(MouseButton::Right),
        );
    });
    choose_open_menu(cx, h, "Read").await;
    act(cx, h, |w, cx| {
        assert!(!view.read(cx).session.envelope(gain).unwrap().enabled());
        w.click(control("read", track), cx);
        assert!(view.read(cx).session.envelope(gain).unwrap().enabled());
        let at = position(w, view.read(cx), gain, track, 3., -12.);
        click_point(
            w,
            cx,
            track,
            at,
            ClickOptions::new().with_button(MouseButton::Right),
        );
    });
    choose_open_menu(cx, h, "Delete point").await;
    let revision = act(cx, h, |w, cx| {
        assert_eq!(points(view.read(cx), gain).len(), 1);
        // A focused lane control must not fall through to Arrange's clip delete.
        w.click(control("read", track), cx);
        assert!(!view.read(cx).session.envelope(gain).unwrap().enabled());
        let revision = view.read(cx).session.revision();
        w.press("delete", cx);
        assert_eq!(view.read(cx).session.revision(), revision);
        assert_eq!(view.read(cx).clip_id(), Some(clip));
        w.click(control("read", track), cx);
        assert!(view.read(cx).session.envelope(gain).unwrap().enabled());
        let empty = position(w, view.read(cx), gain, track, 2., 0.);
        click_point(
            w,
            cx,
            track,
            empty,
            ClickOptions::new().with_button(MouseButton::Right),
        );
        view.read(cx).session.revision()
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| w.press("escape", cx));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).session.revision(), revision);
        let p = points(view.read(cx), gain)[0];
        let at = position(
            w,
            view.read(cx),
            gain,
            track,
            p.pulse() as f64 / MIDI_PPQ as f64,
            p.value(),
        );
        click_point(w, cx, track, at, ClickOptions::new());
        w.press("escape", cx);
        assert_eq!(selected(view.read(cx)), None);
        assert_eq!(w.find(control("lane", track)).focused(), Some(true));
        w.press("escape", cx);
        assert_ne!(w.find(control("lane", track)).focused(), Some(true));
        click_point(w, cx, track, at, ClickOptions::new());
        w.press("tab", cx);
        assert_ne!(w.find(control("lane", track)).focused(), Some(true));
        w.press("shift-tab", cx);
        assert_eq!(w.find(control("lane", track)).focused(), Some(true));
        for key in ["d", "alt-x", "shift-right", PASTE] {
            w.press(key, cx);
        }
        assert!(w.try_find("confirm-replace").is_none());
        assert_eq!(view.read(cx).session.revision(), revision);
        w.press("delete", cx);
        let app = view.read(cx);
        assert!(app.session.envelope(gain).is_none());
        assert_eq!(app.clip_id(), Some(clip));
        assert_eq!(app.session.clips().len(), 1);
        assert_eq!(
            app.session.effective_value(gain, 1.),
            app.session.value(gain)
        );
        assert_eq!(selected(app), None);
    });
}

#[gpui_kit::test]
async fn automation_discards_invalid_and_interrupted_pointer_candidates(cx: &mut TestAppContext) {
    let (h, view, _) = open_active(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    let track = act(cx, h, |w, cx| {
        w.click("add-audio-track", cx);
        let first = view.read(cx).selected;
        for _ in 0..10 {
            w.click("add-audio-track", cx);
        }
        scroll(w, cx, px(5000.));
        w.click(header_target(first), cx);
        w.click("arrange-automation", cx);
        first
    });
    cx.run_until_parked();
    let gain = Param::Gain(track);
    let (original, revision) = act(cx, h, |w, cx| {
        for (beat, value) in [(0.5, -12.), (1.5, -24.)] {
            let at = position(w, view.read(cx), gain, track, beat, value);
            click_point(w, cx, track, at, ClickOptions::new().with_count(2));
        }
        let app = view.read(cx);
        (points(app, gain).to_vec(), app.session.revision())
    });
    assert_eq!(original.len(), 2);
    let unchanged = |app: &FoilApp| {
        assert_eq!(app.session.revision(), revision);
        assert_eq!(points(app, gain), original.as_slice());
        assert_eq!(selected(app), Some(1440));
        assert!(!app.time.gesturing());
    };
    let start = |w: &mut Window, cx: &mut App, beat: f64, y: Pixels| {
        let from = position(w, view.read(cx), gain, track, 0.5, -12.);
        let to = point(ruler_at_beat(w, view.read(cx), beat).x, from.y + y);
        w.pointer_down(from, MouseButton::Left, cx);
        w.pointer_move(to, Some(MouseButton::Left), cx);
        assert!(view.read(cx).time.gesturing());
        assert_eq!(view.read(cx).session.revision(), revision);
        to
    };
    act(cx, h, |w, cx| {
        // Abutting and crossing a neighbor are both invalid, even if the value changes.
        for beat in [1.5, 1.75] {
            let to = start(w, cx, beat, px(8.));
            w.pointer_up(to, MouseButton::Left, cx);
            unchanged(view.read(cx));
        }
        let to = start(w, cx, 1., px(8.));
        w.press("escape", cx);
        w.pointer_up(to, MouseButton::Left, cx);
        unchanged(view.read(cx));

        let to = start(w, cx, 1., px(8.));
        let outside = point(to.x, w.find(control("lane", track)).bounds().top() - px(8.));
        w.pointer_up(outside, MouseButton::Left, cx);
        unchanged(view.read(cx));

        let to = start(w, cx, 1., px(8.));
        w.pointer_move(to, None, cx);
        w.pointer_up(to, MouseButton::Left, cx);
        unchanged(view.read(cx));

        let to = start(w, cx, 1., px(8.));
        let before = view.read(cx).lanes.offset();
        scroll(w, cx, px(-24.));
        assert!(view.read(cx).lanes.offset().y < before.y);
        w.pointer_up(to, MouseButton::Left, cx);
        unchanged(view.read(cx));
        scroll(w, cx, px(5000.));
    });

    let to = act(cx, h, |w, cx| start(w, cx, 1., px(8.)));
    cx.simulate_window_resize(h, size(px(1500.), px(980.)));
    act(cx, h, |w, cx| {
        w.pointer_up(to, MouseButton::Left, cx);
        unchanged(view.read(cx));
    });

    let to = act(cx, h, |w, cx| start(w, cx, 1., px(8.)));
    let mut visual = VisualTestContext::from_window(h, cx);
    visual.deactivate_window();
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        w.pointer_up(to, MouseButton::Left, cx);
        unchanged(view.read(cx));
        w.activate_window();
    });
    cx.run_until_parked();

    let to = act(cx, h, |w, cx| start(w, cx, 1., px(8.)));
    menu(cx, h, control("param", track), "Pan").await;
    act(cx, h, |w, cx| {
        w.pointer_up(to, MouseButton::Left, cx);
        let app = view.read(cx);
        assert_eq!(app.session.revision(), revision);
        assert_eq!(points(app, gain), original.as_slice());
        assert_eq!(
            app.time.automation_location().unwrap().param,
            Param::Pan(track)
        );
        assert!(points(app, Param::Pan(track)).is_empty());
        assert!(!app.time.gesturing());
    });
}

#[gpui_kit::test]
async fn automation_ignores_ime_shortcuts_but_panic_mutes_the_current_output(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_active(cx).await;
    let track = import_at_start(cx, h, &view, wav(dir.path(), "Audible.wav", 48_000, 96_000)).await;
    let gain = Param::Gain(track);
    act(cx, h, |w, cx| w.click("arrange-automation", cx));
    cx.run_until_parked();
    let clip = act(cx, h, |w, cx| {
        w.press("enter", cx);
        let app = view.read(cx);
        assert_eq!(points(app, gain).len(), 1);
        let clip = app.clip_id().unwrap();
        w.click("play", cx);
        clip
    });
    assert!(render(&mut output, 24_000) > 0.);
    awaiting_playback(cx, h, &view, 1.).await;
    act(cx, h, |w, cx| {
        show_browser(w, cx);
        w.click("browser-tab-instruments", cx);
        focus_browser_search(w, cx);
        let input = view.read(cx).browser.input.clone();
        let bounds = w.find("search").bounds();
        let revision = view.read(cx).session.revision();
        let point = points(view.read(cx), gain)[0];
        TestInput::new(ElementInputHandler::new(bounds, input.clone()), w).compose_text(
            None,
            "한",
            Some(1..1),
            cx,
        );
        assert!(input.read(cx).is_composing());
        for key in ["up", "shift-down", "alt-right", "delete", "n", "d"] {
            w.press(key, cx);
        }
        TestInput::new(ElementInputHandler::new(bounds, input.clone()), w).compose_text(
            None,
            "글",
            Some(1..1),
            cx,
        );
        w.press("ctrl-shift-.", cx);
        let app = view.read(cx);
        assert!(app.audio.as_ref().unwrap().status.panic_latched);
        assert!(input.read(cx).is_composing());
        assert_eq!(w.find("search").focused(), Some(true));
        assert_eq!(app.session.revision(), revision);
        assert_eq!(points(app, gain), [point]);
        assert_eq!(app.clip_id(), Some(clip));
        assert!(app.time.viewport().snap_enabled);
    });
    assert_eq!(render(&mut output, 1024), 0.);
}

async fn responsive_lane(cx: &mut TestAppContext, korean: bool) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let (locale, theme, volume, pan, smooth) = if korean {
        ("ko", "dark", "볼륨 자동화", "팬", "부드럽게")
    } else {
        ("en", "light", "Volume automation", "Pan", "Smooth")
    };
    std::fs::write(
        &path,
        format!(r#"{{"version":2,"language":"{locale}","theme":"{theme}","light":"light","dark":"dark"}}"#),
    )
    .unwrap();
    cx.update(|cx| {
        cx.set_global(crate::preferences::Preferences::load(
            Some(path),
            Some(locale),
        ))
    });
    let (h, view, _) = open_active(cx).await;
    let track = act(cx, h, |w, cx| {
        w.click("add-audio-track", cx);
        view.read(cx).selected
    });
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    act(cx, h, |w, _| {
        assert!(w.try_find("arrange-automation").is_none())
    });
    menu(cx, h, "arrange-track-options", volume).await;
    let gain = Param::Gain(track);
    let revision = act(cx, h, |w, cx| {
        for (beat, value) in [(0.5, -12.), (1.5, -6.), (0.5, -12.)] {
            let at = position(w, view.read(cx), gain, track, beat, value);
            click_point(w, cx, track, at, ClickOptions::new().with_count(2));
        }
        assert_eq!(points(view.read(cx), gain).len(), 2);
        view.read(cx).session.revision()
    });
    for (scale, rem) in [(1., 16.), (2., 18.), (1., 18.), (2., 16.)] {
        cx.simulate_window_scale_factor_change(h, scale);
        cx.update(|cx| Theme::update(cx, |theme| theme.font_size = px(rem)));
        for (width, height) in [(640., 480.), (1628., 1044.)] {
            cx.simulate_window_resize(h, size(px(width), px(height)));
            act(cx, h, |w, cx| {
                let app = view.read(cx);
                assert_eq!(app.session.revision(), revision);
                assert_eq!(selected(app), Some(480));
                let lane = w.find(control("lane", track));
                let label = lane.label().unwrap();
                assert!(label.contains(volume), "{label}");
                assert!(lane.value().unwrap().contains("−12.0 dB"));
                let ruler = w.find("timeline-ruler").bounds();
                assert_eq!(
                    (lane.bounds().left(), lane.bounds().right()),
                    (ruler.left(), ruler.right())
                );
                assert_eq!(lane.bounds().size.height, px(rem * 6.));
                for id in ["param", "read", "shape", "close", "value"] {
                    let target = w.find(control(id, track));
                    let bounds = target.bounds();
                    assert!(
                        target.visible() && bounds.right() <= ruler.left(),
                        "{id}: {bounds:?}"
                    );
                    if id != "value" {
                        assert!(
                            bounds.size.width >= px(rem * 1.5)
                                && bounds.size.height >= px(rem * 1.5),
                            "{id}: {bounds:?}"
                        );
                    }
                }
                let list = w.find("arrange-track-list").bounds();
                let add = w.find("add-audio-track").bounds();
                assert!(w.find("arrange-track-options").bounds().right() <= list.left());
                assert!(list.right() <= add.left() && add.right() <= ruler.left());
            });
        }
    }

    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    menu(cx, h, control("shape", track), smooth).await;
    act(cx, h, |w, cx| {
        assert_eq!(
            points(view.read(cx), gain)[0].interpolation(),
            Interpolation::Smooth
        );
        assert_eq!(
            points(view.read(cx), gain)[1].interpolation(),
            Interpolation::Linear
        );
        assert!(w.find(control("lane", track)).visible());
    });
    menu(cx, h, control("param", track), pan).await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        let param = Param::Pan(track);
        assert_eq!(app.time.automation_location().unwrap().param, param);
        let at = position(w, app, param, track, 1., -18.7);
        click_point(w, cx, track, at, ClickOptions::new().with_count(2));
        w.press("shift-up", cx);
        assert_eq!(
            points(view.read(cx), param),
            [AutomationPoint::new(960, -18., Interpolation::Linear)]
        );
        assert_eq!(points(view.read(cx), gain).len(), 2);
        w.click(control("close", track), cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, _| {
        assert!(w.try_find(control("lane", track)).is_none());
        assert_eq!(w.find("arrange-track-options").focused(), Some(true));
    });
}

#[gpui_kit::test]
async fn automation_resizes_in_english_light(cx: &mut TestAppContext) {
    responsive_lane(cx, false).await;
}

#[gpui_kit::test]
async fn automation_resizes_in_korean_dark(cx: &mut TestAppContext) {
    responsive_lane(cx, true).await;
}
