use std::fs;

use foil_project::{
    session::versions::{VersionFrom, VersionOp},
    time::Time,
};

use super::{
    analysis::{analyze, import_tracks, sine, steady, tone, write_frames},
    document::{NEW, OPEN, SAVE, choose_open_path, choose_save_path, save_untitled},
    *,
};
use crate::messages::{Locale, reference as m};

/// Eight seconds of 1 kHz at −23 dBFS, the same on both sides.
fn loud(dir: &Path, name: &str) -> PathBuf {
    write_frames(dir, name, &sine(-23.))
}

fn add_reference(cx: &mut TestAppContext, h: AnyWindowHandle, path: &Path) {
    act(cx, h, |w, cx| w.click("reference-add", cx));
    choose_open_path(cx, path);
    cx.run_until_parked();
}

/// Opens the panel of a song at −43 dBFS.
async fn open_song(
    cx: &mut TestAppContext,
    dir: &Path,
) -> (AnyWindowHandle, Entity<FoilApp>, ManualOutput) {
    let (h, view, output) = open_manual(cx).await;
    import_tracks(cx, h, &view, &[steady(dir, "Song.wav")]);
    act(cx, h, |w, cx| w.click("analysis", cx));
    (h, view, output)
}

fn paths(cx: &mut TestAppContext, view: &Entity<FoilApp>) -> Vec<PathBuf> {
    cx.update(|cx| {
        let references = view.read(cx).session.references();
        references
            .iter()
            .map(|known| known.path().to_owned())
            .collect()
    })
}

fn octave(w: &Window, ix: usize) -> String {
    let octave = w.find(("reference-octave", ix));
    octave.value().unwrap().to_owned()
}

#[gpui_kit::test]
async fn a_reference_is_compared_by_loudness_and_apart_from_it_by_balance(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_song(cx, dir.path()).await;
    act(cx, h, |w, _| {
        assert_eq!(label(w, "reference-choice"), "Reference: No reference");
        assert!(w.try_find("reference-remove").is_none());
    });
    let file = save_untitled(cx, h, dir.path()).await;
    let before = cx.update(|cx| {
        let app = view.read(cx);
        assert!(!app.session.dirty());
        (app.session.history().past().len(), app.session.revision())
    });

    add_reference(cx, h, &loud(dir.path(), "Loud.wav"));
    act(cx, h, |w, _| {
        assert_eq!(label(w, "reference-choice"), "Reference: Loud.wav");
        assert_eq!(label(w, "reference-title"), "Loud.wav");
        let scope = m::NEEDS_ANALYSIS.in_locale(Locale::En);
        assert_eq!(label(w, "reference-scope"), scope);
        assert!(w.try_find("reference-integrated").is_none());
    });
    analyze(cx, h).await;
    act(cx, h, |w, _| {
        for (id, expected) in [
            ("reference-scope", "Whole song and whole reference"),
            (
                "reference-integrated",
                "Integrated: mix −43.0 LUFS, reference −23.0 LUFS",
            ),
            (
                "reference-true-peak",
                "True peak: mix −43.0 dBTP, reference −23.0 dBTP",
            ),
            ("reference-width", "Width: mix 0 %, reference 0 %"),
        ] {
            assert_eq!(label(w, id), expected);
        }
        assert_eq!(octave(w, 5), "+0.0 dB · mix 0.0 dB, reference 0.0 dB");
    });
    cx.update(|cx| {
        let app = view.read(cx);
        assert!(app.session.dirty());
        let after = (app.session.history().past().len(), app.session.revision());
        assert_eq!(after, before);
    });
    assert!(file.is_file());

    // Half of this one is at 125 Hz.
    let mut frames = sine(-23.);
    for (frame, sample) in frames.iter_mut().enumerate() {
        let low = (std::f32::consts::TAU * (frame % 384) as f32 / 384.).sin();
        let low = low * 10_f32.powf(-23. / 20.);
        *sample = sample.map(|value| value + low);
    }
    add_reference(cx, h, &write_frames(dir.path(), "Warm.wav", &frames));
    act(cx, h, |w, _| {
        assert_eq!(label(w, "reference-title"), "Warm.wav");
        assert!(octave(w, 5).starts_with("+3.0 dB"), "{}", octave(w, 5));
        assert!(octave(w, 2).starts_with('−'), "{}", octave(w, 2));
    });
    choose(cx, h, "reference-choice", "Loud.wav");
    cx.run_until_parked();
    act(cx, h, |w, _| {
        assert_eq!(octave(w, 5), "+0.0 dB · mix 0.0 dB, reference 0.0 dB");
    });
}

#[gpui_kit::test]
async fn a_loop_is_compared_with_the_same_length_of_the_reference(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_song(cx, dir.path()).await;
    add_reference(cx, h, &tone(dir.path(), "Steps.wav"));
    act(cx, h, |_, cx| {
        view.update(cx, |app, cx| {
            app.set_audio_loop_beats(0., 8., cx);
        });
    });
    let bounds = cx.update(|cx| {
        let tempo = *view.read(cx).session.tempo();
        crate::messages::transport::loop_bounds(Locale::En, tempo, 0., 8.)
    });
    choose(cx, h, "analysis-range", &bounds);
    analyze(cx, h).await;
    let compared = |cx: &mut TestAppContext| {
        cx.run_until_parked();
        act(cx, h, |w, _| {
            (
                label(w, "reference-scope"),
                label(w, "reference-integrated"),
            )
        })
    };
    let (scope, integrated) = compared(cx);
    assert_eq!(scope, "Loop and 00:04.000 of the reference from 00:00.000");
    assert_eq!(
        integrated,
        "Integrated: mix −43.0 LUFS, reference −43.0 LUFS"
    );
    act(cx, h, |w, cx| {
        tab_to(w, cx, "reference-start");
        for _ in 0..4 {
            w.press("right", cx);
        }
        assert_eq!(w.find("reference-start").value(), Some("00:04.000"));
    });
    let (scope, integrated) = compared(cx);
    assert_eq!(scope, "Loop and 00:04.000 of the reference from 00:04.000");
    assert_eq!(
        integrated,
        "Integrated: mix −43.0 LUFS, reference −23.0 LUFS"
    );
    // Three seconds are left at the latest start, which can still be measured.
    act(cx, h, |w, cx| {
        for (key, expected) in [
            ("end", "00:05.000"),
            ("right", "00:05.000"),
            ("shift-left", "00:00.000"),
            ("shift-right", "00:05.000"),
            ("left", "00:04.000"),
            ("home", "00:00.000"),
        ] {
            w.press(key, cx);
            assert_eq!(w.find("reference-start").value(), Some(expected), "{key}");
        }
        w.press("end", cx);
        assert_eq!(view.read(cx).transport.beat, 0.);
    });
    assert_eq!(
        compared(cx).0,
        "Loop and 00:03.000 of the reference from 00:05.000"
    );
    act(cx, h, |w, cx| w.click("reference-start", cx));
    act(cx, h, |w, _| {
        assert_eq!(w.find("reference-start").value(), Some("00:04.000"));
    });
}

#[gpui_kit::test]
async fn a_file_that_cannot_be_read_leaves_the_comparison_and_the_list(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_song(cx, dir.path()).await;
    let good = loud(dir.path(), "Good.wav").canonicalize().unwrap();
    add_reference(cx, h, &good);
    let text = dir.path().join("Notes.txt");
    fs::write(&text, "not audio").unwrap();
    add_reference(cx, h, &text);
    act(cx, h, |w, _| {
        let error = label(w, "reference-error");
        let expected = m::OPEN_FAILED.in_locale(Locale::En);
        assert!(error.starts_with(expected), "{error}");
        assert_eq!(label(w, "reference-title"), "Good.wav");
        assert!(w.try_find("reference-locate").is_none());
    });
    assert_eq!(paths(cx, &view), std::slice::from_ref(&good));

    choose(cx, h, "reference-choice", "No reference");
    act(cx, h, |w, _| {
        assert!(w.try_find("reference-error").is_none());
        assert!(w.try_find("reference-title").is_none());
    });
    let moved = dir.path().canonicalize().unwrap().join("Moved.wav");
    fs::rename(&good, &moved).unwrap();
    choose(cx, h, "reference-choice", "Good.wav");
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(label(w, "reference-choice"), "Reference: Good.wav");
        assert!(w.find("reference-error").visible());
        assert!(w.try_find("reference-title").is_none());
        w.click("reference-locate", cx);
        assert_eq!(w.find("reference-choice").focused(), Some(true));
    });
    choose_open_path(cx, &moved);
    cx.run_until_parked();
    act(cx, h, |w, _| {
        assert_eq!(label(w, "reference-title"), "Moved.wav");
        assert!(w.try_find("reference-error").is_none());
        assert!(w.try_find("reference-locate").is_none());
    });
    assert_eq!(paths(cx, &view), [moved]);
}

#[gpui_kit::test]
async fn references_are_saved_with_the_project_until_they_are_removed(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_song(cx, dir.path()).await;
    let reference = loud(dir.path(), "Loud.wav");
    add_reference(cx, h, &reference);
    act(cx, h, |w, cx| {
        tab_to(w, cx, "reference-start");
        w.press("right", cx);
    });
    let file = save_untitled(cx, h, dir.path()).await;
    act(cx, h, |w, cx| w.press(NEW, cx));
    assert!(paths(cx, &view).is_empty());
    act(cx, h, |w, cx| {
        assert!(w.try_find("reference-title").is_none());
        w.press(OPEN, cx);
    });
    choose_open_path(cx, &file);
    wait_for_clips(cx, h, &view, 1).await;
    act(cx, h, |w, _| {
        assert_eq!(label(w, "reference-choice"), "Reference: No reference");
    });
    let start = cx.update(|cx| view.read(cx).session.references()[0].start());
    assert_eq!(
        start,
        Time::from_ticks(foil_project::time::TICKS_PER_SECOND)
    );

    // Another project opens before the file does.
    choose(cx, h, "reference-choice", "Loud.wav");
    act(cx, h, |w, cx| {
        assert!(w.find("reference-opening").visible());
        w.press(NEW, cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(label(w, "reference-choice"), "Reference: No reference");
        assert!(w.try_find("reference-title").is_none());
        w.press(OPEN, cx);
    });
    choose_open_path(cx, &file);
    wait_for_clips(cx, h, &view, 1).await;

    choose(cx, h, "reference-choice", "Loud.wav");
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(w.find("reference-start").value(), Some("00:01.000"));
        assert!(!view.read(cx).session.dirty());
        w.click("reference-remove", cx);
        assert_eq!(w.find("reference-choice").focused(), Some(true));
        assert!(w.try_find("reference-title").is_none());
        assert!(view.read(cx).session.dirty());
    });
    assert!(paths(cx, &view).is_empty());
    assert!(reference.is_file());
}

#[gpui_kit::test]
async fn a_file_that_opens_during_a_save_is_listed_after_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_song(cx, dir.path()).await;
    let file = loud(dir.path(), "Loud.wav");
    act(cx, h, |w, cx| {
        w.click("reference-add", cx);
        w.press(SAVE, cx);
    });
    choose_open_path(cx, &file);
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(200));
    cx.run_until_parked();
    act(cx, h, |w, _| {
        assert!(w.find("reference-opening").visible());
        assert_eq!(w.find("reference-add").disabled(), Some(true));
    });
    assert!(paths(cx, &view).is_empty());

    choose_save_path(cx, &dir.path().join("My Song"));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("reference-title").is_some())
        .await;
    assert_eq!(paths(cx, &view), [file.canonicalize().unwrap()]);
    cx.update(|cx| assert!(view.read(cx).session.dirty()));
    let saved = fs::read_to_string(dir.path().join("My Song/My Song.foil")).unwrap();
    assert!(!saved.contains("Loud.wav"));
}

#[gpui_kit::test]
async fn the_last_choice_wins_and_another_branch_keeps_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_song(cx, dir.path()).await;
    cx.update(|cx| {
        cx.set_global(crate::document::RecoveryDir(Some(dir.path().into())));
    });
    let first = loud(dir.path(), "First.wav");
    add_reference(cx, h, &first);
    add_reference(cx, h, &tone(dir.path(), "Second.wav"));
    choose(cx, h, "reference-choice", "First.wav");
    choose(cx, h, "reference-choice", "Second.wav");
    cx.run_until_parked();
    act(cx, h, |w, _| {
        assert_eq!(label(w, "reference-title"), "Second.wav");
        assert!(w.try_find("reference-opening").is_none());
    });

    // A file that is gone stays chosen, with the way to find it.
    fs::remove_file(&first).unwrap();
    choose(cx, h, "reference-choice", "First.wav");
    cx.run_until_parked();
    let branch = |cx: &mut TestAppContext, name: &str| {
        act(cx, h, |w, cx| {
            view.update(cx, |app, cx| {
                let op = VersionOp::CreateBranch {
                    name: name.into(),
                    from: VersionFrom::Working,
                    switch: true,
                };
                assert!(app.request_version(op, w, cx).is_ok_and(|begun| begun));
            });
        });
    };
    let on_branch =
        |cx: &App, name: &str| view.read(cx).session.versions().current().name() == name;
    branch(cx, "Other");
    cx.wait_for(h, TIMEOUT, |_, cx| on_branch(cx, "Other"))
        .await;
    act(cx, h, |w, _| {
        assert_eq!(label(w, "reference-choice"), "Reference: First.wav");
        assert!(w.find("reference-error").visible());
        assert!(w.find("reference-locate").visible());
    });

    // A file that opens during the switch is not lost.
    act(cx, h, |w, cx| w.click("reference-add", cx));
    branch(cx, "Third");
    choose_open_path(cx, &loud(dir.path(), "Late.wav"));
    cx.wait_for(h, TIMEOUT, |w, cx| {
        on_branch(cx, "Third") && w.try_find("reference-title").is_some()
    })
    .await;
    act(cx, h, |w, _| {
        assert_eq!(label(w, "reference-title"), "Late.wav");
    });
    assert_eq!(paths(cx, &view).len(), 3);
}

#[gpui_kit::test]
async fn a_shorter_file_in_place_of_a_reference_moves_its_start(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_song(cx, dir.path()).await;
    let long = loud(dir.path(), "Long.wav");
    add_reference(cx, h, &long);
    act(cx, h, |w, cx| {
        tab_to(w, cx, "reference-start");
        w.press("end", cx);
        assert_eq!(w.find("reference-start").value(), Some("00:05.000"));
    });
    fs::remove_file(&long).unwrap();
    for (seconds, expected) in [(4, 1), (2, 0)] {
        choose(cx, h, "reference-choice", "No reference");
        let listed = cx.update(|cx| {
            let path = view.read(cx).session.references()[0].path().to_owned();
            path.file_name().unwrap().to_string_lossy().into_owned()
        });
        choose(cx, h, "reference-choice", &listed);
        cx.run_until_parked();
        let short = write_frames(
            dir.path(),
            &format!("Short {seconds}.wav"),
            &sine(-23.)[..seconds * 48_000],
        );
        act(cx, h, |w, cx| w.click("reference-locate", cx));
        choose_open_path(cx, &short);
        cx.run_until_parked();
        cx.update(|cx| {
            let start = view.read(cx).session.references()[0].start();
            assert_eq!(start.seconds(), f64::from(expected), "{seconds}");
        });
        // The next one is gone too.
        fs::remove_file(short).unwrap();
    }
}

#[gpui_kit::test]
async fn reference_controls_fit_every_window_in_both_languages(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, _view, _output) = open_song(cx, dir.path()).await;
    for folder in ["First", "Second"] {
        let folder = dir.path().join(folder);
        fs::create_dir(&folder).unwrap();
        add_reference(cx, h, &loud(&folder, "A reference with a long name.wav"));
    }
    act(cx, h, |w, _| {
        assert_eq!(
            label(w, "reference-title"),
            "A reference with a long name.wav (Second)"
        );
    });
    analyze(cx, h).await;
    for locale in ["en-US", "ko-KR"] {
        set_locale(cx, locale);
        for (width, height) in [(640., 480.), (1280., 800.)] {
            cx.simulate_window_resize(h, size(px(width), px(height)));
            act(cx, h, |w, cx| {
                for id in ["reference-choice", "reference-add", "reference-remove"] {
                    assert_inside(w, id);
                }
                tab_to(w, cx, "reference-start");
            });
            act(cx, h, |w, _| assert_inside(w, "reference-start"));
        }
    }
}
