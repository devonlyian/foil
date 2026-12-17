use super::super::*;
use foil_project::session::editing::Selection;
use gpui_kit::Modifiers;

const COPY: &str = if cfg!(target_os = "macos") {
    "cmd-c"
} else {
    "ctrl-c"
};
const PASTE: &str = if cfg!(target_os = "macos") {
    "cmd-v"
} else {
    "ctrl-v"
};

fn assert_near_beat(actual: f64, expected: f64, span: f64, width: Pixels) {
    let one_pixel = span / f64::from(f32::from(width));
    assert!(
        (actual - expected).abs() <= one_pixel,
        "expected beat {expected}, got {actual} (one pixel is {one_pixel} beats)"
    );
}

#[gpui_kit::test]
async fn zoom_keeps_its_input_anchor_and_survives_relayout(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let track = import_at_start(
        cx,
        h,
        &view,
        signal_wav(dir.path(), "Zoom.wav", 48_000, 48_000 * 42, None),
    )
    .await;
    let clip = cx.update(|cx| view.read(cx).clip_id());
    act(cx, h, |w, cx| {
        seek_ruler(w, cx, 0.25);
        assert_eq!(view.read(cx).transport.beat, 8.);
        assert_eq!(view.read(cx).time.viewport().span, 32.);
        w.click("zoom-in", cx);
    });
    cx.run_until_parked();
    let vp = act(cx, h, |w, cx| {
        let zoomed = view.read(cx).time.viewport();
        assert_eq!((zoomed.first, zoomed.span), (4., 16.));
        assert_eq!(view.read(cx).transport.beat, 8.);
        seek_ruler(w, cx, 0.25);
        assert_eq!(view.read(cx).transport.beat, 8.);
        w.press("n", cx);
        assert!(!view.read(cx).time.viewport().snap_enabled);

        let delta = |y| ScrollDelta::Pixels(point(px(0.), px(y)));
        w.scroll(format!("header-name-{track:?}"), delta(48.), cx);
        assert_eq!(view.read(cx).time.viewport().span, 16.);
        w.scroll("timeline-ruler", delta(24.), cx);
        assert_eq!(view.read(cx).time.viewport().span, 16.);
        w.scroll("timeline-ruler", delta(16.), cx);
        let vp = view.read(cx).time.viewport();
        assert_eq!(vp.span, 8.);
        assert_near_beat(
            vp.first,
            8.,
            vp.span,
            w.find("timeline-ruler").bounds().size.width,
        );
        assert_eq!(view.read(cx).transport.beat, 8.);
        vp
    });

    cx.simulate_window_resize(h, size(px(1920.), px(1080.)));
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).time.viewport(), vp);
        w.click("overview-toggle", cx);
        assert_eq!(view.read(cx).time.viewport(), vp);
        w.press("f5", cx);
        assert!(w.find("search").visible());
        w.click("return-timeline", cx);
        assert_eq!(view.read(cx).time.viewport(), vp);
        assert_eq!(view.read(cx).clip_id(), clip);
        assert_eq!(view.read(cx).transport.beat, 8.);
        seek_ruler(w, cx, 0.5);
        for _ in 0..4 {
            w.press("=", cx);
        }
        assert_eq!(view.read(cx).time.viewport().span, 1.);
        assert_eq!(w.find("zoom-in").disabled(), Some(true));
        for _ in 0..10 {
            w.press("-", cx);
        }
        assert_eq!(view.read(cx).time.viewport().span, 512.);
        assert_eq!(w.find("zoom-out").disabled(), Some(true));
        w.press("0", cx);
        let app = view.read(cx);
        let reset = app.time.viewport();
        assert_eq!((reset.first, reset.span), (0., 64.));
        assert!(!reset.snap_enabled);
        assert_eq!(app.session.history().past().len(), 1);
    });
}

#[gpui_kit::test]
async fn ruler_drag_and_shift_scroll_leave_the_playhead_in_place(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    import_at_start(
        cx,
        h,
        &view,
        wav(dir.path(), "Ruler.wav", 48_000, 48_000 * 12),
    )
    .await;
    act(cx, h, |w, cx| {
        seek_ruler(w, cx, 0.125);
        let cursor = view.read(cx).transport.beat;
        let before = view.read(cx).time.viewport();
        let start = ruler_at(w, 0.5);
        w.drag(start, start - point(px(0.), w.rem_size() * 2.5), cx);
        let zoomed = view.read(cx).time.viewport();
        assert!(zoomed.span < before.span);
        let width = w.find("timeline-ruler").bounds().size.width;
        assert_near_beat(
            zoomed.first + zoomed.span / 2.,
            before.first + before.span / 2.,
            zoomed.span,
            width,
        );
        assert_eq!(view.read(cx).transport.beat, cursor);

        w.change_modifiers(Modifiers::shift(), cx);
        w.scroll(
            "timeline-ruler",
            ScrollDelta::Pixels(point(px(0.), px(-48.))),
            cx,
        );
        w.change_modifiers(Modifiers::default(), cx);
        let panned = view.read(cx).time.viewport();
        assert!(panned.first > zoomed.first);
        assert_eq!(panned.span, zoomed.span);
        assert_eq!(view.read(cx).transport.beat, cursor);
        assert_eq!(view.read(cx).session.history().past().len(), 1);
    });
}

#[gpui_kit::test]
async fn free_grid_aligns_the_ruler_range_loop_and_wav_drop_after_zoom(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let track = import_at_start(
        cx,
        h,
        &view,
        signal_wav(dir.path(), "Guide.wav", 48_000, 48_000 * 20, None),
    )
    .await;
    let added = wav(dir.path(), "Off grid.wav", 44_100, 4_410);
    // The 16-beat viewport starts at beat 4 after zooming around beat 8.
    let (start, end) = (9.0625, 11.0625);
    let fraction = |beat: f64| ((beat - 4.) / 16.) as f32;
    let lane = format!("timeline-lane-{track:?}");
    let (ruler_width, target_x) = act(cx, h, |w, cx| {
        seek_ruler(w, cx, 0.25);
        w.press("=", cx);
        seek_ruler(w, cx, fraction(start));
        assert_eq!(view.read(cx).transport.beat, 9.);
        w.press("2", cx);
        let left = ruler_at(w, fraction(start)).x;
        let right = ruler_at(w, fraction(end)).x;
        let lane_y = w.find(lane.clone()).bounds().center().y;
        let ruler_width = w.find("timeline-ruler").bounds().size.width;
        w.change_modifiers(Modifiers::shift(), cx);
        w.drag(point(left, lane_y), point(right, lane_y), cx);
        w.change_modifiers(Modifiers::default(), cx);
        let app = view.read(cx);
        let Some(Selection::Range { tracks, time }) = &app.clip_edit.as_ref().unwrap().selection
        else {
            panic!("Shift-drag with the Range tool must select a time range");
        };
        assert_eq!(tracks, &[track]);
        assert_near_beat(
            app.session.tempo().beat_at(time.start),
            start,
            16.,
            ruler_width,
        );
        assert_near_beat(app.session.tempo().beat_at(time.end), end, 16., ruler_width);
        assert!(app.time.viewport().snap_enabled);
        assert_eq!(app.transport.beat, 9.);

        w.press("escape", cx);
        seek_ruler(w, cx, fraction(start));
        w.press("1", cx);
        w.press("n", cx);
        seek_ruler(w, cx, fraction(start));
        let at = view.read(cx).transport.beat;
        assert_near_beat(at, start, 16., ruler_width);
        w.press("right", cx);
        let stepped = at + 1. / foil_project::time::MIDI_PPQ as f64;
        assert!((view.read(cx).transport.beat - stepped).abs() < 1e-6);
        let marker_y = w.find("loop-marker").bounds().center().y;
        w.drag(point(left, marker_y), point(right, marker_y), cx);
        let app = view.read(cx);
        let loop_beats = app.audio_loop_beats();
        assert_near_beat(loop_beats.start, start, 16., ruler_width);
        assert_near_beat(loop_beats.end, end, 16., ruler_width);
        assert!((app.transport.beat - stepped).abs() < 1e-6);
        assert!(!app.transport.looping);
        let marker = w.find("loop-marker");
        let summary = marker.value().unwrap();
        assert!(summary.contains("00:04.531") && summary.contains("00:05.531"));
        let p = ruler_at(w, fraction(start));
        drop_files(w, cx, p, vec![added.clone()]);
        (ruler_width, p.x)
    });
    wait_for_clips(cx, h, &view, 2).await;
    let revision = act(cx, h, |w, cx| {
        let app = view.read(cx);
        let clip = &app.session.clips()[1];
        assert_ne!(clip.channel(), track);
        assert_near_beat(
            clip.beat_range(app.session.tempo()).start,
            start,
            16.,
            ruler_width,
        );
        let bounds = w.find(format!("timeline-clip-{:?}", clip.id())).bounds();
        assert!(bounds.left() >= target_x - px(1.) && bounds.left() <= target_x + px(1.));
        let revision = app.session.revision();
        let lane_y = w.find(lane).bounds().center().y;
        drop_files(w, cx, point(target_x, lane_y), vec![added]);
        revision
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("import-status").is_some())
        .await;
    act(cx, h, |w, cx| {
        let project = &view.read(cx).session;
        assert_eq!(project.revision(), revision);
        assert_eq!(project.clips().len(), 2);
        assert!(
            w.find("import-status")
                .label()
                .unwrap()
                .contains("overlaps a clip on the target track")
        );
    });
}

pub(super) fn select_menu_item(w: &mut Window, cx: &mut App, label: &str) {
    let mut menu = w.within("popup-menu");
    for _ in 0..24 {
        if let Some(item) = menu.try_find_by_label(label)
            && item.selected() == Some(true)
        {
            assert!(item.visible(), "keyboard-selected {label} is clipped");
            menu.press("enter", cx);
            return;
        }
        menu.press("down", cx);
    }
    panic!("menu keyboard navigation did not reach {label}");
}

#[gpui_kit::test]
async fn clip_toolbar_and_menu_are_reachable_in_both_themes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let track = import_at_start(
        cx,
        h,
        &view,
        signal_wav(dir.path(), "Toolbar.wav", 48_000, 48_000 * 12, None),
    )
    .await;
    for dark in [true, false] {
        cx.update(|cx| crate::theme::change(dark, cx));
        for (width, height) in [
            (640., 480.),
            (767., 800.),
            (768., 800.),
            (1119., 800.),
            (1120., 800.),
            (1280., 800.),
            (1440., 900.),
            (1920., 1080.),
            (1080., 1920.),
        ] {
            cx.simulate_window_resize(h, size(px(width), px(height)));
            let initial_span = act(cx, h, |w, cx| {
                assert!(w.find(format!("header-name-{track:?}")).visible());
                for id in [
                    "view",
                    "clip-actions",
                    "import-wav",
                    "position",
                    "play",
                    "stop",
                    "panic",
                ] {
                    let item = w.find(id);
                    assert!(
                        item.visible() && item.bounds().right() <= px(width),
                        "{id} at {width}×{height}"
                    );
                }
                let label = w.find("clip-actions");
                assert!(label.label().unwrap().starts_with("Clip actions · Pointer"));
                for (available, ids) in [
                    (width >= 768., &["overview-toggle"][..]),
                    (
                        width >= 1120.,
                        &["snap-grid", "zoom-out", "zoom-in", "toolbar-audio-output"],
                    ),
                    (
                        width >= 1440.,
                        &["pointer-tool", "range-tool", "split-tool"],
                    ),
                ] {
                    for &id in ids {
                        assert_eq!(
                            w.try_find(id).is_some_and(|item| item.visible()),
                            available,
                            "{id} at {width}×{height}"
                        );
                    }
                }
                seek_ruler(w, cx, 0.25);
                let initial_span = view.read(cx).time.viewport().span;
                w.press("=", cx);
                assert_eq!(view.read(cx).time.viewport().span, initial_span / 2.);
                if width == 640. {
                    tab_to(w, cx, "clip-actions");
                    w.press("enter", cx);
                } else {
                    w.click("clip-actions", cx);
                }
                initial_span
            });
            cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
                .await;
            act(cx, h, |w, cx| {
                let menu = w.within("popup-menu");
                assert_eq!(
                    menu.try_find_by_label("Move and trim").is_some(),
                    height < 600.
                );
                select_menu_item(w, cx, "Reset zoom");
            });
            cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
                .await;
            act(cx, h, |w, cx| {
                assert_eq!(view.read(cx).time.viewport().span, initial_span);
                assert_eq!(w.find("timeline-ruler").focused(), Some(true));
            });
            if width == 640. {
                choose_view(cx, h, "Overview").await;
                act(cx, h, |w, _| assert!(w.find("timeline-overview").visible()));
                choose_view(cx, h, "Overview").await;
                act(cx, h, |w, _| {
                    assert!(w.try_find("timeline-overview").is_none())
                });
            }
        }
    }
    cx.update(|cx| assert_eq!(view.read(cx).session.history().past().len(), 1));
}

#[gpui_kit::test]
async fn inline_clip_controls_take_timeline_focus_from_browser_search(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    cx.simulate_window_resize(h, size(px(1440.), px(900.)));
    import_at_start(cx, h, &view, wav(dir.path(), "Toolbar.wav", 48_000, 96_000)).await;

    let (viewport, revision, clip) = act(cx, h, |w, cx| {
        seek_ruler(w, cx, 0.);
        let app = view.read(cx);
        let before = (app.time.viewport(), app.session.revision(), app.clip_id());
        w.press("f5", cx);
        w.click("search", cx);
        w.input("Toolbar", cx);
        for key in ["2", "n", "=", "d", "delete"] {
            w.press(key, cx);
        }
        assert_eq!(w.find("search").value(), Some("Toolbar2n=d"));
        for _ in 0..4 {
            w.press("backspace", cx);
        }
        let app = view.read(cx);
        assert_eq!(
            (app.time.viewport(), app.session.revision(), app.clip_id()),
            before
        );
        assert_eq!(
            w.find("clip-actions").label(),
            Some("Clip actions · Pointer")
        );
        assert_eq!(w.find("search").focused(), Some(true));
        assert_eq!(w.find("search").value(), Some("Toolbar"));
        before
    });

    for (button, span, snap, tool) in [
        ("zoom-in", viewport.span / 2., true, "Pointer"),
        ("zoom-out", viewport.span, true, "Pointer"),
        ("snap-grid", viewport.span, false, "Pointer"),
        ("range-tool", viewport.span, false, "Range"),
        ("split-tool", viewport.span, false, "Split"),
        ("pointer-tool", viewport.span, false, "Pointer"),
    ] {
        act(cx, h, |w, cx| {
            w.click("search", cx);
            assert_eq!(w.find("search").focused(), Some(true));
            w.click(button, cx);
        });
        cx.run_until_parked();
        act(cx, h, |w, cx| {
            let app = view.read(cx);
            let viewport = app.time.viewport();
            assert_eq!(
                (viewport.span, viewport.snap_enabled),
                (span, snap),
                "{button}"
            );
            assert_eq!(
                w.find("clip-actions").label(),
                Some(format!("Clip actions · {tool}").as_str()),
            );
            assert_eq!(w.find("timeline-ruler").focused(), Some(true), "{button}");
            assert_eq!(w.find("search").value(), Some("Toolbar"));
            assert_eq!((app.session.revision(), app.clip_id()), (revision, clip));
        });
    }

    act(cx, h, |w, cx| {
        w.press("n", cx);
        assert!(view.read(cx).time.viewport().snap_enabled);

        w.click("search", cx);
        let input = view.read(cx).browser.input.clone();
        let bounds = w.find("search").bounds();
        TestInput::new(ElementInputHandler::new(bounds, input.clone()), w).compose_text(
            None,
            "한",
            Some(1..1),
            cx,
        );
        w.click("range-tool", cx);
        assert!(input.read(cx).is_composing());
        assert_eq!(w.find("search").focused(), Some(true));
        assert_eq!(
            w.find("clip-actions").label(),
            Some("Clip actions · Pointer")
        );
    });
}

fn editing_shortcuts(w: &mut Window, cx: &mut App) {
    for key in ["1", "2", "3", "n", "d", "backspace", "delete", COPY, PASTE] {
        w.press(key, cx);
    }
}

#[gpui_kit::test]
async fn clip_shortcuts_stay_outside_text_and_modal_scopes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let source_file = wav(dir.path(), "Copied.wav", 48_000, 96_000);
    let target_file = wav(dir.path(), "Target.wav", 44_100, 88_200);
    let (h, view, mut output) = open_manual(cx).await;
    act(cx, h, |w, cx| {
        drop_files(
            w,
            cx,
            ruler_at(w, 0.),
            vec![source_file.clone(), target_file],
        );
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| w.click("confirm-import", cx));
    wait_for_clips(cx, h, &view, 2).await;
    let (source, target, target_track, revision, material) = cx.update(|cx| {
        let session = &view.read(cx).session;
        let a = &session.clips()[0];
        let b = &session.clips()[1];
        let Material::Wav(media) = a.material() else {
            unreachable!()
        };
        (a.id(), b.id(), b.channel(), session.revision(), *media)
    });
    let unchanged = |w: &Window, cx: &App| {
        let app = view.read(cx);
        assert_eq!(app.session.revision(), revision);
        assert_eq!(app.clip_id(), Some(target));
        assert!(app.time.viewport().snap_enabled);
        assert!(
            w.find("clip-actions")
                .label()
                .unwrap()
                .starts_with("Clip actions · Pointer")
        );
    };
    act(cx, h, |w, cx| {
        w.click(format!("timeline-clip-{source:?}"), cx);
        w.press(COPY, cx);
        w.click(format!("timeline-clip-{target:?}"), cx);
        w.press("f5", cx);
        w.click("search", cx);
        w.input("Target", cx);
        assert_eq!(w.find("search").value(), Some("Target"));
        editing_shortcuts(w, cx);
        unchanged(w, cx);
        assert_eq!(w.find("search").focused(), Some(true));
        let input = view.read(cx).browser.input.clone();
        let bounds = w.find("search").bounds();
        TestInput::new(ElementInputHandler::new(bounds, input.clone()), w).compose_text(
            None,
            "한",
            Some(1..1),
            cx,
        );
        assert!(input.read(cx).is_composing());
        for key in ["1", "2", "3", "n", "d", "delete", COPY, PASTE] {
            w.press(key, cx);
        }
        unchanged(w, cx);
        // A text command may end the original preedit. Start another before Panic.
        TestInput::new(ElementInputHandler::new(bounds, input.clone()), w).compose_text(
            None,
            "글",
            Some(1..1),
            cx,
        );
        w.press("ctrl-shift-.", cx);
        assert!(view.read(cx).audio.as_ref().unwrap().status.panic_latched);
        assert!(input.read(cx).is_composing());
        assert_eq!(w.find("search").focused(), Some(true));
        unchanged(w, cx);
        TestInput::new(ElementInputHandler::new(bounds, input), w).unmark_text(cx);
        w.click("return-timeline", cx);
        w.click("resume-output", cx);

        w.click("readout-strip-master-gain", cx);
        w.input("-12", cx);
        editing_shortcuts(w, cx);
        assert!(w.find("adjustment-input").visible());
        assert_eq!(
            view.read(cx).session.value(Param::Gain(ChannelId::Master)),
            Some(0.)
        );
        unchanged(w, cx);
        w.press("escape", cx);
        w.click("toolbar-audio-output", cx);
    });
    pump(&mut output);
    act(cx, h, |w, cx| {
        editing_shortcuts(w, cx);
        unchanged(w, cx);
        assert!(w.find("output-cancel").visible());
        w.press("escape", cx);
        drop_files(w, cx, ruler_at(w, 0.), vec![source_file; 2]);
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| {
        editing_shortcuts(w, cx);
        unchanged(w, cx);
        assert!(w.find("confirm-import").visible());
        w.click("cancel-import", cx);
        seek_ruler(w, cx, 0.);
        w.click("play", cx);
    });
    assert!(render(&mut output, 1024) > 0.);
    act(cx, h, |w, cx| {
        seek_ruler(w, cx, 0.);
        w.press(PASTE, cx);
        assert!(w.find("cancel-replace").visible());
        assert_eq!(w.find("cancel-replace").focused(), Some(true));
        editing_shortcuts(w, cx);
        w.press(UNDO, cx);
        w.press(REDO, cx);
        unchanged(w, cx);
        assert!(w.find("confirm-replace").visible());
        assert!(view.read(cx).transport.playing);
        for key in ["ctrl-.", "ctrl-shift->", "ctrl-alt->"] {
            w.press(key, cx);
            assert!(!view.read(cx).audio.as_ref().unwrap().status.panic_latched);
            assert!(w.find("cancel-replace").visible());
        }
    });
    // The seek invalidates queued pages. Return them before pumping the new epoch.
    let mut silent = [f32::NAN; 256];
    output.render(&mut silent, 2);
    assert!(silent.into_iter().all(|sample| sample == 0.));
    assert!(render(&mut output, 1024) > 0.);
    act(cx, h, |w, cx| {
        w.press("ctrl-shift-.", cx);
        assert!(view.read(cx).audio.as_ref().unwrap().status.panic_latched);
        assert!(!view.read(cx).transport.playing);
        assert!(w.try_find("confirm-replace").is_none());
        assert_eq!(w.find("play").disabled(), Some(true));
        unchanged(w, cx);
    });
    let mut samples = [f32::NAN; 512];
    output.render(&mut samples, 2);
    assert!(samples.into_iter().all(|sample| sample == 0.));
    act(cx, h, |w, cx| {
        w.click("resume-output", cx);
        assert!(!view.read(cx).transport.playing);
    });
    assert_eq!(render(&mut output, 1024), 0.);
    act(cx, h, |w, cx| w.click("play", cx));
    assert!(render(&mut output, 1024) > 0.);
    act(cx, h, |w, cx| {
        w.click("stop", cx);
        seek_ruler(w, cx, 6. / 32.);
        w.press(PASTE, cx);
        let app = view.read(cx);
        assert_eq!(app.session.revision(), revision + 1);
        assert_eq!(app.session.clips().len(), 3);
        let copy = &app.session.clips()[2];
        assert_eq!(copy.channel(), target_track);
        assert_eq!(copy.beat_range(app.session.tempo()), 6. ..10.);
        assert!(matches!(copy.material(), Material::Wav(id) if *id == material));
    });
}

#[gpui_kit::test]
async fn demo_clip_navigation_and_edit_are_not_replaced_by_audio_tools(cx: &mut TestAppContext) {
    cx.update(crate::initialize).unwrap();
    let (h, view) = open_mode(cx, 1280., 800., SessionMode::Demo).await;
    act(cx, h, |w, cx| {
        assert!(w.try_find("clip-actions").is_none());
        w.click("timeline-clip-Take3", cx);
        let clip = view.read(cx).clip_id();
        let revision = view.read(cx).session.revision();
        editing_shortcuts(w, cx);
        assert_eq!(view.read(cx).session.revision(), revision);
        assert_eq!(view.read(cx).clip_id(), clip);
        w.press("enter", cx);
        assert_eq!(view.read(cx).panels.dock, Some(crate::layout::Dock::Edit));
        assert!(w.find("edit-value").visible());
    });
}
