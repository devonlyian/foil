use foil_project::{
    review::music::{ChannelProperty, MusicChangeKey, NoteProperty},
    session::{
        automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
        editing::Selection,
        midi::{MidiChange, MidiClipInput, MidiEdit, MidiOp, NoteInput},
        versions::{CheckpointId, VersionFrom, VersionOp, VersionReason},
    },
    time::{MIDI_PPQ, Time},
};

use super::*;
use crate::{comparison::music_id, document::RecoveryDir};

fn snapshot(app: &mut FoilApp) -> CheckpointId {
    let pending = app
        .session
        .prepare_version(VersionOp::Checkpoint {
            label: "Before".into(),
            reason: VersionReason::Manual,
        })
        .unwrap();
    app.session.commit_version(pending).unwrap();
    app.session.versions().current().head().unwrap()
}

fn add_piano(app: &mut FoilApp, w: &mut Window, cx: &mut gpui_kit::Context<FoilApp>) {
    let music = MidiEdit::new(
        &app.session,
        vec![MidiOp::AddTrack {
            name: "Eight bars".into(),
            clips: vec![MidiClipInput::new(
                "Eight bars",
                0,
                32 * MIDI_PPQ,
                vec![NoteInput::new(0, 60, 0, 32 * MIDI_PPQ, 96)],
                Vec::new(),
            )],
        }],
    );
    app.execute(Command::Midi(music), w, cx);
}

fn compare(w: &mut Window, cx: &mut App, id: CheckpointId) {
    w.click(("history-checkpoint-row", id.get()), cx);
    w.click("history-compare-checkpoint", cx);
}

async fn ready(cx: &mut TestAppContext, h: AnyWindowHandle) {
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("audition-match").is_some())
        .await;
}

#[gpui_kit::test]
async fn comparison_history_loop_locate_and_close_restore_the_working_view(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    choose_view(cx, h, "History").await;
    let (before, key, time, viewport) = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            add_piano(app, w, cx);
            let before = snapshot(app);
            let clip = &app.session.clips()[0];
            let Material::Midi(phrase) = clip.material() else {
                unreachable!()
            };
            let note = phrase.notes()[0];
            let id = clip.id();
            app.execute(
                Command::Midi(MidiEdit::new(
                    &app.session,
                    vec![MidiOp::Patch {
                        clip: id,
                        changes: vec![MidiChange::UpdateNote(
                            note.id,
                            NoteInput::new(
                                note.channel,
                                note.pitch,
                                note.start_pulse,
                                note.duration_pulses,
                                70,
                            ),
                        )],
                    }],
                )),
                w,
                cx,
            );
            app.time.locate(16., 24.);
            app.seek(18., cx);
            app.set_audio_loop_beats(4., 8., cx);
            (
                before,
                MusicChangeKey::Note(note.id, NoteProperty::Velocity),
                app.transport.beat,
                app.time.viewport(),
            )
        })
    });
    act(cx, h, |w, cx| {
        w.click("loop", cx);
        compare(w, cx, before);
        assert!(
            w.find("audition-range-a")
                .label()
                .unwrap()
                .contains("2.000–4.000")
        );
    });
    ready(cx, h).await;
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find(music_id("music-locate", key)).is_some()
    })
    .await;
    act(cx, h, |w, cx| {
        w.click(music_id("music-locate", key), cx);
        let app = view.read(cx);
        assert!(app.transport.beat < time);
        assert!(w.find("piano-grid").visible());
        w.click("audition-b", cx);
        assert!(w.find(music_id("compare-mark", key)).visible());
        w.click(music_id("music-check", key), cx);
        assert!(w.try_find(music_id("compare-mark", key)).is_none());
        assert!(w.find(music_id("music-locate", key)).visible());
        w.click(music_id("music-check", key), cx);
        w.click("audition-a", cx);
        assert!(w.try_find(music_id("compare-mark", key)).is_none());
        w.click("audition-loop", cx);
        w.click("audition-listen", cx);
    });
    pump(&mut output);
    let mut samples = [0.; 1024];
    output.render(&mut samples, 2);
    assert!(samples.iter().any(|v| v.abs() > 0.001));
    advance_meter(cx);
    act(cx, h, |w, cx| {
        assert!(!view.read(cx).comparison_heard_b());
        w.click("audition-b", cx);
    });
    output.render(&mut samples, 2);
    advance_meter(cx);
    act(cx, h, |w, cx| {
        assert!(view.read(cx).comparison_heard_b());
        w.click("assistant", cx);
        assert!(view.read(cx).music_audition_playing());
        w.click("history", cx);
        w.click("music-comparison-close", cx);
    });
    act(cx, h, |w, cx| {
        assert!(w.try_find("music-comparison").is_none());
        assert_eq!(w.find("history-compare-checkpoint").focused(), Some(true));
        let app = view.read(cx);
        assert_eq!(app.time.viewport(), viewport);
        assert_eq!(app.transport.beat, time);
        assert!(!app.transport.playing);
    });
}

#[gpui_kit::test]
async fn automation_comparison_locates_the_changed_axis_and_restores_the_prior_lane(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    choose_view(cx, h, "History").await;
    let track = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            add_piano(app, w, cx);
            let track = app.session.clips()[0].channel();
            app.select_channel(track, w, cx);
            track
        })
    });
    let gain = Param::Gain(track);
    let pan = Param::Pan(track);
    let lane = format!("automation-lane-{track:?}");
    act(cx, h, |w, cx| w.click("arrange-automation", cx));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find(lane.clone())
            .is_some_and(|element| element.focused() == Some(true))
    })
    .await;
    let before = act(cx, h, |w, cx| {
        w.press("enter", cx);
        view.update(cx, |app, _| snapshot(app))
    });
    const CHANGED_BEAT: u64 = 28;
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.execute(
                Command::Automation(AutomationEdit::new(
                    &app.session,
                    pan,
                    AutomationOp::Insert(AutomationPoint::new(
                        CHANGED_BEAT * MIDI_PPQ,
                        -60.,
                        Interpolation::Linear,
                    )),
                )),
                w,
                cx,
            );
            app.seek(1., cx);
        });
        compare(w, cx, before);
    });
    let key = MusicChangeKey::Channel(track, ChannelProperty::Automation(pan));
    ready(cx, h).await;
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find(music_id("music-locate", key)).is_some()
    })
    .await;
    let (viewport, revision) = cx.update(|cx| {
        let app = view.read(cx);
        (app.time.viewport(), app.session.revision())
    });
    assert!(viewport.first + viewport.span < CHANGED_BEAT as f64);
    act(cx, h, |w, cx| {
        let button = w.find(music_id("music-locate", key));
        assert!(button.visible());
        assert!(button.bounds().right() <= w.find("music-comparison-close").bounds().right());
        w.click(music_id("music-locate", key), cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find(lane.clone())
            .is_some_and(|element| element.focused() == Some(true))
    })
    .await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert_eq!(app.time.automation_location().unwrap().param, pan);
        let visible = app.time.viewport();
        assert!((visible.first..=visible.first + visible.span).contains(&(CHANGED_BEAT as f64)));
        w.click("music-comparison-close", cx);
        assert_eq!(w.find("history-compare-checkpoint").focused(), Some(true));
        assert!(w.find(lane).visible());
        let app = view.read(cx);
        let restored = app.time.automation_location().unwrap();
        assert_eq!((restored.param, restored.selected), (gain, Some(0)));
        assert_eq!(app.time.viewport(), viewport);
        assert_eq!(app.transport.beat, 1.);
        assert_eq!(app.session.revision(), revision);
    });
}

#[gpui_kit::test]
async fn comparison_silent_a_uses_latest_range_and_panic_never_resumes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    choose_view(cx, h, "History").await;
    let before = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let before = snapshot(app);
            add_piano(app, w, cx);
            before
        })
    });
    act(cx, h, |w, cx| {
        compare(w, cx, before);
        assert!(
            w.find("audition-range-b")
                .label()
                .unwrap()
                .contains("0.000–16.000")
        );
        // Change range during the first render. The second range is outside the
        // first attack, making stale audio detectable even when B is selected.
        view.update(cx, |app, cx| {
            let track = app.selected;
            let tempo = app.session.tempo();
            let time = tempo.time_at(1.).unwrap()..tempo.time_at(2.).unwrap();
            app.set_clip_selection(
                Some(Selection::Range {
                    tracks: vec![track],
                    time,
                }),
                None,
                w,
                cx,
            );
            app.audio_update(w, cx);
        });
    });
    ready(cx, h).await;
    act(cx, h, |w, cx| {
        assert!(
            w.find("audition-range-b")
                .label()
                .unwrap()
                .contains("0.500–1.000")
        );
        assert_eq!(
            w.find("audition-match").label(),
            Some("Loudness not matched")
        );
        w.click("audition-listen", cx);
    });
    pump(&mut output);
    let mut block = [0.; 2048];
    output.render(&mut block, 2);
    assert!(block.iter().all(|&sample| sample == 0.));
    act(cx, h, |w, cx| w.click("audition-b", cx));
    let value = render(&mut output, 4096);
    assert!(value.abs() > 0.0001);
    advance_meter(cx);
    assert!(cx.update(|cx| view.read(cx).comparison_heard_b()));
    render(&mut output, 24_000);
    advance_meter(cx);
    act(cx, h, |w, cx| {
        assert_eq!(
            w.find("audition-playback").label(),
            Some("Listening complete")
        );
        w.click("audition-listen", cx);
    });
    pump(&mut output);
    output.render(&mut block, 2);
    act(cx, h, |w, cx| w.press("ctrl-shift-.", cx));
    output.render(&mut block, 2);
    assert!(block.iter().all(|&sample| sample == 0.));
    act(cx, h, |w, cx| {
        assert!(!view.read(cx).comparison_heard_b());
        w.click("resume-output", cx);
    });
    pump(&mut output);
    output.render(&mut block, 2);
    assert!(block.iter().all(|&sample| sample == 0.));
    act(cx, h, |w, cx| {
        assert!(!view.read(cx).music_audition_playing());
        assert!(w.find("audition-listen").visible());
    });
}

#[gpui_kit::test]
async fn comparison_other_branch_close_restores_running_transport(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    choose_view(cx, h, "History").await;
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            add_piano(app, w, cx);
            let branch = app
                .session
                .prepare_version(VersionOp::CreateBranch {
                    name: "Alternate".into(),
                    from: VersionFrom::Working,
                    switch: false,
                })
                .unwrap();
            app.session.commit_version(branch).unwrap();
            let track = app.selected;
            app.execute(Command::Set(Param::Gain(track), -6.), w, cx);
            app.seek(1., cx);
            cx.notify();
        });
        w.click("play", cx);
    });
    let before = render(&mut output, 4096);
    assert!(before.abs() > 0.0001);
    advance_meter(cx);
    act(cx, h, |w, cx| {
        history::pick_branch(w, cx, "Alternate");
        w.click("history-compare-branch", cx);
    });
    ready(cx, h).await;
    let position = act(cx, h, |w, cx| {
        assert!(
            w.find("audition-title-a")
                .label()
                .unwrap()
                .contains("Alternate")
        );
        let position = view.read(cx).transport.beat;
        w.click("audition-listen", cx);
        position
    });
    render(&mut output, 1024);
    advance_meter(cx);
    act(cx, h, |w, cx| {
        assert!(view.read(cx).music_audition_playing());
        w.click("music-comparison-close", cx);
    });
    pump(&mut output);
    advance_meter(cx);
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert!(app.transport.playing);
        assert_eq!(app.transport.beat, position);
        assert_eq!(app.session.versions().current().name(), "main");
        assert_eq!(w.find("history-compare-branch").focused(), Some(true));
    });
}

#[gpui_kit::test]
async fn comparison_analysis_only_does_not_enable_listen(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    choose_view(cx, h, "History").await;
    act(cx, h, |w, cx| {
        let before = view.update(cx, |app, cx| {
            let before = snapshot(app);
            add_piano(app, w, cx);
            assert!(app.session.end_time() > Time::ZERO);
            let audio = app.audio.as_mut().unwrap();
            audio.engine.take().unwrap().shutdown();
            audio.project_ready = false;
            before
        });
        compare(w, cx, before);
    });
    ready(cx, h).await;
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    act(cx, h, |w, cx| {
        assert!(w.find("music-comparison-close").visible());
        assert!(w.find("audition-listen").visible());
        assert!(w.find("position").visible());
        assert!(
            w.find("audition-blocked")
                .label()
                .unwrap()
                .starts_with("48 kHz analysis only")
        );
        assert_eq!(w.find("audition-listen").disabled(), Some(true));
        w.click("audition-listen", cx);
        assert!(!view.read(cx).music_audition_playing());
    });
}
