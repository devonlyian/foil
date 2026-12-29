use super::*;
use crate::{
    document::{ExportWav, NewProject, SaveProjectAs},
    import::ImportWav,
    output::OpenOutput,
    recording::{RecordingSetup, StartRecording},
};

fn refused(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    action: impl FnOnce(&mut TestAppContext),
) {
    expect_refusal(
        cx,
        h,
        view,
        m::STOP_FIRST.in_locale(crate::messages::Locale::En),
        action,
    );
}

fn expect_refusal(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    message: &str,
    action: impl FnOnce(&mut TestAppContext),
) {
    cx.update(|cx| {
        view.update(cx, |app, cx| {
            app.error = None;
            cx.notify();
        })
    });
    action(cx);
    assert_feedback(cx, h, message);
}

#[gpui_kit::test]
async fn keyboard_record_preserves_text_and_ime_and_ignores_repeat(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    let track = add_track(cx, h, &view);
    act(cx, h, |w, cx| w.press("r", cx));
    act(cx, h, |w, cx| w.click("input-device", cx));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| w.press("escape", cx));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
    act(cx, h, |w, cx| {
        let input = view.read(cx).recording_offset_input().unwrap();
        assert!(w.find("input-device").visible());
        w.click("recording-offset", cx);
        w.press("secondary-a", cx);
        w.press("r", cx);
        assert_eq!(w.find("recording-offset").value(), Some("r"));
        let bounds = w.find("recording-offset").bounds();
        TestInput::new(ElementInputHandler::new(bounds, input.clone()), w).compose_text(
            None,
            "한",
            Some(1..1),
            cx,
        );
        assert!(input.read(cx).is_composing());
        w.press("escape", cx);
        assert!(view.read(cx).recording_modal());
        assert!(!view.read(cx).recording_busy());
    });
    act(cx, h, |w, cx| {
        assert!(w.find("recording-offset").visible());
        w.press("escape", cx);
        assert!(!view.read(cx).recording_modal());
        w.press("r", cx);
    });
    choose_input(cx, h, false);
    arm(cx, h, track);
    act(cx, h, |w, cx| w.key_down("r", false, cx));
    cx.run_until_parked();
    expect_phase(cx, h, &view, "Preparing", 1280., 800.);
    drive(&mut output, 512);
    let id = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
        view.read(cx)
            .audio
            .as_ref()
            .unwrap()
            .status
            .recording
            .id
            .unwrap()
    });
    act(cx, h, |w, cx| {
        w.key_down("r", true, cx);
        w.key_up("r", cx);
        w.press("r", cx);
        w.press("escape", cx);
        assert!(view.read(cx).recording_busy());
        assert_eq!(
            w.find("arrange-status").label(),
            Some(m::STOP_FIRST.in_locale(crate::messages::Locale::En))
        );
    });
    pump_record(&mut output);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
        assert_eq!(
            view.read(cx).audio.as_ref().unwrap().status.recording.id,
            Some(id)
        );
        assert_eq!(output.input_starts(), 1);
        w.press("space", cx);
    });
    pump_record(&mut output);
    wait_finished(cx, h, &view).await;
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).session.takes().len(), 1);
        assert!(w.try_find("arrange-status").is_none());
    });
}

#[gpui_kit::test]
async fn recording_blocks_document_and_music_changes_but_coalesces_save(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    let source = wav(dir.path(), "backing.wav", RATE, RATE);
    let track = import_at_start(cx, h, &view, source.clone()).await;
    act(cx, h, |w, cx| w.click(format!("header-arm-{track:?}"), cx));
    choose_input(cx, h, false);
    arm(cx, h, track);
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        w.click("play", cx);
    });
    act(cx, h, |w, cx| w.click("record", cx));
    assert_feedback(
        cx,
        h,
        m::STOP_PLAYBACK.in_locale(crate::messages::Locale::En),
    );
    act(cx, h, |w, cx| {
        w.click("stop", cx);
        w.click("record", cx);
    });
    cx.run_until_parked();
    drive(&mut output, 512);
    let (origin, revision, at, gain, looping, output_choice) = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
        let app = view.read(cx);
        (
            app.session.origin(),
            app.session.revision(),
            app.transport.beat,
            app.session.value(Param::Gain(ChannelId::Master)),
            app.audio_loop(),
            app.audio.as_ref().unwrap().status.selected.clone(),
        )
    });
    refused(cx, h, &view, |cx| {
        act(cx, h, |w, cx| w.click("mix-mute-Master", cx))
    });
    refused(cx, h, &view, |cx| {
        act(cx, h, |w, cx| {
            let header = format!("header-name-{track:?}");
            w.click(header.clone(), cx);
            assert_eq!(w.find(header).focused(), Some(true));
            w.press(UNDO, cx);
        })
    });
    refused(cx, h, &view, |cx| {
        act(cx, h, |w, cx| {
            seek_ruler(w, cx, 0.5);
            assert_eq!(view.read(cx).transport.beat, at);
        })
    });
    refused(cx, h, &view, |cx| {
        act(cx, h, |w, cx| {
            let marker = w.find("loop-marker").bounds();
            w.drag(
                point(marker.left() + px(10.), marker.center().y),
                point(marker.left() + px(54.), marker.center().y),
                cx,
            );
        })
    });
    refused(cx, h, &view, |cx| {
        act(cx, h, |w, cx| {
            let slider = w.find("slider-strip-master-gain").bounds();
            w.drag(slider.center(), slider.origin + point(px(4.), px(4.)), cx);
            assert!(view.read(cx).live_audio_adjustment().is_none());
            assert_eq!(view.read(cx).value(Param::Gain(ChannelId::Master)), gain);
        })
    });
    refused(cx, h, &view, |cx| dispatch(cx, h, ImportWav));
    refused(cx, h, &view, |cx| {
        act(cx, h, |w, cx| {
            drop_files(w, cx, ruler_at(w, 0.25), vec![source])
        })
    });
    refused(cx, h, &view, |cx| dispatch(cx, h, ExportWav));
    refused(cx, h, &view, |cx| dispatch(cx, h, OpenOutput));
    refused(cx, h, &view, |cx| dispatch(cx, h, SaveProjectAs));
    refused(cx, h, &view, |cx| dispatch(cx, h, NewProject));
    refused(cx, h, &view, |cx| act(cx, h, |w, cx| w.press(OPEN, cx)));
    refused(cx, h, &view, |cx| {
        assert!(!VisualTestContext::from_window(h, cx).simulate_close())
    });
    assert!(!cx.did_prompt_for_new_path());
    assert!(!cx.did_prompt_for_paths());
    assert!(!cx.has_pending_prompt());
    act(cx, h, |w, cx| {
        let previous_dock = view.read(cx).panels.dock;
        w.press("f3", cx);
        let app = view.read(cx);
        assert_ne!(app.panels.dock, previous_dock);
        assert_eq!(app.session.origin(), origin);
        assert_eq!(app.session.revision(), revision);
        assert_eq!(app.audio_loop(), looping);
        assert_eq!(app.audio.as_ref().unwrap().status.selected, output_choice);
        w.press(SAVE, cx);
        w.press(SAVE, cx);
        assert!(w.find("save-pending").visible());
    });
    assert!(!cx.did_prompt_for_new_path());
    act(cx, h, |w, cx| w.click("stop", cx));
    pump_record(&mut output);
    wait_finished(cx, h, &view).await;
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| Some(dir.path().join("Once")));
    let saved = dir.path().join("Once/Once.foil");
    cx.wait_for(h, TIMEOUT, |_, cx| {
        saved.is_file() && !view.read(cx).session.dirty()
    })
    .await;
    assert!(!cx.did_prompt_for_new_path());
    assert!(!cx.did_prompt_for_paths());
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.update(|cx| view.read(cx).session.origin()), origin);
}

#[gpui_kit::test]
async fn record_refuses_setup_modal_import_picker_and_active_export(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, _output) = open_recording(cx, dir.path()).await;
    let track = import_at_start(cx, h, &view, wav(dir.path(), "backing.wav", RATE, RATE)).await;
    act(cx, h, |w, cx| w.click(format!("header-arm-{track:?}"), cx));
    expect_refusal(
        cx,
        h,
        &view,
        m::BUSY.in_locale(crate::messages::Locale::En),
        |cx| dispatch(cx, h, StartRecording { keyboard: false }),
    );
    choose_input(cx, h, false);
    arm(cx, h, track);

    act(cx, h, |w, cx| w.click("import-wav", cx));
    assert!(cx.did_prompt_for_paths());
    expect_refusal(
        cx,
        h,
        &view,
        m::BUSY.in_locale(crate::messages::Locale::En),
        |cx| dispatch(cx, h, StartRecording { keyboard: false }),
    );
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();

    dispatch(cx, h, OpenOutput);
    act(cx, h, |w, _| assert!(w.find("output-device").visible()));
    expect_refusal(
        cx,
        h,
        &view,
        m::BUSY.in_locale(crate::messages::Locale::En),
        |cx| dispatch(cx, h, StartRecording { keyboard: false }),
    );
    act(cx, h, |w, cx| w.press("escape", cx));

    dispatch(cx, h, ExportWav);
    act(cx, h, |w, _| assert!(w.find("export-start").visible()));
    expect_refusal(
        cx,
        h,
        &view,
        m::BUSY.in_locale(crate::messages::Locale::En),
        |cx| dispatch(cx, h, StartRecording { keyboard: false }),
    );
    act(cx, h, |w, cx| w.press("escape", cx));

    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let job = ExportJob::prepare(
                &app.session,
                &ExportSettings {
                    mastering: true,
                    range: ExportRange::SONG,
                    rate_hz: RATE,
                    depth: ExportDepth::Float32,
                },
            )
            .unwrap();
            app.render_export(job, dir.path().join("export.wav"), w, cx);
            app.request_recording(w, cx);
            assert!(app.error.as_ref().is_some_and(|error| error.is(m::BUSY)));
            assert!(!app.recording_busy());
        });
    });
    cx.wait_for(h, TIMEOUT, |_, cx| !view.read(cx).exporting())
        .await;
    assert!(dir.path().join("export.wav").is_file());
}

#[gpui_kit::test]
async fn monitoring_requires_confirmation_and_recording_only_allows_disabling_it(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    let track = add_track(cx, h, &view);
    act(cx, h, |w, cx| w.press("r", cx));
    choose_input(cx, h, false);
    arm(cx, h, track);
    pump_record(&mut output);
    assert_eq!(output.input_starts(), 0, "arming must never open input");

    let monitor = format!("header-monitor-{track:?}");
    let open_monitor = |cx: &mut TestAppContext| act(cx, h, |w, cx| w.click(monitor.clone(), cx));
    let enable_monitor = |cx: &mut TestAppContext| {
        open_monitor(cx);
        act(cx, h, |w, cx| w.click("enable-monitor", cx));
        cx.run_until_parked();
    };
    let monitored = |cx: &mut TestAppContext| {
        cx.update(|cx| view.read(cx).recording.track(track).unwrap().is_monitored())
    };

    open_monitor(cx);
    act(cx, h, |w, cx| {
        assert_eq!(
            w.find("monitor-confirm").label(),
            Some(m::PREVIEW.in_locale(crate::messages::Locale::En))
        );
        assert_eq!(
            w.find("monitor-route").label(),
            Some("Audio 1 · Mono 1 → Manual output (1, 2 ch)")
        );
        assert_eq!(output.input_starts(), 0);
        w.click("recording-cancel", cx);
    });
    pump_record(&mut output);
    assert_eq!(output.input_starts(), 0);
    assert!(!monitored(cx));

    enable_monitor(cx);
    pump_record(&mut output);
    assert_eq!(output.input_starts(), 1);
    act(cx, h, |w, cx| w.click("record", cx));
    cx.run_until_parked();
    drive(&mut output, 512);
    act(cx, h, |w, cx| {
        w.click(monitor.clone(), cx);
        assert!(!view.read(cx).recording.track(track).unwrap().is_monitored());
        assert_eq!(w.find(monitor.clone()).disabled(), Some(true));
        view.update(cx, |app, cx| app.toggle_track_monitor(track, w, cx));
        assert!(
            view.read(cx)
                .error
                .as_ref()
                .is_some_and(|error| error.is(m::STOP_FIRST))
        );
        assert!(!view.read(cx).recording_modal());
        w.click("stop", cx);
    });
    pump_record(&mut output);
    wait_finished(cx, h, &view).await;
    assert_eq!(
        output.input_starts(),
        2,
        "monitor-off must not restart capture"
    );

    enable_monitor(cx);
    pump_record(&mut output);
    act(cx, h, |w, cx| w.press("ctrl-shift-.", cx));
    assert!(!monitored(cx));
    act(cx, h, |w, cx| w.click("resume-output", cx));
    enable_monitor(cx);
    pump_record(&mut output);
    assert!(monitored(cx));
    let mut replacement = Session::empty();
    replacement.execute(Command::AddAudioTrack).unwrap();
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.replace_session(replacement, None, w, cx))
    });
    pump_record(&mut output);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
        w.render_frame(cx);
        assert!(w.find(monitor).label().unwrap().ends_with(" · Off"));
        assert!(!view.read(cx).audio.as_ref().unwrap().status.monitoring);
    });
}

#[gpui_kit::test]
async fn count_in_and_punch_keep_safety_controls_visible_in_every_phase(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    for (ix, (width, height)) in [(640., 480.), (1920., 1080.)].into_iter().enumerate() {
        cx.simulate_window_resize(h, size(px(1280.), px(800.)));
        if ix > 0 {
            act(cx, h, |w, cx| {
                view.update(cx, |app, cx| {
                    app.replace_session(Session::empty(), None, w, cx)
                })
            });
            set_access(cx, &view, Ok(InputAccess::Ready));
        }
        let track = add_track(cx, h, &view);
        act(cx, h, |w, cx| w.press("r", cx));
        select_input_and_route(cx, h);
        act(cx, h, |w, cx| {
            menu_item(w, cx, "recording-count-in", "1 bar")
        });
        cx.run_until_parked();
        act(cx, h, |w, cx| {
            w.click("punch-in-out", cx);
            w.scroll(
                "recording-setup-scroll",
                ScrollDelta::Pixels(point(px(0.), px(-250.))),
                cx,
            );
            for (id, value) in [
                ("record-punch-start", "1.2.1"),
                ("record-punch-end", "1.3.1"),
            ] {
                w.click(id, cx);
                w.press("secondary-a", cx);
                w.input(value, cx);
            }
        });
        apply_setup(cx, h);
        arm(cx, h, track);
        cx.simulate_window_resize(h, size(px(width), px(height)));
        act(cx, h, |w, cx| w.press("r", cx));
        cx.run_until_parked();
        expect_phase(cx, h, &view, "Preparing", width, height);
        let mut clock = CaptureDrive::prime(&mut output);
        clock.advance(&mut output, 128);
        expect_phase(cx, h, &view, "Count-in 4", width, height);

        act(cx, h, |w, cx| {
            if ix == 0 {
                w.press("space", cx);
            } else {
                w.click("stop", cx);
            }
        });
        expect_phase(cx, h, &view, "Finishing", width, height);
        pump_record(&mut output);
        wait_finished(cx, h, &view).await;
        assert!(cx.update(|cx| view.read(cx).session.takes().is_empty()));
        act(cx, h, |w, cx| w.press("r", cx));
        cx.run_until_parked();
        clock = CaptureDrive::prime(&mut output);
        clock.advance(&mut output, 128);
        clock.advance(&mut output, BEAT_FRAMES);
        expect_phase(cx, h, &view, "Count-in 3", width, height);
        clock.advance(&mut output, 3 * BEAT_FRAMES - 128 + 512);
        expect_phase(cx, h, &view, "Waiting for punch", width, height);
        clock.advance(&mut output, BEAT_FRAMES);
        expect_phase(cx, h, &view, "Recording · Take 1", width, height);
        act(cx, h, |w, cx| w.click("stop", cx));
        expect_phase(cx, h, &view, "Finishing", width, height);
        pump_record(&mut output);
        wait_finished(cx, h, &view).await;
        assert_eq!(cx.update(|cx| view.read(cx).session.takes().len()), 1);
    }
}

#[gpui_kit::test]
async fn monitoring_open_failures_clear_the_toggle_and_report_each_attempt(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    let track = add_track(cx, h, &view);
    dispatch(cx, h, RecordingSetup);
    choose_input(cx, h, false);
    output.set_input_open_failure(true);
    let monitor = format!("header-monitor-{track:?}");
    let mut first_failure = None;
    for _ in 0..2 {
        act(cx, h, |w, cx| w.click(monitor.clone(), cx));
        act(cx, h, |w, cx| w.click("enable-monitor", cx));
        cx.run_until_parked();
        assert!(cx.update(|cx| view.read(cx).recording.track(track).unwrap().is_monitored()));
        pump_record(&mut output);
        act(cx, h, |w, cx| {
            view.update(cx, |app, cx| app.audio_update(w, cx));
            w.render_frame(cx);
            let status = w.find("arrange-status");
            let error = status.label().unwrap();
            assert!(
                status.visible() && error.contains("Refresh inputs"),
                "{error}"
            );
            assert!(w.find(monitor.clone()).label().unwrap().ends_with(" · Off"));
            if let Some(first) = &first_failure {
                assert_eq!(error, first);
            } else {
                first_failure = Some(error.to_owned());
            }
        });
    }
    assert_eq!(output.input_starts(), 0);
}

async fn pick_output_rate(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    output: &mut ManualOutput,
    label: &str,
) {
    pump_record(output);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("output-rate")
            .is_some_and(|button| button.visible() && button.disabled().is_none())
    })
    .await;
    act(cx, h, |w, cx| w.click("output-rate", cx));
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| {
        let mut menu = w.within("popup-menu");
        let item = menu.find_by_label(label).path().last().unwrap().clone();
        menu.click(item, cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| w.click("settings-confirm", cx));
    pump_record(output);
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("output-device").is_none())
        .await;
}

#[gpui_kit::test]
async fn setup_links_to_audio_output_when_inputs_cannot_use_its_rate(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    let _track = add_track(cx, h, &view);
    dispatch(cx, h, OpenOutput);
    pick_output_rate(cx, h, &mut output, "44.1 kHz").await;
    dispatch(cx, h, RecordingSetup);
    act(cx, h, |w, cx| {
        assert_eq!(
            view.read(cx)
                .audio
                .as_ref()
                .unwrap()
                .status
                .selected
                .as_ref()
                .unwrap()
                .rate_hz,
            44_100,
        );
        assert!(w.find("recording-audio-output").visible());
        w.click("recording-audio-output", cx);
    });
    pick_output_rate(cx, h, &mut output, "48 kHz").await;
    dispatch(cx, h, RecordingSetup);
    act(cx, h, |w, _| {
        assert!(w.try_find("recording-audio-output").is_none())
    });
    choose_input(cx, h, false);

    dispatch(cx, h, OpenOutput);
    pick_output_rate(cx, h, &mut output, "44.1 kHz").await;
    dispatch(cx, h, RecordingSetup);
    act(cx, h, |w, _| {
        assert!(
            w.find("input-device")
                .label()
                .unwrap()
                .contains("Manual input")
        );
        assert!(w.find("recording-audio-output").visible());
    });
}

#[gpui_kit::test]
async fn preferences_recording_setup_handoff_preserves_focus_and_never_opens_input(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    let first = add_track(cx, h, &view);
    let selected = add_track(cx, h, &view);
    assert_ne!(selected, first);
    act(cx, h, |w, cx| w.click("toolbar-audio-output", cx));
    pump_record(&mut output);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("settings-recording-setup").disabled().is_none()
    })
    .await;
    act(cx, h, |w, cx| {
        assert_eq!(
            w.find("recording-device").value(),
            Some("No input connected")
        );
        w.click("settings-recording-setup", cx);
        assert!(w.try_find("settings-dialog").is_none());
        assert!(w.find("apply-recording-setup").visible());
        let name = view.read(cx).session.channel(selected).unwrap().name();
        assert!(w.find("input-track").label().unwrap().ends_with(name));
        w.press("escape", cx);
        assert!(w.try_find("apply-recording-setup").is_none());
    });
    act(cx, h, |w, cx| {
        w.simulate_next_frame(cx);
        w.render_frame(cx);
        assert_eq!(w.find("toolbar-audio-output").focused(), Some(true));
    });

    dispatch(cx, h, RecordingSetup);
    pump_record(&mut output);
    choose_input(cx, h, false);
    pump_record(&mut output);
    act(cx, h, |w, cx| w.click("toolbar-audio-output", cx));
    pump_record(&mut output);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("recording-device")
            .value()
            .is_some_and(|value| value == "Manual input (1, 1 ch) · Selected")
    })
    .await;
    assert_eq!(output.input_starts(), 0);
}

#[gpui_kit::test]
async fn rejected_output_apply_leaves_recording_setup_closed_and_keeps_panic(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    add_track(cx, h, &view);
    let previous = act(cx, h, |w, cx| {
        let previous = view
            .read(cx)
            .audio
            .as_ref()
            .unwrap()
            .status
            .selected
            .clone()
            .unwrap();
        w.press("ctrl-shift-.", cx);
        w.click("toolbar-audio-output", cx);
        previous
    });
    pump_record(&mut output);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("output-device").disabled().is_none()
    })
    .await;
    act(cx, h, |w, cx| {
        menu_item(w, cx, "output-device", "Manual output (2, 2 ch)")
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| menu_item(w, cx, "output-rate", "44.1 kHz"));
    cx.run_until_parked();

    act(cx, h, |w, cx| {
        assert_eq!(w.find("settings-recording-setup").disabled(), Some(true));
        assert_eq!(
            w.find("settings-recording-reason").label(),
            Some("Apply or cancel your changes first.")
        );
        assert_eq!(w.find("output-latency").value(), Some("Unavailable"));
        assert!(w.find("settings-apply").disabled().is_none());
        // The alternate device disappears after choosing a draft, before Apply reaches the engine.
        output.disconnect_secondary_output();
        w.click("settings-apply", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.find("settings-dialog").visible());
        assert!(w.find("output-details").visible());
        assert!(w.find("output-rate").label().unwrap().ends_with("44.1 kHz"));
        assert_eq!(w.find("output-latency").value(), Some("Unavailable"));
        assert_eq!(w.find("settings-recording-setup").disabled(), Some(true));
        assert!(w.try_find("apply-recording-setup").is_none());
        let status = &view.read(cx).audio.as_ref().unwrap().status;
        assert_eq!(status.selected.as_ref(), Some(&previous));
        assert!(status.panic_latched);
    });
    assert_eq!(output.input_starts(), 0);
}

#[gpui_kit::test]
async fn redo_does_not_rearm_a_track_whose_add_was_undone(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    let track = add_track(cx, h, &view);
    act(cx, h, |w, cx| w.press("r", cx));
    choose_input(cx, h, false);
    arm(cx, h, track);
    act(cx, h, |w, cx| {
        w.press(UNDO, cx);
        assert!(view.read(cx).session.channel(track).is_none());
        assert!(view.read(cx).recording.track(track).is_none());
        w.press(REDO, cx);
        assert!(view.read(cx).session.channel(track).is_some());
        assert!(view.read(cx).audio.as_ref().unwrap().project_ready);
        assert!(
            w.find(format!("header-arm-{track:?}"))
                .label()
                .unwrap()
                .ends_with(" · Off")
        );
        w.press("r", cx);
    });
    assert_feedback(cx, h, m::ARM_FIRST.in_locale(crate::messages::Locale::En));
    pump_record(&mut output);
    assert_eq!(output.input_starts(), 0);
}
