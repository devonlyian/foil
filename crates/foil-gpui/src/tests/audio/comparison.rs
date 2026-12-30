use foil_project::{
    review::music::{ChannelProperty, ClipProperty, MusicChangeKey, NoteProperty},
    session::{
        automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
        editing::Selection,
        midi::{MidiChange, MidiClipInput, MidiEdit, MidiOp, NoteInput},
        timing::{Marker, MarkerBase, MarkerTrack, TimingChange, TimingEdit},
        versions::{CheckpointId, VersionFrom, VersionOp, VersionReason},
    },
    time::{MIDI_PPQ, MeterChange, TempoPoint, TempoRate, Time, Transition},
};

use super::*;
use crate::{comparison::music_id, document::RecoveryDir};

pub(super) fn snapshot(app: &mut FoilApp) -> CheckpointId {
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

pub(super) fn compare(w: &mut Window, cx: &mut App, id: CheckpointId) {
    w.click(("history-checkpoint-row", id.get()), cx);
    w.click("history-compare-checkpoint", cx);
}

pub(super) async fn ready(cx: &mut TestAppContext, h: AnyWindowHandle) {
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
        // Checks choose what to restore. They do not hide the difference.
        assert_eq!(w.find(music_id("music-check", key)).checked(), Some(false));
        w.click(music_id("music-check", key), cx);
        assert!(w.find(music_id("compare-mark", key)).visible());
        assert!(w.find(music_id("music-locate", key)).visible());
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

const RESTORE: &str = "history-restore-changes";

fn change_note(
    app: &mut FoilApp,
    ix: usize,
    edit: impl FnOnce(foil_project::session::midi::MidiNote) -> MidiChange,
    w: &mut Window,
    cx: &mut gpui_kit::Context<FoilApp>,
) -> foil_project::session::midi::EventId {
    let clip = &app.session.clips()[0];
    let Material::Midi(phrase) = clip.material() else {
        unreachable!()
    };
    let note = phrase.notes()[ix];
    let edit = MidiEdit::new(
        &app.session,
        vec![MidiOp::Patch {
            clip: clip.id(),
            changes: vec![edit(note)],
        }],
    );
    app.execute(Command::Midi(edit), w, cx);
    note.id
}

fn pitches(app: &FoilApp) -> Vec<u8> {
    let Material::Midi(phrase) = app.session.clips()[0].material() else {
        unreachable!()
    };
    phrase.notes().iter().map(|note| note.pitch).collect()
}

fn add_phrase(app: &mut FoilApp, w: &mut Window, cx: &mut gpui_kit::Context<FoilApp>) {
    let notes = [60, 62, 64]
        .into_iter()
        .zip(0..)
        .map(|(pitch, beat)| NoteInput::new(0, pitch, beat * MIDI_PPQ, MIDI_PPQ, 96))
        .collect();
    let edit = MidiEdit::new(
        &app.session,
        vec![MidiOp::AddTrack {
            name: "Guitar".into(),
            clips: vec![MidiClipInput::new(
                "Riff",
                0,
                4 * MIDI_PPQ,
                notes,
                Vec::new(),
            )],
        }],
    );
    app.execute(Command::Midi(edit), w, cx);
}

async fn rows(cx: &mut TestAppContext, h: AnyWindowHandle, key: MusicChangeKey) {
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find(music_id("music-check", key)).is_some()
    })
    .await;
}

#[gpui_kit::test]
async fn tempo_map_comparison_names_and_reveals_the_first_difference(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    choose_view(cx, h, "History").await;
    let bar = |bar: u64| (bar - 1) * 4 * MIDI_PPQ;
    let before = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            add_phrase(app, w, cx);
            let before = snapshot(app);
            let mut map = app.session.tempo().clone();
            for (at, bpm) in [(bar(3), 60.), (bar(5), 100.)] {
                let rate = TempoRate::from_bpm(bpm).unwrap();
                map = map
                    .with_point(None, TempoPoint::new(at, rate, Transition::Hold))
                    .unwrap();
            }
            map = map
                .with_meter(None, MeterChange::new(7, 3, 4).unwrap())
                .unwrap();
            let markers = [("Chorus", bar(5)), ("Outro", bar(101))]
                .map(|(name, at)| Marker::new(uuid::Uuid::new_v4(), name.into(), at).unwrap());
            for change in [
                TimingChange::Map(map),
                TimingChange::Markers(
                    MarkerTrack::new(MarkerBase::Musical, markers.into()).unwrap(),
                ),
            ] {
                let edit = TimingEdit::new(&app.session, change).unwrap();
                app.execute(Command::Timing(Box::new(edit)), w, cx);
            }
            // The last marker stays reachable past the end of the music.
            assert!(app.time.viewport().pan_end() >= (bar(101) / MIDI_PPQ) as f64);
            before
        })
    });
    act(cx, h, |w, cx| compare(w, cx, before));
    for key in [
        MusicChangeKey::Tempo,
        MusicChangeKey::Meter,
        MusicChangeKey::Markers,
    ] {
        rows(cx, h, key).await;
    }
    for (key, values, first_bar) in [
        (
            MusicChangeKey::Tempo,
            "A: No point · 1 more · B: 60 BPM · 1 more",
            3,
        ),
        (MusicChangeKey::Meter, "A: No change · B: 3/4", 7),
        (
            MusicChangeKey::Markers,
            "A: No marker · 1 more · B: Chorus · 1 more",
            5,
        ),
    ] {
        act(cx, h, |w, cx| {
            let id = music_id("music-locate", key);
            let label = w.find(id.clone()).label().unwrap().to_owned();
            assert!(label.ends_with(values), "{label}");
            w.click(id, cx);
            let beat = view.read(cx).transport.beat;
            let expected = (bar(first_bar) / MIDI_PPQ) as f64;
            assert!((beat - expected).abs() < 1e-3, "{key:?}: {beat}");
        });
    }
}

#[gpui_kit::test]
async fn history_restores_only_checked_changes_and_keeps_later_work(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    choose_view(cx, h, "History").await;
    let pitch = |note: foil_project::session::midi::MidiNote, pitch| {
        MidiChange::UpdateNote(
            note.id,
            NoteInput::new(0, pitch, note.start_pulse, note.duration_pulses, 96),
        )
    };
    let (before, first, second, third) = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            add_phrase(app, w, cx);
            let before = snapshot(app);
            let first = change_note(app, 0, |note| pitch(note, 48), w, cx);
            let second = change_note(app, 1, |note| pitch(note, 50), w, cx);
            let third = change_note(app, 2, |note| MidiChange::Delete(note.id), w, cx);
            (before, first, second, third)
        })
    });
    let first = MusicChangeKey::Note(first, NoteProperty::Pitch);
    let second = MusicChangeKey::Note(second, NoteProperty::Pitch);
    let third = MusicChangeKey::Note(third, NoteProperty::Presence);
    let check = |key| music_id("music-check", key);
    act(cx, h, |w, cx| compare(w, cx, before));
    rows(cx, h, first).await;
    act(cx, h, |w, cx| {
        assert_eq!(w.find(RESTORE).disabled(), Some(true));
        w.click(check(first), cx);
        w.click(music_id("music-locate", second), cx);
        w.click(check(third), cx);
        // An edit made while comparing is a new difference, not a new choice.
        view.update(cx, |app, cx| {
            app.execute(Command::Set(Param::Gain(ChannelId::Master), -6.), w, cx);
        });
    });
    let gain = MusicChangeKey::Channel(
        ChannelId::Master,
        ChannelProperty::Value(Param::Gain(ChannelId::Master)),
    );
    rows(cx, h, gain).await;
    act(cx, h, |w, cx| {
        for (key, checked) in [(first, true), (third, true), (second, false), (gain, false)] {
            assert_eq!(w.find(check(key)).checked(), Some(checked), "{key:?}");
        }
        tab_to(w, cx, "music-comparison-close");
        tab_to(w, cx, RESTORE);
        w.press("enter", cx);
        assert_eq!(
            w.find("restore-selected").label(),
            Some("Change back · Pitch · Guitar\nBring back · Note · Guitar")
        );
        w.press("escape", cx);
        assert!(w.try_find("history-dialog").is_none());
        assert_eq!(w.find(RESTORE).focused(), Some(true));
        assert_eq!(pitches(view.read(cx)), [48, 50]);
        w.press("enter", cx);
        w.click("history-dialog-confirm", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("history-dialog").is_none())
        .await;
    rows(cx, h, second).await;
    act(cx, h, |w, cx| {
        assert_eq!(pitches(view.read(cx)), [60, 50, 64]);
        let session = &view.read(cx).session;
        assert_eq!(session.value(Param::Gain(ChannelId::Master)), Some(-6.));
        assert!(w.try_find(check(first)).is_none());
        assert_eq!(w.find(check(second)).checked(), Some(false));
        assert_eq!(w.find(RESTORE).disabled(), Some(true));
        // Focus stays in the comparison: the next stop is its first control.
        w.press("tab", cx);
        assert_eq!(w.find("history-bring-bars").focused(), Some(true));
        view.update(cx, |app, cx| app.execute(Command::Undo, w, cx));
        assert_eq!(pitches(view.read(cx)), [48, 50]);
    });
    rows(cx, h, first).await;
    act(cx, h, |w, _| {
        assert_eq!(w.find(check(first)).checked(), Some(false));
    });
}

#[gpui_kit::test]
async fn history_names_missing_changes_before_restoring_a_clip(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    cx.update(|cx| cx.set_global(crate::preferences::Preferences::load(None, Some("ko"))));
    let (h, view, _) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    choose_view(cx, h, "기록").await;
    let (before, clip) = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            add_phrase(app, w, cx);
            let before = snapshot(app);
            let clip = app.session.clips()[0].id();
            let delete = foil_project::session::editing::ClipEdit::new(
                &app.session,
                foil_project::session::editing::Operation::Delete(Selection::Clips(vec![clip])),
            );
            app.execute(Command::EditClips(delete), w, cx);
            (before, clip)
        })
    });
    let presence = MusicChangeKey::Clip(clip, ClipProperty::Presence);
    act(cx, h, |w, cx| compare(w, cx, before));
    rows(cx, h, presence).await;
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    act(cx, h, |w, cx| {
        let window = w.viewport_size();
        for id in [RESTORE, "restore-pick-all"] {
            let bounds = w.find(id).bounds();
            assert!(w.find(id).visible(), "{id}");
            assert!(bounds.right() <= window.width && bounds.bottom() <= window.height);
        }
        // The row shows both its name and its values above the buttons.
        let row = w.find(music_id("music-locate", presence)).bounds();
        assert!(row.bottom() + row.size.height <= w.find(RESTORE).bounds().top());
        w.click(music_id("music-check", presence), cx);
        w.click(RESTORE, cx);
        assert_eq!(w.find("history-dialog-confirm").disabled(), Some(true));
        assert_eq!(
            w.find("restore-issues").label(),
            Some("‘Riff’ 클립의 음표나 컨트롤러 일부가 빠집니다.")
        );
        assert_eq!(
            w.find("restore-needed").label(),
            Some("되살리기 · 음표 · Guitar × 3")
        );
        for id in ["restore-include", "history-dialog-confirm"] {
            assert!(w.find(id).bounds().bottom() <= window.height, "{id}");
        }
        w.click("restore-include", cx);
        assert!(w.try_find("restore-issues").is_none());
        assert!(view.read(cx).session.clips().is_empty());
        w.click("history-dialog-confirm", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("history-dialog").is_none())
        .await;
    act(cx, h, |w, cx| {
        assert_eq!(pitches(view.read(cx)), [60, 62, 64]);
        view.update(cx, |app, cx| app.execute(Command::Undo, w, cx));
        assert!(view.read(cx).session.clips().is_empty());
    });
}

#[gpui_kit::test]
async fn history_plays_the_checked_changes_before_restoring_them(cx: &mut TestAppContext) {
    const PREVIEW: &str = "restore-preview";
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    choose_view(cx, h, "History").await;
    let (before, clip) = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            add_phrase(app, w, cx);
            let before = snapshot(app);
            let clip = app.session.clips()[0].id();
            let delete = foil_project::session::editing::ClipEdit::new(
                &app.session,
                foil_project::session::editing::Operation::Delete(Selection::Clips(vec![clip])),
            );
            app.execute(Command::EditClips(delete), w, cx);
            (before, clip)
        })
    });
    let presence = MusicChangeKey::Clip(clip, ClipProperty::Presence);
    act(cx, h, |w, cx| compare(w, cx, before));
    ready(cx, h).await;
    rows(cx, h, presence).await;
    let revision = cx.update(|cx| view.read(cx).session.revision());
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    act(cx, h, |w, cx| {
        assert_eq!(w.find(PREVIEW).disabled(), Some(true));
        w.click(music_id("music-check", presence), cx);
        w.click(PREVIEW, cx);
        // A clip without its notes cannot be restored, so there is nothing to play.
        let hint = w.find("restore-hint");
        assert!(hint.label().unwrap().contains("can’t be restored alone"));
        assert!(hint.visible());
        assert!(w.try_find("audition-match").is_none());
        assert_eq!(w.find("audition-listen").disabled(), Some(true));
        w.click("restore-pick-all", cx);
        let hint = w.find("restore-hint");
        assert!(hint.label().unwrap().starts_with("A plays the current"));
    });
    cx.simulate_window_resize(h, size(px(1280.), px(800.)));
    ready(cx, h).await;
    act(cx, h, |w, cx| {
        assert_eq!(w.find("audition-title-a").label(), Some("A · main"));
        assert_eq!(
            w.find("audition-title-b").label(),
            Some("B · main + 4 changes")
        );
        w.click("audition-a", cx);
        w.click("audition-listen", cx);
    });
    pump(&mut output);
    let mut block = [0.; 2048];
    output.render(&mut block, 2);
    assert!(block.iter().all(|&sample| sample == 0.));
    act(cx, h, |w, cx| w.click("audition-b", cx));
    assert!(render(&mut output, 4096).abs() > 0.0001);
    act(cx, h, |_, cx| {
        let session = &view.read(cx).session;
        assert_eq!(session.revision(), revision);
        assert!(session.clips().is_empty());
    });

    // An edit renders the result again on top of the new working copy.
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.execute(Command::Set(Param::Gain(ChannelId::Master), -6.), w, cx);
        });
        assert!(!view.read(cx).music_audition_playing());
    });
    ready(cx, h).await;
    act(cx, h, |w, cx| {
        assert_eq!(
            w.find("audition-title-b").label(),
            Some("B · main + 4 changes")
        );
        w.click(RESTORE, cx);
        w.click("history-dialog-confirm", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("history-dialog").is_none()
            && w.find("audition-title-a").label() == Some("A · main · Before")
    })
    .await;
    act(cx, h, |w, cx| {
        assert_eq!(pitches(view.read(cx)), [60, 62, 64]);
        assert_eq!(w.find(PREVIEW).disabled(), Some(true));
        let gain = view.read(cx).session.value(Param::Gain(ChannelId::Master));
        assert_eq!(gain, Some(-6.));
    });
}

#[gpui_kit::test]
async fn history_brings_bars_from_another_tempo_after_showing_where_they_land(
    cx: &mut TestAppContext,
) {
    bring_bars(cx, false).await;
}

#[gpui_kit::test]
async fn tempo_map_history_fits_brought_audio_to_the_beats(cx: &mut TestAppContext) {
    bring_bars(cx, true).await;
}

async fn bring_bars(cx: &mut TestAppContext, fit: bool) {
    const OPEN: &str = "history-bring-bars";
    const CONFIRM: &str = "history-dialog-confirm";
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    // Eight bars at 96 BPM last 20 s.
    import_at_start(
        cx,
        h,
        &view,
        signal_wav(dir.path(), "Guitar.wav", 48_000, 48_000 * 20, None),
    )
    .await;
    choose_view(cx, h, "History").await;
    let before = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            add_phrase(app, w, cx);
            app.execute(Command::SetTempo(96), w, cx);
            let before = snapshot(app);
            app.execute(Command::SetTempo(92), w, cx);
            before
        })
    });
    let clips = |app: &FoilApp| -> Vec<_> {
        app.session
            .clips()
            .iter()
            .map(|clip| (clip.is_audio(), clip.time_range().unwrap()))
            .collect()
    };
    act(cx, h, |w, cx| compare(w, cx, before));
    ready(cx, h).await;
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    act(cx, h, |w, cx| {
        let window = w.viewport_size();
        let original = clips(view.read(cx));
        tab_to(w, cx, OPEN);
        w.press("enter", cx);
        for id in [CONFIRM, "passage-placement"] {
            assert!(w.find(id).bounds().bottom() <= window.height, "{id}");
        }
        // The track of the selected clip is the first choice.
        let track = |ix: usize| ("passage-track", ix);
        assert_eq!(w.find(track(0)).checked(), Some(false));
        assert_eq!(w.find(track(1)).checked(), Some(true));
        w.click(track(1), cx);
        assert_eq!(w.find(CONFIRM).disabled(), Some(true));
        w.click("passage-from", cx);
        w.press("enter", cx);
        assert!(w.try_find("history-dialog").is_some());
        assert_eq!(
            w.find("passage-placement").label(),
            Some(
                "From: bar 1 · 00:00.000–00:02.500 · 96 BPM\n\
                 To: bar 1 · 00:00.000–00:02.608 · 92 BPM\n\
                 Choose at least one track."
            )
        );
        w.click(track(0), cx);
        w.click(track(1), cx);
        for (id, text) in [
            ("passage-from", "3"),
            ("passage-through", "2"),
            ("passage-at", "9"),
        ] {
            w.click(id, cx);
            w.press("secondary-a", cx);
            w.input(text, cx);
        }
        assert_eq!(
            w.find("passage-placement").label(),
            Some("The last bar comes before the first.")
        );
        assert_eq!(w.find(CONFIRM).disabled(), Some(true));
        w.click("passage-from", cx);
        w.press("secondary-a", cx);
        w.input("1", cx);
        assert_eq!(
            w.find("passage-placement").label(),
            Some(
                "From: bars 1–2 · 00:00.000–00:05.000 · 96 BPM\n\
                 To: bars 9–10 · 00:20.869–00:26.086 · 92 BPM\n\
                 Audio keeps its length: it ends at 010.04.04, 0.22 s before the bars do."
            )
        );
        assert_eq!(clips(view.read(cx)), original);
        w.click("passage-fit-audio", cx);
        assert_eq!(
            w.find("passage-placement").label(),
            Some(
                "From: bars 1–2 · 00:00.000–00:05.000 · 96 BPM\n\
                 To: bars 9–10 · 00:20.869–00:26.086 · 92 BPM\n\
                 Audio fits the bars: it ends at 011.01.01."
            )
        );
        w.press("escape", cx);
        assert!(w.try_find("history-dialog").is_none());
        assert_eq!(w.find(OPEN).focused(), Some(true));
        assert_eq!(clips(view.read(cx)), original);
    });
    act(cx, h, |w, cx| {
        // The keyboard alone reaches the three fields in order.
        w.press("enter", cx);
        for text in ["1", "2", "9"] {
            w.press("secondary-a", cx);
            w.input(text, cx);
            w.press("tab", cx);
        }
        w.press("space", cx);
        // A reopened dialog keeps the audio's length until asked otherwise.
        assert_eq!(w.find("passage-fit-audio").checked(), Some(false));
        if fit {
            w.click("passage-fit-audio", cx);
        }
        tab_to(w, cx, CONFIRM);
        w.click("passage-at", cx);
        w.press("enter", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("history-dialog").is_none())
        .await;
    act(cx, h, |w, cx| {
        let brought: Vec<_> = clips(view.read(cx))
            .into_iter()
            .filter(|(_, time)| time.start.seconds() > 20.8)
            .map(|(audio, time)| (audio, time.end.seconds() - time.start.seconds()))
            .collect();
        assert_eq!(brought.len(), 2);
        for (audio, seconds) in brought {
            // Audio keeps 5 s or fills two bars; the one-bar phrase takes four beats at 92 BPM.
            let expected = match (audio, fit) {
                (true, false) => 5.,
                (true, true) => 8. * 60. / 92.,
                (false, _) => 4. * 60. / 92.,
            };
            assert!((seconds - expected).abs() < 1e-3, "{audio}: {seconds}");
        }
        assert_eq!(
            view.read(cx).session.tempo().initial_rate().bpm().round() as u16,
            92
        );
        view.update(cx, |app, cx| app.execute(Command::Undo, w, cx));
        assert_eq!(clips(view.read(cx)).len(), 2);
    });
}

#[gpui_kit::test]
async fn history_filter_narrows_the_changes_without_changing_the_restored_ones(
    cx: &mut TestAppContext,
) {
    const FILTER: &str = "music-filter";
    const COUNT: &str = "music-selection-count";
    const PICK: &str = "restore-pick-all";
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    choose_view(cx, h, "History").await;
    let (before, notes) = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            add_phrase(app, w, cx);
            let before = snapshot(app);
            let notes = [(0, 48), (2, 52)].map(|(ix, pitch)| {
                let edit = |note: foil_project::session::midi::MidiNote| {
                    MidiChange::UpdateNote(
                        note.id,
                        NoteInput::new(0, pitch, note.start_pulse, note.duration_pulses, 96),
                    )
                };
                let id = change_note(app, ix, edit, w, cx);
                MusicChangeKey::Note(id, NoteProperty::Pitch)
            });
            app.execute(Command::Set(Param::Gain(ChannelId::Master), -6.), w, cx);
            (before, notes)
        })
    });
    let gain = MusicChangeKey::Channel(
        ChannelId::Master,
        ChannelProperty::Value(Param::Gain(ChannelId::Master)),
    );
    let check = |key| music_id("music-check", key);
    act(cx, h, |w, cx| compare(w, cx, before));
    ready(cx, h).await;
    rows(cx, h, gain).await;
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    act(cx, h, |w, cx| {
        assert_eq!(w.find(PICK).label(), Some("Select all"));
        for key in notes {
            w.click(check(key), cx);
        }
        w.click(FILTER, cx);
        w.press("space", cx);
        w.input("MASTER gain", cx);
    });
    act(cx, h, |w, cx| {
        assert!(!view.read(cx).transport.playing);
        assert!(notes.iter().all(|&key| w.try_find(check(key)).is_none()));
        assert_eq!(w.find(COUNT).label(), Some("2 of 3 selected · 1 shown"));
        let row = w.find(music_id("music-locate", gain)).bounds();
        assert!(row.bottom() + row.size.height <= w.find(RESTORE).bounds().top());
        assert!(w.find(RESTORE).visible());

        // Only the listed rows follow the button.
        assert_eq!(w.find(PICK).label(), Some("Select shown"));
        w.click(PICK, cx);
        assert_eq!(w.find(COUNT).label(), Some("3 of 3 selected · 1 shown"));
        assert_eq!(w.find(PICK).label(), Some("Clear shown"));
        w.click(PICK, cx);
    });
    cx.simulate_window_resize(h, size(px(1280.), px(800.)));
    act(cx, h, |w, cx| {
        w.click(music_id("music-locate", gain), cx);
        assert_eq!(w.find(COUNT).label(), Some("2 of 3 selected · 1 shown"));

        w.click(FILTER, cx);
        let bounds = w.find(FILTER).bounds();
        let input = view.read(cx).change_filter_input().clone();
        w.press("secondary-a", cx);
        TestInput::new(ElementInputHandler::new(bounds, input), w).compose_text(
            None,
            "한",
            Some(1..1),
            cx,
        );
        assert!(view.read(cx).composing(cx));
        w.press("escape", cx);
        assert!(!view.read(cx).composing(cx));
        assert_eq!(w.find(FILTER).value(), Some(" MASTER gain"));
        w.press("secondary-a", cx);
        w.input("no such change", cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(
            w.find("music-filter-empty").label(),
            Some("No matching changes.")
        );
        assert_eq!(w.find(PICK).disabled(), Some(true));
        assert_ne!(w.find(RESTORE).disabled(), Some(true));
        w.click(RESTORE, cx);
        w.click("history-dialog-confirm", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("history-dialog").is_none())
        .await;
    act(cx, h, |w, cx| {
        assert_eq!(pitches(view.read(cx)), [60, 62, 64]);
        let session = &view.read(cx).session;
        assert_eq!(session.value(Param::Gain(ChannelId::Master)), Some(-6.));
        // The filter outlives the edit; Escape clears it before closing the comparison.
        assert_eq!(w.find(FILTER).value(), Some("no such change"));
        view.update(cx, |app, cx| app.execute(Command::Undo, w, cx));
        assert_eq!(pitches(view.read(cx)), [48, 62, 52]);
        w.click(FILTER, cx);
        w.press("escape", cx);
        assert_eq!(w.find(FILTER).value(), Some(""));
        assert!(w.try_find("music-comparison-close").is_some());
        w.press("escape", cx);
        assert!(w.try_find("music-comparison-close").is_none());
        assert_eq!(w.find("history-compare-checkpoint").focused(), Some(true));
    });
}

const MERGE: &str = "history-merge";
const APPLY: &str = "history-merge-apply";
const STATUS: &str = "merge-status";
const MASTER: Param = Param::Gain(ChannelId::Master);
const MASTER_GAIN: MusicChangeKey =
    MusicChangeKey::Channel(ChannelId::Master, ChannelProperty::Value(MASTER));

/// Main and "Alternate" disagree about the master; only "Alternate" moves the first note.
fn disagree(app: &mut FoilApp, w: &mut Window, cx: &mut gpui_kit::Context<FoilApp>) {
    add_phrase(app, w, cx);
    snapshot(app);
    let main = app.session.versions().active_branch();
    let version = |app: &mut FoilApp, op| {
        let pending = app.session.prepare_version(op).unwrap();
        app.session.commit_version(pending).unwrap();
    };
    version(
        app,
        VersionOp::CreateBranch {
            name: "Alternate".into(),
            from: VersionFrom::Working,
            switch: true,
        },
    );
    let lower = |note: foil_project::session::midi::MidiNote| {
        MidiChange::UpdateNote(
            note.id,
            NoteInput::new(0, 48, note.start_pulse, note.duration_pulses, 96),
        )
    };
    change_note(app, 0, lower, w, cx);
    app.session.execute(Command::Set(MASTER, -6.)).unwrap();
    version(app, VersionOp::Switch(main));
    app.execute(Command::Set(MASTER, -3.), w, cx);
}

async fn review_merge(cx: &mut TestAppContext, h: AnyWindowHandle, status: &'static str) {
    act(cx, h, |w, cx| {
        history::pick_branch(w, cx, "Alternate");
        tab_to(w, cx, MERGE);
        w.press("enter", cx);
    });
    merge_status(cx, h, status).await;
}

async fn merge_status(cx: &mut TestAppContext, h: AnyWindowHandle, status: &'static str) {
    cx.wait_for(h, TIMEOUT, move |w, _| {
        w.try_find(STATUS)
            .is_some_and(|label| label.label() == Some(status))
    })
    .await;
}

#[gpui_kit::test]
async fn history_merges_a_branch_after_its_conflict_is_decided(cx: &mut TestAppContext) {
    const ONE_UNDO: &str = "One Undo reverses the merge.";
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    choose_view(cx, h, "History").await;
    act(cx, h, |w, cx| {
        assert!(w.try_find(MERGE).is_none());
        view.update(cx, |app, cx| disagree(app, w, cx));
    });
    let edits = cx.update(|cx| view.read(cx).session.history().past().len());
    review_merge(cx, h, "Decide 1 conflict to merge.").await;
    let incoming = music_id("merge-incoming", MASTER_GAIN);
    let current = music_id("merge-current", MASTER_GAIN);
    let track = act(cx, h, |w, cx| {
        assert_eq!(w.find(APPLY).disabled(), Some(true));
        assert_eq!(w.find("audition-title-a").label(), Some("A · main"));
        assert_eq!(
            w.find("audition-title-b").label(),
            Some("B · main + Alternate")
        );
        assert_eq!(
            w.find("merge-view-conflicts").label(),
            Some("Conflicts · 1")
        );
        assert_eq!(w.find("merge-view-incoming").label(), Some("Incoming · 1"));
        assert_eq!(
            w.find(incoming.clone()).label(),
            Some("Use incoming: Gain · Master · 001.01.01 · −6.0 dB")
        );
        // A volume has no clip to put on another track.
        assert!(w.try_find(music_id("merge-both", MASTER_GAIN)).is_none());

        w.click("merge-view-incoming", cx);
        let Material::Midi(phrase) = view.read(cx).session.clips()[0].material() else {
            unreachable!()
        };
        let pitch = MusicChangeKey::Note(phrase.notes()[0].id, NoteProperty::Pitch);
        assert!(w.find(music_id("music-locate", pitch)).visible());
        assert!(w.try_find(music_id("music-check", pitch)).is_none());
        w.click("merge-view-conflicts", cx);
        tab_to(w, cx, &incoming);
        w.press("enter", cx);
        assert_eq!(w.find(incoming.clone()).checked(), Some(true));
        assert_eq!(w.find(incoming.clone()).focused(), Some(true));
        assert_eq!(w.find(STATUS).label(), Some(ONE_UNDO));
        view.read(cx).session.clips()[0].channel()
    });

    // An edit elsewhere compares everything again and keeps the decision.
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.execute(Command::Set(Param::Gain(track), -1.), w, cx);
        });
        w.render_frame(cx);
        assert_eq!(w.find(STATUS).label(), Some("Comparing versions…"));
        assert_eq!(w.find(APPLY).disabled(), Some(true));
    });
    merge_status(cx, h, ONE_UNDO).await;
    act(cx, h, |w, cx| {
        assert_eq!(w.find(incoming.clone()).checked(), Some(true));
        assert_eq!(w.find(current).checked(), Some(false));
        assert_eq!(view.read(cx).session.value(MASTER), Some(-3.));
        tab_to(w, cx, APPLY);
        w.press("enter", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("music-comparison-close").is_none()
    })
    .await;
    act(cx, h, |w, cx| {
        assert_eq!(w.find("history-branch").focused(), Some(true));
        let app = view.read(cx);
        assert_eq!(app.session.value(MASTER), Some(-6.));
        assert_eq!(app.session.value(Param::Gain(track)), Some(-1.));
        assert_eq!(pitches(app), [48, 62, 64]);
        assert_eq!(app.session.history().past().len(), edits + 2);
        let merged = app.session.versions().current().head().unwrap();
        let row = w.find(("history-checkpoint-row", merged.get()));
        let label = row.label().unwrap();
        assert!(label.starts_with("Merge Alternate · main · Parents: Before + Alternate"));
        w.press(UNDO, cx);
        let app = view.read(cx);
        assert_eq!(app.session.value(MASTER), Some(-3.));
        assert_eq!(pitches(app), [60, 62, 64]);
    });
    // The same branch can be merged again after Undo, and Escape leaves the review.
    review_merge(cx, h, "Decide 1 conflict to merge.").await;
    act(cx, h, |w, cx| {
        w.press("escape", cx);
        assert!(w.try_find("music-comparison-close").is_none());
        assert_eq!(w.find(MERGE).focused(), Some(true));
    });
}

#[gpui_kit::test]
async fn history_merge_failure_keeps_the_song_and_the_review(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let blocked = dir.path().join("occupied");
    std::fs::write(&blocked, b"not a folder").unwrap();
    let (h, view, _) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(blocked))));
    choose_view(cx, h, "History").await;
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| disagree(app, w, cx));
    });
    review_merge(cx, h, "Decide 1 conflict to merge.").await;
    let before = act(cx, h, |w, cx| {
        w.click(music_id("merge-current", MASTER_GAIN), cx);
        w.click(APPLY, cx);
        view.read(cx).session.revision()
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("project-status").is_some_and(|status| {
            status
                .label()
                .is_some_and(|text| text.contains("version recovery copy"))
        })
    })
    .await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert_eq!(app.session.revision(), before);
        assert_eq!(pitches(app), [60, 62, 64]);
        let choice = w.find(music_id("merge-current", MASTER_GAIN));
        assert_eq!(choice.checked(), Some(true));
        assert_ne!(w.find(APPLY).disabled(), Some(true));
        w.click("music-comparison-close", cx);
        assert_eq!(w.find(MERGE).focused(), Some(true));
    });
}

#[gpui_kit::test]
async fn history_merge_renders_each_way_to_solve_an_overlap(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(dir.path().into()))));
    choose_view(cx, h, "History").await;
    let theirs = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            add_phrase(app, w, cx);
            snapshot(app);
            let track = app.session.clips()[0].channel();
            let main = app.session.versions().active_branch();
            let version = |app: &mut FoilApp, op| {
                let pending = app.session.prepare_version(op).unwrap();
                app.session.commit_version(pending).unwrap();
            };
            let phrase = |app: &FoilApp, name: &str, pitch| {
                let notes = vec![NoteInput::new(0, pitch, 0, 4 * MIDI_PPQ, 96)];
                let clip = MidiClipInput::new(name, 4 * MIDI_PPQ, 4 * MIDI_PPQ, notes, vec![]);
                let add = MidiOp::AddClip { track, clip };
                Command::Midi(MidiEdit::new(&app.session, vec![add]))
            };
            version(
                app,
                VersionOp::CreateBranch {
                    name: "Alternate".into(),
                    from: VersionFrom::Working,
                    switch: true,
                },
            );
            let add = phrase(app, "Theirs", 72);
            app.session.execute(add).unwrap();
            let theirs = app.session.clips().last().unwrap().id();
            version(app, VersionOp::Switch(main));
            let add = phrase(app, "Ours", 60);
            app.execute(add, w, cx);
            theirs
        })
    });
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    review_merge(cx, h, "Decide 1 conflict to merge.").await;
    let first = MusicChangeKey::Clip(theirs, ClipProperty::Presence);
    let id = |choice| music_id(choice, first);
    act(cx, h, |w, _| {
        assert_eq!(
            w.find(id("merge-title")).label(),
            Some("“Theirs” and “Ours” would overlap.")
        );
        let window = w.viewport_size();
        for choice in ["merge-current", "merge-incoming", "merge-both"] {
            let button = w.find(id(choice));
            assert!(button.visible(), "{choice}");
            assert!(button.bounds().right() <= window.width);
            assert!(button.bounds().bottom() <= w.find(STATUS).bounds().top());
        }
        assert!(w.find(APPLY).bounds().bottom() <= window.height);
        assert_eq!(
            w.find(id("merge-current")).label(),
            Some("Keep current: “Theirs” and “Ours” would overlap. · Ours")
        );
    });
    cx.simulate_window_resize(h, size(px(1280.), px(800.)));
    ready(cx, h).await;
    act(cx, h, |w, cx| {
        w.click(id("merge-locate"), cx);
        let app = view.read(cx);
        let located = app.session.clip(app.clip_id().unwrap()).unwrap();
        assert_eq!(located.name(), "Ours");
    });
    ready(cx, h).await;
    // Both choices take no row from the other branch, but they sound different.
    for choice in ["merge-both", "merge-current", "merge-both"] {
        act(cx, h, |w, cx| {
            w.click(id(choice), cx);
            assert_eq!(w.find(id(choice)).checked(), Some(true));
            assert!(view.read(cx).music_comparison_rendering());
        });
        ready(cx, h).await;
    }
    act(cx, h, |w, cx| w.click(APPLY, cx));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("music-comparison-close").is_none()
    })
    .await;
    act(cx, h, |_, cx| {
        let session = &view.read(cx).session;
        let names: Vec<_> = session
            .channels()
            .iter()
            .map(|track| track.name())
            .collect();
        assert_eq!(names[..2], ["Guitar", "Guitar (Alternate)"]);
        assert_eq!(session.clips().len(), 3);
    });
}
