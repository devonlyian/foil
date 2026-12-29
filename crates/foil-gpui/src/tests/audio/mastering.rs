use foil_project::{
    review::music::{ChannelProperty, MusicChangeKey},
    session::{DeviceId, effects::BuiltInEffect, effects::MASTERING_LIMITER, routing::RoutingOp},
};

use super::{
    analysis::{ANALYSIS, analyze, import_tracks, steady},
    comparison::{compare, ready, snapshot},
    music_workflow::{branch_from_original, switch_branch},
    reference::{add_reference, loud},
    *,
};
use crate::{
    comparison::music_id,
    document::RecoveryDir,
    messages::{Locale, analysis, mastering as m, reference},
};

/// The limiter's parameter addresses.
const GAIN: u64 = 0;
const CEILING: u64 = 1;

const ON: &str = "mastering-on";
const ADD_EFFECT: &str = "mastering-add-insert-Mastering";
const MATCH: &str = "mastering-match";
const TARGET: &str = "readout-mastering-mastering-target";

fn ceiling_readout() -> String {
    format!("readout-mastering-effect-{MASTERING_LIMITER}-{CEILING}")
}

fn limiter(address: u64) -> Param {
    Param::Effect {
        device: MASTERING_LIMITER,
        parameter: BuiltInEffect::Limiter.parameter(address).unwrap(),
    }
}

fn value(cx: &mut TestAppContext, view: &Entity<FoilApp>, param: Param) -> f32 {
    cx.update(|cx| view.read(cx).session.value(param).unwrap())
}

fn edits(cx: &mut TestAppContext, view: &Entity<FoilApp>) -> usize {
    cx.update(|cx| view.read(cx).session.history().past().len())
}

fn set(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    param: Param,
    value: f32,
) {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.execute(Command::Set(param, value), w, cx));
    });
}

fn inserts(cx: &mut TestAppContext, view: &Entity<FoilApp>) -> Vec<DeviceId> {
    cx.update(|cx| {
        let channel = view.read(cx).session.mastering().unwrap();
        channel.inserts().to_vec()
    })
}

/// Opens the panel of a song at −43 dBFS with mastering on.
async fn open_mastered(
    cx: &mut TestAppContext,
    dir: &Path,
) -> (AnyWindowHandle, Entity<FoilApp>, ManualOutput, ChannelId) {
    let (h, view, output) = open_manual(cx).await;
    let tracks = import_tracks(cx, h, &view, &[steady(dir, "Song.wav")]);
    act(cx, h, |w, cx| {
        w.click("mastering", cx);
        w.click(ON, cx);
    });
    cx.run_until_parked();
    (h, view, output, tracks[0])
}

async fn wait_for_match(cx: &mut TestAppContext, h: AnyWindowHandle) {
    cx.wait_for(h, ANALYSIS, |w, _| w.try_find("mastering-cancel").is_none())
        .await;
}

async fn match_target(cx: &mut TestAppContext, h: AnyWindowHandle) {
    act(cx, h, |w, cx| w.click(MATCH, cx));
    act(cx, h, |w, _| {
        assert!(w.find("mastering-cancel").visible());
        assert!(w.find("mastering-progress").visible());
    });
    wait_for_match(cx, h).await;
}

/// The loudest sample of the next few blocks, once a changed setting has taken effect.
fn peak(output: &mut ManualOutput) -> f32 {
    render(output, 8192);
    let mut samples = [0.; 2048];
    pump(output);
    output.render(&mut samples, 2);
    samples.iter().fold(0., |peak, value| value.abs().max(peak))
}

#[gpui_kit::test]
async fn turning_mastering_on_is_one_step_that_undo_takes_back(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_manual(cx).await;
    import_tracks(cx, h, &view, &[steady(dir.path(), "Song.wav")]);
    act(cx, h, |w, cx| {
        w.click("mastering", cx);
        assert_eq!(label(w, "mastering-intro"), m::INTRO.in_locale(Locale::En));
        assert_eq!(w.find(ON).checked(), Some(false));
        for id in ["mastering-limiter", MATCH] {
            assert!(w.try_find(id).is_none(), "{id}");
        }
    });
    let before = edits(cx, &view);
    act(cx, h, |w, cx| w.click(ON, cx));
    assert_eq!(edits(cx, &view), before + 1);
    act(cx, h, |w, cx| {
        assert_eq!(w.find(ON).checked(), Some(true));
        assert!(w.find("mastering-limiter").visible());
        assert!(w.try_find("mastering-intro").is_none());
        w.press(UNDO, cx);
    });
    act(cx, h, |w, cx| {
        assert!(view.read(cx).session.mastering().is_none());
        assert_eq!(label(w, "mastering-intro"), m::INTRO.in_locale(Locale::En));
        assert_eq!(w.find(ON).checked(), Some(false));
        assert!(w.try_find("mastering-limiter").is_none());
        assert!(w.try_find(MATCH).is_none());
    });
}

#[gpui_kit::test]
async fn an_effect_goes_above_the_limiter_and_changes_what_is_heard(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output, _) = open_mastered(cx, dir.path()).await;
    choose(cx, h, ADD_EFFECT, "EQ · Foil");
    cx.run_until_parked();
    let chain = inserts(cx, &view);
    let limiter = DeviceId::Plugin(MASTERING_LIMITER);
    assert_eq!(chain.len(), 2);
    assert_eq!(chain[1], limiter);
    let device = chain[0];
    let DeviceId::Plugin(uuid) = device else {
        panic!("a built-in effect");
    };
    act(cx, h, |w, cx| {
        let row = w.find(format!("mastering-insert-slot-Mastering-{device:?}"));
        assert!(row.bounds().bottom() <= w.find("mastering-limiter").bounds().top());
        w.click("play", cx);
    });
    let before = peak(&mut output);
    assert!(before > 0.);

    act(cx, h, |w, cx| {
        w.click(format!("mastering-device-Mastering-{device:?}"), cx);
    });
    cx.run_until_parked();
    let editor = cx.update(|cx| {
        let open = &view.read(cx).effect_windows;
        assert_eq!(open.len(), 1);
        open[0].handle
    });
    act(cx, editor, |w, cx| {
        w.click(format!("readout-effect-effect-{uuid}-0"), cx);
    });
    cx.run_until_parked();
    act(cx, editor, |w, cx| {
        w.input("6", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    let ratio = peak(&mut output) / before;
    // +6 dB.
    assert!((ratio - 1.995).abs() < 0.05, "{ratio}");
}

#[gpui_kit::test]
async fn the_limiter_has_no_menu_and_nothing_moves_below_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, _) = open_mastered(cx, dir.path()).await;
    for _ in 0..2 {
        choose(cx, h, ADD_EFFECT, "EQ · Foil");
        cx.run_until_parked();
    }
    let chain = inserts(cx, &view);
    let limiter = DeviceId::Plugin(MASTERING_LIMITER);
    assert_eq!(chain.len(), 3);
    assert_eq!(chain[2], limiter);
    act(cx, h, |w, cx| {
        for key in ["insert-commands", "bypass"] {
            let id = format!("mastering-{key}-Mastering-{limiter:?}");
            assert!(w.try_find(id).is_none(), "{key}");
        }
        w.click(
            format!("mastering-insert-commands-Mastering-{:?}", chain[1]),
            cx,
        );
        let menu = w.within("popup-menu");
        assert!(menu.try_find_by_label("Move earlier").is_some());
        assert!(menu.try_find_by_label("Move later").is_none());
    });
}

#[gpui_kit::test]
async fn matching_sets_the_limiter_in_one_step(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, track) = open_mastered(cx, dir.path()).await;
    set(cx, h, &view, Param::MasteringTarget, -24.);
    let before = edits(cx, &view);
    match_target(cx, h).await;
    act(cx, h, |w, _| {
        let result = label(w, "mastering-result");
        assert!(result.starts_with("−24.0 LUFS"), "{result}");
        assert!(w.try_find("mastering-shortfall").is_none());
        assert!(w.try_find("mastering-stale").is_none());
        assert!(w.try_find("mastering-error").is_none());
    });
    assert_eq!(edits(cx, &view), before + 1);
    let gain = value(cx, &view, limiter(GAIN));
    assert!((gain - 19.).abs() <= 0.2, "{gain}");

    act(cx, h, |w, cx| w.press(UNDO, cx));
    assert_eq!(value(cx, &view, limiter(GAIN)), 0.);
    assert_eq!(edits(cx, &view), before);

    match_target(cx, h).await;
    set(cx, h, &view, Param::Gain(track), -3.);
    act(cx, h, |w, _| {
        assert_eq!(label(w, "mastering-stale"), m::STALE.in_locale(Locale::En));
        assert!(w.find("mastering-result").visible());
    });
}

#[gpui_kit::test]
async fn a_target_out_of_reach_stops_at_the_most_gain_and_says_so(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, _) = open_mastered(cx, dir.path()).await;
    assert_eq!(value(cx, &view, Param::MasteringTarget), -14.);
    match_target(cx, h).await;
    assert_eq!(value(cx, &view, limiter(GAIN)), 24.);
    act(cx, h, |w, _| {
        let shortfall = label(w, "mastering-shortfall");
        assert!(shortfall.contains("LU below the target"), "{shortfall}");
    });
}

#[gpui_kit::test]
async fn a_match_is_not_applied_after_an_edit_or_a_cancellation(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, _) = open_mastered(cx, dir.path()).await;
    set(cx, h, &view, Param::MasteringTarget, -24.);

    act(cx, h, |w, cx| w.click(MATCH, cx));
    set(cx, h, &view, Param::Gain(ChannelId::Master), -3.);
    let before = edits(cx, &view);
    cx.run_until_parked();
    wait_for_match(cx, h).await;
    act(cx, h, |w, _| {
        assert_eq!(
            label(w, "mastering-error"),
            m::CHANGED.in_locale(Locale::En)
        );
        assert!(w.try_find("mastering-result").is_none());
    });
    assert_eq!(value(cx, &view, limiter(GAIN)), 0.);
    assert_eq!(edits(cx, &view), before);

    act(cx, h, |w, cx| w.click(MATCH, cx));
    act(cx, h, |w, cx| w.click("mastering-cancel", cx));
    cx.run_until_parked();
    act(cx, h, |w, _| {
        assert!(w.find(MATCH).visible());
        for id in [
            "mastering-cancel",
            "mastering-progress",
            "mastering-result",
            "mastering-error",
        ] {
            assert!(w.try_find(id).is_none(), "{id}");
        }
    });
    assert_eq!(value(cx, &view, limiter(GAIN)), 0.);
    assert_eq!(edits(cx, &view), before);
}

#[gpui_kit::test]
async fn the_controls_say_why_they_cannot_match_and_the_mixer_opens_the_panel(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_manual(cx).await;
    act(cx, h, |w, cx| {
        w.click("mastering", cx);
        w.click(ON, cx);
    });
    act(cx, h, |w, _| {
        assert_eq!(w.find(MATCH).disabled(), Some(true));
        assert_eq!(
            label(w, "mastering-blocked"),
            analysis::EMPTY.in_locale(Locale::En)
        );
    });
    import_tracks(cx, h, &view, &[steady(dir.path(), "Song.wav")]);
    act(cx, h, |w, cx| {
        assert_ne!(w.find(MATCH).disabled(), Some(true));
        assert!(w.try_find("mastering-blocked").is_none());
        w.click(ON, cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(w.find(MATCH).disabled(), Some(true));
        assert_eq!(
            label(w, "mastering-blocked"),
            m::NEEDS_ON.in_locale(Locale::En)
        );
        w.click("history", cx);
        show_mix(w, cx);
    });
    let before = edits(cx, &view);
    act(cx, h, |w, cx| w.click("mix-mastering", cx));
    act(cx, h, |w, _| {
        assert_eq!(w.find(ON).checked(), Some(false));
    });
    assert_eq!(edits(cx, &view), before);

    let (demo, _) = open_mode(cx, 1280., 800., SessionMode::Demo).await;
    act(cx, demo, |w, _| {
        for id in ["mastering", "mix-mastering"] {
            assert!(w.try_find(id).is_none(), "{id}");
        }
    });
}

#[gpui_kit::test]
async fn analysis_and_the_reference_measure_what_leaves_mastering(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, _) = open_mastered(cx, dir.path()).await;
    set(cx, h, &view, limiter(GAIN), 10.);
    act(cx, h, |w, cx| w.click("analysis", cx));
    add_reference(cx, h, &loud(dir.path(), "Loud.wav"));
    analyze(cx, h).await;
    act(cx, h, |w, _| {
        let row = |ix: usize| {
            let row = w.find(("analysis-row", ix));
            row.label().unwrap().to_owned()
        };
        assert!(row(0).starts_with("Mastering, −33.0 LUFS"), "{}", row(0));
        assert!(row(1).starts_with("Master, −43.0 LUFS"), "{}", row(1));
        assert_eq!(label(w, "analysis-title"), "Mastering");
        assert_eq!(
            label(w, "reference-integrated"),
            "Integrated: mix −33.0 LUFS, reference −23.0 LUFS"
        );
    });

    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.routing_edit(RoutingOp::Mastering(false), w, cx)
        });
    });
    analyze(cx, h).await;
    act(cx, h, |w, _| {
        let first = w.find(("analysis-row", 0_usize));
        let first = first.label().unwrap();
        assert!(first.starts_with("Master, −43.0 LUFS"), "{first}");
        assert_eq!(label(w, "analysis-title"), "Master");
        assert_eq!(
            label(w, "reference-integrated"),
            "Integrated: mix −43.0 LUFS, reference −23.0 LUFS"
        );
    });
}

#[gpui_kit::test]
async fn each_branch_shows_whether_it_is_mastered(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    import_tracks(cx, h, &view, &[steady(dir.path(), "Song.wav")]);
    branch_from_original(cx, h, &view).await;
    act(cx, h, |w, cx| {
        w.click("mastering", cx);
        w.click(ON, cx);
    });
    for (branch, on) in [("main", false), ("Quiet", true)] {
        act(cx, h, |w, cx| w.click("history", cx));
        switch_branch(cx, h, branch).await;
        act(cx, h, |w, cx| w.click("mastering", cx));
        act(cx, h, |w, _| {
            assert_eq!(w.find(ON).checked(), Some(on), "{branch}");
            assert_eq!(w.try_find("mastering-limiter").is_some(), on, "{branch}");
        });
    }
}

#[gpui_kit::test]
async fn a_mastering_change_in_the_history_comparison_opens_the_panel(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, _) = open_mastered(cx, dir.path()).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    choose_view(cx, h, "History").await;
    let before = act(cx, h, |_, cx| view.update(cx, |app, _| snapshot(app)));
    set(cx, h, &view, Param::MasteringTarget, -9.);
    act(cx, h, |w, cx| compare(w, cx, before));
    ready(cx, h).await;
    let key = MusicChangeKey::Channel(
        ChannelId::Mastering,
        ChannelProperty::Value(Param::MasteringTarget),
    );
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find(music_id("music-locate", key)).is_some()
    })
    .await;
    act(cx, h, |w, cx| {
        assert!(w.try_find(ON).is_none());
        w.click(music_id("music-locate", key), cx);
    });
    act(cx, h, |w, _| assert!(w.find(ON).visible()));
}

#[gpui_kit::test]
async fn mastering_fits_every_window_in_both_languages(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, _view, _output, _) = open_mastered(cx, dir.path()).await;
    choose(cx, h, ADD_EFFECT, "EQ · Foil");
    cx.run_until_parked();
    // Out of reach, so that the longest result is shown.
    match_target(cx, h).await;
    let ceiling = ceiling_readout();
    for locale in ["en-US", "ko-KR"] {
        set_locale(cx, locale);
        for (width, height) in [(640., 480.), (1280., 800.)] {
            cx.simulate_window_resize(h, size(px(width), px(height)));
            for id in [
                ON,
                ADD_EFFECT,
                TARGET,
                ceiling.as_str(),
                MATCH,
                "mastering-a",
                "mastering-b",
                "mastering-listen",
                "mastering-loop",
            ] {
                act(cx, h, |w, cx| tab_to(w, cx, id));
                act(cx, h, |w, _| {
                    assert_inside(w, SharedString::from(id.to_owned()));
                    assert_inside(w, "mastering");
                });
            }
        }
    }
}

#[gpui_kit::test]
async fn the_narrowest_browser_keeps_all_ten_tabs(cx: &mut TestAppContext) {
    let (h, _view, _output) = open_manual(cx).await;
    act(cx, h, show_browser);
    act(cx, h, |w, cx| {
        let from = w.find("resize-side").bounds().center();
        let to = point(w.viewport_size().width, from.y);
        w.drag(from, to, cx);
    });
    for locale in ["en-US", "ko-KR"] {
        set_locale(cx, locale);
        act(cx, h, |w, _| {
            let mut right = px(0.);
            for id in [
                "browser-tab-home",
                "browser-tab-instruments",
                "browser-tab-effects",
                "browser-tab-files",
                "browser-tab-pool",
                "assistant",
                "history",
                "analysis",
                "mastering",
                "close-side",
            ] {
                assert_inside(w, id);
                let bounds = w.find(id).bounds();
                assert!(bounds.left() >= right, "{id} overlaps the tab before it");
                right = bounds.right();
            }
        });
    }
}

/// Renders what is needed and starts to play.
fn listen(cx: &mut TestAppContext, h: AnyWindowHandle) {
    act(cx, h, |w, cx| w.click("mastering-listen", cx));
    cx.run_until_parked();
}

fn listening(cx: &mut TestAppContext, h: AnyWindowHandle, view: &Entity<FoilApp>) -> bool {
    act(cx, h, |w, cx| {
        let playing = view.read(cx).audition_playing();
        let expected = if playing { "Stop" } else { "Listen" };
        assert_eq!(label(w, "mastering-listen"), expected);
        playing
    })
}

#[gpui_kit::test]
async fn before_and_after_are_heard_at_the_same_loudness(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output, _) = open_mastered(cx, dir.path()).await;
    set(cx, h, &view, limiter(GAIN), 10.);
    act(cx, h, |w, cx| {
        w.click("mastering-listen", cx);
        assert!(w.find("mastering-preparing").visible());
        assert_eq!(label(w, "mastering-listen"), "Cancel");
    });
    cx.run_until_parked();
    assert!(listening(cx, h, &view));
    act(cx, h, |w, _| {
        assert_eq!(label(w, "mastering-loudness-match"), "Loudness matched");
    });
    let generation = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let audio = view.read(cx).audio.as_ref().unwrap();
            let audition = audio.status.audition.as_ref();
            audition.map(|status| status.generation)
        })
    };
    let first = generation(cx);
    let before = 20. * peak(&mut output).log10();
    act(cx, h, |w, cx| w.click("mastering-b", cx));
    let after = 20. * peak(&mut output).log10();
    // Ten decibels apart without the match.
    assert!((before + 43.).abs() <= 0.5, "{before}");
    assert!((after - before).abs() <= 0.5, "{after}");
    act(cx, h, |w, cx| w.click("mastering-a", cx));
    assert!(listening(cx, h, &view));
    assert_eq!(generation(cx), first);
}

#[gpui_kit::test]
async fn listening_to_mastering_and_to_the_reference_take_turns(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, _) = open_mastered(cx, dir.path()).await;
    act(cx, h, |w, cx| w.click("analysis", cx));
    add_reference(cx, h, &loud(dir.path(), "Loud.wav"));
    act(cx, h, |w, cx| w.click("reference-listen", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(label(w, "reference-listen"), "Stop");
        w.click("mastering", cx);
    });
    listen(cx, h);
    assert!(listening(cx, h, &view));
    act(cx, h, |w, cx| w.click("analysis", cx));
    act(cx, h, |w, cx| {
        assert_eq!(label(w, "reference-listen"), "Listen");
        w.click("reference-listen", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(label(w, "reference-listen"), "Stop");
        w.click("mastering", cx);
    });
    act(cx, h, |w, _| {
        assert_eq!(label(w, "mastering-listen"), "Listen");
    });
}

#[gpui_kit::test]
async fn mastering_stops_being_heard_after_an_edit_space_or_panic(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output, _) = open_mastered(cx, dir.path()).await;
    listen(cx, h);
    assert!(listening(cx, h, &view));
    set(cx, h, &view, limiter(GAIN), 3.);
    assert!(!listening(cx, h, &view));

    listen(cx, h);
    assert!(listening(cx, h, &view));
    act(cx, h, |w, cx| {
        view.read(cx).focus.clone().focus(w, cx);
        w.press("space", cx);
    });
    assert!(!listening(cx, h, &view));
    cx.update(|cx| assert!(!view.read(cx).transport.playing));

    listen(cx, h);
    assert!(listening(cx, h, &view));
    act(cx, h, |w, cx| w.press("ctrl-shift-.", cx));
    act(cx, h, |w, cx| {
        assert!(!view.read(cx).audition_playing());
        assert_eq!(
            label(w, "mastering-listen-blocked"),
            "Resume output before listening."
        );
        assert_eq!(w.find("mastering-listen").disabled(), Some(true));
        w.click("resume-output", cx);
    });
    cx.run_until_parked();
    assert!(!listening(cx, h, &view));
    assert_eq!(render(&mut output, 4800), 0.);

    listen(cx, h);
    assert!(listening(cx, h, &view));
    act(cx, h, |w, cx| w.click(ON, cx));
    act(cx, h, |w, cx| {
        assert!(!view.read(cx).audition_playing());
        assert_eq!(
            label(w, "mastering-listen-blocked"),
            m::NEEDS_ON.in_locale(Locale::En)
        );
        assert_eq!(w.find("mastering-listen").disabled(), Some(true));
    });
}

#[gpui_kit::test]
async fn mastering_is_not_heard_without_a_loudness_match(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output, track) = open_mastered(cx, dir.path()).await;
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.execute(Command::Mute(track), w, cx));
    });
    listen(cx, h);
    assert!(!listening(cx, h, &view));
    assert_eq!(render(&mut output, 4800), 0.);
    act(cx, h, |w, _| {
        assert_eq!(
            label(w, "mastering-loudness-match"),
            reference::UNMATCHED.in_locale(Locale::En)
        );
    });
}

#[gpui_kit::test]
async fn listening_without_a_loop_stops_thirty_seconds_from_the_playhead(cx: &mut TestAppContext) {
    use foil_project::time::{TICKS_PER_SECOND, Time};
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_manual(cx).await;
    let song = super::analysis::write_frames(
        dir.path(),
        "Long.wav",
        &super::analysis::sine(-30.).repeat(5),
    );
    import_tracks(cx, h, &view, &[song]);
    act(cx, h, |w, cx| {
        w.click("mastering", cx);
        w.click(ON, cx);
        view.update(cx, |app, cx| app.seek(8., cx));
    });
    let range = cx.update(|cx| view.read(cx).mastering_listening_range().unwrap());
    assert_eq!(
        range,
        Time::from_ticks(4 * TICKS_PER_SECOND)..Time::from_ticks(34 * TICKS_PER_SECOND)
    );
}

#[gpui_kit::test]
async fn an_active_loop_is_heard_and_otherwise_what_follows_the_playhead(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output, _) = open_mastered(cx, dir.path()).await;
    // A loop from the second to the fourth second, which is off, and the playhead at the fourth.
    act(cx, h, |_, cx| {
        view.update(cx, |app, cx| {
            app.set_audio_loop_beats(4., 8., cx);
            app.seek(8., cx);
        });
    });
    for (looping, seconds) in [(false, 4), (true, 2)] {
        if looping {
            act(cx, h, |w, cx| w.click("loop", cx));
        }
        listen(cx, h);
        render(&mut output, 48_000 * seconds - 48_000 / 5);
        advance_meter(cx);
        assert!(listening(cx, h, &view), "{looping}");
        render(&mut output, 48_000 / 2);
        advance_meter(cx);
        assert!(!listening(cx, h, &view), "{looping}");
    }
}
