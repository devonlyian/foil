use foil_audio::{AuditionSide, AuditionStatus};
use foil_dsp::loudness::LoudnessMeter;
use foil_project::{
    review::music::{ChannelProperty, MusicChangeKey},
    session::{
        DeviceId, Session,
        effects::BuiltInEffect,
        effects::MASTERING_LIMITER,
        routing::{AuKey, PluginKey, PluginState, RoutingOp},
        versions::CheckpointId,
    },
    time::{TICKS_PER_SECOND, Time},
};

use super::{
    analysis::{ANALYSIS, analyze, import_tracks, sine, steady, write_frames},
    comparison::{compare, snapshot},
    effects::editor_event,
    music_workflow::{branch_from_original, switch_branch},
    reference::{add_reference, loud},
    *,
};
use crate::{
    comparison::music_id,
    document::RecoveryDir,
    messages::{Locale, analysis, mastering as m, reference},
};

pub(super) mod matching;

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
async fn compact_master_keeps_the_level_and_opens_mastering_without_toggling_it(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, _) = open_mastered(cx, dir.path()).await;
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    let before = edits(cx, &view);
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        for id in [
            "mix-mastering",
            "readout-strip-master-gain",
            "mix-peak-Master",
        ] {
            assert_inside(w, id);
        }
        assert_eq!(label(w, "mix-mastering"), m::STRIP_ON.in_locale(Locale::En));
        w.click("mix-mastering", cx);
        assert_eq!(w.find(ON).checked(), Some(true));
    });
    assert_eq!(edits(cx, &view), before);
}

#[gpui_kit::test]
async fn analysis_and_the_reference_measure_what_leaves_mastering(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, track) = open_mastered(cx, dir.path()).await;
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

    // The values shown follow the selection, the reference stays with what leaves mastering.
    let name = cx.update(|cx| {
        let channel = view.read(cx).session.channel(track).unwrap();
        channel.name().to_owned()
    });
    act(cx, h, |w, cx| tab_to(w, cx, "analysis-channels"));
    for (ix, title) in [(1_usize, "Master"), (2, name.as_str()), (0, "Mastering")] {
        act(cx, h, |w, cx| {
            assert_inside(w, ("analysis-row", ix));
            w.click(("analysis-row", ix), cx);
        });
        act(cx, h, |w, _| {
            assert_eq!(label(w, "analysis-title"), title);
            assert_eq!(
                label(w, "reference-integrated"),
                "Integrated: mix −33.0 LUFS, reference −23.0 LUFS"
            );
        });
    }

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

    // The row that stood for mastering is gone, and the keys move within what is left.
    act(cx, h, |w, cx| {
        assert_eq!(w.find(("analysis-row", 0_usize)).selected(), Some(true));
        tab_to(w, cx, "analysis-channels");
    });
    for (key, title) in [
        ("end", name.as_str()),
        ("home", "Master"),
        ("down", name.as_str()),
        ("down", name.as_str()),
        ("up", "Master"),
        ("up", "Master"),
    ] {
        act(cx, h, |w, cx| w.press(key, cx));
        act(cx, h, |w, _| {
            assert_eq!(label(w, "analysis-title"), title, "{key}");
            assert_eq!(
                label(w, "reference-integrated"),
                "Integrated: mix −43.0 LUFS, reference −23.0 LUFS"
            );
        });
    }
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

/// Compares the working copy with a checkpoint and goes to one of the changes.
async fn locate_change(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    before: CheckpointId,
    property: ChannelProperty,
    shown: &str,
) {
    let key = MusicChangeKey::Channel(ChannelId::Mastering, property);
    let locate = music_id("music-locate", key);
    act(cx, h, |w, cx| w.click("history", cx));
    act(cx, h, |w, cx| compare(w, cx, before));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find(locate.clone()).is_some())
        .await;
    act(cx, h, |w, cx| {
        assert!(w.try_find(ON).is_none());
        w.click(locate.clone(), cx);
    });
    act(cx, h, |w, _| {
        assert!(w.find(ON).visible(), "{property:?}");
        assert!(
            w.find(SharedString::from(shown.to_owned())).visible(),
            "{property:?}"
        );
    });
    act(cx, h, |w, cx| w.click("history", cx));
    act(cx, h, |w, cx| w.click("music-comparison-close", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| w.click("mastering", cx));
}

#[gpui_kit::test]
async fn a_mastering_change_in_the_history_comparison_opens_the_panel(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    // Room for every checkpoint of this test.
    cx.simulate_window_resize(h, size(px(1280.), px(1200.)));
    import_tracks(cx, h, &view, &[steady(dir.path(), "Song.wav")]);
    choose_view(cx, h, "History").await;
    let checkpoint =
        |cx: &mut TestAppContext| act(cx, h, |_, cx| view.update(cx, |app, _| snapshot(app)));
    let limiter_row = format!(
        "mastering-device-Mastering-{:?}",
        DeviceId::Plugin(MASTERING_LIMITER)
    );

    let before = checkpoint(cx);
    act(cx, h, |w, cx| w.click("mastering", cx));
    act(cx, h, |w, cx| w.click(ON, cx));
    cx.run_until_parked();
    locate_change(cx, h, before, ChannelProperty::Presence, &limiter_row).await;

    // A bypassed plug-in, whose editor can report edits without being hosted.
    let external = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let unit = PluginState::new(
                PluginKey::AudioUnit {
                    component: AuKey::new(
                        u32::from_be_bytes(*b"aufx"),
                        u32::from_be_bytes(*b"lpas"),
                        u32::from_be_bytes(*b"appl"),
                    ),
                    version: 1,
                },
                "Editor filter",
                std::sync::Arc::from([]),
            );
            app.routing_edit(
                RoutingOp::Insert {
                    channel: ChannelId::Mastering,
                    index: 0,
                    unit,
                },
                w,
                cx,
            );
            let device = app.session.mastering().unwrap().inserts()[0];
            app.execute(Command::Bypass(ChannelId::Mastering, device), w, cx);
            device
        })
    });
    let external_row = format!("mastering-device-Mastering-{external:?}");

    let before = checkpoint(cx);
    choose(cx, h, ADD_EFFECT, "EQ · Foil");
    cx.run_until_parked();
    locate_change(cx, h, before, ChannelProperty::Inserts, &external_row).await;

    let before = checkpoint(cx);
    set(cx, h, &view, limiter(GAIN), 3.);
    let property = ChannelProperty::InsertState(DeviceId::Plugin(MASTERING_LIMITER));
    locate_change(cx, h, before, property, &limiter_row).await;

    let before = checkpoint(cx);
    editor_event(cx, h, &view, external, b"turned");
    cx.update(|cx| {
        let state = view.read(cx).session.plugin_state(external).unwrap();
        assert_eq!(state.state().as_ref(), b"turned");
    });
    let property = ChannelProperty::InsertState(external);
    locate_change(cx, h, before, property, &external_row).await;

    let before = checkpoint(cx);
    set(cx, h, &view, Param::MasteringTarget, -9.);
    let property = ChannelProperty::Value(Param::MasteringTarget);
    locate_change(cx, h, before, property, TARGET).await;

    let before = checkpoint(cx);
    act(cx, h, |w, cx| w.click(ON, cx));
    cx.run_until_parked();
    locate_change(cx, h, before, ChannelProperty::Active, &limiter_row).await;
    act(cx, h, |w, _| assert_eq!(w.find(ON).checked(), Some(false)));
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
    for &(width, height) in SUPPORTED_SIZES {
        cx.simulate_window_resize(h, size(px(width), px(height)));
        act(cx, h, show_browser);
        // A side column can be narrowed. A band or a replaced workspace has one size.
        act(cx, h, |w, cx| {
            if let Some(handle) = w.try_find("resize-side") {
                let from = handle.bounds().center();
                w.drag(from, point(w.viewport_size().width, from.y), cx);
            }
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
                    assert!(
                        bounds.left() >= right,
                        "{id} overlaps the tab before it at {width}×{height} in {locale}"
                    );
                    right = bounds.right();
                }
            });
        }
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

/// The status of what is heard, once the view has caught up with the output.
fn audition(cx: &mut TestAppContext, view: &Entity<FoilApp>) -> Option<AuditionStatus> {
    advance_meter(cx);
    cx.update(|cx| {
        let audio = view.read(cx).audio.as_ref().unwrap();
        audio.status.audition.clone()
    })
}

/// Appends the next `frames` of the output's left side.
fn capture(output: &mut ManualOutput, heard: &mut Vec<f32>, frames: usize) {
    let mut block = [0.; 1024];
    for start in (0..frames).step_by(512) {
        pump(output);
        let block = &mut block[..(frames - start).min(512) * 2];
        output.render(block, 2);
        heard.extend(block.as_chunks::<2>().0.iter().map(|&[left, _]| left));
    }
}

/// The amplitude of one tone in a whole number of its periods.
fn amplitude(samples: &[f32], hz: f64) -> f64 {
    let (mut sin, mut cos) = (0., 0.);
    for (frame, &sample) in samples.iter().enumerate() {
        let (s, c) = (std::f64::consts::TAU * hz * frame as f64 / 48_000.).sin_cos();
        sin += s * f64::from(sample);
        cos += c * f64::from(sample);
    }
    2. * sin.hypot(cos) / samples.len() as f64
}

fn loudness(samples: &[f32]) -> f64 {
    let frames: Vec<f32> = samples.iter().flat_map(|&sample| [sample; 2]).collect();
    let mut meter = LoudnessMeter::new(48_000).unwrap();
    meter.add_frames(&frames).unwrap();
    meter.finish().unwrap().integrated_lufs().unwrap()
}

#[gpui_kit::test]
async fn before_and_after_are_heard_at_the_same_loudness(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    // A low and a high tone, of which mastering takes the low one away.
    let song: Vec<[f32; 2]> = (0..8 * 48_000)
        .map(|frame| {
            let at = std::f64::consts::TAU * f64::from(frame) / 48_000.;
            let sample = 0.03 * ((100. * at).sin() + (1_000. * at).sin());
            [sample as f32; 2]
        })
        .collect();
    import_tracks(cx, h, &view, &[write_frames(dir.path(), "Two.wav", &song)]);
    act(cx, h, |w, cx| {
        w.click("mastering", cx);
        w.click(ON, cx);
    });
    cx.run_until_parked();
    choose(cx, h, ADD_EFFECT, "EQ · Foil");
    cx.run_until_parked();
    let DeviceId::Plugin(eq) = inserts(cx, &view)[0] else {
        panic!("a built-in effect");
    };
    // The first band: on, a low cut at 400 Hz with 48 dB per octave.
    for (address, setting) in [(32, 1.), (33, 3.), (34, 400.), (37, 3.)] {
        let parameter = BuiltInEffect::Equalizer.parameter(address).unwrap();
        let param = Param::Effect {
            device: eq,
            parameter,
        };
        set(cx, h, &view, param, setting);
    }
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
    // The output fills its buffer before the first frame.
    let mut heard = Vec::new();
    capture(&mut output, &mut heard, 4096);
    heard.clear();
    let first = audition(cx, &view).unwrap();

    // Each side after its start and the change of sides have settled, in whole periods.
    const SETTLE: usize = 9_600;
    const HEARD: usize = 38_400;
    let mut sides = Vec::new();
    for id in ["mastering-a", "mastering-b", "mastering-a"] {
        act(cx, h, |w, cx| w.click(id, cx));
        capture(&mut output, &mut heard, SETTLE);
        sides.push(heard.len()..heard.len() + HEARD);
        capture(&mut output, &mut heard, HEARD);
    }
    let last = audition(cx, &view).unwrap();
    assert_eq!(last.generation, first.generation);
    // Changing sides neither restarts nor skips.
    assert_eq!(last.offset_frames - first.offset_frames, heard.len() as u64);
    assert!(listening(cx, h, &view));

    let [before, after, again] = [0, 1, 2].map(|ix| &heard[sides[ix].clone()]);
    let (low, high) = (amplitude(before, 100.), amplitude(before, 1_000.));
    assert!((low / high - 1.).abs() < 0.05, "{low} {high}");
    let (low, matched) = (amplitude(after, 100.), amplitude(after, 1_000.));
    assert!(low < 0.02 * matched, "{low} {matched}");
    // What is left has to be louder to make up for the tone that is gone.
    assert!(matched > 1.2 * high, "{matched} {high}");
    let (before_lufs, after_lufs) = (loudness(before), loudness(after));
    assert!(
        (after_lufs - before_lufs).abs() < 0.3,
        "{before_lufs} {after_lufs}"
    );
    // Back before mastering, the tones go on where the song is by now. Both repeat every 480 frames.
    for (ix, &sample) in again.iter().enumerate() {
        let at = sides[2].start + ix;
        let earlier = sides[0].start + (at - sides[0].start) % 480;
        assert!((sample - heard[earlier]).abs() < 1e-4, "frame {at}");
    }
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
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    // Forty seconds.
    let song = write_frames(dir.path(), "Long.wav", &sine(-30.).repeat(5));
    import_tracks(cx, h, &view, &[song]);
    act(cx, h, |w, cx| {
        w.click("mastering", cx);
        w.click(ON, cx);
        view.update(cx, |app, cx| app.seek(8., cx));
    });
    cx.run_until_parked();
    let range = cx.update(|cx| view.read(cx).mastering_listening_range().unwrap());
    assert_eq!(
        range,
        Time::from_ticks(4 * TICKS_PER_SECOND)..Time::from_ticks(34 * TICKS_PER_SECOND)
    );
    listen(cx, h);
    render(&mut output, 30 * 48_000 - 48_000 / 5);
    advance_meter(cx);
    assert!(listening(cx, h, &view));
    render(&mut output, 48_000 / 2);
    advance_meter(cx);
    assert!(!listening(cx, h, &view));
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

#[gpui_kit::test]
async fn each_comparison_keeps_its_own_side_and_repeat(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output, _) = open_mastered(cx, dir.path()).await;
    act(cx, h, |w, cx| {
        w.click("mastering-b", cx);
        w.click("mastering-loop", cx);
        w.click("analysis", cx);
    });
    add_reference(cx, h, &loud(dir.path(), "Loud.wav"));
    act(cx, h, |w, cx| {
        assert_eq!(w.find("reference-a").checked(), Some(true));
        assert_eq!(w.find("reference-b").checked(), Some(false));
        assert_eq!(w.find("reference-loop").checked(), Some(false));
        w.click("reference-listen", cx);
    });
    cx.run_until_parked();
    render(&mut output, 4096);
    assert_eq!(audition(cx, &view).unwrap().side, AuditionSide::A);

    // The other comparison's sides and repeat leave what is heard alone.
    act(cx, h, |w, cx| {
        w.click("mastering", cx);
        w.click("mastering-a", cx);
        w.click("mastering-b", cx);
        w.click("mastering-loop", cx);
        w.click("mastering-loop", cx);
    });
    render(&mut output, 4096);
    let status = audition(cx, &view).unwrap();
    assert_eq!(status.side, AuditionSide::A);
    act(cx, h, |w, cx| {
        assert!(view.read(cx).audition_playing());
        assert_eq!(label(w, "mastering-listen"), "Listen");
        w.click("mastering-listen", cx);
    });
    cx.run_until_parked();
    render(&mut output, 4096);
    let status = audition(cx, &view).unwrap();
    assert_eq!(status.side, AuditionSide::B);
    act(cx, h, |w, cx| {
        w.click("analysis", cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(w.find("reference-a").checked(), Some(true));
        assert_eq!(w.find("reference-loop").checked(), Some(false));
        w.click("reference-b", cx);
        w.click("reference-a", cx);
        w.click("reference-b", cx);
        w.click("reference-loop", cx);
    });
    render(&mut output, 4096);
    assert_eq!(audition(cx, &view).unwrap().side, AuditionSide::B);
    act(cx, h, |w, cx| w.click("reference-a", cx));
    render(&mut output, 4096);
    assert_eq!(audition(cx, &view).unwrap().side, AuditionSide::B);
    act(cx, h, |w, cx| w.click("mastering", cx));
    act(cx, h, |w, _| {
        assert_eq!(w.find("mastering-b").checked(), Some(true));
        assert_eq!(w.find("mastering-loop").checked(), Some(true));
    });

    // With mastering off it cannot be heard, and its controls still reach nothing else.
    act(cx, h, |w, cx| {
        w.click(ON, cx);
        w.click("analysis", cx);
    });
    act(cx, h, |w, cx| w.click("reference-listen", cx));
    cx.run_until_parked();
    render(&mut output, 4096);
    let reference = audition(cx, &view).unwrap();
    assert_eq!(reference.side, AuditionSide::A);
    act(cx, h, |w, cx| w.click("mastering", cx));
    act(cx, h, |w, cx| {
        assert_eq!(w.find("mastering-listen").disabled(), Some(true));
        w.click("mastering-listen", cx);
        w.click("mastering-a", cx);
        w.click("mastering-b", cx);
    });
    cx.run_until_parked();
    render(&mut output, 4096);
    let status = audition(cx, &view).unwrap();
    assert_eq!(status.generation, reference.generation);
    assert_eq!(status.side, AuditionSide::A);
    cx.update(|cx| assert!(view.read(cx).audition_playing()));
}

#[gpui_kit::test]
async fn the_reference_and_mastering_choose_their_passage_apart(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, _) = open_mastered(cx, dir.path()).await;
    act(cx, h, |w, cx| w.click("analysis", cx));
    add_reference(cx, h, &loud(dir.path(), "Loud.wav"));
    // A loop from the second to the fourth second, and the playhead at the start.
    act(cx, h, |_, cx| {
        view.update(cx, |app, cx| app.set_audio_loop_beats(4., 8., cx));
    });
    let seconds = |from, to| {
        Time::from_ticks(from * TICKS_PER_SECOND)..Time::from_ticks(to * TICKS_PER_SECOND)
    };
    let (whole, looped) = (seconds(0, 8), seconds(2, 4));
    for (analysis_loop, repeats) in [(false, false), (true, false), (false, true), (true, true)] {
        act(cx, h, |w, cx| {
            view.update(cx, |app, _| app.analysis.loop_only = analysis_loop);
            if w.find("loop").checked() != Some(repeats) {
                w.click("loop", cx);
            }
        });
        let (reference, mastering) = cx.update(|cx| {
            let app = view.read(cx);
            (
                app.listening_range().unwrap(),
                app.mastering_listening_range().unwrap(),
            )
        });
        let passage = |on: bool| if on { &looped } else { &whole };
        assert_eq!(
            &reference,
            passage(analysis_loop),
            "{analysis_loop} {repeats}"
        );
        assert_eq!(&mastering, passage(repeats), "{analysis_loop} {repeats}");
    }
}

#[gpui_kit::test]
async fn another_project_ends_listening_and_starts_afresh(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    let song = steady(dir.path(), "Song.wav");
    for stage in ["preparing", "prepared", "playing"] {
        import_tracks(cx, h, &view, std::slice::from_ref(&song));
        act(cx, h, |w, cx| {
            if w.try_find(ON).is_none() {
                w.click("mastering", cx);
            }
        });
        act(cx, h, |w, cx| w.click(ON, cx));
        cx.run_until_parked();
        act(cx, h, |w, cx| {
            // Nothing is left of the project before.
            assert_eq!(w.find("mastering-a").checked(), Some(true), "{stage}");
            assert_eq!(w.find("mastering-b").checked(), Some(false), "{stage}");
            assert_eq!(w.find("mastering-loop").checked(), Some(false), "{stage}");
            assert_eq!(label(w, "mastering-listen"), "Listen", "{stage}");
            for id in ["mastering-preparing", "mastering-loudness-match"] {
                assert!(w.try_find(id).is_none(), "{stage}: {id}");
            }
            w.click("mastering-b", cx);
            w.click("mastering-loop", cx);
        });
        if stage != "preparing" {
            listen(cx, h);
            assert!(listening(cx, h, &view));
        }
        if stage == "prepared" {
            act(cx, h, |w, cx| w.click("mastering-listen", cx));
            assert!(!listening(cx, h, &view));
        }
        act(cx, h, |w, cx| {
            if stage == "preparing" {
                w.click("mastering-listen", cx);
                assert!(w.find("mastering-preparing").visible());
            }
            view.update(cx, |app, cx| {
                app.replace_session(Session::empty(), None, w, cx)
            });
        });
        cx.run_until_parked();
        assert!(audition(cx, &view).is_none(), "{stage}");
        cx.update(|cx| assert!(!view.read(cx).audition_playing(), "{stage}"));
        assert_eq!(render(&mut output, 4800), 0., "{stage}");
    }
}

#[gpui_kit::test]
async fn the_keyboard_reaches_each_effect_and_the_limiter(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output, _) = open_mastered(cx, dir.path()).await;
    // More than the smallest window shows at once.
    for _ in 0..4 {
        choose(cx, h, ADD_EFFECT, "EQ · Foil");
        cx.run_until_parked();
    }
    let chain = inserts(cx, &view);
    let limiter = DeviceId::Plugin(MASTERING_LIMITER);
    assert_eq!(chain.len(), 5);
    let control = |key: &str, device: DeviceId| format!("mastering-{key}-Mastering-{device:?}");
    let assert_scrolled_to = |w: &Window, id: &str| {
        assert_inside(w, SharedString::from(id.to_owned()));
        let bounds = w.find(SharedString::from(id.to_owned())).bounds();
        let panel = w.find("mastering-scroll").bounds();
        assert!(
            bounds.top() >= panel.top() && bounds.bottom() <= panel.bottom(),
            "{id} is scrolled away: {bounds:?} in {panel:?}"
        );
    };
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    let mut ids = Vec::new();
    for &device in &chain[..4] {
        ids.extend(["device", "insert-commands", "bypass"].map(|key| control(key, device)));
    }
    ids.push(control("device", limiter));
    // Down the chain, back to its first effect and down once more.
    for id in ids.iter().chain(&ids) {
        act(cx, h, |w, cx| tab_to(w, cx, id));
        act(cx, h, |w, _| assert_scrolled_to(w, id));
    }

    let first = chain[0];
    let commands = control("insert-commands", first);
    act(cx, h, |w, cx| tab_to(w, cx, &commands));
    act(cx, h, |w, cx| w.press("enter", cx));
    act(cx, h, |w, cx| {
        let menu = w.within("popup-menu");
        assert!(menu.find_by_label("Move later").visible());
        w.press("escape", cx);
    });
    let bypass = control("bypass", first);
    act(cx, h, |w, cx| tab_to(w, cx, &bypass));
    act(cx, h, |w, cx| w.press("enter", cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(view.read(cx).session.bypassed(ChannelId::Mastering, first));
        assert_eq!(
            w.find(SharedString::from(bypass.clone())).checked(),
            Some(true)
        );
    });

    let device = control("device", limiter);
    act(cx, h, |w, cx| tab_to(w, cx, &device));
    act(cx, h, |w, cx| w.press("enter", cx));
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(view.read(cx).effect_windows.len(), 1));
}
