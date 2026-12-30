use std::{fs, ops::Range};

use foil_audio::{
    ExportDepth, ExportJob, ExportRange, ExportSettings, InputAccess, InputAccessError,
    recording::RecordingJournal,
};
use foil_dsp::wav::WavReader;
use foil_project::{
    session::{Session, storage},
    time::Time,
};

use super::*;
use crate::{document::RecoveryDir, messages::recording as m};

mod controls;
mod midi;

const RATE: u32 = 48_000;
const BEAT_FRAMES: usize = 24_000;
const SAVE: &str = if cfg!(target_os = "macos") {
    "cmd-s"
} else {
    "ctrl-s"
};
const OPEN: &str = if cfg!(target_os = "macos") {
    "cmd-o"
} else {
    "ctrl-o"
};

pub(super) fn menu_item(w: &mut Window, cx: &mut App, owner: &'static str, label: &str) {
    w.click(owner, cx);
    let mut menu = w.within("popup-menu");
    let item = menu.find_by_label(label).path().last().unwrap().clone();
    menu.click(item, cx);
}

fn set_access(
    cx: &mut TestAppContext,
    view: &Entity<FoilApp>,
    result: Result<InputAccess, InputAccessError>,
) {
    cx.update(|cx| {
        view.update(cx, |app, _| {
            app.recording.access = Some(Box::new(move || {
                let (send, result_channel) = async_channel::bounded(1);
                send.try_send(result).unwrap();
                result_channel
            }));
        })
    });
}

pub(super) async fn open_recording(
    cx: &mut TestAppContext,
    root: &Path,
) -> (AnyWindowHandle, Entity<FoilApp>, ManualOutput) {
    let (h, view, output) = open_manual(cx).await;
    cx.update(|cx| cx.set_global(RecoveryDir(Some(root.to_owned()))));
    set_access(cx, &view, Ok(InputAccess::Ready));
    (h, view, output)
}

pub(super) fn select_input_and_route(cx: &mut TestAppContext, h: AnyWindowHandle) {
    act(cx, h, |w, cx| {
        menu_item(w, cx, "input-device", "Manual input (1, 1 ch)")
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| menu_item(w, cx, "input-route", "Mono 1"));
    cx.run_until_parked();
}

fn choose_input(cx: &mut TestAppContext, h: AnyWindowHandle, looped: bool) {
    select_input_and_route(cx, h);
    if looped {
        act(cx, h, |w, cx| {
            if !w.find("loop-takes").visible() {
                w.scroll(
                    "recording-setup-scroll",
                    ScrollDelta::Pixels(point(px(0.), px(-250.))),
                    cx,
                );
            }
            w.click("loop-takes", cx);
            w.scroll(
                "recording-setup-scroll",
                ScrollDelta::Pixels(point(px(0.), px(-250.))),
                cx,
            );
            w.click("record-loop-end", cx);
            w.press("secondary-a", cx);
            w.input("1.2.1", cx);
        });
    }
    apply_setup(cx, h);
}

pub(super) fn apply_setup(cx: &mut TestAppContext, h: AnyWindowHandle) {
    act(cx, h, |w, cx| {
        w.click("apply-recording-setup", cx);
        assert!(
            w.try_find("input-device").is_none(),
            "setup failed: {:?}",
            w.try_find("recording-setup-error")
                .and_then(|error| error.label().map(str::to_owned))
        );
    });
}

fn add_track(cx: &mut TestAppContext, h: AnyWindowHandle, view: &Entity<FoilApp>) -> ChannelId {
    act(cx, h, |w, cx| {
        w.click("add-audio-track", cx);
        assert!(view.read(cx).audio.as_ref().unwrap().project_ready);
        w.press(UNDO, cx);
        assert!(view.read(cx).audio.as_ref().unwrap().project_ready);
        assert!(view.read(cx).session.clips().is_empty());
        w.press(REDO, cx);
        assert!(view.read(cx).audio.as_ref().unwrap().project_ready);
        assert!(view.read(cx).selected.is_source());
        view.read(cx).selected
    })
}

pub(super) fn arm(cx: &mut TestAppContext, h: AnyWindowHandle, track: ChannelId) {
    act(cx, h, |w, cx| {
        w.click(format!("header-arm-{track:?}"), cx);
        assert!(
            w.find(format!("header-arm-{track:?}"))
                .label()
                .unwrap()
                .ends_with(" · On")
        );
    });
}

pub(super) fn pump_record(output: &mut ManualOutput) {
    while output.pump() {}
    while output.pump_recording() {}
    while output.pump() {}
}

fn ns(frame: usize) -> u64 {
    frame as u64 * 1_000_000_000 / u64::from(RATE)
}

struct CaptureDrive {
    input_at: usize,
    output_at: usize,
}

impl CaptureDrive {
    fn prime(output: &mut ManualOutput) -> Self {
        assert!(output.pump_recording());
        output.capture_at(&[0.25; 128], 1, 0);
        pump_record(output);
        Self {
            input_at: 128,
            output_at: 0,
        }
    }

    fn advance(&mut self, output: &mut ManualOutput, frames: usize) {
        let mut block = [0.; 256];
        for frame in (0..frames).step_by(128) {
            let count = (frames - frame).min(128);
            let mut samples = [0.25; 128];
            for (ix, sample) in samples[..count].iter_mut().enumerate() {
                if self.input_at + ix >= BEAT_FRAMES {
                    *sample = -0.5;
                }
            }
            output.capture_at(&samples[..count], 1, ns(self.input_at));
            self.input_at += count;
            pump_record(output);
            output.render_at(&mut block[..2 * count], 2, ns(self.output_at));
            self.output_at += count;
            pump_record(output);
        }
    }
}

fn drive(output: &mut ManualOutput, frames: usize) {
    CaptureDrive::prime(output).advance(output, frames);
}

fn assert_feedback(cx: &mut TestAppContext, h: AnyWindowHandle, expected: &str) {
    act(cx, h, |w, _| {
        assert_eq!(w.find("arrange-status").label(), Some(expected))
    });
}

pub(super) fn dispatch(cx: &mut TestAppContext, h: AnyWindowHandle, action: impl gpui_kit::Action) {
    act(cx, h, |w, cx| w.dispatch_action(Box::new(action), cx));
    cx.run_until_parked();
}

fn expect_phase(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    label: &str,
    width: f32,
    height: f32,
) {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
        w.render_frame(cx);
        let status = w.find("recording-status");
        assert!(
            status.label().unwrap().starts_with(label),
            "Expected {label}; got {:?}",
            status.label(),
        );
        for id in ["record", "recording-status", "stop"] {
            let control = w.find(id);
            assert!(
                control.visible()
                    && control.bounds().right() <= px(width)
                    && control.bounds().bottom() <= px(height)
                    && control.bounds().left() >= px(0.)
                    && control.bounds().top() >= px(0.),
                "{id} at {label} was clipped in {width}×{height}: {:?}",
                control.bounds(),
            );
        }
        assert_ne!(w.find("stop").disabled(), Some(true));
    });
}

pub(super) async fn wait_finished(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
) {
    cx.wait_for(h, TIMEOUT, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
        !view.read(cx).recording_busy()
    })
    .await;
}

fn active_take(app: &FoilApp) -> foil_project::session::TakeId {
    app.session.clips()[0]
        .take_id()
        .expect("expected a recorded clip")
}

#[gpui_kit::test]
async fn history_blocks_branch_switch_from_recording_permission_through_result(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    let track = add_track(cx, h, &view);
    act(cx, h, |w, cx| w.press("r", cx));
    choose_input(cx, h, false);
    arm(cx, h, track);
    choose_view(cx, h, "History").await;
    act(cx, h, |w, cx| {
        w.click("history-new-branch", cx);
        w.click("history-name", cx);
        w.input("Alternate", cx);
        w.click("history-dialog-confirm", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("history-dialog").is_none())
        .await;
    act(cx, h, |w, cx| {
        super::history::pick_branch(w, cx, "Alternate")
    });
    cx.run_until_parked();

    let (answer, receiver) = async_channel::bounded(1);
    cx.update(|cx| {
        view.update(cx, |app, _| {
            app.recording.access = Some(Box::new(move || receiver.clone()));
        });
    });
    act(cx, h, |w, cx| {
        w.click("record", cx);
        assert!(view.read(cx).recording_permission_pending());
        for id in ["history-switch", "history-merge"] {
            assert_eq!(w.find(id).disabled(), Some(true), "{id}");
            w.click(id, cx);
        }
        assert_eq!(w.find("active-branch").label(), Some("main"));
        assert!(w.try_find("music-comparison-close").is_none());
    });
    answer.try_send(Ok(InputAccess::Ready)).unwrap();
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(view.read(cx).recording_busy());
        for id in ["history-switch", "history-merge"] {
            assert_eq!(w.find(id).disabled(), Some(true), "{id}");
            w.click(id, cx);
        }
        assert_eq!(w.find("active-branch").label(), Some("main"));
        assert!(w.try_find("music-comparison-close").is_none());
    });
    drive(&mut output, 128);
    act(cx, h, |w, cx| {
        w.click("stop", cx);
        assert!(view.read(cx).recording_busy());
        assert_eq!(w.find("history-switch").disabled(), Some(true));
    });
    pump_record(&mut output);
    wait_finished(cx, h, &view).await;
    act(cx, h, |w, cx| w.click("history-switch", cx));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("active-branch").label() == Some("Alternate")
    })
    .await;
}

#[gpui_kit::test]
async fn tempo_map_review_inspector_override_then_clear_restores_take_clock(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    let track = add_track(cx, h, &view);
    act(cx, h, |w, cx| w.press("r", cx));
    choose_input(cx, h, false);
    arm(cx, h, track);
    act(cx, h, |w, cx| w.click("record", cx));
    cx.run_until_parked();
    drive(&mut output, BEAT_FRAMES);
    act(cx, h, |w, cx| w.click("stop", cx));
    pump_record(&mut output);
    wait_finished(cx, h, &view).await;
    act(cx, h, |w, cx| {
        let id = view.read(cx).session.clips()[0].id();
        w.click(format!("timeline-clip-{id:?}"), cx);
        w.press("f4", cx);
    });
    cx.run_until_parked();
    let recorded = act(cx, h, |w, cx| {
        let label = w.find("file-tempo").label().unwrap().to_owned();
        assert!(label.contains("Recorded"), "{label}");
        w.click("file-tempo", cx);
        let impact = w.find("timing-form-impact").label().unwrap().to_owned();
        assert!(impact.contains("Clips: 1 · Takes: 1"), "{impact}");
        w.input("90", cx);
        w.press("enter", cx);
        label
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.find("file-tempo").label().unwrap().contains("90.00 BPM"));
        w.click("file-tempo", cx);
        w.click("timing-form-clear", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, _| {
        assert_eq!(w.find("file-tempo").label(), Some(recorded.as_str()));
    });
}

#[gpui_kit::test]
async fn records_loop_passes_and_comps_a_selected_take_through_save_and_export(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("recovery");
    let (h, view, mut output) = open_recording(cx, &root).await;
    let track = add_track(cx, h, &view);
    act(cx, h, |w, cx| w.press("r", cx));
    choose_input(cx, h, true);
    arm(cx, h, track);
    act(cx, h, |w, cx| {
        let label = w
            .find(format!("header-monitor-{track:?}"))
            .label()
            .unwrap()
            .to_owned();
        assert!(label.ends_with(" · Off"), "{label}");
        w.click(format!("header-monitor-{track:?}"), cx);
        assert!(view.read(cx).recording_modal());
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("enable-monitor")
            .is_some_and(|button| button.visible())
    })
    .await;
    act(cx, h, |w, cx| w.click("enable-monitor", cx));
    cx.run_until_parked();
    pump_record(&mut output);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
        assert!(view.read(cx).recording.track(track).unwrap().is_monitored());
        assert!(view.read(cx).audio.as_ref().unwrap().status.monitoring);
        w.click("record", cx);
    });
    cx.run_until_parked();
    assert!(cx.update(|cx| view.read(cx).recording_busy()));
    drive(&mut output, 2 * BEAT_FRAMES);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
        assert!(w.find("stop").visible());
        w.press(UNDO, cx);
        assert!(
            view.read(cx)
                .error
                .as_ref()
                .is_some_and(|error| error.is(m::STOP_FIRST))
        );
        w.press(OPEN, cx);
        assert!(
            view.read(cx)
                .error
                .as_ref()
                .is_some_and(|error| error.is(m::STOP_FIRST))
        );
        w.click(format!("header-monitor-{track:?}"), cx);
        assert!(!view.read(cx).recording.track(track).unwrap().is_monitored());
        assert!(view.read(cx).recording_busy());
        w.press(SAVE, cx);
        assert!(w.find("save-pending").visible());
        assert!(view.read(cx).session.clips().is_empty());
        w.click("stop", cx);
    });
    pump_record(&mut output);
    wait_finished(cx, h, &view).await;
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| Some(dir.path().join("Tracking")));
    let project = dir.path().join("Tracking/Tracking.foil");
    cx.wait_for(h, TIMEOUT, |w, _| {
        project.is_file() && w.try_find("project-progress").is_none()
    })
    .await;
    let [take_1, take_2] = cx.update(|cx| {
        let app = view.read(cx);
        assert!(app.audio.as_ref().unwrap().project_ready);
        let ids: Vec<_> = app
            .session
            .recorded_takes(track)
            .map(|take| take.id())
            .collect();
        let ids: [_; 2] = ids.try_into().unwrap();
        assert_eq!(active_take(app), ids[1]);
        ids
    });
    assert!(RecordingJournal::new(root).leftovers().is_empty());
    act(cx, h, |w, cx| {
        w.press(UNDO, cx);
        assert_eq!(view.read(cx).session.takes().len(), 1);
        assert_eq!(active_take(view.read(cx)), take_1);
        w.press(REDO, cx);
        assert_eq!(active_take(view.read(cx)), take_2);
        menu_item(w, cx, "view", crate::messages::takes::SHOW.text(cx));
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.find("takes-editor").visible());
        // The active lane starts focused. Select the first original by its lane label.
        let item = w
            .elements()
            .into_iter()
            .find(|element| {
                element.visible()
                    && element
                        .label()
                        .is_some_and(|label| label.starts_with("Take 1"))
            })
            .unwrap();
        let at = item.bounds().center();
        w.pointer_down(at, MouseButton::Left, cx);
        w.pointer_up(at, MouseButton::Left, cx);
        w.click("use-whole-take", cx);
        assert_eq!(active_take(view.read(cx)), take_1);
        w.press(UNDO, cx);
        assert_eq!(active_take(view.read(cx)), take_2);
        w.press(REDO, cx);
        assert_eq!(active_take(view.read(cx)), take_1);
        w.press(SAVE, cx);
    });
    cx.wait_for(h, TIMEOUT, |_, cx| !view.read(cx).session.dirty())
        .await;
    let origin = cx.update(|cx| view.read(cx).session.origin());
    act(cx, h, |w, cx| w.press(OPEN, cx));
    cx.simulate_path_prompt_response(|_| Some(vec![project.clone()]));
    cx.wait_for(h, TIMEOUT, |_, cx| view.read(cx).session.origin() != origin)
        .await;
    act(cx, h, |w, cx| w.click("play", cx));
    let mut playback = [0.; 2048];
    pump(&mut output);
    output.render(&mut playback, 2);
    assert!(playback[1024] > 0.);
    let export_path = dir.path().join("comp.wav");
    let settings = ExportSettings {
        mastering: true,
        range: ExportRange::Span(Range {
            start: Time::ZERO,
            end: Time::from_frames(1024, RATE).unwrap(),
        }),
        rate_hz: RATE,
        depth: ExportDepth::Float32,
    };
    let job = cx.update(|cx| ExportJob::prepare(&view.read(cx).session, &settings).unwrap());
    let run = job
        .start(&export_path, None)
        .unwrap()
        .advance(1024)
        .unwrap();
    run.finish().unwrap();
    let mut exported = [0.; 2048];
    assert_eq!(
        WavReader::open(&export_path)
            .unwrap()
            .read_at(0, &mut exported)
            .unwrap(),
        1024
    );
    assert_eq!(playback, exported);
}

#[gpui_kit::test]
async fn midi_record_bypasses_mic_permission_but_mixed_arm_requires_it(cx: &mut TestAppContext) {
    use std::{cell::Cell, rc::Rc};

    use foil_audio::MidiMessage;
    use foil_project::session::midi::{MidiEdit, MidiOp};

    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    let wav = add_track(cx, h, &view);
    act(cx, h, |w, cx| w.click(format!("header-arm-{wav:?}"), cx));
    choose_input(cx, h, false);
    let requests = Rc::new(Cell::new(0));
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            assert!(!app.recording.track(wav).unwrap().is_armed());
            let edit = MidiEdit::new(
                &app.session,
                vec![MidiOp::AddTrack {
                    name: "Piano".into(),
                    clips: Vec::new(),
                }],
            );
            app.execute(Command::Midi(edit), w, cx);
            app.select_channel(app.session.channels()[1].id(), w, cx);
            let requests = Rc::clone(&requests);
            app.recording.access = Some(Box::new(move || {
                requests.set(requests.get() + 1);
                let (send, rx) = async_channel::bounded(1);
                send.try_send(Err(InputAccessError::Denied)).unwrap();
                rx
            }));
        });
    });
    pump_record(&mut output);
    act(cx, h, |w, cx| w.press("r", cx));
    act(cx, h, |w, cx| {
        menu_item(w, cx, "midi-source", "Computer keyboard")
    });
    cx.run_until_parked();
    apply_setup(cx, h);
    act(cx, h, |w, cx| w.press("r", cx));
    act(cx, h, |w, cx| w.click("record", cx));
    cx.run_until_parked();
    assert!(cx.update(|cx| view.read(cx).recording_busy()));
    pump_record(&mut output);
    assert_eq!(requests.get(), 0);
    assert_eq!(output.input_starts(), 0);
    cx.update(|cx| {
        view.update(cx, |app, _| {
            let engine = app.audio.as_mut().unwrap().engine.as_mut().unwrap();
            for (frame, bytes) in [(100, [0x90, 60, 96]), (100 + BEAT_FRAMES, [0x80, 60, 0])] {
                engine
                    .send_midi_at(MidiMessage::from_bytes(&bytes).unwrap(), ns(frame))
                    .unwrap();
            }
        });
    });
    let mut block = [0.; 256];
    for at in (0..100 + BEAT_FRAMES + 128).step_by(128) {
        output.render_at(&mut block, 2, ns(at));
        pump_record(&mut output);
    }
    act(cx, h, |w, cx| w.click("stop", cx));
    pump_record(&mut output);
    wait_finished(cx, h, &view).await;
    let pitch_and_length = |session: &Session| {
        let [clip] = session.clips() else {
            panic!("expected one MIDI clip")
        };
        let Material::Midi(phrase) = clip.material() else {
            panic!("expected a MIDI clip")
        };
        let [note] = phrase.notes() else {
            panic!("expected one recorded note")
        };
        (note.pitch, note.duration_pulses)
    };
    assert_eq!(
        cx.update(|cx| pitch_and_length(&view.read(cx).session)),
        (60, 960)
    );
    let snapshot = storage::read_project(&dir.path().join("untitled.foil-recovery")).unwrap();
    let recovered = Session::from_project_file(snapshot, None, vec![]).unwrap();
    assert_eq!(pitch_and_length(&recovered), (60, 960));
    assert!(
        RecordingJournal::new(dir.path().to_owned())
            .leftovers()
            .is_empty()
    );
    act(cx, h, |w, cx| w.press(UNDO, cx));
    assert!(cx.update(|cx| view.read(cx).session.clips().is_empty()));

    arm(cx, h, wav);
    act(cx, h, |w, cx| w.click("record", cx));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("arrange-status").is_some_and(|status| {
            status
                .label()
                .is_some_and(|label| label.contains("System Settings"))
        })
    })
    .await;
    assert_eq!(requests.get(), 1);
    assert_eq!(output.input_starts(), 0);
    assert!(!cx.update(|cx| view.read(cx).recording_busy()));
}

#[gpui_kit::test]
async fn permission_requires_a_fresh_press_and_zero_frame_stop_cleans_the_run(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    let track = add_track(cx, h, &view);
    act(cx, h, |w, cx| w.click(format!("header-arm-{track:?}"), cx));
    choose_input(cx, h, false);
    arm(cx, h, track);
    set_access(cx, &view, Err(InputAccessError::Denied));
    act(cx, h, |w, cx| w.press("r", cx));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("arrange-status").is_some_and(|status| {
            status
                .label()
                .is_some_and(|label| label.contains("System Settings"))
        })
    })
    .await;
    assert!(!cx.update(|cx| view.read(cx).recording_busy()));
    set_access(cx, &view, Ok(InputAccess::PromptGranted));
    act(cx, h, |w, cx| w.key_down("r", false, cx));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("arrange-status").is_some_and(|status| {
            status.label() == Some(m::PERMISSION_READY.in_locale(crate::messages::Locale::En))
        })
    })
    .await;
    set_access(cx, &view, Ok(InputAccess::Ready));
    act(cx, h, |w, cx| {
        w.key_down("r", true, cx);
        w.key_up("r", cx);
    });
    cx.run_until_parked();
    assert!(!cx.update(|cx| view.read(cx).recording_busy()));
    act(cx, h, |w, cx| w.press("r", cx));
    cx.run_until_parked();
    assert!(cx.update(|cx| view.read(cx).recording_busy()));
    assert!(output.pump_recording());
    act(cx, h, |w, cx| w.press("space", cx));
    pump_record(&mut output);
    wait_finished(cx, h, &view).await;
    assert!(cx.update(|cx| view.read(cx).session.takes().is_empty()));
    assert!(
        RecordingJournal::new(dir.path().to_owned())
            .leftovers()
            .is_empty()
    );
    assert_eq!(
        fs::read_dir(dir.path().join("recordings")).unwrap().count(),
        0
    );
}

#[gpui_kit::test]
async fn second_pass_failure_keeps_the_first_pass_and_recovery_files(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let path = dir.path().join("near-limit.foil-recovery");
    storage::write_recovery(session.to_project_file().unwrap(), &path, None).unwrap();
    let json = fs::read_to_string(&path).unwrap();
    let last_id = u64::MAX - 1;
    let edited = json.replace(
        "\"next_take_id\": 1",
        &format!("\"next_take_id\": {last_id}"),
    );
    assert_ne!(json, edited);
    fs::write(&path, edited).unwrap();
    let session =
        Session::from_project_file(storage::read_project(&path).unwrap(), None, Vec::new())
            .unwrap();
    let track = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.replace_session(session, None, w, cx);
            app.selected
        })
    });
    set_access(cx, &view, Ok(InputAccess::Ready));
    act(cx, h, |w, cx| w.click(format!("header-arm-{track:?}"), cx));
    choose_input(cx, h, true);
    arm(cx, h, track);
    act(cx, h, |w, cx| w.click("record", cx));
    cx.run_until_parked();
    drive(&mut output, 2 * BEAT_FRAMES);
    act(cx, h, |w, cx| w.click("stop", cx));
    pump_record(&mut output);
    wait_finished(cx, h, &view).await;
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).session.takes().len(), 1);
        assert_eq!(active_take(view.read(cx)).get(), last_id);
        w.click("recording-report", cx);
        let detail = w.find("recording-stop-detail");
        assert!(
            detail
                .label()
                .unwrap()
                .contains("take 2 (1 applied, 1 remaining)")
        );
        assert!(detail.label().unwrap().contains("track-"));
        assert!(w.find("recording-stop-recover").visible());
        w.press("escape", cx);
        w.press(UNDO, cx);
        assert!(view.read(cx).session.takes().is_empty());
    });
    let registrations = RecordingJournal::new(dir.path().to_owned()).leftovers();
    assert_eq!(registrations.len(), 1);
    assert_eq!(
        registrations[0]
            .as_ref()
            .unwrap()
            .summary()
            .unwrap()
            .common_frames,
        2 * BEAT_FRAMES as u64
    );
}

#[gpui_kit::test]
async fn panic_preserves_input_without_applying_it_and_keeps_safety_controls_visible(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    let track = add_track(cx, h, &view);
    act(cx, h, |w, cx| w.click(format!("header-arm-{track:?}"), cx));
    choose_input(cx, h, false);
    arm(cx, h, track);
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    act(cx, h, |w, cx| w.click("record", cx));
    cx.run_until_parked();
    drive(&mut output, 512);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
        w.render_frame(cx);
        assert!(w.find(format!("recorded-range-{track:?}")).visible());
        for id in ["record", "recording-status", "stop"] {
            let control = w.find(id);
            assert!(
                control.visible() && control.bounds().right() <= px(640.),
                "{id} clipped while recording"
            );
        }
        w.press("ctrl-shift-.", cx);
        assert!(view.read(cx).recording_busy());
        for id in ["record", "recording-status", "stop", "resume-output"] {
            let control = w.find(id);
            assert!(
                control.visible() && control.bounds().right() <= px(640.),
                "{id} clipped after Panic"
            );
        }
    });
    pump_record(&mut output);
    wait_finished(cx, h, &view).await;
    act(cx, h, |w, cx| {
        assert!(view.read(cx).session.takes().is_empty());
        assert!(view.read(cx).audio.as_ref().unwrap().status.panic_latched);
        w.click("recording-report", cx);
        let detail = w.find("recording-stop-detail");
        assert!(
            detail
                .label()
                .unwrap()
                .contains("Output was muted by Panic.")
        );
        assert!(detail.label().unwrap().contains("512 frames"));
        assert!(w.find("recording-stop-recover").visible());
    });
    let registrations = RecordingJournal::new(dir.path().to_owned()).leftovers();
    assert_eq!(registrations.len(), 1);
    assert_eq!(
        registrations[0]
            .as_ref()
            .unwrap()
            .summary()
            .unwrap()
            .common_frames,
        512
    );
}

#[gpui_kit::test]
async fn replacing_the_window_document_discards_a_result_in_flight(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    let track = add_track(cx, h, &view);
    act(cx, h, |w, cx| w.click(format!("header-arm-{track:?}"), cx));
    choose_input(cx, h, false);
    arm(cx, h, track);
    act(cx, h, |w, cx| w.click("record", cx));
    cx.run_until_parked();
    drive(&mut output, 512);
    act(cx, h, |w, cx| w.click("stop", cx));
    pump_record(&mut output);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.audio_update(w, cx);
            app.replace_session(Session::empty(), None, w, cx);
        })
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let app = view.read(cx);
        assert!(app.session.takes().is_empty());
        assert!(app.session.channel(track).is_none());
        assert!(!app.recording_busy());
        assert!(app.audio.as_ref().unwrap().project_ready);
    });
    let registrations = RecordingJournal::new(dir.path().to_owned()).leftovers();
    assert_eq!(registrations.len(), 1);
    assert_eq!(
        registrations[0]
            .as_ref()
            .unwrap()
            .summary()
            .unwrap()
            .common_frames,
        512
    );
}
