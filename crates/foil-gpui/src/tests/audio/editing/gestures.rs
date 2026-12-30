use super::super::*;
use super::{COPY, PASTE, avoid_overlaps, ruler_at_beat, seek_beat};
use foil_project::{
    session::{
        ClipId,
        editing::Selection,
        timing::{TimingChange, TimingEdit},
    },
    time::{TICKS_PER_SECOND, TempoMap, TempoPoint, TempoRate, Time, Transition},
};
use gpui_kit::{Bounds, KeyDownEvent, Keystroke, Modifiers};
use std::ops::Range;

async fn place(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    at_seconds: f64,
    paths: Vec<PathBuf>,
) -> Vec<(ClipId, ChannelId)> {
    let count = paths.len();
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        let p = ruler_at_beat(w, app, app.session.tempo().beat_at(time(at_seconds)));
        drop_files(w, cx, p, paths);
    });
    if count > 1 {
        wait_for_placement(cx, h).await;
        act(cx, h, |w, cx| w.click("confirm-import", cx));
    }
    wait_for_clips(cx, h, view, count).await;
    cx.update(|cx| {
        view.read(cx)
            .session
            .clips()
            .iter()
            .map(|clip| (clip.id(), clip.channel()))
            .collect()
    })
}

fn clip_key(id: ClipId) -> String {
    format!("timeline-clip-{id:?}")
}

fn clip_bounds(w: &Window, id: ClipId) -> Bounds<Pixels> {
    w.find(clip_key(id)).bounds()
}

fn lane_y(w: &Window, track: ChannelId) -> Pixels {
    w.find(format!("timeline-lane-{track:?}"))
        .bounds()
        .center()
        .y
}

fn lane_at(w: &Window, app: &FoilApp, track: ChannelId, seconds: f64) -> Point<Pixels> {
    let beat = app.session.tempo().beat_at(time(seconds));
    point(ruler_at_beat(w, app, beat).x, lane_y(w, track))
}

fn shift_x(w: &Window, app: &FoilApp, from: Point<Pixels>, seconds: f64) -> Point<Pixels> {
    let width = w.find("timeline-ruler").bounds().size.width;
    // The fixture has a constant tempo, so a time displacement maps to a fixed beat delta.
    let beats = app
        .session
        .tempo()
        .beat_at(time(seconds.abs()))
        .copysign(seconds);
    from + point(width * (beats / app.time.viewport().span) as f32, px(0.))
}

fn press_and_move(w: &mut Window, cx: &mut App, from: Point<Pixels>, to: Point<Pixels>) {
    w.pointer_down(from, MouseButton::Left, cx);
    w.pointer_move(to, Some(MouseButton::Left), cx);
}

fn time(seconds: f64) -> Time {
    Time::from_ticks((seconds * TICKS_PER_SECOND as f64).round() as u64)
}

fn times(seconds: Range<f64>) -> Range<Time> {
    time(seconds.start)..time(seconds.end)
}

fn assert_span(
    app: &FoilApp,
    id: ClipId,
    track: ChannelId,
    project: Range<f64>,
    source: Range<f64>,
) {
    let clip = app.session.clip(id).unwrap();
    assert_eq!(clip.channel(), track);
    assert_eq!(clip.time_range(), Some(times(project)));
    assert_eq!(clip.source_time_range(), Some(times(source)));
}

fn assert_preview(w: &Window, expected_parts: &[&str]) {
    let preview = w.find("clip-edit-preview");
    assert!(preview.visible());
    let label = preview.label().unwrap();
    for part in expected_parts {
        assert!(label.contains(part), "missing {part:?} in {label:?}");
    }
}

#[gpui_kit::test]
async fn boxed_clips_follow_scrolled_rows_in_either_direction(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let stem = wav(dir.path(), "Row.wav", 48_000, 48_000);
    let (h, view) = open(cx).await;
    let rows = place(cx, h, &view, 2., vec![stem; 18]).await;
    let [(above, _), (a, upper), (b, lower), (c, next)] = rows[11..15] else {
        unreachable!()
    };
    act(cx, h, |w, cx| {
        w.click(clip_key(rows[0].0), cx);
        let row_height = w
            .find(format!("timeline-lane-{:?}", rows[0].1))
            .bounds()
            .size
            .height
            + px(1.);
        w.scroll(
            "timeline-scroll",
            ScrollDelta::Pixels(point(px(0.), -(row_height * 11.))),
            cx,
        );
        w.simulate_next_frame(cx);
        w.render_frame(cx);
        assert!(w.try_find(clip_key(rows[0].0)).is_none());
        assert!(w.find(clip_key(a)).visible());
        assert!(w.find(clip_key(b)).visible());

        let offset = view.read(cx).lanes.offset().y / row_height;
        let anchor = lane_at(w, view.read(cx), upper, 2.5);
        let (track, beat) = view.read(cx).lane_hit(anchor, w).unwrap();
        w.pointer_move(anchor, None, cx);
        w.press("e", cx);
        let (zoomed_track, zoomed_beat) = view.read(cx).lane_hit(anchor, w).unwrap();
        assert_eq!(zoomed_track, track);
        assert!((zoomed_beat - beat).abs() < 1e-5);
        w.press("shift-e", cx);
        let grown = w.find(format!("timeline-lane-{upper:?}")).bounds();
        assert!(grown.size.height > row_height);
        assert!(
            (view.read(cx).lanes.offset().y / (grown.size.height + px(1.)) - offset).abs() < 0.05
        );
        assert_eq!(
            view.read(cx)
                .lane_hit(point(anchor.x, grown.center().y), w)
                .unwrap()
                .0,
            track
        );
        w.change_modifiers(
            Modifiers {
                control: true,
                ..Default::default()
            },
            cx,
        );
        w.scroll(
            format!("timeline-lane-{upper:?}"),
            ScrollDelta::Lines(point(0., -1.)),
            cx,
        );
        w.change_modifiers(Modifiers::default(), cx);
        assert_eq!(
            w.find(format!("timeline-lane-{upper:?}"))
                .bounds()
                .size
                .height
                + px(1.),
            row_height
        );
        w.press("0", cx);
        let top_left = lane_at(w, view.read(cx), upper, 1.5);
        let bottom_right = lane_at(w, view.read(cx), lower, 3.5);
        let revision = view.read(cx).session.revision();
        let cursor = view.read(cx).transport.beat;

        let offset = view.read(cx).lanes.offset();
        w.change_modifiers(Modifiers::shift(), cx);
        w.drag(top_left, bottom_right, cx);
        w.change_modifiers(Modifiers::default(), cx);
        assert_eq!(view.read(cx).clip_id(), Some(rows[0].0));
        assert_eq!(view.read(cx).lanes.offset(), offset);
        assert_eq!(w.find(clip_key(a)).selected(), Some(true));
        assert_eq!(w.find(clip_key(b)).selected(), Some(true));

        for (from, to) in [(top_left, bottom_right), (bottom_right, top_left)] {
            w.click(clip_key(c), cx);
            assert_eq!(w.find(clip_key(c)).selected(), Some(true));
            w.drag(from, to, cx);
            for id in [a, b] {
                assert_eq!(w.find(clip_key(id)).selected(), Some(true));
            }
            for id in [above, c] {
                assert_ne!(w.find(clip_key(id)).selected(), Some(true));
            }
            assert_eq!(view.read(cx).session.revision(), revision);
            assert_eq!(view.read(cx).transport.beat, cursor);
        }

        w.change_modifiers(Modifiers::shift(), cx);
        let app = view.read(cx);
        w.drag(lane_at(w, app, next, 3.5), lane_at(w, app, next, 2.5), cx);
        w.change_modifiers(Modifiers::default(), cx);
        assert_eq!(w.find(clip_key(c)).selected(), Some(true));
        let from = clip_bounds(w, b).center();
        w.drag(from, shift_x(w, view.read(cx), from, 2.), cx);
        let app = view.read(cx);
        assert_eq!(app.session.revision(), revision + 1);
        assert_span(app, a, upper, 4.0..5., 0.0..1.);
        assert_span(app, b, lower, 4.0..5., 0.0..1.);
        assert_span(app, c, next, 4.0..5., 0.0..1.);
        assert_span(app, above, rows[11].1, 2.0..3., 0.0..1.);
        assert_eq!(app.transport.beat, cursor);

        let from = clip_bounds(w, b).center();
        let to = shift_x(w, view.read(cx), from, 1.);
        press_and_move(w, cx, from, to);
        assert_preview(w, &["Move"]);
        w.scroll(
            "timeline-scroll",
            ScrollDelta::Pixels(point(px(0.), px(-180.))),
            cx,
        );
        w.simulate_next_frame(cx);
        w.render_frame(cx);
        assert!(w.try_find("clip-edit-preview").is_none());
        w.pointer_up(to, MouseButton::Left, cx);
        assert_eq!(view.read(cx).session.revision(), revision + 1);
        assert_span(view.read(cx), b, lower, 4.0..5., 0.0..1.);
    });
}

#[gpui_kit::test]
async fn eraser_previews_group_and_sweep_without_committing_on_cancel(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let stem = wav(dir.path(), "Erase.wav", 48_000, 48_000);
    let (h, view) = open(cx).await;
    let rows = place(cx, h, &view, 2., vec![stem; 4]).await;
    let [(a, track), (b, _), (c, _), (d, _)] = rows[..] else {
        unreachable!()
    };
    act(cx, h, |w, cx| {
        w.click(clip_key(a), cx);
        w.change_modifiers(Modifiers::shift(), cx);
        w.click(clip_key(c), cx);
        w.change_modifiers(Modifiers::default(), cx);
        w.press("4", cx);

        let first = clip_bounds(w, a).center();
        let last = clip_bounds(w, d).center();
        let revision = view.read(cx).session.revision();
        w.pointer_down(first, MouseButton::Left, cx);
        assert_preview(w, &["Erase clips", "2"]);
        w.pointer_move(last, Some(MouseButton::Left), cx);
        assert_preview(w, &["Erase clips", "4"]);
        w.press("escape", cx);
        w.pointer_up(last, MouseButton::Left, cx);
        assert_eq!(view.read(cx).session.revision(), revision);
        assert_eq!(w.find(clip_key(a)).selected(), Some(true));
        assert_eq!(w.find(clip_key(c)).selected(), Some(true));

        press_and_move(w, cx, first, last);
        view.update(cx, |app, cx| {
            app.execute(foil_project::session::Command::Mute(track), w, cx)
        });
        w.pointer_up(last, MouseButton::Left, cx);
        assert_eq!(view.read(cx).session.revision(), revision + 1);
        assert_eq!(view.read(cx).session.clips().len(), 4);

        w.drag(first, last, cx);
        let app = view.read(cx);
        assert!(app.session.clips().is_empty());
        assert_eq!(app.session.revision(), revision + 2);
        w.press(UNDO, cx);
        for id in [a, b, c, d] {
            assert!(view.read(cx).session.clip(id).is_some());
        }
    });
}

#[gpui_kit::test]
async fn overlap_drag_and_history_resume_playback_at_the_consumed_position(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let under = signal_wav(dir.path(), "Under.wav", 48_000, 192_000, Some(8192));
    let moved = signal_wav(dir.path(), "Moved.wav", 48_000, 192_000, Some(4096));
    let (h, view, mut output) = open_manual(cx).await;
    let clips = place(cx, h, &view, 0., vec![under, moved]).await;
    let [(a, upper), (b, lower)] = clips.as_slice() else {
        unreachable!()
    };
    let (a, upper, b, lower) = (*a, *upper, *b, *lower);
    avoid_overlaps(cx, h).await;
    act(cx, h, |w, cx| w.click("play", cx));
    let original = render(&mut output, 24_000);
    assert!(original > 0.);
    awaiting_playback(cx, h, &view, 1.).await;

    let (to, revision, history) = act(cx, h, |w, cx| {
        let revision = view.read(cx).session.revision();
        let history = view.read(cx).session.history().past().len();
        let from = clip_bounds(w, b).center();
        let to = point(
            shift_x(w, view.read(cx), from, 0.5).x,
            clip_bounds(w, a).center().y,
        );
        press_and_move(w, cx, from, to);
        assert_preview(w, &["Move", "Under", "001.02.01", "003.02.01", "Replace 1"]);
        let app = view.read(cx);
        assert_span(app, a, upper, 0.0..4., 0.0..4.);
        assert_span(app, b, lower, 0.0..4., 0.0..4.);
        assert_eq!(app.transport.beat, 1.);
        assert_eq!(app.session.revision(), revision);
        assert_eq!(app.session.history().past().len(), history);
        (to, revision, history)
    });
    assert!((render(&mut output, 1024) - original).abs() < 1e-5);
    let mut consumed = 25_024;
    awaiting_playback(cx, h, &view, consumed as f64 / 24_000.).await;

    act(cx, h, |w, cx| {
        let cursor = view.read(cx).transport.beat;
        w.pointer_up(to, MouseButton::Left, cx);
        assert!(w.try_find("clip-edit-preview").is_none());
        assert!(w.try_find("confirm-replace").is_none());
        let app = view.read(cx);
        assert_eq!(app.session.revision(), revision + 1);
        assert_eq!(app.session.history().past().len(), history + 1);
        assert_eq!(app.transport.beat, cursor);
        assert_span(app, a, upper, 0.0..0.5, 0.0..0.5);
        assert_span(app, b, upper, 0.5..4.5, 0.0..4.);
    });
    for (key, expected) in [
        (None, original / 3.),
        (Some(UNDO), original),
        (Some(REDO), original / 3.),
    ] {
        if let Some(key) = key {
            act(cx, h, |w, cx| {
                let cursor = view.read(cx).transport.beat;
                w.press(key, cx);
                let app = view.read(cx);
                assert_eq!(app.transport.beat, cursor);
                if key == UNDO {
                    assert_span(app, b, lower, 0.0..4., 0.0..4.);
                } else {
                    assert_span(app, b, upper, 0.5..4.5, 0.0..4.);
                }
            });
        }
        // An old ready page must not leak before the new plan is pumped.
        let mut samples = [f32::NAN; 512];
        output.render(&mut samples, 2);
        assert!(samples.into_iter().all(|sample| sample == 0.));
        assert!((render(&mut output, 1024) - expected).abs() < 1e-5);
        consumed += 1024;
        awaiting_playback(cx, h, &view, consumed as f64 / 24_000.).await;
    }
    cx.update(|cx| {
        let status = &view.read(cx).audio.as_ref().unwrap().status;
        assert_eq!(status.state, PlaybackState::Playing);
        assert_eq!(status.dropouts, 0);
    });
}

#[gpui_kit::test]
async fn tempo_map_layered_drop_keeps_the_covered_clip_reachable_from_the_menu(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let wav = wav(dir.path(), "Layer.wav", 48_000, 192_000);
    let (h, view) = open(cx).await;
    let rows = place(cx, h, &view, 0., vec![wav.clone(), wav]).await;
    let (a, upper) = rows[0];
    let (b, lower) = rows[1];
    act(cx, h, |w, cx| {
        let history = view.read(cx).session.history().past().len();
        let from = clip_bounds(w, b).center();
        let to = point(
            shift_x(w, view.read(cx), from, 0.5).x,
            clip_bounds(w, a).center().y,
        );
        press_and_move(w, cx, from, to);
        assert_preview(w, &["Move", "Snap"]);
        assert_span(view.read(cx), b, lower, 0.0..4., 0.0..4.);
        w.pointer_up(to, MouseButton::Left, cx);
        assert!(w.try_find("confirm-replace").is_none());
        let app = view.read(cx);
        assert_eq!(app.session.history().past().len(), history + 1);
        assert_span(app, a, upper, 0.0..4., 0.0..4.);
        assert_span(app, b, upper, 0.5..4.5, 0.0..4.);
        assert!(app.session.clip(b).unwrap().layer() > app.session.clip(a).unwrap().layer());

        let label = format!(
            "{} · 001.01.01–003.01.01",
            app.session.clip(a).unwrap().name()
        );
        w.click(clip_key(b), cx);
        w.click("clip-actions", cx);
        for _ in 0..48 {
            if w.try_find_by_label(&label)
                .is_some_and(|item| item.visible())
            {
                break;
            }
            w.press("down", cx);
        }
        let at = w.find_by_label(&label).bounds().center();
        w.pointer_down(at, MouseButton::Left, cx);
        w.pointer_up(at, MouseButton::Left, cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).clip_id(), Some(a));
        w.press("delete", cx);
        let app = view.read(cx);
        assert!(app.session.clip(a).is_none());
        assert_span(app, b, upper, 0.5..4.5, 0.0..4.);
    });
}

#[gpui_kit::test]
async fn changed_release_target_needs_confirmation_instead_of_using_old_preview(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let wav = wav(dir.path(), "Take.wav", 48_000, 192_000);
    let (h, view) = open(cx).await;
    let rows = place(cx, h, &view, 0., vec![wav.clone(), wav]).await;
    let (a, upper) = rows[0];
    let (b, lower) = rows[1];
    avoid_overlaps(cx, h).await;
    act(cx, h, |w, cx| {
        w.click(clip_key(b), cx);
        let revision = view.read(cx).session.revision();
        let from = clip_bounds(w, b).center();
        let preview = lane_at(w, view.read(cx), upper, 2.5);
        let release = lane_at(w, view.read(cx), upper, 2.75);
        for cancel in [true, false] {
            press_and_move(w, cx, from, preview);
            assert_preview(w, &["001.02.01", "Replace 1"]);
            w.pointer_up(release, MouseButton::Left, cx);
            w.simulate_next_frame(cx);
            w.render_frame(cx);
            assert_eq!(w.find("cancel-replace").focused(), Some(true));
            assert_eq!(view.read(cx).session.revision(), revision);
            assert_span(view.read(cx), b, lower, 0.0..4., 0.0..4.);
            if cancel {
                w.press("escape", cx);
                w.simulate_next_frame(cx);
                w.render_frame(cx);
                assert!(w.try_find("confirm-replace").is_none());
                assert_eq!(w.find(clip_key(b)).focused(), Some(true));
                assert_eq!(view.read(cx).session.revision(), revision);
            } else {
                w.click("confirm-replace", cx);
            }
        }
        let app = view.read(cx);
        assert_eq!(app.session.revision(), revision + 1);
        assert_span(app, a, upper, 0.0..0.75, 0.0..0.75);
        assert_span(app, b, upper, 0.75..4.75, 0.0..4.);
    });
}

#[gpui_kit::test]
async fn range_edge_adjustment_and_partial_move_share_the_drawn_boundaries(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let wav = wav(dir.path(), "Range.wav", 48_000, 240_000);
    let (h, view) = open(cx).await;
    let rows = place(cx, h, &view, 0., vec![wav.clone(), wav]).await;
    let tracks = vec![rows[0].1, rows[1].1];
    avoid_overlaps(cx, h).await;
    act(cx, h, |w, cx| {
        seek_ruler(w, cx, 0.);
        w.press("2", cx);
        let revision = view.read(cx).session.revision();
        let app = view.read(cx);
        w.drag(
            lane_at(w, app, tracks[1], 3.),
            lane_at(w, app, tracks[0], 1.),
            cx,
        );
        let selection = |interval| {
            Some(Selection::Range {
                tracks: tracks.clone(),
                time: times(interval),
            })
        };
        assert_eq!(
            view.read(cx).clip_edit.as_ref().unwrap().selection,
            selection(1.0..3.)
        );
        let end = lane_at(w, view.read(cx), tracks[0], 3.) - point(px(1.), px(0.));
        w.drag(end, shift_x(w, view.read(cx), end, 0.5), cx);
        let app = view.read(cx);
        assert_eq!(
            app.clip_edit.as_ref().unwrap().selection,
            selection(1.0..3.5)
        );
        assert_eq!(app.clip_id(), None);
        assert_eq!(app.session.revision(), revision);
        assert_eq!(app.transport.beat, 0.);

        w.press("1", cx); // A drawn range remains movable with Pointer.
        let from = lane_at(w, view.read(cx), tracks[0], 2.);
        let to = lane_at(w, view.read(cx), tracks[0], 5.);
        press_and_move(w, cx, from, to);
        assert_preview(w, &["Move", "2 tracks", "Replace 2"]);
        assert_eq!(view.read(cx).session.revision(), revision);
        w.pointer_up(to, MouseButton::Left, cx);

        let app = view.read(cx);
        assert_eq!(app.session.revision(), revision + 1);
        assert_eq!(
            app.clip_edit.as_ref().unwrap().selection,
            selection(4.0..6.5)
        );
        assert_eq!(app.transport.beat, 0.);
        for (id, track) in rows {
            assert_span(app, id, track, 0.0..1., 0.0..1.);
            let mut pieces = app
                .session
                .clips()
                .iter()
                .filter(|clip| clip.channel() == track)
                .map(|clip| {
                    (
                        clip.time_range().unwrap(),
                        clip.source_time_range().unwrap(),
                    )
                })
                .collect::<Vec<_>>();
            pieces.sort_by_key(|(project, _)| project.start);
            assert_eq!(
                pieces,
                [
                    (times(0.0..1.), times(0.0..1.)),
                    (times(3.5..4.), times(3.5..4.)),
                    (times(4.0..6.5), times(1.0..3.5))
                ]
            );
        }
    });
}

#[gpui_kit::test]
async fn real_clip_edges_trim_and_shift_temporarily_bypasses_snap(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let rows = place(
        cx,
        h,
        &view,
        0.,
        vec![
            wav(dir.path(), "Trim.wav", 48_000, 288_000),
            wav(dir.path(), "Other.wav", 48_000, 24_000),
        ],
    )
    .await;
    let (id, track) = rows[0];
    let (other, lower) = rows[1];
    act(cx, h, |w, _| w.activate_window());
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        // Keep both the attempts beyond the source and the later shifted clip on-screen.
        seek_beat(w, cx, &view, 0.);
        let last = view.read(cx).session.tempo().beat_at(time(6.75));
        while view.read(cx).time.viewport().span <= last {
            w.press("w", cx);
        }
        let edge = point(px(2.), px(0.));
        let b = clip_bounds(w, id);
        let from = point(b.left(), b.center().y) + edge;
        w.drag(from, shift_x(w, view.read(cx), from, 0.5), cx);
        assert_span(view.read(cx), id, track, 0.5..6., 0.5..6.);

        let b = clip_bounds(w, id);
        let from = point(b.right(), b.center().y) - edge;
        w.drag(from, shift_x(w, view.read(cx), from, -0.5), cx);
        assert_span(view.read(cx), id, track, 0.5..5.5, 0.5..5.5);
        let revision = view.read(cx).session.revision();
        let b = clip_bounds(w, id);
        let from = point(b.right(), b.center().y) - edge;
        let past_eof = shift_x(w, view.read(cx), from, 1.);
        press_and_move(w, cx, from, past_eof);
        assert_preview(w, &["Keep the clip inside the source"]);
        w.pointer_up(past_eof, MouseButton::Left, cx);
        assert_eq!(view.read(cx).session.revision(), revision);
        assert_span(view.read(cx), id, track, 0.5..5.5, 0.5..5.5);

        let from = clip_bounds(w, id).center();
        let to = shift_x(w, view.read(cx), from, 1.04);
        w.pointer_down(from, MouseButton::Left, cx);
        w.change_modifiers(Modifiers::shift(), cx);
        w.pointer_move(to, Some(MouseButton::Left), cx);
        assert_preview(w, &["Move", "Free"]);
        w.pointer_up(to, MouseButton::Left, cx);
        w.change_modifiers(Modifiers::default(), cx);
        let clip = view.read(cx).session.clip(id).unwrap();
        let project = clip.time_range().unwrap();
        assert!(
            (project.start.seconds() - 1.54).abs() < 0.001,
            "{project:?}"
        );
        assert_eq!(
            project.end.ticks() - project.start.ticks(),
            time(5.).ticks()
        );
        assert_eq!(clip.source_time_range(), Some(times(0.5..5.5)));

        // A purely vertical move preserves the off-grid position even with Snap on.
        let from = clip_bounds(w, id).center();
        let to = point(from.x, lane_y(w, lower));
        w.drag(from, to, cx);
        let clip = view.read(cx).session.clip(id).unwrap();
        assert_eq!(clip.channel(), lower);
        assert_eq!(clip.time_range(), Some(project));
        assert_eq!(clip.source_time_range(), Some(times(0.5..5.5)));

        // Releasing Shift restored the grid without toggling the stored Snap state.
        let from = clip_bounds(w, id).center();
        w.drag(from, shift_x(w, view.read(cx), from, 0.16), cx);
        assert_span(view.read(cx), id, lower, 1.75..6.75, 0.5..5.5);
        assert_span(view.read(cx), other, lower, 0.0..0.5, 0.0..0.5);

        // The fade control has its own hit zone and does not move either clip edge.
        let from = w
            .within(clip_key(id))
            .find(format!("fade-handle-In({id:?})"))
            .bounds()
            .center();
        w.drag(from, shift_x(w, view.read(cx), from, 0.5), cx);
        let app = view.read(cx);
        assert_span(app, id, lower, 1.75..6.75, 0.5..5.5);
        let (fade_in, fade_out) = app.session.clip(id).unwrap().fades().unwrap();
        assert!(fade_in > Time::ZERO);
        assert_eq!(fade_out, Time::ZERO);
    });
}

#[gpui_kit::test]
async fn tempo_map_review_time_linear_drag_moves_by_elapsed_time(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    cx.run_until_parked();
    let file = wav(dir.path(), "Move.wav", 48_000, 96_000);
    let (id, _) = place(cx, h, &view, 0., vec![file]).await[0];
    // The clip ends where 120 BPM gives way to 60.
    act(cx, h, |w, cx| {
        w.activate_window();
        view.update(cx, |app, cx| {
            let point = |pulse, bpm| {
                let rate = TempoRate::from_bpm(bpm).unwrap();
                TempoPoint::new(pulse, rate, Transition::Hold)
            };
            let meters = app.session.tempo().meters().to_vec();
            let map = TempoMap::new(vec![point(0, 120.), point(3840, 60.)], meters).unwrap();
            let edit = TimingEdit::new(&app.session, TimingChange::Map(map)).unwrap();
            app.execute(Command::Timing(Box::new(edit)), w, cx);
        });
    });
    cx.run_until_parked();
    tempo_map::choose_timebase(cx, h, "Time-linear").await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        let (visible, tempo) = (app.time.viewport(), app.session.tempo());
        let seconds = |beat| tempo.time_at(beat).unwrap().seconds();
        let shown = seconds(visible.first + visible.span) - seconds(visible.first);
        let width = w.find("timeline-ruler").bounds().size.width;
        let from = clip_bounds(w, id).center();
        let to = from + point(width * (3. / shown) as f32, px(0.));
        w.pointer_down(from, MouseButton::Left, cx);
        w.change_modifiers(Modifiers::shift(), cx);
        w.pointer_move(to, Some(MouseButton::Left), cx);
        w.pointer_up(to, MouseButton::Left, cx);
        w.change_modifiers(Modifiers::default(), cx);
        let clip = view.read(cx).session.clip(id).unwrap();
        let start = clip.time_range().unwrap().start;
        assert!((start.seconds() - 3.).abs() < 0.01, "{start:?}");
    });
}

#[gpui_kit::test]
async fn viewport_cutoffs_are_move_surfaces_not_trim_handles(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let (id, track) = place(
        cx,
        h,
        &view,
        2.,
        vec![signal_wav(dir.path(), "Long.wav", 48_000, 960_000, None)],
    )
    .await[0];
    avoid_overlaps(cx, h).await;
    act(cx, h, |w, cx| {
        let b = clip_bounds(w, id);
        assert!((b.right() - w.find("timeline-ruler").bounds().right()).abs() < px(1.5));
        let from = point(b.right() - px(2.), b.center().y);
        w.drag(from, shift_x(w, view.read(cx), from, -1.), cx);
        assert_span(view.read(cx), id, track, 1.0..21., 0.0..20.);

        seek_ruler(w, cx, 0.25);
        w.press("pagedown", cx);
        let page = view.read(cx).time.viewport();
        let b = clip_bounds(w, id);
        assert!((b.left() - w.find("timeline-ruler").bounds().left()).abs() < px(1.5));
        let from = point(b.left() + px(2.), b.center().y);
        w.drag(from, shift_x(w, view.read(cx), from, 1.), cx);
        assert_span(view.read(cx), id, track, 2.0..22., 0.0..20.);
        let current = view.read(cx).time.viewport();
        assert_eq!((current.first, current.span), (page.first, page.span));
        assert!((clip_bounds(w, id).left() - b.left()).abs() < px(1.));

        // Set a range, zoom into its right portion, then move that visible portion.
        w.press("0", cx);
        seek_beat(w, cx, &view, 0.);
        while view.read(cx).time.viewport().span <= 28. {
            w.press("w", cx);
        }
        seek_beat(w, cx, &view, 24.);
        w.press("2", cx);
        let app = view.read(cx);
        w.drag(lane_at(w, app, track, 4.), lane_at(w, app, track, 14.), cx);
        w.pointer_move(ruler_at_beat(w, view.read(cx), 24.), None, cx);
        w.press("=", cx);
        let app = view.read(cx);
        let zoomed = app.time.viewport();
        assert!((8. ..20.).contains(&zoomed.first));
        let from = lane_at(w, app, track, 10.);
        let to = shift_x(w, app, from, 1.);
        press_and_move(w, cx, from, to);
        assert_preview(w, &["Move", "Replace 1"]);
        w.pointer_up(to, MouseButton::Left, cx);
        let app = view.read(cx);
        assert_eq!(
            app.clip_edit.as_ref().unwrap().selection,
            Some(Selection::Range {
                tracks: vec![track],
                time: times(5.0..15.),
            })
        );
        assert_eq!(app.time.viewport(), zoomed);
    });
}

#[gpui_kit::test]
async fn shift_toggle_keeps_the_current_page_when_the_primary_is_offscreen(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let clips = place(
        cx,
        h,
        &view,
        0.,
        vec![
            wav(dir.path(), "Short.wav", 48_000, 48_000),
            signal_wav(dir.path(), "Long.wav", 48_000, 864_000, None),
        ],
    )
    .await;
    let [(short, _), (long, _)] = clips.as_slice() else {
        unreachable!()
    };
    act(cx, h, |w, cx| {
        w.click(clip_key(*short), cx);
        w.click_with_modifiers(clip_key(*long), Modifiers::shift(), cx);
        seek_ruler(w, cx, 0.25);
        w.press("pagedown", cx);
        let page = view.read(cx).time.viewport();
        assert!(w.try_find(clip_key(*short)).is_none());

        w.click_with_modifiers(clip_key(*long), Modifiers::shift(), cx);
        assert_eq!(view.read(cx).clip_id(), Some(*short));
        assert_eq!(view.read(cx).time.viewport(), page);
        assert_ne!(w.find(clip_key(*long)).selected(), Some(true));

        w.click_with_modifiers(clip_key(*long), Modifiers::shift(), cx);
        assert_eq!(view.read(cx).clip_id(), Some(*long));
        assert_eq!(view.read(cx).time.viewport(), page);
        assert_eq!(w.find(clip_key(*long)).selected(), Some(true));
    });
}

#[gpui_kit::test]
async fn new_clip_has_keyboard_focus_on_the_first_draw(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let edge = act(cx, h, |w, cx| {
        // Zoom from the minimum around beat zero so the page ends on the snap grid.
        seek_beat(w, cx, &view, 0.);
        while view.read(cx).time.viewport().zoom_available(1) {
            w.press("e", cx);
        }
        while view.read(cx).time.viewport().span < 16. {
            w.press("w", cx);
        }
        let app = view.read(cx);
        let vp = app.time.viewport();
        app.session
            .tempo()
            .time_at(vp.first + vp.span)
            .unwrap()
            .seconds()
    });
    let (id, track) = place(
        cx,
        h,
        &view,
        edge - 2.,
        vec![wav(dir.path(), "Cut.wav", 48_000, 96_000)],
    )
    .await[0];
    act(cx, h, |w, cx| {
        seek_beat(w, cx, &view, (edge - 1.) * 2.);
        w.click(clip_key(id), cx);
        let edit = |w: &mut Window, cx: &mut App, key: &'static str, project| {
            // Unlike press(), raw keydown leaves the post-command draw to the test.
            w.dispatch_event(
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: Keystroke::parse(key).unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
            let result = view.read(cx).clip_id().unwrap();
            assert_span(view.read(cx), result, track, project, 1.0..2.);
            w.simulate_next_frame(cx);
            w.render_frame(cx);
            assert_eq!(w.find(clip_key(result)).focused(), Some(true));
            w.key_up(key, cx);
        };
        edit(w, cx, "alt-x", edge - 1. ..edge);
        // The duplicate touches the prior page's right edge but does not intersect it.
        let page = view.read(cx).time.viewport();
        assert_eq!((page.first + page.span) / 2., edge);
        edit(w, cx, "d", edge..edge + 1.);
        assert!(view.read(cx).time.viewport().first > page.first);
        w.press(COPY, cx);
        seek_ruler(w, cx, 0.75);
        let cursor = view.read(cx).transport.beat / 2.;
        edit(w, cx, PASTE, cursor..cursor + 1.);
    });
}

#[gpui_kit::test]
async fn invalid_destinations_cannot_move_or_seek_the_clip(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let (id, track) = place(
        cx,
        h,
        &view,
        0.,
        vec![wav(dir.path(), "Keep.wav", 48_000, 192_000)],
    )
    .await[0];
    act(cx, h, |w, cx| {
        seek_ruler(w, cx, 0.25);
        w.click(clip_key(id), cx);
        let revision = view.read(cx).session.revision();
        let cursor = view.read(cx).transport.beat;
        let from = clip_bounds(w, id).center();
        let negative_origin = shift_x(w, view.read(cx), from, -1.);
        press_and_move(w, cx, from, negative_origin);
        assert_preview(w, &["after project start"]);
        w.pointer_up(negative_origin, MouseButton::Left, cx);
        let add = point(from.x, w.find("add-lane").bounds().center().y);
        let header = w.find(format!("header-name-{track:?}")).bounds().center();
        for to in [add, header, point(px(-20.), from.y)] {
            press_and_move(w, cx, from, to);
            w.pointer_up(to, MouseButton::Left, cx);
            assert!(w.try_find("confirm-replace").is_none());
            assert!(w.try_find("clip-edit-preview").is_none());
            let app = view.read(cx);
            assert_eq!(app.session.revision(), revision);
            assert_eq!(app.transport.beat, cursor);
            assert_eq!(app.clip_id(), Some(id));
        }
        assert_span(view.read(cx), id, track, 0.0..4., 0.0..4.);
    });
}

#[gpui_kit::test]
async fn escape_resize_lost_button_and_panic_discard_late_drag_releases(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    let (id, track) = place(
        cx,
        h,
        &view,
        0.,
        vec![wav(dir.path(), "Cancel.wav", 48_000, 192_000)],
    )
    .await[0];
    let (revision, cursor) = act(cx, h, |w, cx| {
        seek_beat(w, cx, &view, 2.);
        w.click(clip_key(id), cx);
        let app = view.read(cx);
        (app.session.revision(), app.transport.beat)
    });
    let start = |w: &mut Window, cx: &mut App| {
        let from = clip_bounds(w, id).center();
        let to = shift_x(w, view.read(cx), from, 1.);
        press_and_move(w, cx, from, to);
        assert_preview(w, &["Move"]);
        to
    };
    let finish = |w: &mut Window, cx: &mut App, to, expected_cursor| {
        assert!(w.try_find("clip-edit-preview").is_none());
        w.pointer_up(to, MouseButton::Left, cx);
        let app = view.read(cx);
        assert_eq!(app.session.revision(), revision);
        assert_eq!(app.transport.beat, expected_cursor);
        assert_eq!(app.clip_id(), Some(id));
        assert_span(app, id, track, 0.0..4., 0.0..4.);
    };
    act(cx, h, |w, cx| {
        let to = start(w, cx);
        w.press("escape", cx);
        finish(w, cx, to, cursor);
        assert_eq!(w.find(clip_key(id)).focused(), Some(true));

        let to = start(w, cx);
        w.pointer_move(to, None, cx);
        finish(w, cx, to, cursor);
    });
    let to = act(cx, h, start);
    cx.simulate_window_resize(h, size(px(1320.), px(800.)));
    act(cx, h, |w, cx| finish(w, cx, to, cursor));

    act(cx, h, |w, cx| w.click("play", cx));
    assert!(render(&mut output, 1024) > 0.);
    awaiting_playback(cx, h, &view, cursor + 1024. / 24_000.).await;
    act(cx, h, |w, cx| {
        let cursor = view.read(cx).transport.beat;
        let to = start(w, cx);
        w.press("ctrl-shift-.", cx);
        finish(w, cx, to, cursor);
        assert!(view.read(cx).audio.as_ref().unwrap().status.panic_latched);
    });
    let mut samples = [f32::NAN; 512];
    output.render(&mut samples, 2);
    assert!(samples.into_iter().all(|sample| sample == 0.));
}
