use std::{fs, ops::Range};

use foil_audio::{ExportDepth, ExportJob, ExportRange, ExportSettings};
use foil_dsp::wav::{RecordingWriter, WavReader};
use foil_project::{
    session::{
        RecordedPass, RecordedTrack, Session, TakeId,
        editing::{ClipEdit, Operation, Selection},
        storage::{read_project, write_recovery},
    },
    time::{TICKS_PER_SECOND, Time},
};

use super::super::*;
use super::{Edit, beat_fraction, next_frame};
use crate::import::check_file;

const RATE: u32 = 48_000;

fn at(seconds: f64) -> Time {
    Time::from_ticks((seconds * TICKS_PER_SECOND as f64).round() as u64)
}

fn track(app: &mut FoilApp, w: &mut Window, cx: &mut gpui_kit::Context<FoilApp>) -> ChannelId {
    app.execute(Command::AddAudioTrack, w, cx);
    assert!(app.audio.as_ref().unwrap().project_ready);
    assert!(app.selected.is_source());
    app.selected
}

struct Tracks {
    a: ChannelId,
    b: ChannelId,
    a_takes: [TakeId; 3],
    b_takes: [TakeId; 2],
    b_second_file: PathBuf,
}

fn fixture(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    dir: &Path,
) -> Tracks {
    let sources: Vec<_> = [0.125, -0.25, 0.375, 0.0625, -0.125]
        .into_iter()
        .enumerate()
        .map(|(ix, level)| {
            let path = dir.join(format!("input-{ix}.wav"));
            let mut writer =
                RecordingWriter::new(fs::File::create(&path).unwrap(), RATE, 1).unwrap();
            let block = [level; RATE as usize / 8];
            for _ in 0..48 {
                writer.write_interleaved(&block).unwrap();
            }
            writer.finish().unwrap();
            (check_file(&path).unwrap(), path)
        })
        .collect();
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let a = track(app, w, cx);
            app.execute(Command::Undo, w, cx);
            assert!(app.audio.as_ref().unwrap().project_ready);
            assert!(app.session.channel(a).is_none());
            app.execute(Command::Redo, w, cx);
            assert!(app.audio.as_ref().unwrap().project_ready);
            assert_eq!(app.selected, a);
            let b = track(app, w, cx);
            for ((source, _), (track, start, end, offset, active)) in sources.iter().zip([
                (a, 0., 4., 0., true),
                (a, 0., 4., 0.5, true),
                (a, 0., 4., 1., true),
                (b, 0., 4., 0., true),
                (b, 1., 3., 2., false),
            ]) {
                let pass = RecordedPass::new(
                    app.session.origin(),
                    app.session.revision(),
                    at(start)..at(end),
                    vec![RecordedTrack::new(track, source.clone(), at(offset))],
                )
                .with_activation(active);
                app.execute(Command::RecordPass(pass), w, cx);
            }
            app.select_channel(a, w, cx);
            Tracks {
                a,
                b,
                a_takes: app
                    .session
                    .recorded_takes(a)
                    .map(|take| take.id())
                    .collect::<Vec<_>>()
                    .try_into()
                    .unwrap(),
                b_takes: app
                    .session
                    .recorded_takes(b)
                    .map(|take| take.id())
                    .collect::<Vec<_>>()
                    .try_into()
                    .unwrap(),
                b_second_file: sources[4].1.clone(),
            }
        })
    })
}

#[gpui_kit::test]
async fn takes_fade_controls_validate_cancel_drag_and_undo(cx: &mut TestAppContext) {
    use crate::editor::fades::FadeTarget;
    let dir = tempfile::tempdir().unwrap();
    let path = wav(dir.path(), "fade-preview.wav", RATE, 48_000);
    let (h, view) = open(cx).await;
    import_at_start(cx, h, &view, path).await;
    let clip = cx.update(|cx| view.read(cx).session.clips()[0].id());
    let revision = cx.update(|cx| view.read(cx).session.revision());
    let field: SharedString = format!("fade-value-{:?}", FadeTarget::In(clip)).into();
    act(cx, h, |w, _| w.activate_window());
    cx.run_until_parked();

    act(cx, h, |w, cx| {
        if w.try_find("inspector-heading").is_none() {
            w.click("inspector", cx);
        }
        let panel = w.find("inspector-panel").bounds();
        let bounds = w.find(field.clone()).bounds();
        if bounds.bottom() > panel.bottom() || bounds.top() < panel.top() {
            let delta = panel.center().y - bounds.center().y;
            w.scroll(
                "inspector-panel",
                ScrollDelta::Pixels(point(px(0.), delta)),
                cx,
            );
        }
        let bounds = w.find(field.clone()).bounds();
        assert!(
            panel.contains(&bounds.center()),
            "{bounds:?} outside {panel:?}"
        );
        w.click(field.clone(), cx);
        assert!(
            w.try_find("adjustment-input")
                .is_some_and(|input| input.visible()),
            "Couldn’t activate fade at {bounds:?} within {panel:?}"
        );
        w.input("1500", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.find("adjustment-input").visible());
        assert_eq!(view.read(cx).session.revision(), revision);
        w.press("escape", cx);
        assert!(w.try_find("adjustment-input").is_none());

        w.click(field.clone(), cx);
        w.input("10.5", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| view.read(cx).session.clip(clip).unwrap().fades()),
        Some((at(0.0105), Time::ZERO))
    );

    act(cx, h, |w, cx| {
        w.press("f2", cx);
        let handle: SharedString = format!("fade-handle-{:?}", FadeTarget::In(clip)).into();
        let start = w.within("edit-material").find(handle).bounds().center();
        w.pointer_down(start, MouseButton::Left, cx);
        assert!(view.read(cx).adjustments.fade_drag.is_some());
        w.pointer_move(start + point(px(40.), px(0.)), Some(MouseButton::Left), cx);
        assert_eq!(view.read(cx).session.revision(), revision + 1);
        assert!(view.read(cx).adjustments.fade_drag.is_some());
        w.press("escape", cx);
        w.pointer_up(start + point(px(40.), px(0.)), MouseButton::Left, cx);
        assert!(view.read(cx).adjustments.fade_drag.is_none());
        assert_eq!(
            view.read(cx).session.clip(clip).unwrap().fades(),
            Some((at(0.0105), Time::ZERO))
        );
        w.pointer_down(start, MouseButton::Left, cx);
        w.pointer_move(start + point(px(56.), px(0.)), Some(MouseButton::Left), cx);
        w.pointer_up(start + point(px(56.), px(0.)), MouseButton::Left, cx);
        let edited = view.read(cx).session.clip(clip).unwrap().fades().unwrap().0;
        assert!(edited > at(0.0105));
        w.press(UNDO, cx);
        assert_eq!(
            view.read(cx).session.clip(clip).unwrap().fades(),
            Some((at(0.0105), Time::ZERO))
        );
        w.press(UNDO, cx);
        assert_eq!(
            view.read(cx).session.clip(clip).unwrap().fades(),
            Some((Time::ZERO, Time::ZERO))
        );
    });
}

async fn show_from_menu(cx: &mut TestAppContext, h: AnyWindowHandle) {
    act(cx, h, |w, cx| w.click("view", cx));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| {
        crate::tests::responsive::select_menu_item(w, cx, "Show takes")
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("takes-editor").is_some_and(|e| e.visible())
    })
    .await;
}

fn link(w: &mut Window, cx: &mut App, other: ChannelId) {
    w.click("link-tracks", cx);
    assert!(w.find("link-tracks-dialog").visible());
    w.click(format!("link-track-{other:?}"), cx);
    w.click("link-tracks-apply", cx);
    assert!(w.try_find("link-tracks-dialog").is_none());
}

fn wave_at(w: &Window, app: &FoilApp, take: TakeId, seconds: f64) -> Point<Pixels> {
    let wave = w.find(format!("take-wave-{}", take.get()));
    let b = wave.bounds();
    assert!(wave.visible(), "wave {} is clipped: {b:?}", take.get());
    let fraction = beat_fraction(app, app.session.tempo().beat_at(at(seconds)));
    point(b.left() + b.size.width * fraction, b.center().y)
}

fn swipe(w: &mut Window, cx: &mut App, view: &Entity<FoilApp>, take: TakeId, start: f64, end: f64) {
    let app = view.read(cx);
    let from = wave_at(w, app, take, start);
    let to = wave_at(w, app, take, end);
    w.pointer_down(from, MouseButton::Left, cx);
    w.pointer_move(to, Some(MouseButton::Left), cx);
    w.pointer_up(to, MouseButton::Left, cx);
}

fn history(app: &FoilApp) -> usize {
    app.session.history().past().len()
}

fn source_at(app: &FoilApp, track: ChannelId, time: f64) -> (TakeId, Time) {
    let time = at(time);
    let clip = app
        .session
        .clips()
        .iter()
        .find(|clip| clip.channel() == track && clip.time_range().unwrap().contains(&time))
        .unwrap();
    let delta = time.ticks() - clip.time_range().unwrap().start.ticks();
    (
        clip.take_id().unwrap(),
        Time::from_ticks(clip.source_time_range().unwrap().start.ticks() + delta),
    )
}

fn reject(app: &FoilApp, count: usize, reason: &str) {
    assert_eq!(history(app), count);
    let error = app
        .error
        .as_ref()
        .unwrap()
        .in_locale(crate::messages::Locale::En);
    assert!(error.contains(reason), "{error}");
    assert!(
        error.contains("Shorten the range or unlink the tracks."),
        "{error}"
    );
}

#[gpui_kit::test]
async fn linked_swipes_use_lane_position_and_change_both_tracks_in_one_undo(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let Tracks {
        a,
        b,
        a_takes: [_, a2, _],
        b_takes: [b1, b2],
        b_second_file,
    } = fixture(cx, h, &view, dir.path());
    let original = fs::read(&b_second_file).unwrap();
    show_from_menu(cx, h).await;
    act(cx, h, |w, cx| {
        assert!(w.find("active-comp").visible());
        let count = history(view.read(cx));
        let beat = view.read(cx).transport.beat;
        swipe(w, cx, &view, a2, 1.75, 1.25);
        let app = view.read(cx);
        assert_eq!(history(app), count + 1);
        assert_eq!(source_at(app, a, 1.5), (a2, at(2.)));
        assert_eq!(source_at(app, b, 1.5), (b1, at(1.5)));
        assert_eq!(app.transport.beat, beat);
        link(w, cx, b);
        assert_eq!(history(view.read(cx)), count + 1);
        let from = wave_at(w, view.read(cx), a2, 2.);
        let to = wave_at(w, view.read(cx), a2, 2.5);
        w.pointer_down(from, MouseButton::Left, cx);
        w.pointer_move(to, Some(MouseButton::Left), cx);
        w.render_frame(cx);
        let target = w.find(format!("take-target-{}", b2.get()));
        assert!(
            target
                .label()
                .unwrap()
                .contains("Audio 2 · Take 2 · 00:02.000 – 00:02.500")
        );
        assert_eq!(source_at(view.read(cx), b, 2.25), (b1, at(2.25)));
        w.pointer_up(to, MouseButton::Left, cx);
        let app = view.read(cx);
        assert_eq!(history(app), count + 2);
        assert!(matches!(
            app.session.history().past().last(),
            Some(Edit::Comp(_))
        ));
        assert_eq!(source_at(app, a, 2.25), (a2, at(2.75)));
        assert_eq!(source_at(app, b, 2.25), (b2, at(3.25)));
        assert_eq!(source_at(app, b, 2.5), (b1, at(2.5)));
        w.press(UNDO, cx);
        assert_eq!(source_at(view.read(cx), b, 2.25), (b1, at(2.25)));
        assert_eq!(source_at(view.read(cx), a, 1.5), (a2, at(2.)));
        w.press(REDO, cx);
        assert_eq!(source_at(view.read(cx), b, 2.25), (b2, at(3.25)));
        assert_eq!(view.read(cx).transport.beat, beat);
        let mut tabs = w.within("editor-tabs");
        let clip = tabs.find_by_label("Clip").path().last().unwrap().clone();
        tabs.click(clip, cx);
        assert!(w.try_find("takes-editor").is_none());
        crate::theme::change(false, None, cx);
        w.render_frame(cx);
        let mut tabs = w.within("editor-tabs");
        let takes = tabs.find_by_label("Takes").path().last().unwrap().clone();
        tabs.click(takes, cx);
        assert_eq!(
            w.find("linked-takes-status").label(),
            Some("2 linked tracks: Audio 1, Audio 2")
        );
        assert_eq!(history(view.read(cx)), count + 2);
    });
    assert_eq!(fs::read(b_second_file).unwrap(), original);
}

#[gpui_kit::test]
async fn missing_uncovered_and_offline_linked_lanes_never_partially_replace_the_comp(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let Tracks {
        a,
        b,
        a_takes: [_, a2, a3],
        b_takes: [b1, _],
        b_second_file,
    } = fixture(cx, h, &view, dir.path());
    show_from_menu(cx, h).await;
    act(cx, h, |w, cx| {
        link(w, cx, b);
        let count = history(view.read(cx));
        swipe(w, cx, &view, a2, 0.25, 0.75);
        reject(view.read(cx), count, "does not cover the selection");
        // Navigate down to the virtual lane even when not all rows fit the dock.
        w.press("down", cx);
        next_frame(w, cx);
        assert_eq!(
            w.find(format!("take-lane-{}", a3.get())).selected(),
            Some(true)
        );
        w.click("use-whole-take", cx);
        reject(view.read(cx), count, "is missing");
        assert_eq!(source_at(view.read(cx), a, 0.5), (a3, at(1.5)));
        assert_eq!(source_at(view.read(cx), b, 0.5), (b1, at(0.5)));
    });
    fs::remove_file(b_second_file).unwrap();
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let file = app.session.to_project_file().unwrap();
            let sources = file.resolve_media(None, |path| check_file(path).ok());
            let session = Session::from_project_file(file, None, sources).unwrap();
            app.replace_session(session, None, w, cx);
        })
    });
    show_from_menu(cx, h).await;
    act(cx, h, |w, cx| {
        // The group is window-local and does not survive a document replacement.
        assert!(w.try_find("unlink-tracks").is_none());
        link(w, cx, b);
        let count = history(view.read(cx));
        swipe(w, cx, &view, a2, 1.5, 2.);
        reject(view.read(cx), count, "is offline");
        assert_eq!(source_at(view.read(cx), a, 1.75), (a3, at(2.75)));
        assert_eq!(source_at(view.read(cx), b, 1.75), (b1, at(1.75)));
        view.update(cx, |app, cx| {
            app.select_channel(b, w, cx);
            cx.notify();
        });
        next_frame(w, cx);
        let offline = view.read(cx).session.recorded_takes(b).nth(1).unwrap().id();
        assert!(
            w.find(format!("take-lane-{}", offline.get()))
                .label()
                .unwrap()
                .contains("Missing")
        );
        assert!(w.find(format!("locate-take-{}", offline.get())).visible());
    });
}

#[gpui_kit::test]
async fn take_gestures_cancel_on_escape_focus_and_stale_revision_and_survive_clip_deletion(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let Tracks {
        a,
        a_takes: [a1, a2, _],
        ..
    } = fixture(cx, h, &view, dir.path());
    show_from_menu(cx, h).await;
    act(cx, h, |w, cx| {
        let count = history(view.read(cx));
        let from = wave_at(w, view.read(cx), a2, 1.);
        let to = wave_at(w, view.read(cx), a2, 2.);
        w.pointer_down(from, MouseButton::Left, cx);
        w.pointer_move(to, Some(MouseButton::Left), cx);
        w.press("escape", cx);
        w.pointer_up(to, MouseButton::Left, cx);
        assert_eq!(history(view.read(cx)), count);
        w.pointer_down(from, MouseButton::Left, cx);
        w.pointer_move(to, Some(MouseButton::Left), cx);
        view.read(cx).focus.clone().focus(w, cx);
        w.pointer_up(to, MouseButton::Left, cx);
        assert_eq!(history(view.read(cx)), count);
        w.pointer_down(from, MouseButton::Left, cx);
        w.pointer_move(to, Some(MouseButton::Left), cx);
        view.update(cx, |app, cx| {
            app.execute(Command::Set(Param::Gain(a), -1.), w, cx)
        });
        w.pointer_up(to, MouseButton::Left, cx);
        assert_eq!(history(view.read(cx)), count + 1);
        let other = view.update(cx, |app, cx| {
            let other = track(app, w, cx);
            app.select_channel(a, w, cx);
            app.show_takes(w, cx);
            other
        });
        next_frame(w, cx);
        link(w, cx, other);
        w.press(UNDO, cx);
        assert!(view.read(cx).session.channel(other).is_none());
        assert!(w.try_find("unlink-tracks").is_none());
        assert_eq!(
            w.find("linked-takes-status").label(),
            Some("Tracks unlinked because a member was removed.")
        );
        view.update(cx, |app, cx| {
            let ids = app
                .session
                .clips()
                .iter()
                .filter(|clip| clip.channel() == a)
                .map(|clip| clip.id())
                .collect();
            let edit = ClipEdit::new(&app.session, Operation::Delete(Selection::Clips(ids)));
            app.execute(Command::EditClips(edit), w, cx);
            assert!(app.session.clips().iter().all(|clip| clip.channel() != a));
        });
    });
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    show_from_menu(cx, h).await;
    act(cx, h, |w, cx| {
        assert!(!view.read(cx).layout(w).show_arrange);
        assert!(w.find("active-comp").visible());
        assert!(w.find(format!("take-lane-{}", a1.get())).visible());
        assert!(w.try_find("edit-split").is_none());
        assert!(w.try_find("edit-actions").is_none());
        assert!(w.find("use-whole-take").visible());
        w.press("up", cx);
        w.press("shift-right", cx);
        w.press("enter", cx);
        assert_eq!(source_at(view.read(cx), a, 0.), (a1, Time::ZERO));
        let clip = view
            .read(cx)
            .session
            .clips()
            .iter()
            .find(|clip| clip.channel() == a)
            .unwrap();
        assert_eq!(clip.time_range().unwrap(), Time::ZERO..at(0.125));

        w.click("takes-snap", cx);
        w.press("down", cx);
        w.press("right", cx);
        w.press("shift-right", cx);
        w.press("enter", cx);
        let app = view.read(cx);
        let one_frame = Time::from_frames(1, RATE).unwrap();
        let two_frames = Time::from_frames(2, RATE).unwrap();
        let single_frame = app
            .session
            .clips()
            .iter()
            .find(|clip| clip.take_id() == Some(a2))
            .unwrap();
        assert_eq!(single_frame.time_range().unwrap(), one_frame..two_frames);
        let view_before = app.time.viewport();
        let beat = app.transport.beat;
        w.click("takes-zoom-in", cx);
        assert_eq!(view.read(cx).time.viewport().span, view_before.span / 2.);
        w.scroll(
            "take-list",
            ScrollDelta::Pixels(point(px(-90.), px(0.))),
            cx,
        );
        assert!(view.read(cx).time.viewport().first > view_before.first);
        assert_eq!(view.read(cx).transport.beat, beat);
    });
}

#[gpui_kit::test]
async fn inactive_waveforms_and_preserved_originals_remain_available(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let Tracks {
        a,
        b,
        a_takes: [_, a2, _],
        b_takes: [_, b2],
        ..
    } = fixture(cx, h, &view, dir.path());
    show_from_menu(cx, h).await;
    act(cx, h, next_frame);
    cx.wait_for(h, TIMEOUT, |w, cx| {
        let app = view.read(cx);
        let take = app.session.take(a2).unwrap();
        let wave = w.find(format!("take-wave-{}", a2.get())).bounds();
        let start = RATE as u64 / 2;
        let end = start + 4 * RATE as u64;
        let tempo = app.session.tempo();
        let range = take.time_range();
        let beats = tempo.beat_at(range.start)..tempo.beat_at(range.end);
        let vp = app.time.viewport();
        let visible = beats.start.max(vp.first)..beats.end.min(vp.first + vp.span);
        let axis = vp.axis(wave.size.width.into(), tempo);
        let pixels = f64::from((axis.x(visible.end) - axis.x(visible.start)) * w.scale_factor());
        let level = crate::waveforms::WaveSpan::from_frames(
            take.media(),
            start as f64..end as f64,
            start..end,
            range,
            &axis,
            visible,
            pixels,
        )
        .unwrap();
        level
            .peak(0, 8, app.waveforms.as_ref().unwrap())
            .is_some_and(|peak| peak.min == -0.25 && peak.max == -0.25)
    })
    .await;
    cx.run_until_parked();
    cx.update(|cx| {
        let app = view.read(cx);
        let unseen = app.session.take(b2).unwrap().media();
        assert_eq!(app.waveforms.as_ref().unwrap().source_steps(unseen), 0);
    });
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let active = app
                .session
                .clips()
                .iter()
                .find(|clip| clip.channel() == a)
                .unwrap();
            app.execute(Command::Set(active.param(), -4.), w, cx);
        });
        swipe(w, cx, &view, a2, 1.5, 2.);
        let original = view
            .read(cx)
            .session
            .takes()
            .iter()
            .find(|take| {
                take.track() == a && take.kind() == foil_project::session::TakeKind::Original
            })
            .unwrap()
            .id();
        link(w, cx, b);
        w.click(format!("take-wave-{}", a2.get()), cx);
        w.press("down", cx);
        w.press("down", cx);
        next_frame(w, cx);
        let lane = w.find(format!("take-lane-{}", original.get()));
        assert!(lane.visible());
        assert!(lane.label().unwrap().starts_with("Original ·"));
        assert_eq!(
            w.find("take-preview-error").label(),
            Some("Unlink the tracks before selecting an Original lane.")
        );
        let count = history(view.read(cx));
        w.click("use-whole-take", cx);
        assert_eq!(history(view.read(cx)), count);
        w.click("unlink-tracks", cx);
        w.click("use-whole-take", cx);
        let app = view.read(cx);
        assert_eq!(history(app), count + 1);
        let restored = app
            .session
            .clips()
            .iter()
            .find(|clip| clip.take_id() == Some(original))
            .unwrap();
        assert_eq!(restored.time_range().unwrap(), at(1.5)..at(2.));
        assert_eq!(app.session.value(restored.param()), Some(-4.));
    });
}

#[gpui_kit::test]
async fn a_reopened_comp_renders_and_exports_the_same_take_boundary(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let Tracks {
        a,
        b,
        a_takes: [a1, _, a3],
        ..
    } = fixture(cx, h, &view, dir.path());
    show_from_menu(cx, h).await;
    act(cx, h, |w, cx| {
        w.click("use-whole-take", cx);
        w.press("down", cx);
        w.press("down", cx);
        next_frame(w, cx);
        swipe(w, cx, &view, a3, 2., 4.);
        let app = view.read(cx);
        assert_eq!(source_at(app, a, 1.999), (a1, at(1.999)));
        assert_eq!(source_at(app, a, 2.), (a3, at(3.)));
        view.update(cx, |app, cx| app.execute(Command::Mute(b), w, cx));
        let fade = view.read(cx).session.crossfades()[0];
        let revision = view.read(cx).session.revision();
        w.press("f2", cx);
        next_frame(w, cx);
        let target = format!("timeline-clip-{:?}", fade.right);
        w.click(target.clone(), cx);
        assert_eq!(view.read(cx).clip_id(), Some(fade.right));
        assert!(view.read(cx).clip_input_allowed(w, cx));
        assert_eq!(w.find(target).focused(), Some(true));
        w.press("alt-right", cx);
        assert!(view.read(cx).replacing());
        next_frame(w, cx);
        assert!(w.find("cancel-replace").visible());
        assert_eq!(view.read(cx).session.revision(), revision);
        w.press("escape", cx);
        assert_eq!(view.read(cx).session.crossfades(), &[fade]);
    });
    let path = dir.path().join("comp.foil-recovery");
    let snapshot = cx.update(|cx| view.read(cx).session.to_project_file().unwrap());
    write_recovery(snapshot, &path, Some(dir.path())).unwrap();
    let file = read_project(&path).unwrap();
    let media = file.resolve_media(Some(dir.path()), |path| check_file(path).ok());
    let session = Session::from_project_file(file, Some(dir.path()), media).unwrap();
    let boundary = 2 * u64::from(RATE);
    let fade = session
        .crossfades()
        .iter()
        .find(|fade| {
            session.clip(fade.left).unwrap().channel() == a
                && session.clip(fade.left).unwrap().time_range().unwrap().end == at(2.)
        })
        .expect("the comp kept its crossfade after reopening");
    assert_eq!(fade.duration().frame_at(RATE).unwrap(), 240);
    let start = Time::from_frames(boundary - 2, RATE).unwrap();
    let end = Time::from_frames(boundary + 2, RATE).unwrap();
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(&session).unwrap();
    engine.seek(start);
    engine.play().unwrap();
    pump(&mut output);
    let mut rendered = [0.; 8];
    output.render(&mut rendered, 2);
    for (frame, &[left, right]) in rendered.as_chunks::<2>().0.iter().enumerate() {
        let angle = std::f64::consts::FRAC_PI_2 * (118 + frame) as f64 / 239.;
        let expected =
            (0.125 * angle.cos() + 0.375 * angle.sin()) * std::f64::consts::FRAC_1_SQRT_2;
        assert!((f64::from(left) - expected).abs() < 1e-6);
        assert_eq!(left, right);
    }
    let settings = ExportSettings {
        mastering: true,
        range: ExportRange::Span(Range { start, end }),
        rate_hz: RATE,
        depth: ExportDepth::Float32,
    };
    let wav = dir.path().join("comp-boundary.wav");
    let mut export = ExportJob::prepare(&session, &settings)
        .unwrap()
        .start(&wav, None)
        .unwrap();
    while !export.is_complete() {
        export = export.advance(4).unwrap();
    }
    export.finish().unwrap();
    let mut exported = [0.; 8];
    assert_eq!(
        WavReader::open(&wav)
            .unwrap()
            .read_at(0, &mut exported)
            .unwrap(),
        4
    );
    assert_eq!(exported, rendered);
}
