use std::fs;

use foil_project::{
    session::{
        ImportBatch, Placement,
        versions::{VersionFrom, VersionOp},
    },
    time::Time,
};

use super::{
    analysis::{analyze, import_tracks, sine, steady, tone, write_frames},
    browser::{browse, select_file},
    comparison::{compare, ready, snapshot},
    document::{NEW, OPEN, SAVE, choose_open_path, choose_save_path, project_menu, save_untitled},
    effects::{add_insert, add_track, editor_event},
    *,
};
use crate::messages::{Locale, reference as m};

/// Eight seconds of 1 kHz at −23 dBFS, the same on both sides.
pub(super) fn loud(dir: &Path, name: &str) -> PathBuf {
    write_frames(dir, name, &sine(-23.))
}

pub(super) fn add_reference(cx: &mut TestAppContext, h: AnyWindowHandle, path: &Path) {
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

fn import_at(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    file: &Path,
    seconds: u64,
) {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let batch = ImportBatch::new(
                app.session.origin(),
                app.session.revision(),
                vec![foil_audio::probe_wav(file).unwrap()],
                Time::from_ticks(seconds * foil_project::time::TICKS_PER_SECOND),
                Placement::SeparateTracks,
            );
            app.execute(Command::Import(batch), w, cx);
        });
    });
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
async fn an_mp3_is_compared_and_saved_under_its_own_name(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_song(cx, dir.path()).await;
    let song = dir.path().canonicalize().unwrap().join("Song.mp3");
    let bytes = include_bytes!("../../../../foil-dsp/src/decode/tone.mp3");
    fs::write(&song, bytes).unwrap();
    add_reference(cx, h, &song);
    analyze(cx, h).await;
    act(cx, h, |w, _| {
        assert_eq!(label(w, "reference-title"), "Song.mp3");
        let integrated = label(w, "reference-integrated");
        assert!(integrated.ends_with("reference −12.5 LUFS"), "{integrated}");
    });
    assert_eq!(paths(cx, &view), [song]);
    let file = save_untitled(cx, h, dir.path()).await;
    let saved = fs::read_to_string(file).unwrap();
    assert!(saved.contains("Song.mp3") && !saved.contains("foil-reference-"));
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
            act(cx, h, |w, cx| {
                assert_inside(w, "reference-start");
                tab_to(w, cx, "reference-loop");
            });
            act(cx, h, |w, _| {
                for id in [
                    "reference-a",
                    "reference-b",
                    "reference-listen",
                    "reference-loop",
                ] {
                    assert_inside(w, id);
                }
            });
        }
    }
}

/// A song at −43 dBFS with an open reference at −23 dBFS. The sides of the song are the same,
/// those of the reference opposite.
async fn open_pair(
    cx: &mut TestAppContext,
    dir: &Path,
) -> (AnyWindowHandle, Entity<FoilApp>, ManualOutput) {
    let (h, view, output) = open_song(cx, dir).await;
    let frames: Vec<_> = sine(-23.)
        .iter()
        .map(|&[left, right]| [left, -right])
        .collect();
    add_reference(cx, h, &write_frames(dir, "Loud.wav", &frames));
    (h, view, output)
}

/// Renders what is needed and starts to play.
fn listen(cx: &mut TestAppContext, h: AnyWindowHandle) {
    act(cx, h, |w, cx| w.click("reference-listen", cx));
    cx.run_until_parked();
}

fn listening(cx: &mut TestAppContext, h: AnyWindowHandle, view: &Entity<FoilApp>) -> bool {
    act(cx, h, |w, cx| {
        let playing = view.read(cx).audition_playing();
        let expected = if playing { "Stop" } else { "Listen" };
        assert_eq!(label(w, "reference-listen"), expected);
        playing
    })
}

#[derive(Debug, PartialEq)]
enum Heard {
    Mix,
    Reference,
}

/// Which side is in the next tenth of a second, after a change has settled, and its peak in dBFS.
fn hear(output: &mut ManualOutput) -> (Heard, f32) {
    // The output fills its buffer and then fades over five milliseconds.
    render(output, 4096);
    let mut samples = vec![0.; 2 * 4800];
    for block in samples.chunks_mut(1024) {
        pump(output);
        output.render(block, 2);
    }
    let sides = samples.as_chunks::<2>().0;
    let heard = if sides
        .iter()
        .all(|[left, right]| (left - right).abs() < 1e-4)
    {
        Heard::Mix
    } else {
        assert!(
            sides
                .iter()
                .all(|[left, right]| (left + right).abs() < 1e-4)
        );
        Heard::Reference
    };
    let peak = samples
        .iter()
        .fold(0_f32, |peak, value| peak.max(value.abs()));
    (heard, 20. * peak.log10())
}

fn set_master(cx: &mut TestAppContext, h: AnyWindowHandle, view: &Entity<FoilApp>, db: f32) {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.execute(Command::Set(Param::Gain(ChannelId::Master), db), w, cx);
        });
    });
}

#[gpui_kit::test]
async fn the_mix_and_the_reference_are_heard_at_the_same_loudness(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_pair(cx, dir.path()).await;
    act(cx, h, |w, cx| {
        w.click("reference-listen", cx);
        assert!(w.find("reference-preparing").visible());
        assert_eq!(label(w, "reference-listen"), "Cancel");
    });
    cx.run_until_parked();
    assert!(listening(cx, h, &view));
    act(cx, h, |w, _| {
        assert_eq!(label(w, "reference-match"), "Loudness matched");
        assert_eq!(w.find("reference-loop").disabled(), Some(true));
    });
    let generation = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let audio = view.read(cx).audio.as_ref().unwrap();
            audio
                .status
                .audition
                .as_ref()
                .map(|status| status.generation)
        })
    };
    let first = generation(cx);
    let (side, mix) = hear(&mut output);
    assert_eq!(side, Heard::Mix);
    act(cx, h, |w, cx| w.click("reference-b", cx));
    let (side, reference) = hear(&mut output);
    assert_eq!(side, Heard::Reference);
    assert!((mix + 43.).abs() <= 0.5, "{mix}");
    assert!((reference - mix).abs() <= 0.5, "{reference}");
    assert_eq!(generation(cx), first);

    // Space stops the reference and does not start the song.
    act(cx, h, |w, cx| {
        view.read(cx).focus.clone().focus(w, cx);
        w.press("space", cx);
    });
    assert!(!listening(cx, h, &view));
    cx.update(|cx| assert!(!view.read(cx).transport.playing));

    // The same again needs no render, and keeps the side.
    act(cx, h, |w, cx| {
        w.click("reference-listen", cx);
        assert!(w.try_find("reference-preparing").is_none());
    });
    assert!(listening(cx, h, &view));
    assert_eq!(hear(&mut output).0, Heard::Reference);

    // At the end the output is free again.
    render(&mut output, 9 * 48_000);
    advance_meter(cx);
    assert!(!listening(cx, h, &view));
    assert_eq!(generation(cx), None);
    act(cx, h, |w, cx| {
        assert_ne!(w.find("reference-loop").disabled(), Some(true));
        w.click("reference-loop", cx);
    });
    listen(cx, h);
    render(&mut output, 9 * 48_000);
    advance_meter(cx);
    assert!(listening(cx, h, &view));
}

#[gpui_kit::test]
async fn what_is_heard_is_never_older_than_the_song_or_the_choice(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_pair(cx, dir.path()).await;
    listen(cx, h);
    assert!(listening(cx, h, &view));
    set_master(cx, h, &view, -3.);
    assert!(!listening(cx, h, &view));
    act(cx, h, |w, _| {
        assert!(w.try_find("reference-match").is_none());
    });

    // An edit during the render.
    act(cx, h, |w, cx| {
        w.click("reference-listen", cx);
        assert!(w.find("reference-preparing").visible());
    });
    set_master(cx, h, &view, 0.);
    cx.run_until_parked();
    assert!(!listening(cx, h, &view));

    // A cancelled render, a moved start, a moved playhead and playback of the song.
    type Interrupt = fn(&mut Window, &mut App);
    let interrupts: [Interrupt; 4] = [
        |w, cx| w.click("reference-listen", cx),
        |w, cx| {
            tab_to(w, cx, "reference-start");
            w.press("right", cx);
        },
        |w, cx| seek_ruler(w, cx, 0.2),
        |w, cx| w.click("play", cx),
    ];
    for (ix, interrupt) in interrupts.into_iter().enumerate() {
        act(cx, h, |w, cx| {
            w.click("reference-listen", cx);
            assert!(w.find("reference-preparing").visible(), "{ix}");
            interrupt(w, cx);
        });
        cx.run_until_parked();
        assert!(!listening(cx, h, &view), "{ix}");
    }
    cx.update(|cx| assert!(view.read(cx).transport.playing));

    // The song stops for the reference, and removing the reference stops that.
    listen(cx, h);
    assert!(listening(cx, h, &view));
    cx.update(|cx| assert!(!view.read(cx).transport.playing));
    act(cx, h, |w, cx| w.click("reference-remove", cx));
    advance_meter(cx);
    cx.update(|cx| {
        let app = view.read(cx);
        assert!(!app.audition_playing());
        assert!(app.audio.as_ref().unwrap().status.audition.is_none());
    });
}

#[gpui_kit::test]
async fn a_reference_does_not_resume_after_panic(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_pair(cx, dir.path()).await;
    listen(cx, h);
    act(cx, h, |w, cx| w.press("ctrl-shift-.", cx));
    act(cx, h, |w, cx| {
        assert!(!view.read(cx).audition_playing());
        assert_eq!(
            label(w, "reference-blocked"),
            "Resume output before listening."
        );
        assert_eq!(w.find("reference-listen").disabled(), Some(true));
        w.click("resume-output", cx);
    });
    cx.run_until_parked();
    assert!(!listening(cx, h, &view));
    assert_eq!(render(&mut output, 4800), 0.);
    act(cx, h, |w, _| {
        assert!(w.try_find("reference-blocked").is_none());
    });
}

#[gpui_kit::test]
async fn only_one_comparison_is_heard_at_a_time(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_pair(cx, dir.path()).await;
    cx.update(|cx| {
        cx.set_global(crate::document::RecoveryDir(Some(dir.path().into())));
    });
    choose_view(cx, h, "History").await;
    act(cx, h, |w, cx| {
        let before = view.update(cx, |app, _| snapshot(app));
        view.update(cx, |app, cx| {
            app.execute(Command::Set(Param::Gain(ChannelId::Master), -3.), w, cx);
        });
        w.render_frame(cx);
        compare(w, cx, before);
    });
    ready(cx, h).await;
    act(cx, h, |w, cx| {
        w.click("audition-listen", cx);
        assert_eq!(label(w, "audition-listen"), "Stop");
        w.click("analysis", cx);
    });
    listen(cx, h);
    assert!(listening(cx, h, &view));
    act(cx, h, |w, cx| {
        assert!(!view.read(cx).music_audition_playing());
        w.click("history", cx);
        assert_eq!(label(w, "audition-listen"), "Listen");
        w.click("audition-listen", cx);
        assert!(view.read(cx).music_audition_playing());
        w.click("analysis", cx);
        assert_eq!(label(w, "reference-listen"), "Listen");
    });
}

#[gpui_kit::test]
async fn a_loop_without_clips_says_why_it_cannot_be_heard(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_pair(cx, dir.path()).await;
    let song = cx.update(|cx| view.read(cx).session.end_time());
    assert_eq!(song.seconds(), 8.);
    // The second clip leaves a gap after the first.
    import_at(cx, h, &view, &steady(dir.path(), "Later.wav"), 16);
    act(cx, h, |_, cx| {
        view.update(cx, |app, cx| {
            app.set_audio_loop_beats(20., 24., cx);
        });
    });
    let bounds = cx.update(|cx| {
        let tempo = *view.read(cx).session.tempo();
        crate::messages::transport::loop_bounds(Locale::En, tempo, 20., 24.)
    });
    choose(cx, h, "analysis-range", &bounds);
    listen(cx, h);
    act(cx, h, |w, _| {
        let expected = m::NO_CLIPS.in_locale(Locale::En);
        assert_eq!(label(w, "reference-listen-error"), expected);
    });
    assert!(!listening(cx, h, &view));
    // That says nothing about the whole song.
    choose(cx, h, "analysis-range", "Whole song");
    act(cx, h, |w, _| {
        assert!(w.try_find("reference-listen-error").is_none());
    });
}

#[gpui_kit::test]
async fn nothing_is_heard_without_a_loudness_match(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_pair(cx, dir.path()).await;
    let unmatched = m::UNMATCHED.in_locale(Locale::En);
    // The louder side is chosen before.
    act(cx, h, |w, cx| w.click("reference-b", cx));
    let track = cx.update(|cx| view.read(cx).session.clips()[0].channel());
    let mute = |cx: &mut TestAppContext| {
        act(cx, h, |w, cx| {
            view.update(cx, |app, cx| app.execute(Command::Mute(track), w, cx));
        });
    };
    mute(cx);
    listen(cx, h);
    assert!(!listening(cx, h, &view));
    assert_eq!(render(&mut output, 4800), 0.);
    act(cx, h, |w, cx| {
        assert_eq!(label(w, "reference-match"), unmatched);
        // Known already, so nothing is rendered again.
        w.click("reference-listen", cx);
        assert!(w.try_find("reference-preparing").is_none());
        assert_eq!(label(w, "reference-match"), unmatched);
    });
    assert!(!listening(cx, h, &view));
    mute(cx);
    act(cx, h, |w, _| {
        assert!(w.try_find("reference-match").is_none());
    });

    // Too short to measure.
    let short = write_frames(dir.path(), "Short.wav", &sine(-1.)[..9_600]);
    add_reference(cx, h, &short);
    listen(cx, h);
    assert!(!listening(cx, h, &view));
    act(cx, h, |w, _| {
        assert_eq!(label(w, "reference-match"), unmatched);
    });
    choose(cx, h, "reference-choice", "Loud.wav");
    cx.run_until_parked();
    listen(cx, h);
    assert!(listening(cx, h, &view));
    assert_eq!(hear(&mut output).0, Heard::Reference);
}

#[gpui_kit::test]
async fn a_match_is_shown_only_for_the_passage_it_was_found_in(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_pair(cx, dir.path()).await;
    let range = |cx: &mut TestAppContext| {
        let range = cx.update(|cx| view.read(cx).listening_range().unwrap());
        (range.start.seconds(), range.end.seconds())
    };
    let seek = |cx: &mut TestAppContext, beat: f64| {
        act(cx, h, |_, cx| view.update(cx, |app, cx| app.seek(beat, cx)));
    };
    let shown =
        |cx: &mut TestAppContext| act(cx, h, |w, _| w.try_find("reference-match").is_some());
    // Four seconds are left from the eighth beat on.
    seek(cx, 8.);
    assert_eq!(range(cx), (4., 8.));
    listen(cx, h);
    assert!(shown(cx));
    render(&mut output, 48_000 * 38 / 10);
    advance_meter(cx);
    assert!(listening(cx, h, &view));
    render(&mut output, 48_000 / 2);
    advance_meter(cx);
    assert!(!listening(cx, h, &view));
    assert!(shown(cx));
    seek(cx, 6.);
    assert!(!shown(cx));
    seek(cx, 8.);
    assert!(shown(cx));

    // From the end of the song it starts over, and a long song is cut.
    seek(cx, 16.);
    assert_eq!(range(cx), (0., 8.));
    let late = steady(dir.path(), "Late.wav");
    for seconds in [16, 40] {
        import_at(cx, h, &view, &late, seconds);
    }
    seek(cx, 4.);
    assert_eq!(range(cx), (2., 32.));
    assert!(!shown(cx));
}

#[gpui_kit::test]
async fn a_reference_that_changed_on_disk_can_be_located_again(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_pair(cx, dir.path()).await;
    write_frames(dir.path(), "Loud.wav", &sine(-23.)[..4 * 48_000]);
    listen(cx, h);
    act(cx, h, |w, _| {
        assert!(label(w, "reference-error").contains("changed"));
        assert!(w.find("reference-locate").visible());
        assert!(w.try_find("reference-title").is_none());
    });
    cx.update(|cx| assert!(!view.read(cx).audition_playing()));
    // Choosing it again reads the new file.
    choose(cx, h, "reference-choice", "Loud.wav");
    cx.run_until_parked();
    listen(cx, h);
    assert!(listening(cx, h, &view));
}

#[gpui_kit::test]
async fn a_changed_choice_outlives_the_wait_for_plugin_edits(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_pair(cx, dir.path()).await;
    let track = add_track(cx, h, &view);
    let device = add_insert(cx, h, &view, track, "Editor filter");
    editor_event(cx, h, &view, device, b"pending edit");
    for moves in [false, true] {
        act(cx, h, |w, cx| {
            w.click("reference-listen", cx);
            let audio = view.read(cx).audio.as_ref().unwrap();
            assert!(audio.plugin_flush_pending());
            if moves {
                tab_to(w, cx, "reference-start");
                w.press("right", cx);
            }
        });
        // The editor never answers.
        cx.executor().advance_clock(Duration::from_secs(12));
        cx.run_until_parked();
        act(cx, h, |w, cx| {
            assert!(!view.read(cx).audition_playing());
            assert!(w.try_find("reference-preparing").is_none());
            let error = w.try_find("reference-listen-error");
            assert_eq!(error.is_some(), !moves);
        });
    }
}

#[gpui_kit::test]
async fn a_file_can_be_previewed_after_the_reference_has_ended(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_pair(cx, dir.path()).await;
    listen(cx, h);
    let file = dir.path().canonicalize().unwrap().join("Loud.wav");
    let file = crate::messages::display_path(&file).to_string();
    browse(cx, h, dir.path(), &file).await;
    act(cx, h, |w, cx| select_file(w, cx, &file));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("browser-play-preview").is_some()
    })
    .await;
    act(cx, h, |w, _| {
        assert!(w.find("browser-preview-blocked").visible());
    });
    render(&mut output, 9 * 48_000);
    advance_meter(cx);
    act(cx, h, |w, cx| {
        assert!(w.try_find("browser-preview-blocked").is_none());
        w.click("browser-play-preview", cx);
    });
    // Straight from the file, without the loudness match.
    let (side, peak) = hear(&mut output);
    assert_eq!(side, Heard::Reference);
    assert!((peak + 23.).abs() <= 0.5, "{peak}");
    cx.update(|cx| assert!(!view.read(cx).audition_playing()));
}

#[gpui_kit::test]
async fn undo_and_collecting_leave_references_alone(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_pair(cx, dir.path()).await;
    let listed = paths(cx, &view);
    let saved = save_untitled(cx, h, dir.path()).await;
    let collect = crate::messages::project::COLLECT.in_locale(Locale::En);
    project_menu(cx, h, collect);
    let media = saved.with_file_name(foil_project::session::storage::MEDIA_DIR);
    cx.wait_for(h, TIMEOUT, |w, _| {
        media.is_dir() && w.try_find("project-progress").is_none()
    })
    .await;
    let copies: Vec<_> = fs::read_dir(&media)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(copies.len(), 1);
    assert!(copies[0].starts_with("Song-"), "{copies:?}");
    act(cx, h, |w, cx| {
        for _ in 0..3 {
            w.press(UNDO, cx);
        }
        assert!(view.read(cx).session.clips().is_empty());
        assert_eq!(label(w, "reference-title"), "Loud.wav");
    });
    assert_eq!(paths(cx, &view), listed);
}
