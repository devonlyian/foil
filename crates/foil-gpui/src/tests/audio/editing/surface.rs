use super::super::*;
use super::{assert_clip, beat_fraction, clip_target, seek_beat};
use foil_project::session::editing::Selection;
use gpui_kit::{Modifiers, test::ClickOptions};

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

#[gpui_kit::test]
async fn arrange_strip_changes_the_view_without_editing_the_song(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    act(cx, h, |w, _| {
        assert_eq!(w.find("timeline-scroll-right").disabled(), Some(true));
        let track_add = w.find("add-audio-track").bounds();
        assert!(track_add.center().y < w.find("timeline-scroll").bounds().top());
    });
    let track = import_at_start(cx, h, &view, wav(dir.path(), "Scroll.wav", 8_000, 64_000)).await;
    let ChannelId::Track(number) = track else {
        panic!("WAV has a source track");
    };
    let gain_slider = format!("slider-header-audio-{number}-gain");
    let (revision, beat, lane) = act(cx, h, |w, cx| {
        let app = view.read(cx);
        let lane = app.layout(w).lane;
        let strip = w.find("arrange-strip").bounds();
        assert_eq!(w.find("timeline-scroll").bounds().bottom(), strip.top());
        let scroll = w.find("timeline-scroll-thumb").bounds();
        let before = app.time.viewport();
        let (revision, beat) = (app.session.revision(), app.transport.beat);
        w.drag(
            point(scroll.left() + px(10.), scroll.center().y),
            point(scroll.right() + px(12.), scroll.center().y),
            cx,
        );
        let after = view.read(cx).time.viewport();
        assert!(after.first > before.first);
        assert_eq!(after.first, after.pan_end() - after.span);
        assert_eq!(after.span, before.span);
        w.click("timeline-scroll-left", cx);
        assert!(view.read(cx).time.viewport().first < after.first);
        w.click("timeline-zoom-slider", cx);
        w.press("end", cx);
        assert_eq!(view.read(cx).time.viewport().span, 1.);
        w.press("left", cx);
        assert_eq!(view.read(cx).time.viewport().span, 2.);
        w.click("track-height", cx);
        (revision, beat, lane)
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| w.press("escape", cx));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
    act(cx, h, |w, cx| {
        assert_eq!(w.find("track-height").focused(), Some(true));
        w.press("enter", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| {
        let mut menu = w.within("popup-menu");
        let item = menu.find_by_label("Normal").path().last().unwrap().clone();
        menu.click(item, cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert!(app.layout(w).lane > lane);
        let header = w.find(format!("timeline-header-{track:?}")).bounds();
        assert_eq!(header.size.height + px(1.), px(96.));
        let controls = w.find(format!("header-arm-{track:?}")).bounds();
        let gain = w.find(gain_slider.clone());
        assert!(gain.visible());
        assert!(gain.bounds().top() >= controls.bottom());
        assert!(gain.bounds().bottom() <= header.bottom());
        assert!(w.try_find(format!("header-input-{track:?}")).is_none());
        assert_eq!(
            (app.session.revision(), app.transport.beat),
            (revision, beat)
        );
        let strip = w.find("arrange-strip").bounds();
        assert!(
            app.lane_hit(point(strip.right() - px(30.), strip.center().y), w)
                .is_none()
        );
        w.click("track-height-adjust", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find_all_by_role(gpui_kit::Role::Slider)
            .iter()
            .any(|slider| slider.label() == Some("Track height · Normal"))
    })
    .await;
    act(cx, h, |w, cx| {
        w.press("tab", cx);
        w.press("up", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert_eq!(app.layout(w).lane, 128.);
        assert_eq!(app.session.revision(), revision);
        let input = format!("header-input-{track:?}");
        assert!(w.find(input.clone()).bounds().top() >= w.find(gain_slider).bounds().bottom());
        w.click(input, cx);
        assert!(view.read(cx).recording_modal());
        assert!(w.find("apply-recording-setup").visible());
    });
}

#[gpui_kit::test]
async fn track_header_keeps_channel_controls_reachable_when_wrapped(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    let track = act(cx, h, |w, cx| {
        w.click("add-audio-track", cx);
        w.click("add-audio-track", cx);
        view.read(cx)
            .session
            .channels()
            .iter()
            .filter(|channel| channel.id().is_source())
            .nth(1)
            .unwrap()
            .id()
    });
    let header = format!("timeline-header-{track:?}");
    let name = format!("header-name-{track:?}");
    let number = format!("header-number-{track:?}");
    let kind = format!("header-type-{track:?}");
    let mute = format!("header-mute-{track:?}");
    let solo = format!("header-solo-{track:?}");
    let arm = format!("header-arm-{track:?}");
    let monitor = format!("header-monitor-{track:?}");

    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    act(cx, h, |w, cx| {
        assert_eq!(w.find(number.clone()).label(), Some("2"));
        assert_eq!(w.find(kind.clone()).label(), Some("Audio track"));
        let header = w.find(header).bounds();
        let name = w.find(name.clone()).bounds();
        let mut right = header.left();
        for control in [&mute, &solo, &arm, &monitor] {
            let control = w.find(control.clone());
            assert!(control.visible());
            let bounds = control.bounds();
            assert!(bounds.top() >= name.bottom() && bounds.bottom() <= header.bottom());
            assert!(bounds.left() >= right && bounds.right() <= header.right());
            right = bounds.right();
        }
        w.click(mute.clone(), cx);
        assert!(view.read(cx).session.muted(track));
    });
    cx.simulate_window_resize(h, size(px(1280.), px(800.)));
    act(cx, h, |w, cx| {
        let monitor = w.find(monitor).bounds();
        let name = w.find(name).bounds();
        assert_eq!(monitor.center().y, name.center().y);
        assert!(monitor.right() <= name.left());
        assert!(name.right() <= w.find(kind).bounds().left());
        w.click(mute, cx);
        assert!(!view.read(cx).session.muted(track));
        w.click("track-height", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| {
        let mut menu = w.within("popup-menu");
        let item = menu.find_by_label("Normal").path().last().unwrap().clone();
        menu.click(item, cx);
    });
    cx.run_until_parked();
    let ChannelId::Track(number) = track else {
        panic!("Audio track has a source ID");
    };
    act(cx, h, |w, cx| {
        let gain = Param::Gain(track);
        let before = view.read(cx).session.value(gain).unwrap();
        w.click(format!("slider-header-audio-{number}-gain"), cx);
        w.press("home", cx);
        assert!(view.read(cx).session.value(gain).unwrap() < before);
        w.press("secondary-z", cx);
        assert_eq!(view.read(cx).session.value(gain), Some(before));
    });
}

#[gpui_kit::test]
async fn track_column_releases_mute_and_lane_arrows_scroll(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        for _ in 0..3 {
            w.click("add-audio-track", cx);
        }
        assert_eq!(w.find("lanes-scroll-up").disabled(), Some(true));
        w.click("track-height", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| {
        let mut menu = w.within("popup-menu");
        let item = menu.find_by_label("X-Large").path().last().unwrap().clone();
        menu.click(item, cx);
    });
    cx.run_until_parked();
    let tracks = act(cx, h, |w, cx| {
        assert_eq!(
            w.find("track-height").label(),
            Some("Track height · X-Large")
        );
        let lane = view.read(cx).layout(w).lane;
        let before = view.read(cx).lanes.offset().y;
        w.click("lanes-scroll-down", cx);
        assert_eq!(view.read(cx).lanes.offset().y, before - px(lane));
        assert_ne!(w.find("lanes-scroll-up").disabled(), Some(true));
        w.click("lanes-scroll-up", cx);
        assert_eq!(view.read(cx).lanes.offset().y, before);
        view.read(cx)
            .session
            .channels()
            .iter()
            .map(|channel| channel.id())
            .filter(|id| id.is_source())
            .collect::<Vec<_>>()
    });
    view.update(cx, |app, _| {
        app.session.execute(Command::Mute(tracks[0])).unwrap();
        app.session.execute(Command::Mute(tracks[2])).unwrap();
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        let edits = view.read(cx).session.history().past().len();
        assert_eq!(w.find("unmute-all").checked(), Some(true));
        w.click("unmute-all", cx);
        let app = view.read(cx);
        assert!(!app.session.any_source_muted());
        assert_eq!(app.session.history().past().len(), edits + 1);
        w.click("unmute-all", cx);
        let app = view.read(cx);
        assert_eq!(app.session.muted_sources(), vec![tracks[0], tracks[2]]);
        assert_eq!(app.session.history().past().len(), edits + 2);
    });
    act(cx, h, |w, cx| {
        let revision = view.read(cx).session.revision();
        let control = w.find("waveform-zoom").bounds();
        assert_eq!(w.find("waveform-zoom").value(), Some("×1.0"));
        w.drag(
            control.center(),
            point(control.center().x, control.center().y - px(30.)),
            cx,
        );
        assert_eq!(w.find("waveform-zoom").value(), Some("×2.0"));
        w.press("down", cx);
        assert_eq!(w.find("waveform-zoom").value(), Some("×1.5"));
        assert_eq!(view.read(cx).session.revision(), revision);
    });
}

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
    let (before, anchor_fraction) = act(cx, h, |w, cx| {
        let anchor_fraction = beat_fraction(view.read(cx), 8.);
        seek_ruler(w, cx, anchor_fraction);
        assert_eq!(view.read(cx).transport.beat, 8.);
        let before = view.read(cx).time.viewport();
        let width = f64::from(f32::from(w.find("timeline-ruler").bounds().size.width));
        assert_eq!(before.span, width / 50.);
        w.click("zoom-in", cx);
        (before, anchor_fraction)
    });
    cx.run_until_parked();
    let vp = act(cx, h, |w, cx| {
        let zoomed = view.read(cx).time.viewport();
        assert_eq!(
            (zoomed.first, zoomed.span),
            ((before.first + 8.) / 2., before.span / 2.)
        );
        assert_eq!(view.read(cx).transport.beat, 8.);
        seek_ruler(w, cx, anchor_fraction);
        assert_eq!(view.read(cx).transport.beat, 8.);
        w.press("n", cx);
        let zoomed = view.read(cx).time.viewport();
        assert!(!zoomed.snap_enabled);

        let delta = |y| ScrollDelta::Pixels(point(px(0.), px(y)));
        w.scroll(format!("header-name-{track:?}"), delta(48.), cx);
        assert_eq!(view.read(cx).time.viewport(), zoomed);
        w.scroll("timeline-ruler", delta(24.), cx);
        assert_eq!(view.read(cx).time.viewport(), zoomed);
        w.scroll("timeline-ruler", delta(16.), cx);
        let vp = view.read(cx).time.viewport();
        assert_eq!(vp.span, zoomed.span / 2.);
        assert_near_beat(
            vp.first + vp.span / 2.,
            zoomed.first + zoomed.span / 2.,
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
        show_browser(w, cx);
        assert!(w.find("browser-home-search").visible());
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
        let width = f64::from(f32::from(w.find("timeline-ruler").bounds().size.width));
        assert_eq!((reset.first, reset.span), (0., width / 50.));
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
    super::avoid_overlaps(cx, h).await;
    let added = wav(dir.path(), "Off grid.wav", 44_100, 4_410);
    let (start, end) = (9.0625, 11.0625);
    let lane = format!("timeline-lane-{track:?}");
    let (span, ruler_width, target_x) = act(cx, h, |w, cx| {
        // Keep the imported clip's reveal bar visible after zoom so the drop and result
        // share a viewport and can be compared at the original pointer position.
        let reveal_end = start + 4.;
        seek_beat(w, cx, &view, 0.);
        while {
            let vp = view.read(cx).time.viewport();
            (vp.first + vp.span + end) / 2. <= reveal_end
        } {
            w.press("w", cx);
        }
        seek_beat(w, cx, &view, end);
        w.press("=", cx);
        let vp = view.read(cx).time.viewport();
        assert!(vp.first + vp.span > reveal_end);
        let span = vp.span;
        seek_beat(w, cx, &view, start);
        assert_eq!(view.read(cx).transport.beat, 9.);
        w.press("2", cx);
        let app = view.read(cx);
        let left = ruler_at(w, beat_fraction(app, start)).x;
        let right = ruler_at(w, beat_fraction(app, end)).x;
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
            span,
            ruler_width,
        );
        assert_near_beat(
            app.session.tempo().beat_at(time.end),
            end,
            span,
            ruler_width,
        );
        assert!(app.time.viewport().snap_enabled);
        assert_eq!(app.transport.beat, 9.);

        w.press("escape", cx);
        seek_beat(w, cx, &view, start);
        w.press("1", cx);
        w.press("n", cx);
        seek_beat(w, cx, &view, start);
        let at = view.read(cx).transport.beat;
        assert_near_beat(at, start, span, ruler_width);
        w.press("right", cx);
        let stepped = at + 1. / foil_project::time::MIDI_PPQ as f64;
        assert!((view.read(cx).transport.beat - stepped).abs() < 1e-6);
        let marker_y = w.find("loop-marker").bounds().center().y;
        w.drag(point(left, marker_y), point(right, marker_y), cx);
        let app = view.read(cx);
        let loop_beats = app.audio_loop_beats();
        assert_near_beat(loop_beats.start, start, span, ruler_width);
        assert_near_beat(loop_beats.end, end, span, ruler_width);
        assert!((app.transport.beat - stepped).abs() < 1e-6);
        assert!(!app.transport.looping);
        let marker = w.find("loop-marker");
        let summary = marker.value().unwrap();
        assert!(summary.contains("00:04.531") && summary.contains("00:05.531"));
        let p = ruler_at(w, beat_fraction(app, start));
        drop_files(w, cx, p, vec![added.clone()]);
        (span, ruler_width, p.x)
    });
    wait_for_clips(cx, h, &view, 2).await;
    let revision = act(cx, h, |w, cx| {
        let app = view.read(cx);
        let clip = &app.session.clips()[1];
        assert_ne!(clip.channel(), track);
        assert_near_beat(
            clip.beat_range(app.session.tempo()).start,
            start,
            span,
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

pub(super) async fn choose_arrange_option(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    id: &'static str,
    item: &'static str,
) {
    act(cx, h, |w, cx| w.click(id, cx));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| {
        crate::tests::responsive::select_menu_item(w, cx, item);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
}

/// Establish 32–64 logical units per beat; one zoom-out brings this to 16–32.
pub(super) fn zoom_before_adaptive_eighth(w: &mut Window, cx: &mut App, view: &Entity<FoilApp>) {
    seek_beat(w, cx, view, 0.);
    let width = view.read(cx).layout(w).timeline;
    let steps = (width / 32.).log2().floor() as u32;
    w.click("timeline-zoom-slider", cx);
    w.press("end", cx);
    for _ in 0..steps {
        w.press("left", cx);
    }
    assert_eq!(view.read(cx).time.viewport().span, 2_f64.powi(steps as i32));
}

#[gpui_kit::test]
async fn clock_ruler_and_adaptive_snap_share_arrange_coordinates(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    let revision = act(cx, h, |w, cx| {
        seek_beat(w, cx, &view, 2.);
        assert_eq!(w.find("timeline-ruler").value(), Some("00001.03.01.00"));
        view.read(cx).session.revision()
    });

    choose_arrange_option(cx, h, "arrange-timebase", "Seconds").await;
    act(cx, h, |w, cx| {
        assert_eq!(w.find("timeline-ruler").value(), Some("00:01.000"));
        seek_beat(w, cx, &view, 4.);
        assert_eq!(w.find("timeline-ruler").value(), Some("00:02.000"));
    });
    choose_arrange_option(cx, h, "arrange-timebase", "Bars").await;
    act(cx, h, |w, cx| {
        seek_beat(w, cx, &view, 4.);
        assert_eq!(w.find("timeline-ruler").value(), Some("00002.01.01.00"));
    });

    choose_arrange_option(cx, h, "arrange-snap-mode", "Adaptive").await;
    let drop_beat = act(cx, h, |w, cx| {
        zoom_before_adaptive_eighth(w, cx, &view);
        seek_beat(w, cx, &view, 4.18);
        assert_eq!(view.read(cx).transport.beat, 4.25);
        w.press("w", cx);
        assert_eq!(
            view.read(cx).time.viewport().arrange_grid(),
            crate::timeline::Grid::Eighth,
        );
        seek_beat(w, cx, &view, 4.18);
        assert_eq!(view.read(cx).transport.beat, 4.);
        w.press("right", cx);
        assert_eq!(view.read(cx).transport.beat, 4.5);

        let app = view.read(cx);
        let fraction = beat_fraction(app, 4.18);
        let span = app.time.viewport().span;
        let ruler_width = w.find("timeline-ruler").bounds().size.width;
        w.click_with_options(
            "timeline-ruler",
            ClickOptions::new()
                .with_offset(point(ruler_width * fraction, px(10.)))
                .with_modifiers(Modifiers {
                    alt: true,
                    ..Default::default()
                }),
            cx,
        );
        assert_near_beat(view.read(cx).transport.beat, 4.18, span, ruler_width);
        w.press("n", cx);
        seek_beat(w, cx, &view, 4.18);
        assert_near_beat(view.read(cx).transport.beat, 4.18, span, ruler_width);
        w.press("n", cx);

        seek_beat(w, cx, &view, 4.44);
        let app = view.read(cx);
        let beat = app.transport.beat;
        assert_eq!(beat, 4.5);
        assert_eq!(app.session.revision(), revision);
        let drop = ruler_at(w, beat_fraction(app, 4.44));
        drop_files(
            w,
            cx,
            drop,
            vec![wav(dir.path(), "Adaptive.wav", 48_000, 48_000)],
        );
        beat
    });

    wait_for_clips(cx, h, &view, 1).await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        let clip = &app.session.clips()[0];
        let id = clip.id();
        let range = clip.beat_range(app.session.tempo());
        assert_eq!(range, drop_beat..drop_beat + 2.);
        w.click(format!("timeline-clip-{id:?}"), cx);
        w.press("alt-left", cx);
        let app = view.read(cx);
        assert_eq!(
            app.session
                .clip(id)
                .unwrap()
                .beat_range(app.session.tempo()),
            4. ..6.
        );
    });

    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    act(cx, h, |w, cx| {
        assert!(w.try_find("arrange-timebase").is_none());
        assert!(w.try_find("arrange-snap-mode").is_none());
        w.click("clip-actions", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| {
        assert!(
            w.within("popup-menu")
                .try_find_by_label("Snap mode")
                .is_some()
        );
        // Selecting the submenu exposes both a trigger and a menu named Ruler.
        for _ in 0..48 {
            if w.try_find_by_label("Seconds")
                .is_some_and(|item| item.visible())
            {
                break;
            }
            w.press("down", cx);
        }
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find_by_label("Seconds")
            .is_some_and(|item| item.visible())
    })
    .await;
    act(cx, h, |w, cx| {
        let seconds = w.find_by_label("Seconds").bounds().center();
        w.pointer_down(seconds, MouseButton::Left, cx);
        w.pointer_up(seconds, MouseButton::Left, cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    act(cx, h, |w, cx| {
        seek_beat(w, cx, &view, 4.18);
        assert_eq!(view.read(cx).transport.beat, 4.);
        assert_eq!(w.find("timeline-ruler").value(), Some("00:02.000"));
    });
    choose_arrange_option(cx, h, "arrange-snap-mode", "Grid").await;
    act(cx, h, |w, cx| {
        seek_beat(w, cx, &view, 4.18);
        assert_eq!(view.read(cx).transport.beat, 4.25);
    });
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
        cx.update(|cx| crate::theme::change(dark, None, cx));
        for (width, height) in [
            (640., 480.),
            (767., 800.),
            (768., 800.),
            (1119., 800.),
            (1120., 800.),
            (1280., 800.),
            (1440., 900.),
            (1628., 1044.),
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
                ] {
                    let item = w.find(id);
                    assert!(
                        item.visible() && item.bounds().right() <= px(width),
                        "{id} at {width}×{height}"
                    );
                }
                let label = w.find("clip-actions");
                assert!(label.label().unwrap().starts_with("Clip actions · Pointer"));
                for id in [
                    "overview-toggle",
                    "snap-grid",
                    "arrange-follow",
                    "arrange-timebase",
                    "arrange-snap-mode",
                    "zoom-out",
                    "zoom-in",
                    "toolbar-audio-output",
                    "pointer-tool",
                    "range-tool",
                    "split-tool",
                ] {
                    if let Some(item) = w.try_find(id) {
                        assert!(
                            item.visible() && item.bounds().right() <= px(width),
                            "{id} at {width}×{height}"
                        );
                    }
                }
                if width == 640. {
                    assert!(w.try_find("split-tool").is_none());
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
                crate::tests::responsive::select_menu_item(w, cx, "Reset zoom");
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
        show_browser(w, cx);
        w.click("browser-tab-instruments", cx);
        focus_browser_search(w, cx);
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

#[gpui_kit::test]
async fn audio_editor_splits_the_zoomed_wav_and_restores_it_in_one_undo(cx: &mut TestAppContext) {
    use crate::editor::fades::FadeTarget;

    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_manual(cx).await;
    let path = wav(dir.path(), "Zoomed.wav", 48_000, 48_000 * 4);
    let track = import_at_start(cx, h, &view, path.clone()).await;
    let id = act(cx, h, |w, cx| {
        let id = view.read(cx).session.clips()[0].id();
        w.click(clip_target(id), cx);
        w.press("f2", cx);
        id
    });

    for show_arrange in [true, false] {
        if !show_arrange {
            cx.simulate_window_resize(h, size(px(640.), px(480.)));
        }
        act(cx, h, |w, cx| {
            let app = view.read(cx);
            assert_eq!(app.layout(w).show_arrange, show_arrange);
            assert_eq!(app.session.tempo().initial_rate().bpm().round() as u16, 120);
            let revision = app.session.revision();
            let beat = app.transport.beat;
            let fade_in = format!("fade-handle-{:?}", FadeTarget::In(id));
            let fade_out = format!("fade-handle-{:?}", FadeTarget::Out(id));
            {
                let edit = w.within("edit-material");
                assert!(edit.find(fade_in.clone()).visible());
                assert!(edit.find(fade_out.clone()).visible());
            }

            w.click("audio-edit-zoom-in", cx);
            w.click("audio-edit-scroll", cx);
            w.press("end", cx);
            assert_eq!(view.read(cx).session.revision(), revision);
            assert_eq!(view.read(cx).transport.beat, beat);
            {
                let edit = w.within("edit-material");
                assert!(edit.try_find(fade_in).is_none());
                assert!(edit.find(fade_out).visible());
            }

            w.click("edit-ruler", cx);
            assert_eq!(view.read(cx).transport.beat, 6.);
            w.click("edit-split", cx);
            let app = view.read(cx);
            let [left, right] = app.session.clips() else {
                panic!("split should result in two clips");
            };
            assert_eq!(left.id(), id);
            assert_eq!(left.material(), right.material());
            assert_clip(app, left.id(), track, 0. ..3., 0. ..3.);
            assert_clip(app, right.id(), track, 3. ..4., 3. ..4.);
            assert_eq!(app.session.media_sources().len(), 1);
            assert_eq!(
                app.session.media_sources()[0]
                    .fingerprint()
                    .path()
                    .file_name(),
                path.file_name()
            );
            assert_eq!(app.session.revision(), revision + 1);
            assert_eq!(w.find("edit-split").disabled(), Some(true));
            if show_arrange {
                w.click_with_modifiers(clip_target(left.id()), Modifiers::shift(), cx);
                assert_eq!(w.find("edit-split").disabled(), Some(true));
                assert_eq!(w.find("edit-actions").disabled(), Some(true));
            } else {
                assert_eq!(w.find("edit-ruler").focused(), Some(true));
            }

            w.press(UNDO, cx);
            let app = view.read(cx);
            assert_eq!(app.session.clips().len(), 1);
            assert_clip(app, id, track, 0. ..4., 0. ..4.);
            w.click("audio-edit-fit", cx);
        });
    }
}

#[gpui_kit::test]
async fn audio_editor_menu_commands_target_only_the_displayed_clip(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let track = import_at_start(cx, h, &view, wav(dir.path(), "Menu.wav", 48_000, 48_000)).await;
    let id = act(cx, h, |w, cx| {
        let id = view.read(cx).session.clips()[0].id();
        w.click(clip_target(id), cx);
        id
    });
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    act(cx, h, |w, cx| {
        w.press("f2", cx);
        assert!(!view.read(cx).layout(w).show_arrange);
    });

    choose_audio_edit_action(cx, h, "Duplicate").await;
    let copy = act(cx, h, |w, cx| {
        let app = view.read(cx);
        let copy = app.clip_id().expect("duplicate is selected");
        assert_ne!(copy, id);
        assert_clip(app, id, track, 0. ..1., 0. ..1.);
        assert_clip(app, copy, track, 1. ..2., 0. ..1.);
        w.click("edit-ruler", cx);
        copy
    });
    choose_audio_edit_action(cx, h, "Trim end to cursor").await;
    act(cx, h, |_, cx| {
        assert_clip(view.read(cx), copy, track, 1. ..1.5, 0. ..0.5);
    });
    choose_audio_edit_action(cx, h, "Delete").await;
    act(cx, h, |w, cx| {
        assert!(view.read(cx).session.clip(copy).is_none());
        assert_clip(view.read(cx), id, track, 0. ..1., 0. ..1.);
        assert_eq!(w.find("edit-ruler").focused(), Some(true));
        w.press(UNDO, cx);
        assert_clip(view.read(cx), copy, track, 1. ..1.5, 0. ..0.5);
    });
}

async fn choose_audio_edit_action(cx: &mut TestAppContext, h: AnyWindowHandle, label: &str) {
    act(cx, h, |w, cx| w.click("edit-actions", cx));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| {
        crate::tests::responsive::select_menu_item(w, cx, label);
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
async fn audio_editor_trim_confirmation_preserves_the_clip_and_returns_focus_on_cancel(
    cx: &mut TestAppContext,
) {
    use foil_project::{
        session::editing::{ClipEdit, Operation},
        time::Time,
    };

    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_manual(cx).await;
    let track = import_at_start(
        cx,
        h,
        &view,
        wav(dir.path(), "Fades.wav", 48_000, 48_000 * 4),
    )
    .await;
    let (id, fades) = act(cx, h, |w, cx| {
        let id = view.read(cx).session.clips()[0].id();
        let fades = (
            view.read(cx).session.tempo().time_at(2.).unwrap(),
            Time::ZERO,
        );
        view.update(cx, |app, cx| {
            let edit = ClipEdit::new(
                &app.session,
                Operation::SetFades {
                    clip: id,
                    fade_in: fades.0,
                    fade_out: fades.1,
                },
            );
            app.execute(Command::EditClips(edit), w, cx);
        });
        assert_eq!(view.read(cx).session.clip(id).unwrap().fades(), Some(fades));
        w.click(clip_target(id), cx);
        w.press("f2", cx);
        (id, fades)
    });

    for show_arrange in [true, false] {
        if !show_arrange {
            cx.simulate_window_resize(h, size(px(640.), px(480.)));
        }
        let revision = act(cx, h, |w, cx| {
            assert_eq!(view.read(cx).layout(w).show_arrange, show_arrange);
            let bounds = w.find("edit-ruler").bounds();
            w.click_at("edit-ruler", point(px(1.), bounds.size.height / 2.), cx);
            assert_eq!(w.find("edit-split").disabled(), Some(true));
            w.click("edit-ruler", cx);
            assert_eq!(view.read(cx).transport.beat, 4.);
            view.read(cx).session.revision()
        });
        choose_audio_edit_action(cx, h, "Trim start to cursor").await;
        act(cx, h, |w, cx| {
            assert_eq!(w.find("confirm-replace").label(), Some("Apply edit"));
            assert_eq!(view.read(cx).session.revision(), revision);
            w.press("escape", cx);
            super::next_frame(w, cx);
            assert!(w.try_find("confirm-replace").is_none());
            assert_eq!(w.find("edit-actions").focused(), Some(true));
            assert_eq!(view.read(cx).session.revision(), revision);
            assert_clip(view.read(cx), id, track, 0. ..4., 0. ..4.);
            assert_eq!(view.read(cx).session.clip(id).unwrap().fades(), Some(fades));
        });
        choose_audio_edit_action(cx, h, "Trim start to cursor").await;
        act(cx, h, |w, cx| {
            w.click("confirm-replace", cx);
            assert_clip(view.read(cx), id, track, 2. ..4., 2. ..4.);
            if !show_arrange {
                assert_eq!(w.find("edit-ruler").focused(), Some(true));
            }
            w.press(UNDO, cx);
            assert_clip(view.read(cx), id, track, 0. ..4., 0. ..4.);
            assert_eq!(view.read(cx).session.clip(id).unwrap().fades(), Some(fades));
        });
    }
}

#[gpui_kit::test]
async fn audio_editor_leaves_empty_and_offline_clips_uneditable(cx: &mut TestAppContext) {
    use super::super::document::{NEW, OPEN, choose_open_path, save_untitled};

    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        w.press("f2", cx);
        assert_eq!(w.find("edit-split").disabled(), Some(true));
        assert_eq!(w.find("edit-actions").disabled(), Some(true));
        w.press("f2", cx);
    });

    let path = wav(dir.path(), "Offline.wav", 48_000, 48_000);
    import_at_start(cx, h, &view, path.clone()).await;
    let project = save_untitled(cx, h, dir.path()).await;
    std::fs::remove_file(&path).unwrap();
    act(cx, h, |w, cx| {
        w.press(NEW, cx);
        w.press(OPEN, cx);
    });
    choose_open_path(cx, &project);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("missing-media-dialog").is_some()
    })
    .await;

    act(cx, h, |w, cx| {
        w.press("escape", cx);
        let app = view.read(cx);
        let clip = app.session.clips()[0].id();
        let media = app.session.media_sources()[0].id();
        let revision = app.session.revision();
        w.click(clip_target(clip), cx);
        w.press("f2", cx);
        w.click("edit-ruler", cx);
        assert_eq!(w.find("edit-split").disabled(), Some(true));
        assert_eq!(w.find("edit-actions").disabled(), Some(true));
        assert!(
            w.within("clip-editor")
                .find(format!("media-locate-{media:?}"))
                .visible()
        );
        assert_eq!(view.read(cx).session.revision(), revision);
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
    super::avoid_overlaps(cx, h).await;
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
        show_browser(w, cx);
        w.click("browser-tab-instruments", cx);
        focus_browser_search(w, cx);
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

        show_mix(w, cx);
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
        assert!(w.find("settings-cancel").visible());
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
        seek_beat(w, cx, &view, 6.);
        let cursor = view.read(cx).transport.beat;
        w.press(PASTE, cx);
        let app = view.read(cx);
        assert_eq!(app.session.revision(), revision + 1);
        assert_eq!(app.session.clips().len(), 3);
        let copy = &app.session.clips()[2];
        assert_eq!(copy.channel(), target_track);
        assert_eq!(copy.beat_range(app.session.tempo()), cursor..cursor + 4.);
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
