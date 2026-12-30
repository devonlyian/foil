mod automation;
mod gestures;
mod peaks;
mod piano;
mod surface;
mod takes;

use std::ops::Range;

use foil_project::{
    history::Edit,
    session::{
        ClipId,
        editing::{ClipAction, ClipDelta},
        midi::{MidiClipInput, MidiEdit, MidiOp, NoteInput},
    },
};
use gpui_kit::Modifiers;

use super::*;

pub(super) async fn avoid_overlaps(cx: &mut TestAppContext, h: AnyWindowHandle) {
    act(cx, h, |w, cx| {
        w.click("clip-actions", cx);
        crate::tests::responsive::select_menu_item(w, cx, "No overlap when editing");
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
}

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

fn clip_target(id: ClipId) -> String {
    format!("timeline-clip-{id:?}")
}

fn media_target(id: ClipId) -> String {
    format!("media-clip-{id:?}")
}

fn header_target(id: ChannelId) -> String {
    format!("header-name-{id:?}")
}

fn assert_clip(app: &FoilApp, id: ClipId, track: ChannelId, time: Range<f64>, source: Range<f64>) {
    let clip = app
        .session
        .clip(id)
        .unwrap_or_else(|| panic!("missing {id:?}"));
    let bounds = clip.time_range().unwrap();
    let source_bounds = clip.source_time_range().unwrap();
    assert_eq!(clip.channel(), track);
    assert_eq!(bounds.start.seconds()..bounds.end.seconds(), time);
    assert_eq!(
        source_bounds.start.seconds()..source_bounds.end.seconds(),
        source
    );
}

fn latest_edit(app: &FoilApp, count: usize, action: ClipAction) -> &ClipDelta {
    let past = app.session.history().past();
    assert_eq!(past.len(), count);
    let Some(Edit::Clips(edit)) = past.last() else {
        panic!("expected {action:?} after {past:?}");
    };
    assert_eq!(edit.action(), action);
    edit
}

pub(super) fn next_frame(w: &mut Window, cx: &mut App) {
    w.simulate_next_frame(cx);
    w.render_frame(cx);
}

fn beat_fraction(app: &FoilApp, beat: f64) -> f32 {
    let vp = app.time.viewport();
    let fraction = (beat - vp.first) / vp.span;
    assert!(
        (0. ..=1.).contains(&fraction),
        "beat {beat} is outside the viewport {vp:?}"
    );
    fraction as f32
}

fn ruler_at_beat(w: &Window, app: &FoilApp, beat: f64) -> Point<Pixels> {
    ruler_at(w, beat_fraction(app, beat))
}

fn seek_beat(w: &mut Window, cx: &mut App, view: &Entity<FoilApp>, beat: f64) {
    seek_ruler(w, cx, beat_fraction(view.read(cx), beat));
}

#[gpui_kit::test]
async fn transport_tempo_commits_once_and_undo_redo_preserve_wav_time(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let track = import_at_start(
        cx,
        h,
        &view,
        wav(dir.path(), "Tempo bed.wav", 48_000, 96_000),
    )
    .await;
    let clip = cx.update(|cx| view.read(cx).session.clips()[0].id());

    act(cx, h, |w, cx| {
        w.click(clip_target(clip), cx);
        w.click("tempo", cx);
        assert!(w.find("tempo-input").visible());
        w.input("0", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(w.find("tempo-input").value(), Some("0"));
        assert_eq!(
            view.read(cx).session.tempo().initial_rate().bpm().round() as u16,
            120
        );
        w.press("escape", cx);
        assert!(w.try_find("tempo-input").is_none());
        assert_eq!(w.find("tempo").focused(), Some(true));

        w.press("enter", cx);
        let input = view.read(cx).adjustments.numeric_input();
        let bounds = w.find("tempo-input").bounds();
        let mut ime = TestInput::new(ElementInputHandler::new(bounds, input), w);
        ime.compose_text(None, "92", Some(2..2), cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(
            view.read(cx).session.tempo().initial_rate().bpm().round() as u16,
            120
        );
        assert!(w.find("tempo-input").visible());
        w.press("escape", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.find("tempo-input").visible());
        assert!(
            !view
                .read(cx)
                .adjustments
                .numeric_input()
                .read(cx)
                .is_composing()
        );
        w.press("escape", cx);
        assert!(w.try_find("tempo-input").is_none());

        w.press("enter", cx);
        w.input("92", cx);
        assert_eq!(
            view.read(cx).session.tempo().initial_rate().bpm().round() as u16,
            120
        );
        w.press("enter", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert_eq!(app.session.tempo().initial_rate().bpm().round() as u16, 92);
        assert_eq!(app.session.history().past().len(), 2);
        assert!(matches!(
            app.session.history().past().last(),
            Some(Edit::Tempo(_))
        ));
        assert_eq!(w.find("tempo").label(), Some("Edit tempo · 92 BPM"));
        assert_eq!(app.clip_id(), Some(clip));
        assert_clip(app, clip, track, 0. ..2., 0. ..2.);
        w.press(UNDO, cx);

        let app = view.read(cx);
        assert_eq!(app.session.tempo().initial_rate().bpm().round() as u16, 120);
        assert_eq!(w.find("tempo").label(), Some("Edit tempo · 120 BPM"));
        assert_clip(app, clip, track, 0. ..2., 0. ..2.);
        w.press(REDO, cx);

        let app = view.read(cx);
        assert_eq!(app.session.tempo().initial_rate().bpm().round() as u16, 92);
        assert_eq!(w.find("tempo").label(), Some("Edit tempo · 92 BPM"));
        assert_clip(app, clip, track, 0. ..2., 0. ..2.);
    });
}

#[gpui_kit::test]
async fn tempo_map_tapping_the_caption_drafts_a_tempo_that_applies_once(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    let bpm = |cx: &App| view.read(cx).session.tempo().initial_rate().bpm();
    let edits = |cx: &App| view.read(cx).session.history().past().len();
    let tap_after = |cx: &mut TestAppContext, millis| {
        cx.executor().advance_clock(Duration::from_millis(millis));
        act(cx, h, |w, cx| w.click("tap-tempo", cx));
        cx.run_until_parked();
        act(cx, h, |w, _| {
            w.find("tempo-input").value().unwrap().to_owned()
        })
    };

    // One tap measures nothing; the draft never reaches the song by itself.
    assert_eq!(tap_after(cx, 0), "120.00");
    assert_eq!(tap_after(cx, 600), "100.00");
    assert_eq!(tap_after(cx, 600), "100.00");
    assert_eq!(tap_after(cx, 900), "100.00");
    // A long pause restarts the measurement and keeps the last draft until the next pair.
    assert_eq!(tap_after(cx, 2_100), "100.00");
    assert_eq!(tap_after(cx, 750), "80.00");
    cx.update(|cx| assert_eq!((bpm(cx), edits(cx)), (120., 0)));

    act(cx, h, |w, cx| w.press("enter", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("tempo-input").is_none());
        assert_eq!((bpm(cx), edits(cx)), (80., 1));
    });

    // The apply button commits a new measurement; Escape drops one.
    tap_after(cx, 3_000);
    assert_eq!(tap_after(cx, 500), "120.00");
    act(cx, h, |w, cx| w.press("escape", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("tempo-input").is_none());
        assert_eq!((bpm(cx), edits(cx)), (80., 1));
    });
    tap_after(cx, 3_000);
    assert_eq!(tap_after(cx, 400), "150.00");
    act(cx, h, |w, cx| w.click("tempo-apply", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("tempo-input").is_none());
        assert_eq!((bpm(cx), edits(cx)), (150., 2));
    });
}

#[gpui_kit::test]
async fn adding_a_piano_and_undo_leave_the_playing_transport_running(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Guide.wav", 48_000, 144_000)).await;

    act(cx, h, |w, cx| w.click("play", cx));
    let guide = render(&mut output, 257);
    assert!(guide > 0.1);
    advance_meter(cx);
    act(cx, h, |window, cx| {
        view.update(cx, |app, cx| {
            let edit = MidiEdit::new(
                &app.session,
                vec![MidiOp::AddTrack {
                    name: "Foil Piano".into(),
                    clips: vec![MidiClipInput::new(
                        "Melody",
                        0,
                        5760,
                        vec![NoteInput::new(0, 69, 0, 4800, 100)],
                        vec![],
                    )],
                }],
            );
            app.execute(Command::Midi(edit), window, cx);
        });
    });

    let mut heard_piano = false;
    for _ in 0..5 {
        let sample = render(&mut output, 4097);
        assert!(
            sample > 0.08,
            "the guide lost output during the arrangement change"
        );
        heard_piano |= (sample - guide).abs() > 0.01;
    }
    assert!(heard_piano);
    advance_meter(cx);
    act(cx, h, |w, cx| {
        assert!(view.read(cx).transport.playing);
        w.press(UNDO, cx);
        assert_eq!(view.read(cx).session.clips().len(), 1);
    });
    for _ in 0..5 {
        assert!(render(&mut output, 4097) > 0.08);
    }
    assert_eq!(render(&mut output, 257), guide);
    advance_meter(cx);
    act(cx, h, |_, cx| assert!(view.read(cx).transport.playing));
}

#[gpui_kit::test]
async fn selection_split_duplicate_and_move_keep_arrange_inspector_browser_and_focus_in_sync(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let files = vec![
        wav(dir.path(), "Lead.wav", 44_100, 88_200),
        wav(dir.path(), "Double.wav", 48_000, 96_000),
    ];
    let (h, view) = open(cx).await;
    choose_view(cx, h, "Overview").await;
    act(cx, h, |w, cx| {
        w.press("f4", cx);
        drop_files(w, cx, ruler_at(w, 0.), files);
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| w.press("enter", cx));
    wait_for_clips(cx, h, &view, 2).await;
    let (lead, double, lead_track, double_track) = cx.update(|cx| {
        let clips = view.read(cx).session.clips();
        (
            clips[0].id(),
            clips[1].id(),
            clips[0].channel(),
            clips[1].channel(),
        )
    });

    act(cx, h, |w, cx| {
        w.click(clip_target(lead), cx);
        w.click_with_modifiers(clip_target(double), Modifiers::shift(), cx);
        assert_eq!(w.find(clip_target(lead)).selected(), Some(true));
        assert_eq!(w.find(clip_target(double)).selected(), Some(true));
        assert_eq!(view.read(cx).clip_id(), Some(double));
        assert_eq!(
            w.find("inspector-clip-selection").label(),
            Some("Primary clip · 2 selected")
        );
        w.press("shift-enter", cx);
        next_frame(w, cx);
        assert_eq!(view.read(cx).clip_id(), Some(lead));
        assert_ne!(w.find(clip_target(double)).selected(), Some(true));
        assert!(w.try_find("inspector-clip-selection").is_none());
        w.click_with_modifiers(clip_target(double), Modifiers::shift(), cx);
        seek_beat(w, cx, &view, 2.);
        assert_eq!(view.read(cx).session.history().past().len(), 1);
        assert_eq!(w.find(clip_target(lead)).selected(), Some(true));
        assert_eq!(w.find(clip_target(double)).selected(), Some(true));
        w.click("clip-actions", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| {
        let mut menu = w.within("popup-menu");
        let split = menu.find_by_label("Split at cursor");
        menu.click(split.path().last().unwrap().clone(), cx);
    });
    wait_for_clips(cx, h, &view, 4).await;
    let (right, other_right) = act(cx, h, |w, cx| {
        next_frame(w, cx);
        let app = view.read(cx);
        let edit = latest_edit(app, 2, ClipAction::Split);
        let [right, other_right] = edit.result_ids() else {
            panic!("expected two split results")
        };
        for (left, right, track) in [
            (lead, *right, lead_track),
            (double, *other_right, double_track),
        ] {
            assert_clip(app, left, track, 0. ..1., 0. ..1.);
            assert_clip(app, right, track, 1. ..2., 1. ..2.);
            assert_ne!(w.find(clip_target(left)).selected(), Some(true));
            assert_eq!(w.find(clip_target(right)).selected(), Some(true));
            let left_end = w.find(clip_target(left)).bounds().right();
            let right_start = w.find(clip_target(right)).bounds().left();
            assert!((left_end - right_start).abs() <= px(1.));
        }
        assert_eq!(w.find(clip_target(*right)).focused(), Some(true));
        assert_eq!(app.transport.beat, 2.);
        assert!(w.find("timeline-overview").visible());
        (*right, *other_right)
    });
    act(cx, h, |w, cx| {
        show_browser(w, cx);
        w.click("browser-tab-pool", cx);
        let original = w.find(media_target(lead));
        let piece = w.find(media_target(right));
        assert_eq!(original.checked(), Some(false));
        assert_eq!(piece.checked(), Some(true));
        assert_eq!(w.find(media_target(other_right)).checked(), Some(true));
        assert!(piece.label().unwrap().contains("Lead.wav"));
        assert!(
            piece
                .label()
                .unwrap()
                .contains(view.read(cx).session.clip(right).unwrap().name())
        );
        assert_ne!(piece.label(), original.label());
        w.click(media_target(right), cx);
        assert_eq!(view.read(cx).clip_id(), Some(right));
        assert_eq!(w.find(media_target(other_right)).checked(), Some(false));
        assert_eq!(view.read(cx).transport.beat, 2.);
        w.press("f5", cx);
        w.click(clip_target(right), cx);
        w.press("enter", cx);
        assert_eq!(view.read(cx).panels.dock, Some(crate::layout::Dock::Edit));
        assert!(w.find("edit-value").visible());
        assert_eq!(
            w.find("inspector-clip-source").label(),
            Some("Clip 00:01.000 · Source 00:01.000–00:02.000")
        );
        assert_eq!(
            w.find("inspector-clip-start").label(),
            Some("Start · 00001.03.01.00")
        );
        assert_eq!(
            w.find("inspector-clip-end").label(),
            Some("End · 00002.01.01.00")
        );
        w.press("f2", cx);
        w.click(clip_target(right), cx);
        w.press("d", cx);
    });
    let first_copy = act(cx, h, |w, cx| {
        next_frame(w, cx);
        let app = view.read(cx);
        let copy = latest_edit(app, 3, ClipAction::Duplicate).result_ids()[0];
        assert_clip(app, copy, lead_track, 2. ..3., 1. ..2.);
        assert_eq!(w.find(clip_target(copy)).focused(), Some(true));
        copy
    });
    let moved = act(cx, h, |w, cx| {
        w.press("d", cx);
        next_frame(w, cx);
        let app = view.read(cx);
        let next = latest_edit(app, 4, ClipAction::Duplicate).result_ids()[0];
        assert_ne!(next, first_copy);
        assert_clip(app, next, lead_track, 3. ..4., 1. ..2.);
        w.press("alt-down", cx);
        next_frame(w, cx);
        let app = view.read(cx);
        assert_eq!(latest_edit(app, 5, ClipAction::Move).result_ids(), &[next]);
        assert_clip(app, next, double_track, 3. ..4., 1. ..2.);
        let lane = w.find(format!("timeline-lane-{double_track:?}")).bounds();
        assert!(lane.contains(&w.find(clip_target(next)).bounds().center()));
        assert_eq!(w.find(clip_target(next)).focused(), Some(true));
        w.click(header_target(lead_track), cx);
        assert_eq!(view.read(cx).clip_id(), Some(lead));
        assert_ne!(w.find(clip_target(next)).selected(), Some(true));
        w.click(clip_target(next), cx);
        w.press("delete", cx);
        assert!(w.try_find(clip_target(next)).is_none());
        assert!(view.read(cx).clip_id().is_none());
        latest_edit(view.read(cx), 6, ClipAction::Delete);
        next
    });
    act(cx, h, |w, cx| {
        w.press(UNDO, cx);
        next_frame(w, cx);
        let app = view.read(cx);
        assert_clip(app, moved, double_track, 3. ..4., 1. ..2.);
        assert_eq!(app.clip_id(), Some(moved));
        w.click("redo", cx);
        let app = view.read(cx);
        latest_edit(app, 6, ClipAction::Delete);
        assert!(app.session.clip(moved).is_none());
        assert_eq!(app.selected, double_track);
        assert_eq!(
            app.session.channels().last().unwrap().id(),
            ChannelId::Master
        );
        assert!(!app.session.muted(ChannelId::Master));
        assert_eq!(app.transport.beat, 2.);
    });
}

#[gpui_kit::test]
async fn pool_selection_toggles_clips_and_survives_browser_filtering(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    choose_view(cx, h, "Overview").await;
    import_at_start(cx, h, &view, wav(dir.path(), "Loop.wav", 48_000, 96_000)).await;
    let first = cx.update(|cx| view.read(cx).session.clips()[0].id());
    let second = act(cx, h, |w, cx| {
        w.press("f4", cx);
        w.click(clip_target(first), cx);
        w.press("d", cx);
        next_frame(w, cx);
        latest_edit(view.read(cx), 2, ClipAction::Duplicate).result_ids()[0]
    });
    let both = |w: &Window, app: &FoilApp, primary: ClipId| {
        for id in [first, second] {
            assert_eq!(w.find(media_target(id)).checked(), Some(true));
            assert_eq!(w.find(clip_target(id)).selected(), Some(true));
        }
        assert_eq!(app.clip_id(), Some(primary));
        for label in ["inspector-clip-selection", "browser-pool-selection"] {
            assert_eq!(w.find(label).label(), Some("Primary clip · 2 selected"));
        }
        assert_eq!(app.session.history().past().len(), 2);
    };
    act(cx, h, |w, cx| {
        show_browser(w, cx);
        w.click("browser-tab-pool", cx);
        w.click(media_target(first), cx);
        assert_eq!(w.find(media_target(second)).checked(), Some(false));
        assert!(w.try_find("browser-pool-selection").is_none());
        w.click_with_modifiers(media_target(second), Modifiers::shift(), cx);
        next_frame(w, cx);
        both(w, view.read(cx), second);
        assert_ne!(w.find(clip_target(second)).focused(), Some(true));

        w.click_with_modifiers(media_target(second), Modifiers::secondary_key(cx), cx);
        next_frame(w, cx);
        assert_eq!(w.find(media_target(second)).checked(), Some(false));
        assert_eq!(view.read(cx).clip_id(), Some(first));

        tab_to(w, cx, &media_target(second));
        w.press("shift-enter", cx);
        next_frame(w, cx);
        both(w, view.read(cx), second);
        assert_eq!(w.find(media_target(second)).focused(), Some(true));
        w.press("shift-enter", cx);
        assert_eq!(w.find(media_target(second)).checked(), Some(false));
        assert_eq!(w.find(media_target(second)).focused(), Some(true));
        assert!(w.try_find("browser-pool-selection").is_none());
        w.press("shift-enter", cx);
        focus_browser_search(w, cx);
        w.input("00:02.000", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find(media_target(first)).is_none() && w.try_find(media_target(second)).is_some()
    })
    .await;
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).clip_id(), Some(second));
        assert_eq!(
            w.find("browser-pool-selection").label(),
            Some("Primary clip · 2 selected")
        );
        w.input("no such clip", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find(media_target(second)).is_none()
    })
    .await;
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).clip_id(), Some(second));
        assert_eq!(
            w.find("browser-pool-selection").label(),
            Some("Primary clip · 2 selected")
        );
        for id in [first, second] {
            assert_eq!(w.find(clip_target(id)).selected(), Some(true));
        }
        w.press("escape", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find(media_target(first)).is_some())
        .await;
    act(cx, h, |w, cx| {
        both(w, view.read(cx), second);
        w.click(media_target(first), cx);
        assert_eq!(w.find(media_target(first)).checked(), Some(true));
        assert_eq!(w.find(media_target(second)).checked(), Some(false));
        assert!(w.try_find("browser-pool-selection").is_none());
        assert_eq!(view.read(cx).session.history().past().len(), 2);
    });
}

#[gpui_kit::test]
async fn collapsed_range_restarts_at_the_new_ruler_position(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Range.wav", 48_000, 192_000)).await;
    act(cx, h, |w, cx| {
        let revision = view.read(cx).session.revision();
        w.press("f4", cx);
        seek_beat(w, cx, &view, 2.);
        w.press("shift-right", cx);
        w.press("shift-left", cx);
        assert!(w.try_find("inspector-time-range").is_none());
        for _ in 0..4 {
            w.press("right", cx);
        }
        w.press("shift-right", cx);
        assert_eq!(
            w.find("inspector-time-range").label(),
            Some("Time range · 1 track · 00:01.500–00:01.625")
        );
        // Seeking with a real selection keeps it. Reversing through zero
        // still uses its fixed edge, not the independently moved cursor.
        seek_beat(w, cx, &view, 6.);
        w.press("shift-left", cx);
        w.press("shift-left", cx);
        assert_eq!(
            w.find("inspector-time-range").label(),
            Some("Time range · 1 track · 00:01.375–00:01.500")
        );
        w.press("shift-right", cx);
        seek_beat(w, cx, &view, 4.);
        w.press("shift-left", cx);
        assert_eq!(
            w.find("inspector-time-range").label(),
            Some("Time range · 1 track · 00:01.875–00:02.000")
        );
        assert_eq!(view.read(cx).session.revision(), revision);
    });
}

#[gpui_kit::test]
async fn keyboard_range_copy_split_and_confirm_paste_preserve_gaps_and_undo_in_one_step(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    avoid_overlaps(cx, h).await;
    // A and C contain source audio; the copied region's middle row is empty.
    // At the destination only that empty row covers existing audio.
    for (ix, (name, hz, frames, beat)) in [
        ("A.wav", 44_100, 22_050, 1.),
        ("B.wav", 48_000, 96_000, 3.),
        ("C.wav", 48_000, 72_000, 0.),
    ]
    .into_iter()
    .enumerate()
    {
        let file = wav(dir.path(), name, hz, frames);
        act(cx, h, |w, cx| {
            drop_files(w, cx, ruler_at_beat(w, view.read(cx), beat), vec![file])
        });
        wait_for_clips(cx, h, &view, ix + 1).await;
    }
    let ([a, b, c], [top, middle, bottom], revision) = cx.update(|cx| {
        let app = view.read(cx);
        let [a, b, c] = app.session.clips() else {
            panic!("expected three imports")
        };
        (
            [a.id(), b.id(), c.id()],
            [a.channel(), b.channel(), c.channel()],
            app.session.revision(),
        )
    });
    act(cx, h, |w, cx| {
        w.press("f4", cx);
        w.click(header_target(top), cx);
        seek_beat(w, cx, &view, 0.5);
        w.press("2", cx);
        for _ in 0..8 {
            w.press("shift-right", cx);
        }
        w.press("shift-down", cx);
        w.press("shift-down", cx);
        assert_eq!(
            w.find("inspector-time-range").label(),
            Some("Time range · 3 tracks · 00:00.250–00:01.250")
        );
        assert!(w.try_find("inspector-clip-source").is_none());
        assert!(w.try_find("inspector-clip-start").is_none());
        assert!(w.try_find("inspector-clip-end").is_none());
        assert!(view.read(cx).clip_id().is_none());
        assert_eq!(view.read(cx).transport.beat, 0.5);
        w.press(COPY, cx);
        assert_eq!(view.read(cx).session.revision(), revision);
        w.press("alt-x", cx);
        next_frame(w, cx);
        let app = view.read(cx);
        let edit = latest_edit(app, 4, ClipAction::SplitRange);
        let [fully_contained, inside] = *edit.result_ids() else {
            panic!("expected both clips inside the range")
        };
        assert_eq!(fully_contained, a);
        assert_clip(app, a, top, 0.5..1., 0. ..0.5);
        assert_clip(app, c, bottom, 0. ..0.25, 0. ..0.25);
        assert_clip(app, inside, bottom, 0.25..1.25, 0.25..1.25);
        let tail = app.session.clips().last().unwrap().id();
        assert_clip(app, tail, bottom, 1.25..1.5, 1.25..1.5);
        assert_ne!(w.find(clip_target(c)).selected(), Some(true));
        assert_eq!(w.find(clip_target(inside)).selected(), Some(true));
        assert_ne!(w.find(clip_target(tail)).selected(), Some(true));
        assert_eq!(w.find(clip_target(a)).focused(), Some(true));
        w.press(UNDO, cx);
        assert!(view.read(cx).session.clip(inside).is_none());
        assert!(view.read(cx).session.clip(tail).is_none());
        assert_clip(view.read(cx), c, bottom, 0. ..1.5, 0. ..1.5);
        // Selecting a track and seeking does not retarget the copied rectangle.
        w.click(header_target(top), cx);
        seek_beat(w, cx, &view, 4.);
    });
    let revision = cx.update(|cx| view.read(cx).session.revision());
    act(cx, h, |w, cx| {
        w.press(PASTE, cx);
        next_frame(w, cx);
        assert!(w.find("confirm-replace").visible());
        assert_eq!(w.find("cancel-replace").focused(), Some(true));
        w.key_down(PASTE, true, cx);
        w.key_up(PASTE, cx);
        w.press(UNDO, cx);
        assert_eq!(view.read(cx).session.revision(), revision);
        assert_clip(view.read(cx), b, middle, 1.5..3.5, 0. ..2.);
        w.press("enter", cx);
        next_frame(w, cx);
        assert!(w.try_find("confirm-replace").is_none());
        assert_eq!(w.find("timeline-ruler").focused(), Some(true));
        assert_eq!(view.read(cx).session.revision(), revision);
        assert_eq!(view.read(cx).session.history().future().len(), 1);
        w.press(PASTE, cx);
        next_frame(w, cx);
        assert_eq!(w.find("cancel-replace").focused(), Some(true));
        w.press("tab", cx);
        assert_eq!(w.find("confirm-replace").focused(), Some(true));
        w.press("enter", cx);
    });
    let (copy_a, copy_c, tail) = act(cx, h, |w, cx| {
        next_frame(w, cx);
        let app = view.read(cx);
        let edit = latest_edit(app, 4, ClipAction::Paste);
        let [copy_a, copy_c] = edit.result_ids() else {
            panic!("expected two pasted clips")
        };
        assert_eq!(edit.replacement_count(), 1);
        assert!(app.session.history().future().is_empty());
        assert_eq!(app.session.revision(), revision + 1);
        assert_clip(app, *copy_a, top, 2.25..2.75, 0. ..0.5);
        assert_clip(app, *copy_c, bottom, 2. ..3., 0.25..1.25);
        assert_clip(app, b, middle, 1.5..2., 0. ..0.5);
        let tail = app
            .session
            .clips()
            .iter()
            .find(|clip| clip.channel() == middle && clip.id() != b)
            .unwrap()
            .id();
        assert_clip(app, tail, middle, 3. ..3.5, 1.5..2.);
        assert_eq!(w.find("timeline-ruler").focused(), Some(true));
        assert_eq!(
            w.find("inspector-time-range").label(),
            Some("Time range · 3 tracks · 00:02.000–00:03.000")
        );
        assert_eq!(app.transport.beat, 4.);
        (*copy_a, *copy_c, tail)
    });
    act(cx, h, |w, cx| {
        w.press(UNDO, cx);
        let app = view.read(cx);
        assert_eq!(app.session.history().past().len(), 3);
        assert_clip(app, b, middle, 1.5..3.5, 0. ..2.);
        assert!(
            app.session.clip(copy_a).is_none()
                && app.session.clip(copy_c).is_none()
                && app.session.clip(tail).is_none()
        );
        w.press(REDO, cx);
        next_frame(w, cx);
        let app = view.read(cx);
        assert_eq!(
            latest_edit(app, 4, ClipAction::Paste).result_ids(),
            &[copy_a, copy_c]
        );
        assert_clip(app, tail, middle, 3. ..3.5, 1.5..2.);
        assert_eq!(w.find("timeline-ruler").focused(), Some(true));
        assert_eq!(app.transport.beat, 4.);
    });
}

#[gpui_kit::test]
async fn confirming_paste_during_playback_uses_the_invocation_cursor_and_resumes_new_audio(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    let track = import_at_start(cx, h, &view, wav(dir.path(), "Copy.wav", 48_000, 24_000)).await;
    avoid_overlaps(cx, h).await;
    let destination = signal_wav(dir.path(), "Bed.wav", 48_000, 144_000, Some(-8192));
    act(cx, h, |w, cx| {
        let y = w
            .find(format!("timeline-lane-{track:?}"))
            .bounds()
            .center()
            .y;
        let x = ruler_at_beat(w, view.read(cx), 2.).x;
        drop_files(w, cx, point(x, y), vec![destination]);
    });
    wait_for_clips(cx, h, &view, 2).await;
    let copied = cx.update(|cx| view.read(cx).session.clips()[0].id());
    act(cx, h, |w, cx| {
        w.click(clip_target(copied), cx);
        w.press(COPY, cx);
        seek_beat(w, cx, &view, 2.5);
        w.press("space", cx);
    });
    assert!(render(&mut output, 6_000) < -0.1);
    awaiting_playback(cx, h, &view, 2.75).await;
    act(cx, h, |w, cx| {
        w.press(PASTE, cx);
        assert!(w.find("confirm-replace").visible());
    });
    assert!(render(&mut output, 6_000) < -0.1);
    awaiting_playback(cx, h, &view, 3.).await;
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).session.history().past().len(), 2);
        w.click("confirm-replace", cx);
        let app = view.read(cx);
        let pasted = latest_edit(app, 3, ClipAction::Paste).result_ids()[0];
        assert_clip(app, pasted, track, 1.375..1.875, 0. ..0.5);
        assert_eq!(app.transport.beat, 3.);
    });
    let mut stale = [1.; 256];
    output.render(&mut stale, 2);
    assert!(stale.iter().all(|&sample| sample == 0.));
    assert!(render(&mut output, 128) > 0.1);
    awaiting_playback(cx, h, &view, 3. + 128. / 24_000.).await;
    act(cx, h, |w, cx| w.press(UNDO, cx));
    output.render(&mut stale, 2);
    assert!(stale.iter().all(|&sample| sample == 0.));
    assert!(render(&mut output, 128) < -0.1);
    awaiting_playback(cx, h, &view, 3. + 256. / 24_000.).await;
    act(cx, h, |w, cx| w.press(REDO, cx));
    output.render(&mut stale, 2);
    assert!(stale.iter().all(|&sample| sample == 0.));
    assert!(render(&mut output, 128) > 0.1);
    awaiting_playback(cx, h, &view, 3. + 384. / 24_000.).await;
}
