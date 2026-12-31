//! Vocal pitch correction through its real controls. The microphone sings a sine and the pitch of
//! the manual output says which scale, key and engine are heard.

use foil_audio::plugin::ParameterInfo;
use foil_project::session::{
    live::{PitchEngine, PitchScale, PitchSettings, ScaleKind},
    storage::live::LiveFile,
};

use super::{
    rack::{add_external, cue_under_focus, preset_of, tall, type_value},
    *,
};

/// Long enough for a new setting to be prepared and for the corrector to lock.
const SING: usize = 400;
/// The part of a sung stretch that is measured: its last half second.
const MEASURED: usize = RATE as usize / 2;

/// Feeds the microphone a sine of `hz` and renders, returning the left channel.
fn sing(rig: &mut Rig, cx: &mut TestAppContext, hz: f64) -> Vec<f32> {
    let mut heard = Vec::with_capacity(SING * BLOCK);
    let mut out = [0.; BLOCK * 2];
    for _ in 0..SING {
        rig.settle(cx);
        let block: [f32; BLOCK] = std::array::from_fn(|i| {
            let t = (rig.captured + i as u64) as f64 / f64::from(RATE);
            (0.2 * (std::f64::consts::TAU * hz * t).sin()) as f32
        });
        let capture_ns = rig.captured * 1_000_000_000 / u64::from(RATE);
        rig.output.capture_at(&block, 1, capture_ns);
        rig.captured += BLOCK as u64;
        rig.output.render(&mut out, 2);
        heard.extend(out.iter().step_by(2));
    }
    rig.settle(cx);
    heard
}

/// The pitch between the first and last rising zero crossing.
fn frequency(samples: &[f32]) -> f64 {
    let crossings: Vec<f64> = samples
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| pair[0] < 0. && pair[1] >= 0.)
        .map(|(i, pair)| i as f64 + f64::from(-pair[0]) / f64::from(pair[1] - pair[0]))
        .collect();
    let (Some(first), Some(last)) = (crossings.first(), crossings.last()) else {
        return 0.;
    };
    (crossings.len() - 1) as f64 * f64::from(RATE) / (last - first)
}

/// Sings `hz` and expects `expected` out of the speakers.
#[track_caller]
fn sings(rig: &mut Rig, cx: &mut TestAppContext, hz: f64, expected: f64) {
    let heard = sing(rig, cx, hz);
    let heard = frequency(&heard[heard.len() - MEASURED..]);
    let cents = 1200. * (heard / expected).log2();
    assert!(
        cents.abs() < 8.,
        "sang {hz} Hz, expected {expected} Hz, heard {heard} Hz"
    );
}

/// The pitch settings of the scene that is playing.
fn playing(rig: &Rig, cx: &mut TestAppContext) -> PitchSettings {
    rig.read(cx, |app, _| app.live.active.as_ref().unwrap().scene.pitch)
}

fn engine(rig: &Rig, cx: &mut TestAppContext, song: SongId) -> PitchEngine {
    preset_of(rig, cx, song).pitch().clone()
}

/// Opens the panel unless it is open already.
fn open_panel(rig: &Rig, cx: &mut TestAppContext) {
    if act(cx, rig.h, |w, _| w.try_find("live-pitch-engine").is_none()) {
        rig.click(cx, "live-pitch");
    }
}

/// Puts Foil's corrector on the cued song and leaves the panel open.
fn use_built_in(rig: &mut Rig, cx: &mut TestAppContext, song: SongId) {
    open_panel(rig, cx);
    choose(cx, rig.h, "live-pitch-engine", "Foil built-in");
    rig.click(cx, "live-pitch-apply");
    for _ in 0..64 {
        rig.run(cx, 1);
        if rig.read(cx, |app, _| app.live.pending.is_none())
            && engine(rig, cx, song) == PitchEngine::BuiltIn
        {
            return;
        }
    }
    panic!("the built-in corrector was never prepared");
}

/// A cued song with the built-in corrector hard on the chromatic-or-song scale, and the mic open.
async fn corrected_song(cx: &mut TestAppContext, dir: &Path) -> (Rig, SongId, SongId) {
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir).await;
    tall(cx, &rig);
    rig.cue(cx, a);
    use_built_in(&mut rig, cx, a);
    rig.click(cx, "live-pitch-enable");
    rig.click(cx, "live-pitch-hard");
    rig.mic_on(cx);
    (rig, a, b)
}

async fn save_set(rig: &mut Rig, cx: &mut TestAppContext) {
    rig.key(cx, SECONDARY_S);
    let view = rig.view.clone();
    cx.wait_for(rig.h, TIMEOUT, |_, cx| {
        let live = &view.read(cx).live;
        !live.busy() && !live.dirty()
    })
    .await;
}

async fn close_and_open(rig: &mut Rig, cx: &mut TestAppContext, path: PathBuf) {
    choose(cx, rig.h, "live-file", "Close set");
    let view = rig.view.clone();
    cx.wait_for(rig.h, TIMEOUT, |_, cx| {
        view.read(cx).live.document.is_none()
    })
    .await;
    rig.click(cx, "live-open");
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|_| Some(vec![path]));
    cx.wait_for(rig.h, TIMEOUT, |_, cx| {
        let live = &view.read(cx).live;
        live.document.is_some() && !live.busy()
    })
    .await;
}

fn set_path(rig: &Rig, cx: &mut TestAppContext) -> PathBuf {
    rig.read(cx, |app, _| {
        app.live.document.as_ref().unwrap().path.clone()
    })
}

#[gpui_kit::test]
async fn live_pitch_correction_is_heard_and_bypass_and_reference_change_it(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (mut rig, _, _) = corrected_song(cx, dir.path()).await;
    choose(cx, rig.h, "live-pitch-scale", "Chromatic");
    sings(&mut rig, cx, 430., 440.);

    rig.click(cx, "live-pitch-enable");
    sings(&mut rig, cx, 430., 430.);
    rig.click(cx, "live-pitch-enable");
    sings(&mut rig, cx, 430., 440.);

    let revision = rig.revision(cx);
    rig.click(cx, "live-pitch-tone");
    type_value(&rig, cx, "live-value-pitch-reference_tenths_hz", "440.1");
    act(cx, rig.h, |w, cx| w.press("enter", cx));
    assert_eq!(playing(&rig, cx).reference_tenths_hz, 4401);
    type_value(&rig, cx, "live-value-pitch-reference_tenths_hz", "500");
    act(cx, rig.h, |w, cx| w.press("enter", cx));
    assert_eq!(playing(&rig, cx).reference_tenths_hz, 4401);
    type_value(&rig, cx, "live-value-pitch-reference_tenths_hz", "442");
    act(cx, rig.h, |w, cx| w.press("enter", cx));
    sings(&mut rig, cx, 430., 442.);
    rig.click(cx, "live-pitch-notes");
    choose(cx, rig.h, "live-pitch-note-9", "Bypass");
    sings(&mut rig, cx, 430., 430.);
    rig.click(cx, "live-pitch-clear-notes");
    sings(&mut rig, cx, 430., 442.);
    rig.click(cx, "live-pitch-vibrato");
    choose(cx, rig.h, "live-pitch-vibrato-shape", "Sine");
    type_value(&rig, cx, "live-value-pitch-vibrato_rate_tenths_hz", "6.3");
    act(cx, rig.h, |w, cx| w.press("enter", cx));
    assert_eq!(playing(&rig, cx).vibrato.rate_tenths_hz, 63);
    assert_eq!(
        rig.revision(cx),
        revision,
        "performing does not edit the set"
    );
}

#[gpui_kit::test]
async fn live_pitch_without_a_song_key_passes_the_voice_until_a_scale_is_chosen(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    // A constant backing has no key, and the scene follows the song.
    let (mut rig, _, _) = corrected_song(cx, dir.path()).await;
    assert_eq!(playing(&rig, cx).scale, PitchScale::FollowSong);
    sings(&mut rig, cx, 430., 430.);
    choose(cx, rig.h, "live-pitch-scale", "Chromatic");
    sings(&mut rig, cx, 430., 440.);
}

#[gpui_kit::test]
async fn live_pitch_manual_key_moves_with_the_song_and_is_saved_per_scene(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (mut rig, a, _) = corrected_song(cx, dir.path()).await;
    choose(cx, rig.h, "live-pitch-scale", "Choose key");
    choose(cx, rig.h, "live-pitch-root", "C");
    choose(cx, rig.h, "live-pitch-scale-kind", "Major");
    let manual = PitchScale::Manual {
        root: 0,
        scale: ScaleKind::Major,
    };
    assert_eq!(playing(&rig, cx).scale, manual);
    // Just above F4: F in C major.
    sings(&mut rig, cx, 355., 349.23);

    // Two semitones up the same setting means D major, where F sharp is nearest.
    rig.click(cx, "live-transpose-up");
    rig.wait_cued(cx, a);
    rig.click(cx, "live-transpose-up");
    rig.wait_cued(cx, a);
    assert_eq!(
        playing(&rig, cx).scale,
        manual,
        "stored in the original key"
    );
    sings(&mut rig, cx, 355., 369.99);

    let first = preset_of(&rig, cx, a).initial_scene();
    rig.click(cx, "live-pitch-save");
    assert!(preset_of(&rig, cx, a).scene(first).unwrap().pitch.enabled);
    rig.click(cx, "live-scene-new");
    act(cx, rig.h, |w, cx| w.input("Chorus", cx));
    rig.click(cx, "live-scene-name-save");
    choose(cx, rig.h, "live-pitch-scale", "Chromatic");
    rig.click(cx, "live-pitch-save");
    // F4 and a bit is its own semitone when every note is a target.
    sings(&mut rig, cx, 355., 349.23);
    rig.click(cx, &format!("live-scene-{}", first.0));
    assert_eq!(playing(&rig, cx).scale, manual);
    sings(&mut rig, cx, 355., 369.99);

    let saved = preset_of(&rig, cx, a);
    let path = set_path(&rig, cx);
    rig.click(cx, "live-mic");
    rig.hears(cx, 0.);
    save_set(&mut rig, cx).await;
    close_and_open(&mut rig, cx, path).await;
    let reopened = preset_of(&rig, cx, a);
    assert_eq!(reopened.pitch(), &PitchEngine::BuiltIn);
    assert_eq!(reopened.scenes(), saved.scenes());
    let scales: Vec<_> = reopened
        .scenes()
        .iter()
        .map(|scene| scene.pitch.scale)
        .collect();
    assert_eq!(scales, [manual, PitchScale::Chromatic]);
}

#[gpui_kit::test]
async fn live_pitch_typed_value_stays_with_the_song_it_was_typed_for(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir.path()).await;
    tall(cx, &rig);
    rig.cue(cx, a);
    use_built_in(&mut rig, cx, a);
    let saved = preset_of(&rig, cx, a);

    type_value(&rig, cx, "live-value-pitch-retune_ms", "200");
    cue_under_focus(&mut rig, cx, b);
    let view = rig.view.clone();
    act(cx, rig.h, |w, cx| {
        view.read(cx).live.focus.clone().focus(w, cx);
    });
    act(cx, rig.h, |_, _| {});
    assert_eq!(
        playing(&rig, cx).retune_ms,
        PitchSettings::default().retune_ms
    );
    assert_eq!(preset_of(&rig, cx, a), saved);
    assert_eq!(engine(&rig, cx, b), PitchEngine::None);
}

#[gpui_kit::test]
async fn live_pitch_escape_closes_one_layer_at_a_time_and_panic_beats_composition(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, _) = rig.two_songs(cx, dir.path()).await;
    tall(cx, &rig);
    rig.cue(cx, a);
    use_built_in(&mut rig, cx, a);
    rig.click(cx, "live-pitch");
    let latched = |app: &FoilApp, _: &App| app.audio.as_ref().unwrap().status.panic_latched;
    let compose = |w: &mut Window, cx: &mut App| {
        let Some(AnyInputState::Input(input)) = w.focused_input(cx) else {
            panic!("the numeric field is focused");
        };
        let bounds = w.find("live-value-pitch-retune_ms").bounds();
        TestInput::new(ElementInputHandler::new(bounds, input.clone()), w).compose_text(
            None,
            "한",
            Some(1..1),
            cx,
        );
        assert!(input.read(cx).is_composing());
    };

    act(cx, rig.h, |w, cx| {
        tab_to(w, cx, "live-pitch");
        w.press("enter", cx);
    });
    choose(cx, rig.h, "live-pitch-scale", "Chromatic");
    act(cx, rig.h, |w, cx| w.click("live-pitch-notes", cx));
    act(cx, rig.h, |w, cx| w.click("live-pitch-note-0", cx));
    act(cx, rig.h, |w, cx| {
        assert!(w.try_find("popup-menu").is_some());
        w.press("escape", cx);
    });
    cx.run_until_parked();
    act(cx, rig.h, |w, _| {
        assert!(w.try_find("popup-menu").is_none());
        assert!(w.try_find("live-pitch-note-0").is_some(), "one layer");
    });

    rig.click(cx, "live-pitch-main");
    act(cx, rig.h, |w, cx| {
        w.click("live-value-pitch-retune_ms", cx);
        compose(w, cx);
        w.press("escape", cx);
    });
    cx.run_until_parked();
    act(cx, rig.h, |w, cx| {
        assert!(w.try_find("live-pitch-engine").is_some(), "one layer");
        w.press("escape", cx);
    });
    cx.run_until_parked();
    act(cx, rig.h, |w, _| {
        assert!(w.try_find("live-pitch-engine").is_none());
        assert_eq!(w.find("live-pitch").focused(), Some(true));
    });
    rig.settle(cx);
    assert!(!rig.read(cx, latched));

    rig.click(cx, "live-pitch");
    act(cx, rig.h, |w, cx| {
        w.click("live-value-pitch-retune_ms", cx);
        compose(w, cx);
        w.press("ctrl-shift-.", cx);
    });
    rig.settle(cx);
    assert!(rig.read(cx, latched));
}

#[gpui_kit::test]
async fn live_pitch_on_a_read_only_set_plays_but_cannot_edit_the_document(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, _) = rig.two_songs(cx, dir.path()).await;
    tall(cx, &rig);
    rig.cue(cx, a);
    use_built_in(&mut rig, cx, a);
    let path = set_path(&rig, cx);
    save_set(&mut rig, cx).await;
    choose(cx, rig.h, "live-file", "Close set");
    let view = rig.view.clone();
    cx.wait_for(rig.h, TIMEOUT, |_, cx| {
        view.read(cx).live.document.is_none()
    })
    .await;
    // Another holder of the set makes this window's copy read-only.
    let _lock = LiveFile::open(&path).unwrap();
    rig.click(cx, "live-open");
    cx.simulate_path_prompt_response(|_| Some(vec![path]));
    cx.wait_for(rig.h, TIMEOUT, |_, cx| {
        let live = &view.read(cx).live;
        live.document.is_some() && !live.busy()
    })
    .await;
    assert!(rig.read(cx, |app, _| app.live.set().unwrap().is_read_only()));

    rig.cue(cx, a);
    open_panel(&rig, cx);
    let revision = rig.revision(cx);
    rig.click(cx, "live-pitch-enable");
    rig.click(cx, "live-pitch-hard");
    choose(cx, rig.h, "live-pitch-scale", "Chromatic");
    rig.mic_on(cx);
    sings(&mut rig, cx, 430., 440.);
    act(cx, rig.h, |w, _| {
        assert_eq!(w.find("live-pitch-save").disabled(), Some(true));
        assert_eq!(w.find("live-pitch-engine").disabled(), Some(true));
    });
    assert_eq!(rig.revision(cx), revision);
}

#[gpui_kit::test]
async fn live_pitch_external_parameters_are_connected_only_when_applied(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir.path()).await;
    tall(cx, &rig);
    let slot = add_external(&mut rig, cx, b);
    rig.cue(cx, a);
    // A song that is not loaded needs neither the plug-in nor its approval to be set up.
    rig.row_action(cx, b, "Song settings");
    open_panel(&rig, cx);
    choose(cx, rig.h, "live-pitch-engine", "External: Gone");
    rig.click(cx, "live-pitch-apply");
    let manual = PitchEngine::External {
        slot,
        bindings: [].into(),
    };
    assert_eq!(engine(&rig, cx, b), manual);
    act(cx, rig.h, |w, _| {
        assert_eq!(w.find("live-pitch-map").disabled(), Some(true));
        assert_eq!(w.find("live-pitch-window").disabled(), Some(true));
    });

    let begin = |rig: &Rig, cx: &mut TestAppContext| {
        let (send, receive) = async_channel::bounded(1);
        cx.update(|cx| {
            rig.view.update(cx, |app, cx| {
                app.stage_live_pitch_parameters(receive);
                cx.notify();
            })
        });
        rig.click(cx, "live-pitch-map");
        send
    };
    let parameter = || ParameterInfo {
        address: 7,
        name: "Strength".into(),
        group: String::new(),
        unit: "%".into(),
        unit_id: 0,
        minimum: 0.,
        maximum: 1.,
        step: None,
        writable: true,
        automatable: true,
        value: Some(0.5),
    };
    let first = begin(&rig, cx);
    assert!(rig.read(cx, |app, _| app.live.busy()));
    rig.click(cx, "live-pitch-map-cancel");
    let next = begin(&rig, cx);
    // The cancelled request completes after a newer one has started.
    match first.try_send(vec![ParameterInfo {
        address: 99,
        ..parameter()
    }]) {
        Ok(()) | Err(async_channel::TrySendError::Closed(_)) => {}
        Err(async_channel::TrySendError::Full(_)) => panic!("duplicate parameter reply"),
    }
    cx.run_until_parked();
    assert!(rig.read(cx, |app, _| app.live.busy()));
    act(cx, rig.h, |w, _| {
        assert!(w.try_find("live-pitch-map-role").is_none())
    });
    next.try_send(vec![parameter()]).unwrap();
    cx.run_until_parked();
    let query = |rig: &Rig, cx: &mut TestAppContext| {
        begin(rig, cx).try_send(vec![parameter()]).unwrap();
        cx.run_until_parked();
    };
    let connect = |rig: &Rig, cx: &mut TestAppContext| {
        choose(cx, rig.h, "live-pitch-map-role", "Amount");
        act(cx, rig.h, |w, cx| {
            w.click(("live-pitch-map-param", 7_u64), cx);
            for (index, text) in [(0_u64, "0.2"), (1, "0.8")] {
                w.click(("live-pitch-map-value", index), cx);
                w.press(
                    if cfg!(target_os = "macos") {
                        "cmd-a"
                    } else {
                        "ctrl-a"
                    },
                    cx,
                );
                w.input(text, cx);
            }
        });
        rig.click(cx, "live-pitch-map-set");
    };

    connect(&rig, cx);
    rig.click(cx, "live-pitch-map-cancel");
    assert_eq!(
        engine(&rig, cx, b),
        manual,
        "a cancelled draft changes nothing"
    );

    // Looking at another preset drops the draft.
    query(&rig, cx);
    connect(&rig, cx);
    rig.click(cx, "live-rack-done");
    act(cx, rig.h, |w, _| {
        assert!(w.try_find("live-pitch-map-apply").is_none());
    });
    assert_eq!(engine(&rig, cx, b), manual);

    rig.row_action(cx, b, "Song settings");
    open_panel(&rig, cx);
    query(&rig, cx);
    connect(&rig, cx);
    rig.click(cx, "live-pitch-map-apply");
    let PitchEngine::External { bindings, .. } = engine(&rig, cx, b) else {
        panic!("the external engine stays selected");
    };
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].address(), 7);
    assert_eq!(bindings[0].values(), &[Some(0.2), Some(0.8)]);
}

#[gpui_kit::test]
async fn live_pitch_engine_change_without_an_output_keeps_the_old_rack(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (song, _) = rig.two_songs(cx, dir.path()).await;
    tall(cx, &rig);
    rig.cue(cx, song);
    use_built_in(&mut rig, cx, song);
    let revision = rig.revision(cx);
    choose(cx, rig.h, "live-pitch-engine", "None");
    cx.update(|cx| rig.view.update(cx, |app, cx| app.live_output_lost(cx)));
    rig.click(cx, "live-pitch-apply");
    assert_eq!(engine(&rig, cx, song), PitchEngine::BuiltIn);
    assert_eq!(rig.revision(cx), revision);
    assert!(rig.read(cx, |app, _| !app.live.notice.is_empty()));
    act(cx, rig.h, |w, _| {
        assert!(w.try_find("live-pitch-cancel").is_some())
    });
}

#[gpui_kit::test]
async fn live_pitch_panel_fits_and_keeps_the_safety_controls_in_reach(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, _) = rig.two_songs(cx, dir.path()).await;
    tall(cx, &rig);
    rig.cue(cx, a);
    use_built_in(&mut rig, cx, a);

    for locale in ["en-US", "ko-KR"] {
        set_locale(cx, locale);
        for dark in [false, true] {
            cx.update(|cx| crate::theme::change(dark, None, cx));
            for (width, height) in [(640., 480.), (1280., 800.)] {
                cx.simulate_window_resize(rig.h, size(px(width), px(height)));
                cx.run_until_parked();
                if width < 768. {
                    rig.click(cx, "live-tab-vocal");
                }
                for tab in [
                    "live-pitch-main",
                    "live-pitch-notes",
                    "live-pitch-tone",
                    "live-pitch-vibrato",
                ] {
                    // The panel scrolls with the rack, so bring its tabs into view first.
                    act(cx, rig.h, |w, cx| {
                        let region = if width < 768. {
                            "live-vocal-region"
                        } else {
                            "live-rack-region"
                        };
                        if !w.find(tab).visible() {
                            w.scroll(region, ScrollDelta::Pixels(point(px(0.), px(-4000.))), cx);
                            w.render_frame(cx);
                            let delta = w.find(region).bounds().top() - w.find(tab).bounds().top();
                            w.scroll(region, ScrollDelta::Pixels(point(px(0.), delta)), cx);
                        }
                        w.render_frame(cx);
                        w.click(tab, cx);
                    });
                    act(cx, rig.h, |w, _| {
                        let viewport = w.viewport_size();
                        for id in [
                            "live-pitch",
                            "live-pitch-enable",
                            "live-pitch-engine",
                            "live-pitch-save",
                            tab,
                        ] {
                            let bounds = w.find(id).bounds();
                            assert!(
                                bounds.left() >= px(0.) && bounds.right() <= viewport.width,
                                "{id} is clipped at {width}x{height} {locale}: {bounds:?}"
                            );
                        }
                        for id in [
                            "live-play",
                            "live-mic",
                            "live-talk",
                            "live-fx",
                            "live-panic",
                        ] {
                            assert_inside(w, id);
                        }
                    });
                }
            }
        }
    }
}
