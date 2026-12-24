use std::{f64::consts::TAU, fs::File};

use foil_dsp::wav::{SampleFormat, WavSpec, WavWriter};
use foil_project::{
    session::{ImportBatch, Placement, Session},
    time::Time,
};

use super::*;
use crate::messages::{Locale, analysis as m, transport};

/// Measuring in a debug build is slow.
const ANALYSIS: Duration = Duration::from_secs(20);

/// Four seconds of 1 kHz at −43 dBFS and four at −23 dBFS, the same on both sides.
fn tone(dir: &Path, name: &str) -> PathBuf {
    tone_with_overs(dir, name, &[])
}

/// The tone, with a sample over full scale at each of `overs` in seconds.
fn tone_with_overs(dir: &Path, name: &str, overs: &[u32]) -> PathBuf {
    let path = dir.join(name);
    let spec = WavSpec {
        sample_rate_hz: 48_000,
        sample_format: SampleFormat::Float32,
        frame_count: 8 * 48_000,
    };
    let mut frames: Vec<_> = (0..8 * 48_000)
        .map(|frame| {
            let db = if frame < 4 * 48_000 { -43. } else { -23. };
            let sample = 10_f64.powf(db / 20.) * (TAU * f64::from(frame) / 48.).sin();
            [sample as f32; 2]
        })
        .collect();
    for &second in overs {
        frames[second as usize * 48_000] = [1.5; 2];
    }
    let mut writer = WavWriter::new(File::create(&path).unwrap(), spec).unwrap();
    writer.write_frames(&frames).unwrap();
    writer.finish().unwrap();
    path
}

fn import_tracks(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    files: &[PathBuf],
) -> Vec<ChannelId> {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let batch = ImportBatch::new(
                app.session.origin(),
                app.session.revision(),
                files
                    .iter()
                    .map(|file| foil_audio::probe_wav(file).unwrap())
                    .collect(),
                Time::ZERO,
                Placement::SeparateTracks,
            );
            app.execute(Command::Import(batch), w, cx);
            let clips = app.session.clips();
            clips.iter().map(|clip| clip.channel()).collect()
        })
    })
}

async fn wait_until_measured(cx: &mut TestAppContext, h: AnyWindowHandle) {
    cx.wait_for(h, ANALYSIS, |w, _| {
        w.try_find("analysis-progress").is_none()
    })
    .await;
}

async fn analyze(cx: &mut TestAppContext, h: AnyWindowHandle) {
    act(cx, h, |w, cx| w.click("analysis-start", cx));
    act(cx, h, |w, _| {
        assert!(w.find("analysis-cancel").visible());
        assert!(w.try_find("analysis-start").is_none());
    });
    wait_until_measured(cx, h).await;
}

fn row(w: &Window, ix: usize) -> String {
    let row = w.find(("analysis-row", ix));
    row.label().unwrap().to_owned()
}

fn beat(cx: &mut TestAppContext, view: &Entity<FoilApp>) -> f64 {
    cx.update(|cx| view.read(cx).transport.beat)
}

#[gpui_kit::test]
async fn analysis_shows_the_mix_and_goes_to_its_loudest_passage(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_manual(cx).await;
    act(cx, h, |w, cx| w.click("analysis", cx));
    act(cx, h, |w, _| {
        assert_eq!(label(w, "analysis-empty"), m::EMPTY.in_locale(Locale::En));
        assert_eq!(w.find("analysis-start").disabled(), Some(true));
    });
    import_tracks(cx, h, &view, &[tone(dir.path(), "Tone.wav")]);
    act(cx, h, |w, _| {
        assert_eq!(label(w, "analysis-intro"), m::INTRO.in_locale(Locale::En));
        assert_eq!(label(w, "analysis-range"), "Range: Whole song");
    });
    let edits = cx.update(|cx| view.read(cx).session.history().past().len());

    analyze(cx, h).await;
    act(cx, h, |w, _| {
        assert!(w.try_find("analysis-intro").is_none());
        assert!(row(w, 0).starts_with("Master, −"), "{}", row(w, 0));
        assert!(row(w, 0).ends_with(" LUFS, −23.0 dBTP"), "{}", row(w, 0));
        assert_eq!(label(w, "analysis-title"), "Master");
        for (id, expected) in [
            ("analysis-short-term", "Short-term max: −23.0 LUFS"),
            ("analysis-true-peak", "True peak: −23.0 dBTP"),
            ("analysis-correlation", "Correlation: +1.00"),
            ("analysis-lowest-correlation", "Min correlation: +1.00"),
            ("analysis-width", "Width: 0 %"),
            ("analysis-go-short-term", "Go to 003.01.01"),
        ] {
            assert_eq!(label(w, id), expected);
        }
        assert!(w.try_find("analysis-overs").is_none());
        let octave = w.find(("analysis-octave", 5_usize));
        assert_eq!(octave.label(), Some("1 kHz"));
        assert_eq!(octave.value(), Some("0.0 dB"));
    });

    act(cx, h, |w, cx| w.click("analysis-go-short-term", cx));
    let loudest = beat(cx, &view);
    assert!((8.0..=8.4).contains(&loudest), "{loudest}");
    act(cx, h, |w, cx| w.click("analysis-go-lowest-correlation", cx));
    assert_eq!(beat(cx, &view), 0.);
    act(cx, h, |w, cx| w.click("analysis-graph", cx));
    let middle = beat(cx, &view);
    assert!((middle - 8.).abs() <= 0.1, "{middle}");
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_eq!(session.history().past().len(), edits);
    });
}

#[gpui_kit::test]
async fn arrow_keys_choose_among_the_channels_that_are_heard(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_manual(cx).await;
    let files = ["Lead.wav", "Quiet.wav", "Pad.wav"].map(|name| tone(dir.path(), name));
    let tracks = import_tracks(cx, h, &view, &files);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.execute(Command::Mute(tracks[1]), w, cx));
        w.click("analysis", cx);
    });
    analyze(cx, h).await;
    act(cx, h, |w, cx| {
        assert!(row(w, 1).starts_with("Lead, "));
        assert!(row(w, 2).starts_with("Pad, "));
        assert!(w.try_find(("analysis-row", 3_usize)).is_none());

        tab_to(w, cx, "analysis-channels");
        w.press("down", cx);
        assert_eq!(label(w, "analysis-title"), "Lead");
        assert_eq!(w.find(("analysis-row", 1_usize)).selected(), Some(true));
        w.press("end", cx);
        w.press("down", cx);
        assert_eq!(label(w, "analysis-title"), "Pad");
        w.press("home", cx);
        w.press("up", cx);
        assert_eq!(label(w, "analysis-title"), "Master");
        assert_eq!(w.find("analysis-channels").focused(), Some(true));
    });
}

#[gpui_kit::test]
async fn a_result_stays_until_the_next_one_replaces_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_manual(cx).await;
    import_tracks(cx, h, &view, &[tone(dir.path(), "Tone.wav")]);
    act(cx, h, |w, cx| w.click("analysis", cx));
    analyze(cx, h).await;

    act(cx, h, |w, cx| {
        assert!(w.try_find("analysis-stale").is_none());
        view.update(cx, |app, cx| {
            app.execute(Command::Set(Param::Gain(ChannelId::Master), -3.), w, cx);
        });
    });
    act(cx, h, |w, _| {
        assert_eq!(label(w, "analysis-stale"), m::STALE.in_locale(Locale::En));
        assert!(row(w, 0).ends_with("−23.0 dBTP"), "{}", row(w, 0));
    });
    analyze(cx, h).await;
    act(cx, h, |w, _| {
        assert!(w.try_find("analysis-stale").is_none());
        assert!(row(w, 0).ends_with("−26.0 dBTP"), "{}", row(w, 0));
    });

    act(cx, h, |_, cx| {
        view.update(cx, |app, cx| app.set_audio_loop_beats(8., 16., cx));
    });
    let bounds = cx.update(|cx| {
        let tempo = *view.read(cx).session.tempo();
        transport::loop_bounds(Locale::En, tempo, 8., 16.)
    });
    choose(cx, h, "analysis-range", &bounds);
    analyze(cx, h).await;
    let measured = |cx: &mut TestAppContext| cx.update(|cx| view.read(cx).measured_frames());
    let looped = Some(4 * 48_000..8 * 48_000);
    assert_eq!(measured(cx), looped);

    // Neither a refusal nor a cancellation takes the result away.
    choose(cx, h, "analysis-range", "Whole song");
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.execute(Command::Mute(ChannelId::Master), w, cx);
        });
        w.click("analysis-start", cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(
            label(w, "analysis-error"),
            m::MASTER_MUTED.in_locale(Locale::En)
        );
        assert!(row(w, 0).starts_with("Master, "));
        view.update(cx, |app, cx| {
            app.execute(Command::Mute(ChannelId::Master), w, cx);
        });
        tab_to(w, cx, "analysis-start");
        w.press("enter", cx);
        assert!(w.try_find("analysis-error").is_none());
        assert_eq!(w.find("analysis-cancel").focused(), Some(true));
        w.press("enter", cx);
        assert_eq!(w.find("analysis-start").focused(), Some(true));
    });
    cx.run_until_parked();
    act(cx, h, |w, _| {
        assert!(w.find("analysis-start").visible());
        assert!(w.try_find("analysis-progress").is_none());
    });
    assert_eq!(measured(cx), looped);
}

#[gpui_kit::test]
async fn overs_are_visited_one_after_another(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_manual(cx).await;
    let file = tone_with_overs(dir.path(), "Hot.wav", &[2, 6]);
    import_tracks(cx, h, &view, &[file]);
    act(cx, h, |w, cx| w.click("analysis", cx));
    analyze(cx, h).await;
    act(cx, h, |w, _| {
        assert_eq!(label(w, "analysis-overs"), "Over 0 dBFS: 2 found");
    });
    act(cx, h, |w, cx| {
        // Zoom in, so that the second place is out of view.
        seek_ruler(w, cx, 0.);
        for _ in 0..3 {
            w.press("e", cx);
        }
        assert!(view.read(cx).time.viewport().span < 8.);
    });
    // The third press starts over.
    for expected in [4., 12., 4.] {
        act(cx, h, |w, cx| w.click("analysis-go-overs", cx));
        let reached = beat(cx, &view);
        assert!((reached - expected).abs() <= 0.01, "{reached}");
        act(cx, h, |_, cx| {
            // Panics if the timeline did not follow.
            beat_fraction(&view, cx, reached);
        });
        cx.wait_for(h, TIMEOUT, |w, _| w.find_all("waveform-state").is_empty())
            .await;
    }
    act(cx, h, |w, cx| {
        w.click(("analysis-row", 1_usize), cx);
        assert_eq!(label(w, "analysis-title"), "Hot");
        assert!(w.try_find("analysis-overs").is_none());
    });
}

#[gpui_kit::test]
async fn an_analysis_does_not_outlive_its_project(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_manual(cx).await;
    let file = tone(dir.path(), "Tone.wav");
    import_tracks(cx, h, &view, std::slice::from_ref(&file));
    act(cx, h, |w, cx| {
        w.click("analysis", cx);
        w.click("analysis-start", cx);
        view.update(cx, |app, cx| {
            app.replace_session(Session::empty(), None, w, cx);
        });
    });
    import_tracks(cx, h, &view, &[file]);
    cx.run_until_parked();
    act(cx, h, |w, _| {
        assert!(w.find("analysis-intro").visible());
        assert!(w.find("analysis-start").visible());
        assert!(w.try_find("analysis-channels").is_none());
    });
}

#[gpui_kit::test]
async fn analysis_fits_every_window_in_both_languages(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_manual(cx).await;
    let files: Vec<_> = (1..=11)
        .map(|ix| wav(dir.path(), &format!("Track {ix}.wav"), 48_000, 24_000))
        .collect();
    import_tracks(cx, h, &view, &files);
    act(cx, h, |w, cx| w.click("analysis", cx));
    analyze(cx, h).await;
    act(cx, h, |w, _| {
        assert!(w.find("analysis-too-short").visible());
        assert_eq!(
            label(w, "analysis-short-term"),
            "Short-term max: Not measurable"
        );
        assert!(w.try_find("analysis-go-short-term").is_none());
    });
    for locale in ["en-US", "ko-KR"] {
        set_locale(cx, locale);
        for (width, height) in [(640., 480.), (1000., 732.), (1280., 800.), (1080., 1920.)] {
            cx.simulate_window_resize(h, size(px(width), px(height)));
            act(cx, h, |w, cx| {
                tab_to(w, cx, "analysis-channels");
                w.press("home", cx);
                for id in ["analysis-range", "analysis-start"] {
                    assert_inside(w, id);
                }
                assert_inside(w, ("analysis-row", 0_usize));
                w.press("end", cx);
                let last = ("analysis-row", files.len());
                assert_eq!(w.find(last).selected(), Some(true));
                assert_inside(w, last);
            });
        }
    }

    let (demo, _) = open_mode(cx, 1280., 800., SessionMode::Demo).await;
    act(cx, demo, |w, _| {
        assert!(w.find("history").visible());
        assert!(w.try_find("analysis").is_none());
    });
}
