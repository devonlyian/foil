//! Fitting the song to a performance and a performance to the song.

use foil_project::session::timing::{AudioTempo, FileTiming, TimingAction};
use gpui_kit::{Modifiers, test::ClickOptions};

use super::*;

const RATE: u32 = 48_000;

/// Clicks from 2 s: sixteen beats at 120 BPM, then 100 BPM until 19.6 s.
/// Accented guides mark every fourth beat louder and with a low thump, so the
/// first downbeat is unambiguous; plain guides leave it to the user.
fn guide(dir: &Path, name: &str, accented: bool) -> PathBuf {
    guide_from(dir, name, 2., accented)
}

/// [`guide`] with its first click at `start` seconds.
fn guide_from(dir: &Path, name: &str, start: f64, accented: bool) -> PathBuf {
    let mut samples = vec![0_f32; (RATE * 20) as usize];
    let beats = (0..16)
        .map(|k| start + 0.5 * f64::from(k))
        .chain((0..17).map(|k| start + 8. + 0.6 * f64::from(k)));
    for (index, at) in beats.enumerate() {
        let start = (at * f64::from(RATE)).round() as usize;
        let downbeat = accented && index % 4 == 0;
        let level = if downbeat { 0.6 } else { 0.35 };
        let tone =
            |frame: usize, hz: f32| (frame as f32 * hz * std::f32::consts::TAU / RATE as f32).sin();
        for frame in 0..(RATE as usize * 12 / 1000) {
            samples[start + frame] += level * tone(frame, 1_000.);
        }
        if downbeat {
            let length = RATE as usize * 40 / 1000;
            for frame in 0..length {
                let fade = 1. - frame as f32 / length as f32;
                samples[start + frame] += 0.35 * fade * tone(frame, 60.);
            }
        }
    }
    let path = signal_wav(dir, name, RATE, samples.len() as u32, None);
    let data: Vec<u8> = samples
        .iter()
        .flat_map(|s| ((s * f32::from(i16::MAX)) as i16).to_le_bytes())
        .collect();
    let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(44)).unwrap();
    file.write_all(&data).unwrap();
    path
}

async fn open_with(
    cx: &mut TestAppContext,
    file: PathBuf,
) -> (AnyWindowHandle, Entity<FoilApp>, ChannelId) {
    let (h, view) = open(cx).await;
    let track = import_at_start(cx, h, &view, file).await;
    (h, view, track)
}

fn clip_element(cx: &mut TestAppContext, view: &Entity<FoilApp>) -> String {
    let id = cx.update(|cx| view.read(cx).session.clips()[0].id());
    format!("timeline-clip-{id:?}")
}

/// Picks `item` from the toolbar clip menu without letting background work run.
fn open_command(cx: &mut TestAppContext, h: AnyWindowHandle, item: &str) {
    act(cx, h, |w, cx| w.click("clip-actions", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| select_menu_item(w, cx, item));
}

fn enabled(w: &Window, id: &'static str) -> bool {
    w.try_find(id)
        .is_some_and(|button| button.disabled() != Some(true))
}

async fn wait_for_review(cx: &mut TestAppContext, h: AnyWindowHandle) {
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("tempo-apply").is_some())
        .await;
    cx.run_until_parked();
}

async fn analyze(cx: &mut TestAppContext, h: AnyWindowHandle, item: &str) {
    open_command(cx, h, item);
    wait_for_review(cx, h).await;
    act(cx, h, |w, _| {
        assert!(w.find("tempo-analysis").visible());
        assert!(w.try_find("tempo-first-confirm").is_none());
        assert!(enabled(w, "tempo-apply"));
    });
}

fn last_action(view: &Entity<FoilApp>, cx: &App) -> Option<TimingAction> {
    match view.read(cx).session.history().past().last()? {
        Edit::Tempo(delta) | Edit::Markers(delta) | Edit::AudioTiming(delta) => {
            Some(delta.action())
        }
        _ => None,
    }
}

/// Seconds between two quarters counted from the second bar.
fn seconds_between(view: &Entity<FoilApp>, cx: &App, from: u64, to: u64) -> f64 {
    let map = view.read(cx).session.tempo();
    let at = |quarter: u64| {
        map.time_at_pulse(BAR + quarter * MIDI_PPQ)
            .unwrap()
            .seconds()
    };
    at(to) - at(from)
}

fn file_timing(view: &Entity<FoilApp>, cx: &App) -> Option<FileTiming> {
    view.read(cx).session.media_sources()[0]
        .file_timing()
        .cloned()
}

#[gpui_kit::test]
async fn tempo_map_detect_review_cancels_and_applies_only_file_timing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_with(cx, guide(dir.path(), "Guide.wav", true)).await;
    let clip = clip_element(cx, &view);
    let before = cx.update(|cx| history(&view, cx));
    let spans = cx.update(|cx| clip_spans(&view, cx));
    let song = cx.update(|cx| points(&view, cx));
    let untouched = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            assert!(!view.read(cx).document.tempo.modal());
            assert_eq!(history(&view, cx), before);
            assert!(file_timing(&view, cx).is_none());
        });
    };

    // Cancel while the job is still queued.
    open_command(cx, h, "Detect tempo…");
    act(cx, h, |w, cx| {
        assert!(w.find("tempo-progress").visible());
        assert!(!enabled(w, "tempo-apply"));
        w.click("tempo-cancel", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, _| {
        assert!(w.try_find("tempo-analysis").is_none())
    });
    untouched(cx);

    // Escape discards a finished review and returns focus to the invoker.
    act(cx, h, |w, cx| {
        w.click(SharedString::from(clip.clone()), cx);
        w.press("alt-shift-d", cx);
    });
    wait_for_review(cx, h).await;
    act(cx, h, |w, cx| w.press("escape", cx));
    cx.run_until_parked();
    act(cx, h, |w, _| {
        assert!(w.try_find("tempo-analysis").is_none());
        assert_eq!(
            w.find(SharedString::from(clip.clone())).focused(),
            Some(true)
        );
    });
    untouched(cx);

    analyze(cx, h, "Detect tempo…").await;
    act(cx, h, |w, cx| w.click("tempo-apply", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("tempo-analysis").is_none());
        assert_eq!(history(&view, cx), before + 1);
        assert_eq!(last_action(&view, cx), Some(TimingAction::Detect));
        assert!(matches!(file_timing(&view, cx), Some(FileTiming::Grid(_))));
        // Detection fits the file to the song, never the song to the file.
        assert_eq!(points(&view, cx), song);
        assert_eq!(clip_spans(&view, cx), spans);
        view.update(cx, |app, cx| app.time.focus_ruler(w, cx));
        w.press(UNDO, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(file_timing(&view, cx).is_none());
        assert_eq!(history(&view, cx), before);
    });
}

#[gpui_kit::test]
async fn tempo_map_extract_replaces_tempo_around_the_pinned_clip_once(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_with(cx, guide(dir.path(), "Guide.wav", true)).await;
    let before = cx.update(|cx| history(&view, cx));
    let spans = cx.update(|cx| clip_spans(&view, cx));
    let song = cx.update(|cx| points(&view, cx));

    analyze(cx, h, "Extract to tempo track…").await;
    act(cx, h, |w, cx| {
        assert!(w.find("tempo-impact").visible());
        assert!(w.find("tempo-bar").visible());
        w.click("tempo-cancel", cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(history(&view, cx), before);
        assert_eq!(points(&view, cx), song);
    });

    analyze(cx, h, "Extract to tempo track…").await;
    // Doubling and halving the candidates returns to the detected beats.
    act(cx, h, |w, cx| w.click("tempo-double", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| w.click("tempo-half", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| w.click("tempo-apply", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("tempo-analysis").is_none());
        assert_eq!(history(&view, cx), before + 1);
        assert_eq!(last_action(&view, cx), Some(TimingAction::Extract));
        // The reference clip is pinned where it was heard.
        assert_eq!(clip_spans(&view, cx), spans);
        assert!(file_timing(&view, cx).is_none());
        let fast = seconds_between(&view, cx, 2, 14);
        let slow = seconds_between(&view, cx, 18, 28);
        assert!((fast - 6.).abs() < 0.05, "{fast} s at 120 BPM");
        assert!((slow - 6.).abs() < 0.05, "{slow} s at 100 BPM");
        view.update(cx, |app, cx| app.time.focus_ruler(w, cx));
        w.press(UNDO, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(points(&view, cx), song);
        assert_eq!(clip_spans(&view, cx), spans);
    });
}

#[gpui_kit::test]
async fn tempo_map_uncertain_downbeat_must_be_confirmed_before_apply(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_with(cx, guide(dir.path(), "Plain.wav", false)).await;
    let before = cx.update(|cx| history(&view, cx));

    open_command(cx, h, "Detect tempo…");
    wait_for_review(cx, h).await;
    act(cx, h, |w, cx| {
        assert!(!enabled(w, "tempo-apply"));
        w.press("enter", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(history(&view, cx), before);
        w.click("tempo-first-confirm", cx);
        assert!(enabled(w, "tempo-apply"));
        let first = label(w, "tempo-first");
        w.click("tempo-first-next", cx);
        assert_ne!(label(w, "tempo-first"), first);
        w.click("tempo-first-previous", cx);
        assert_eq!(label(w, "tempo-first"), first);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(enabled(w, "tempo-apply"));
        w.click("tempo-apply", cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(history(&view, cx), before + 1);
        assert_eq!(last_action(&view, cx), Some(TimingAction::Detect));
    });
}

#[gpui_kit::test]
async fn tempo_map_unmeasurable_audio_offers_retry_and_manual_entry(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let silent = signal_wav(dir.path(), "Silent.wav", RATE, RATE * 4, None);
    let (h, view, _) = open_with(cx, silent).await;
    let before = cx.update(|cx| history(&view, cx));

    open_command(cx, h, "Detect tempo…");
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("tempo-error").is_some())
        .await;
    act(cx, h, |w, cx| {
        assert!(!enabled(w, "tempo-apply"));
        w.click("tempo-retry", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("tempo-error").is_some())
        .await;
    act(cx, h, |w, cx| w.click("tempo-manual", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("tempo-analysis").is_none());
        assert!(w.find("timing-form").visible());
        w.press("escape", cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(history(&view, cx), before));
}

#[gpui_kit::test]
async fn tempo_map_panic_and_song_changes_discard_analysis(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, track) = open_with(cx, guide(dir.path(), "Guide.wav", true)).await;
    let before = cx.update(|cx| history(&view, cx));
    let song = cx.update(|cx| points(&view, cx));

    for park in [false, true] {
        open_command(cx, h, "Extract to tempo track…");
        if park {
            wait_for_review(cx, h).await;
        }
        act(cx, h, |w, cx| {
            w.press("ctrl-shift-.", cx);
            assert!(view.read(cx).audio.as_ref().unwrap().status.panic_latched);
        });
        cx.run_until_parked();
        act(cx, h, |w, cx| {
            assert!(w.try_find("tempo-analysis").is_none(), "parked: {park}");
            assert_eq!(history(&view, cx), before);
            w.click("resume-output", cx);
        });
        cx.run_until_parked();
    }

    // A review of an older revision can never reach the newer song.
    analyze(cx, h, "Extract to tempo track…").await;
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.execute(Command::Mute(track), w, cx));
    });
    cx.run_until_parked();
    let muted = cx.update(|cx| history(&view, cx));
    act(cx, h, |w, cx| {
        if enabled(w, "tempo-apply") {
            w.click("tempo-apply", cx);
        }
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(history(&view, cx), muted);
        assert_eq!(points(&view, cx), song);
    });
}

#[gpui_kit::test]
async fn tempo_map_revoked_approval_fails_the_reviewed_apply(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_with(cx, guide(dir.path(), "Guide.wav", true)).await;
    let before = cx.update(|cx| history(&view, cx));
    let song = cx.update(|cx| points(&view, cx));

    analyze(cx, h, "Extract to tempo track…").await;
    // Revoking approvals leaves the song revision untouched.
    act(cx, h, |w, cx| {
        view.update(cx, |app, _| app.session.revoke_approvals().unwrap());
        w.click("tempo-apply", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(history(&view, cx), before);
        assert_eq!(points(&view, cx), song);
        assert!(w.find("tempo-error").visible());
        assert!(w.find("tempo-retry").visible());
    });
}

#[gpui_kit::test]
async fn tempo_map_context_and_keyboard_entries_open_the_same_commands(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_with(cx, wav(dir.path(), "Bed.wav", RATE, 96_000)).await;
    let clip = clip_element(cx, &view);
    let before = cx.update(|cx| history(&view, cx));

    for (keys, opened) in [
        ("alt-shift-b", "global-form"),
        ("alt-shift-f", "timing-form"),
        ("alt-shift-x", "tempo-analysis"),
    ] {
        act(cx, h, |w, cx| {
            w.click(SharedString::from(clip.clone()), cx);
            w.press(keys, cx);
        });
        cx.run_until_parked();
        act(cx, h, |w, cx| {
            assert!(w.find(opened).visible(), "{keys}");
            w.press("escape", cx);
        });
        cx.run_until_parked();
        act(cx, h, |w, _| {
            assert!(w.try_find(opened).is_none(), "{keys}")
        });
    }

    act(cx, h, |w, cx| {
        w.click_with_options(
            SharedString::from(clip.clone()),
            ClickOptions::new().with_button(MouseButton::Right),
            cx,
        );
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| select_menu_item(w, cx, "Fit clip to time…"));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.find("timing-form").visible());
        w.press("escape", cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(history(&view, cx), before));
}

#[gpui_kit::test]
async fn tempo_map_review_apply_rechecks_the_file_before_committing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let file = guide(dir.path(), "Guide.wav", true);
    let (h, view, _) = open_with(cx, file.clone()).await;
    let before = cx.update(|cx| history(&view, cx));

    analyze(cx, h, "Detect tempo…").await;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(&[0; 4])
        .unwrap();
    act(cx, h, |w, cx| w.click("tempo-apply", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(history(&view, cx), before);
        assert!(file_timing(&view, cx).is_none());
        assert!(w.find("tempo-error").visible());
        assert!(w.find("tempo-retry").visible());
        assert!(!enabled(w, "tempo-apply"));
    });
}

#[gpui_kit::test]
async fn tempo_map_review_closing_while_verifying_applies_nothing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_with(cx, guide(dir.path(), "Guide.wav", true)).await;
    let before = cx.update(|cx| history(&view, cx));

    analyze(cx, h, "Detect tempo…").await;
    act(cx, h, |w, cx| {
        w.click("tempo-apply", cx);
        w.render_frame(cx);
        // The file is still being checked.
        assert!(!enabled(w, "tempo-apply"));
        w.click("tempo-cancel", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("tempo-analysis").is_none());
        assert_eq!(history(&view, cx), before);
        assert!(file_timing(&view, cx).is_none());
    });
}

#[gpui_kit::test]
async fn tempo_map_review_refused_extract_bar_can_be_changed(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    // The nearest bar to a downbeat at 0.5 s is bar 1, which cannot leave 0 s.
    let file = guide_from(dir.path(), "Early.wav", 0.5, true);
    let (h, view, _) = open_with(cx, file).await;
    let before = cx.update(|cx| history(&view, cx));
    let spans = cx.update(|cx| clip_spans(&view, cx));

    open_command(cx, h, "Extract to tempo track…");
    wait_for_review(cx, h).await;
    let refused = act(cx, h, |w, cx| {
        assert!(!enabled(w, "tempo-apply"));
        assert!(w.find("tempo-error").visible());
        let refused = label(w, "tempo-bar");
        w.click("tempo-bar-next", cx);
        refused
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_ne!(label(w, "tempo-bar"), refused);
        assert!(w.try_find("tempo-error").is_none());
        assert!(enabled(w, "tempo-apply"));
        w.click("tempo-apply", cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(history(&view, cx), before + 1);
        assert_eq!(last_action(&view, cx), Some(TimingAction::Extract));
        assert_eq!(clip_spans(&view, cx), spans);
    });
}

#[gpui_kit::test]
async fn tempo_map_review_extract_previews_the_songs_time_signature(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, _, _) = open_with(cx, guide(dir.path(), "Guide.wav", true)).await;
    let tempo_of = |summary: String| summary.split(" BPM").next().unwrap().to_owned();

    analyze(cx, h, "Extract to tempo track…").await;
    let song_tempo = act(cx, h, |w, _| {
        assert!(w.try_find("tempo-meter-note").is_none());
        tempo_of(label(w, "tempo-summary"))
    });

    // Counted in eighths the file is half as fast, but each beat still becomes a quarter.
    choose(cx, h, "tempo-denominator", "8");
    cx.run_until_parked();
    wait_for_review(cx, h).await;
    act(cx, h, |w, _| {
        assert!(w.find("tempo-meter-note").visible());
        assert_eq!(tempo_of(label(w, "tempo-summary")), song_tempo);
    });
}

/// Holds `modifiers` while dragging from `from` towards `to`, without release.
fn drag_with(
    w: &mut Window,
    cx: &mut App,
    modifiers: Modifiers,
    from: Point<Pixels>,
    to: Point<Pixels>,
) {
    w.change_modifiers(modifiers, cx);
    w.pointer_down(from, MouseButton::Left, cx);
    w.pointer_move(to, Some(MouseButton::Left), cx);
}

fn release(w: &mut Window, cx: &mut App, at: Point<Pixels>) {
    w.pointer_up(at, MouseButton::Left, cx);
    w.change_modifiers(Modifiers::default(), cx);
}

#[gpui_kit::test]
async fn tempo_map_bar_line_drag_fits_the_bar_with_and_without_an_anchor(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_with(cx, wav(dir.path(), "Bed.wav", RATE, 96_000)).await;
    show_tempo(cx, h);
    act(cx, h, |w, cx| zoom_out_from_start(w, cx, &view, 24.));
    let before = cx.update(|cx| history(&view, cx));
    let song = cx.update(|cx| points(&view, cx));

    // Bar 5 starts at 8 s; dragging it to beat 20 asks for 10 s.
    for (alternate, expected) in [
        (false, vec![(0, 96.), (4 * BAR, 120.)]),
        (true, vec![(0, 96.)]),
    ] {
        let start = |w: &mut Window, cx: &mut App| {
            let from = lane_at(w, &view, cx, "tempo-lane", 16., 0.5);
            let to = lane_at(w, &view, cx, "tempo-lane", 20., 0.5);
            let mut modifiers = Modifiers::secondary_key(cx);
            modifiers.alt = alternate;
            drag_with(w, cx, modifiers, from, to);
            to
        };
        act(cx, h, |w, cx| {
            let to = start(w, cx);
            assert!(w.find("global-bar-fit").visible());
            assert_eq!(history(&view, cx), before);
            w.press("escape", cx);
            release(w, cx, to);
        });
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(points(&view, cx), song));

        act(cx, h, |w, cx| {
            let to = start(w, cx);
            release(w, cx, to);
        });
        cx.run_until_parked();
        act(cx, h, |w, cx| {
            let fitted = points(&view, cx);
            assert_eq!(fitted.len(), expected.len(), "{fitted:?}");
            for (point, wanted) in fitted.iter().zip(&expected) {
                assert_eq!(point.0, wanted.0);
                // One pixel of drag is a small fraction of a BPM.
                assert!((point.1 - wanted.1).abs() < 1., "{fitted:?}");
            }
            assert_eq!(history(&view, cx), before + 1);
            view.update(cx, |app, cx| app.time.focus_ruler(w, cx));
            w.press(UNDO, cx);
        });
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(points(&view, cx), song));
    }
}

#[gpui_kit::test]
async fn tempo_map_bar_fit_form_rejects_bad_targets_and_applies_once(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_with(cx, wav(dir.path(), "Bed.wav", RATE, 96_000)).await;
    let before = cx.update(|cx| history(&view, cx));
    let song = cx.update(|cx| points(&view, cx));

    open_command(cx, h, "Fit bar to time…");
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        // A following reference would move along with the new tempo.
        assert!(w.find("global-form-reference").visible());
        replace_field(w, cx, "global-form-bar", "5");
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        replace_field(w, cx, "global-form-time", "0");
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("global-form-time").value() == Some("0")
    })
    .await;
    act(cx, h, |w, cx| {
        w.click("global-form-apply", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.find("global-form-error").visible());
        assert_eq!(history(&view, cx), before);
        replace_field(w, cx, "global-form-time", "10");
        w.press("enter", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("global-form").is_none());
        assert_eq!(history(&view, cx), before + 1);
        let fitted = points(&view, cx);
        assert_eq!(fitted.len(), 2);
        assert!((fitted[0].1 - 96.).abs() < 1e-6, "{fitted:?}");
        assert_eq!(fitted[1], (4 * BAR, 120.));
        view.update(cx, |app, cx| app.time.focus_ruler(w, cx));
        w.press(UNDO, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(points(&view, cx), song));

    open_command(cx, h, "Fit bar to time…");
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        replace_field(w, cx, "global-form-time", "3");
        w.click("global-form-cancel", cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(points(&view, cx), song));
}

#[gpui_kit::test]
async fn tempo_map_clip_fit_form_changes_only_the_clip_speed(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_with(cx, wav(dir.path(), "Bed.wav", RATE, 96_000)).await;
    let before = cx.update(|cx| history(&view, cx));
    let song = cx.update(|cx| points(&view, cx));

    open_command(cx, h, "Fit clip to time…");
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        replace_field(w, cx, "timing-form-end", "1.1.1.0");
        w.press("enter", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.find("timing-form-error").visible());
        assert_eq!(history(&view, cx), before);
        replace_field(w, cx, "timing-form-end", "1.3.1.0");
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(w.find("timing-form-end").value(), Some("1.3.1.0"));
        assert!(w.find("timing-form-result").visible());
        w.click("timing-form-apply", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("timing-form").is_none());
        assert_eq!(history(&view, cx), before + 1);
        assert_eq!(last_action(&view, cx), Some(TimingAction::FitClip));
        assert_span(clip_spans(&view, cx)[0], (0., 1.));
        assert_eq!(points(&view, cx), song);
        assert!(file_timing(&view, cx).is_none());
        view.update(cx, |app, cx| app.time.focus_ruler(w, cx));
        w.press(UNDO, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_span(clip_spans(&view, cx)[0], (0., 2.)));
}

#[gpui_kit::test]
async fn tempo_map_clip_edge_drags_fit_speed_or_define_file_tempo(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, track) = open_with(cx, wav(dir.path(), "Bed.wav", RATE, 96_000)).await;
    let clip = clip_element(cx, &view);
    let before = cx.update(|cx| history(&view, cx));
    let edge_to = |w: &mut Window, cx: &mut App, modifiers: Modifiers, beat: f64| {
        let bounds = w.find(SharedString::from(clip.clone())).bounds();
        let from = point(bounds.right() - px(2.), bounds.center().y);
        let to = point(ruler_at(w, beat_fraction(&view, cx, beat)).x, from.y);
        drag_with(w, cx, modifiers, from, to);
        to
    };

    act(cx, h, |w, cx| {
        let to = edge_to(w, cx, Modifiers::alt(), 2.);
        assert!(w.find("clip-edit-preview").visible());
        assert_eq!(history(&view, cx), before);
        w.press("escape", cx);
        release(w, cx, to);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(history(&view, cx), before);
        assert_span(clip_spans(&view, cx)[0], (0., 2.));
    });

    act(cx, h, |w, cx| {
        let to = edge_to(w, cx, Modifiers::alt(), 2.);
        release(w, cx, to);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(history(&view, cx), before + 1);
        assert_eq!(last_action(&view, cx), Some(TimingAction::FitClip));
        assert_span(clip_spans(&view, cx)[0], (0., 1.));
        view.update(cx, |app, cx| app.time.focus_ruler(w, cx));
        w.press(UNDO, cx);
    });
    cx.run_until_parked();

    act(cx, h, |w, cx| w.press("f4", cx));
    choose(cx, h, "track-tempo", "Timestretch");
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(tempo_mode(&view, cx, track), AudioTempo::Stretch));
    let stretched = cx.update(|cx| history(&view, cx));

    act(cx, h, |w, cx| {
        let mut modifiers = Modifiers::secondary_key(cx);
        modifiers.alt = true;
        let to = edge_to(w, cx, modifiers, 3.);
        release(w, cx, to);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        // Defining the file tempo changes every event, so it asks first.
        assert!(w.find("timing-form-impact").visible());
        assert_eq!(history(&view, cx), stretched);
        w.click("timing-form-apply", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("timing-form").is_none());
        assert_eq!(history(&view, cx), stretched + 1);
        assert!(matches!(
            file_timing(&view, cx),
            Some(FileTiming::Constant(rate)) if (rate.bpm() - 90.).abs() < 0.01
        ));
        assert_span(clip_spans(&view, cx)[0], (0., 1.5));
    });
}

#[gpui_kit::test]
async fn tempo_map_tap_tempo_drafts_the_median_and_commits_once(cx: &mut TestAppContext) {
    let (h, view) = open(cx).await;
    let before = cx.update(|cx| history(&view, cx));
    let song = cx.update(|cx| points(&view, cx));
    let tap = |cx: &mut TestAppContext, after_ms: u64| {
        cx.executor().advance_clock(Duration::from_millis(after_ms));
        act(cx, h, |w, cx| w.click("tap-tempo", cx));
        act(cx, h, |w, _| {
            w.find("tempo-input").value().unwrap().to_owned()
        })
    };

    tap(cx, 0);
    assert_eq!(tap(cx, 500), "120.00");
    assert_eq!(tap(cx, 600), "109.091");
    assert_eq!(tap(cx, 600), "100.00");
    act(cx, h, |w, cx| {
        assert_eq!(history(&view, cx), before);
        w.press("escape", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("tempo-input").is_none());
        assert_eq!(points(&view, cx), song);
    });

    // A pause longer than two seconds restarts the series.
    tap(cx, 3_000);
    tap(cx, 900);
    tap(cx, 3_000);
    assert_eq!(tap(cx, 400), "150.00");
    act(cx, h, |w, cx| w.press("enter", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("tempo-input").is_none());
        assert_eq!(history(&view, cx), before + 1);
        assert_eq!(points(&view, cx), vec![(0, 150.)]);
    });
}
