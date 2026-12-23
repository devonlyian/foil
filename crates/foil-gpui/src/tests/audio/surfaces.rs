use foil_dsp::wav::RecordingWriter;
use foil_project::{
    session::{RecordedPass, RecordedTrack},
    time::{MIDI_PPQ, Time},
};
use gpui_kit::{ElementId, component::Theme};
use serde_json::json;

use super::{
    music_workflow::{audition_ready, notes, proposal, send_prompt},
    recording::menu_item,
    *,
};
use crate::{
    assistant::tests::{Fixture, reveal},
    editor::fades::FadeTarget,
};

fn reaches(w: &Window, id: impl Into<ElementId>) {
    let id = id.into();
    let target = w.find(id.clone());
    let bounds = target.bounds();
    let window = w.viewport_size();
    let min = w.rem_size() * 1.5;
    assert!(
        target.visible()
            && bounds.size.width >= min
            && bounds.size.height >= min
            && bounds.left() >= px(0.)
            && bounds.right() <= window.width
            && bounds.top() >= px(0.)
            && bounds.bottom() <= window.height,
        "{id:?} at {window:?}, rem {}, visible {}, bounds {bounds:?}, min {min}",
        w.rem_size(),
        target.visible(),
    );
}

fn transport_reaches(w: &Window) {
    for id in ["return", "play", "stop", "record", "loop", "tempo"] {
        reaches(w, id);
    }
}

fn resize_surfaces(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    mut assert_surface: impl FnMut(&mut Window, &mut App),
) {
    for &(width, height) in SUPPORTED_SIZES.iter().chain(SUPPORTED_SIZES.iter().rev()) {
        cx.simulate_window_resize(h, size(px(width), px(height)));
        act(cx, h, &mut assert_surface);
    }
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    cx.simulate_window_scale_factor_change(h, 2.);
    act(cx, h, &mut assert_surface);
    let default_size = cx.update(|cx| Theme::global(cx).font_size);
    cx.update(|cx| Theme::update(cx, |theme| theme.font_size = px(18.)));
    for (width, height) in [(640., 480.), (1280., 800.)] {
        cx.simulate_window_resize(h, size(px(width), px(height)));
        act(cx, h, &mut assert_surface);
    }
    cx.update(|cx| Theme::update(cx, |theme| theme.font_size = default_size));
    cx.simulate_window_scale_factor_change(h, 1.);
}

#[gpui_kit::test]
async fn empty_session_opens_browser_and_switches_the_shared_dock(cx: &mut TestAppContext) {
    let (h, view, _) = open_manual(cx).await;
    act(cx, h, |w, cx| {
        w.click("browser-home-instruments", cx);
        assert!(w.find("browser-foil-piano").visible());
        w.click("browser-group-foil", cx);
        assert!(w.try_find("browser-foil-piano").is_none());
        w.press("enter", cx);
        assert!(w.find("browser-foil-piano").visible());
        assert!(w.find("timeline-ruler").visible());
        for id in [
            "inspector-heading",
            "edit-empty",
            "mixer-bank",
            "single-channel-panel",
        ] {
            assert!(w.try_find(id).is_none(), "{id} visible on startup");
        }
        let controls = ["edit", "single-channel", "mix", "browser-toggle"];
        for buttons in controls.windows(2) {
            assert!(w.find(buttons[0]).bounds().right() <= w.find(buttons[1]).bounds().left());
        }
        w.press("f2", cx);
        assert!(w.find("edit-empty").visible());
        for id in [
            "editor-toolbar",
            "edit-track-heading",
            "edit-ruler",
            "edit-lane",
        ] {
            assert!(w.find(id).visible());
        }
        w.click("single-channel", cx);
        assert!(w.find("single-channel-empty").visible());
        assert!(w.find("single-channel-select").visible());
        assert!(w.try_find("edit-empty").is_none());
        assert!(w.find("browser-foil-piano").visible());
        w.press("f3", cx);
        assert!(w.find("mix-channel-Master").visible());
        assert!(w.try_find("single-channel-panel").is_none());
        w.press("f3", cx);
        assert!(w.try_find("mixer-bank").is_none());
    });
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    act(cx, h, |w, cx| {
        w.press("f2", cx);
        assert!(w.find("edit-empty").visible());
        assert!(w.try_find("timeline-ruler").is_none());
        w.press("escape", cx);
        assert!(w.find("timeline-ruler").visible());
        assert!(w.try_find("panic").is_none());
        assert_eq!(view.read(cx).transport.beat, 0.);
        assert!(!view.read(cx).session.dirty());
    });
}

#[gpui_kit::test]
async fn source_track_pickers_keep_duplicate_names_distinct_across_panels(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, output) = open_manual(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    act(cx, h, |w, cx| {
        w.click("arrange-track-list", cx);
        assert_eq!(
            w.within("popup-menu")
                .find_by_label("No tracks to select")
                .disabled(),
            Some(true)
        );
        w.press("escape", cx);
        reaches(w, "add-audio-track");
    });
    let wav_track =
        import_at_start(cx, h, &view, wav(dir.path(), "Lead.wav", 48_000, 48_000)).await;
    let (empty_track, fixture) = act(cx, h, |w, cx| {
        w.click("add-audio-track", cx);
        let app = view.read(cx);
        let mut file = serde_json::to_value(app.session.to_project_file().unwrap()).unwrap();
        // An opened project can contain names that the track creation UI would disambiguate.
        for track in file["tracks"].as_array_mut().unwrap() {
            track["name"] = json!("동명");
        }
        file.as_object_mut().unwrap().remove("versions");
        (app.selected, file)
    });
    let file = dir.path().join("Duplicate names.foil");
    std::fs::write(&file, serde_json::to_vec(&fixture).unwrap()).unwrap();
    let origin = cx.update(|cx| view.read(cx).session.origin());
    act(cx, h, |w, cx| w.press(document::OPEN, cx));
    cx.simulate_prompt_answer(
        crate::messages::project::DONT_SAVE.in_locale(crate::messages::Locale::En),
    );
    cx.run_until_parked();
    document::choose_open_path(cx, &file);
    cx.wait_for(h, TIMEOUT, |_, cx| view.read(cx).session.origin() != origin)
        .await;

    let revision = cx.update(|cx| view.read(cx).session.revision());
    act(cx, h, |w, cx| {
        w.click("arrange-track-options", cx);
        crate::tests::responsive::select_menu_item(w, cx, "Inspector");
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("inspector-panel")
            .is_some_and(|panel| panel.visible())
    })
    .await;
    act(cx, h, |w, cx| {
        let clip = view.read(cx).session.clips()[0].id();
        w.click(format!("timeline-clip-{clip:?}"), cx);
        assert_eq!(view.read(cx).selected, wav_track);
        assert_eq!(w.find("inspector-output").label(), Some("Output · Master"));
        assert!(w.find("inspector-clip-source").visible());
        w.click("arrange-track-list", cx);
        assert_eq!(
            w.within("popup-menu").find_by_label("1 · 동명").checked(),
            Some(true)
        );
        crate::tests::responsive::select_menu_item(w, cx, "2 · 동명");
        assert_eq!(view.read(cx).selected, empty_track);
        assert!(w.try_find("inspector-clip-source").is_none());
        assert_eq!(view.read(cx).session.revision(), revision);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;

    act(cx, h, |w, cx| {
        w.click("inspector-recording-setup", cx);
        w.click("recording-cancel", cx);
        assert_eq!(output.input_starts(), 0);
        w.press("f2", cx);
        w.click("edit-track-select", cx);
        assert_eq!(
            w.within("popup-menu").find_by_label("2 · 동명").checked(),
            Some(true)
        );
        crate::tests::responsive::select_menu_item(w, cx, "1 · 동명");
        assert_eq!(view.read(cx).selected, wav_track);
        assert!(w.find("edit-ruler").visible());
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
    act(cx, h, |w, cx| {
        w.press("enter", cx);
        assert_eq!(
            w.within("popup-menu").find_by_label("1 · 동명").checked(),
            Some(true)
        );
        w.press("escape", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
    act(cx, h, |w, cx| {
        w.press("f3", cx);
        let name = format!("inspector-channel-{wav_track:?}");
        assert_eq!(w.find(name).label(), Some("동명"));
        assert!(w.find(format!("mix-strip-{wav_track:?}")).visible());
        w.click("mix-channel-Master", cx);
        assert_eq!(view.read(cx).selected, ChannelId::Master);
        assert!(w.try_find("inspector-recording-setup").is_none());
        assert!(w.try_find("inspector-clip-source").is_none());
        assert_eq!(view.read(cx).session.revision(), revision);
        w.press("f3", cx);
    });

    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    act(cx, h, |w, cx| {
        for id in [
            "arrange-track-options",
            "arrange-track-list",
            "add-audio-track",
        ] {
            reaches(w, id);
        }
        w.click("arrange-track-list", cx);
        crate::tests::responsive::select_menu_item(w, cx, "2 · 동명");
        assert_eq!(view.read(cx).selected, empty_track);
        assert_eq!(view.read(cx).session.revision(), revision);
    });
}

#[gpui_kit::test]
async fn audio_editor_keeps_the_selected_track_frame_without_a_clip(cx: &mut TestAppContext) {
    let (h, view, _) = open_manual(cx).await;
    choose_view(cx, h, "Add audio track").await;
    let (audio, name) = act(cx, h, |w, cx| {
        let app = view.read(cx);
        let track = app.session.channel(app.selected).unwrap();
        let id = track.id();
        let name = track.name().to_owned();
        assert!(app.clip_id().is_none());
        w.press("f2", cx);
        assert_eq!(w.find("edit-track-heading").label(), Some(name.as_str()));
        assert!(w.try_find("edit-empty").is_none());
        assert!(w.try_find("edit-material").is_none());

        let ruler = w.find("edit-ruler").bounds();
        let lane = w.find("edit-lane").bounds();
        let level = w.find("edit-level").bounds();
        assert_eq!(ruler.bottom(), lane.top());
        assert_eq!(ruler.left(), lane.left());
        assert_eq!(level.right(), lane.left());
        assert_eq!(level.top(), lane.top());
        let revision = view.read(cx).session.revision();

        w.click_at("edit-ruler", point(px(39.), px(12.)), cx);
        let snapped = view.read(cx).transport.beat;
        assert!(snapped > 0.);
        assert!(w.find("edit-ruler").focused().unwrap_or(false));
        w.click("edit-snap", cx);
        w.click_at("edit-ruler", point(px(39.), px(12.)), cx);
        assert_ne!(view.read(cx).transport.beat, snapped);
        assert_eq!(view.read(cx).session.revision(), revision);

        w.click("edit-close", cx);
        assert!(w.try_find("edit-ruler").is_none());
        assert!(w.find("timeline-ruler").visible());
        assert_eq!(view.read(cx).selected, id);
        (id, name)
    });
    act(cx, h, |w, cx| {
        w.click("browser-tab-instruments", cx);
        assert!(w.find("browser-foil-piano").visible());
        w.click("browser-foil-piano", cx);
        w.press("enter", cx);
        w.press("f2", cx);
        assert!(w.find("piano-grid").visible());
        w.click("edit-track-select", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_some())
        .await;
    act(cx, h, |w, cx| {
        crate::tests::responsive::select_menu_item(w, cx, &name);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("popup-menu").is_none())
        .await;
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).selected, audio);
        assert!(w.find("edit-ruler").visible());
        assert!(w.try_find("piano-grid").is_none());
    });
}

#[gpui_kit::test]
async fn au_instrument_preview_checkbox_stays_reachable_in_the_korean_editor(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        cx.set_global(crate::preferences::Preferences::load(None, Some("ko")));
    });
    let (h, view, output) = open_manual(cx).await;
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    let revision = act(cx, h, |w, cx| {
        w.click("browser-tab-instruments", cx);
        w.click("browser-foil-piano", cx);
        w.press("enter", cx);
        if w.try_find("return-timeline")
            .is_some_and(|button| button.visible())
        {
            w.click("return-timeline", cx);
        }
        w.press("f2", cx);
        assert_eq!(w.find("piano-grid").focused(), Some(true));
        view.read(cx).session.revision()
    });
    let mut enabled = false;
    for (width, height, dark) in [(1628., 1044., true), (640., 480., false)] {
        cx.update(|cx| crate::theme::change(dark, None, cx));
        cx.simulate_window_resize(h, size(px(width), px(height)));
        act(cx, h, |w, cx| {
            let id = "piano-preview-notes";
            if !w.find(id).visible() {
                w.scroll(
                    "edit-increase",
                    ScrollDelta::Pixels(point(px(0.), px(-300.))),
                    cx,
                );
            }
            reaches(w, id);
            let preview = w.find(id);
            assert_eq!(preview.label(), Some("음표 미리 듣기"));
            assert_eq!(preview.checked(), Some(enabled));
            tab_to(w, cx, id);
            w.press("space", cx);
            enabled = !enabled;
            assert_eq!(w.find(id).checked(), Some(enabled));
            assert_eq!(w.find(id).focused(), Some(true));
            assert!(
                !view.read(cx).transport.playing,
                "Space belongs to the checkbox"
            );

            // Leave the properties focus on a hidden control and reopen by keyboard.
            w.press("f2", cx);
            assert!(w.try_find(id).is_none());
            w.press("f2", cx);
            assert_eq!(w.find("piano-grid").focused(), Some(true));
            assert_eq!(w.find(id).checked(), Some(enabled));
            assert_eq!(view.read(cx).session.revision(), revision);
        });
    }
    assert_eq!(
        output.output_starts(),
        0,
        "changing the option alone plays nothing"
    );
}

#[gpui_kit::test]
async fn responsive_piano_history_connections_and_comp_keep_commands_reachable(
    cx: &mut TestAppContext,
) {
    const RATE: u32 = 48_000;
    const TAKE_FRAMES: usize = RATE as usize;
    let folder = tempfile::tempdir().unwrap();
    let (h, view, _) = open_manual(cx).await;
    act(cx, h, |w, cx| {
        w.click("browser-tab-instruments", cx);
        assert!(w.find("browser-foil-piano").visible());
        w.click("browser-foil-piano", cx);
        w.press("enter", cx);
        w.press("f2", cx);
        let app = view.read(cx);
        let track = app.session.channel(app.selected).unwrap();
        let heading = w.find("edit-track-heading");
        assert_eq!(heading.label(), Some(track.name()));
        assert_eq!(heading.bounds().top(), w.find("piano-grid").bounds().top());
        w.press("enter", cx);
        w.click("piano-zoom-in", cx);
        w.click("loop", cx);
        w.click("play", cx);
    });
    let (clip, loop_range) = cx.update(|cx| {
        let app = view.read(cx);
        (app.clip_id().unwrap(), app.loop_region())
    });
    let original = notes(cx, &view);
    assert!(!original.is_empty());
    resize_surfaces(cx, h, |w, cx| {
        transport_reaches(w);
        for id in [
            "piano-grid",
            "piano-tool",
            "piano-tool-paint",
            "piano-tool-eraser",
            "piano-zoom-in",
            "piano-zoom-slider",
            "piano-edit-event",
        ] {
            reaches(w, id);
        }
        let app = view.read(cx);
        assert_eq!(app.clip_id(), Some(clip));
        assert!(app.transport.looping && app.transport.playing);
        assert_eq!(app.loop_region(), loop_range);
    });
    assert_eq!(notes(cx, &view), original);
    act(cx, h, |w, cx| {
        w.click("stop", cx);
        w.click("piano-edit-event", cx);
    });
    resize_surfaces(cx, h, |w, _| {
        reaches(w, "midi-numeric-confirm");
        reaches(w, "midi-numeric-cancel");
    });
    act(cx, h, |w, cx| w.click("midi-numeric-cancel", cx));
    choose_view(cx, h, "History").await;
    resize_surfaces(cx, h, |w, _| {
        transport_reaches(w);
        for id in [
            "history-new-branch",
            "history-new-checkpoint",
            "history-branch",
        ] {
            reaches(w, id);
        }
    });
    act(cx, h, |w, cx| w.click("history-new-checkpoint", cx));
    resize_surfaces(cx, h, |w, _| {
        reaches(w, "history-dialog-confirm");
        reaches(w, "history-dialog-cancel");
    });
    act(cx, h, |w, cx| w.click("history-dialog-cancel", cx));
    choose_view(cx, h, "Settings…").await;
    act(cx, h, |w, cx| w.click("settings-connections", cx));
    resize_surfaces(cx, h, |w, _| {
        for id in [
            "assistant-model-selector",
            "connection-add",
            "connections-back",
            "settings-cancel",
        ] {
            reaches(w, id);
        }
    });
    act(cx, h, |w, cx| w.click("settings-cancel", cx));
    act(cx, h, |w, cx| menu_item(w, cx, "view", "Arrange"));
    cx.run_until_parked();

    // Seed real takes without opening hardware, then exercise the editor.
    choose_view(cx, h, "Add audio track").await;
    let takes = [
        "First tracking pass.wav",
        "Second tracking pass with a long name.wav",
    ]
    .map(|name| {
        let path = folder.path().join(name);
        let mut wav = RecordingWriter::new(std::fs::File::create(&path).unwrap(), RATE, 1).unwrap();
        for _ in 0..TAKE_FRAMES / 4800 {
            wav.write_interleaved(&[0.125; 4800]).unwrap();
        }
        wav.finish().unwrap();
        crate::import::check_file(&path).unwrap()
    });
    let track_clip = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            let track = app.selected;
            for source in takes {
                let pass = RecordedPass::new(
                    app.session.origin(),
                    app.session.revision(),
                    Time::ZERO..Time::from_frames(TAKE_FRAMES as u64, RATE).unwrap(),
                    vec![RecordedTrack::new(track, source, Time::ZERO)],
                );
                app.execute(Command::RecordPass(pass), w, cx);
            }
            assert_eq!(app.session.recorded_takes(track).count(), 2);
            app.session
                .clips()
                .iter()
                .find(|clip| clip.channel() == track)
                .unwrap()
                .id()
        })
    });
    choose_view(cx, h, "Show takes").await;
    resize_surfaces(cx, h, |w, _| {
        transport_reaches(w);
        for id in ["use-whole-take", "link-tracks", "active-comp"] {
            reaches(w, id);
        }
    });
    act(cx, h, |w, cx| menu_item(w, cx, "view", "Arrange"));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        w.double_click(format!("timeline-clip-{track_clip:?}"), cx)
    });
    let fade = format!("fade-handle-{:?}", FadeTarget::In(track_clip));
    resize_surfaces(cx, h, |w, _| {
        transport_reaches(w);
        let handle = w.within("edit-material").find(fade.clone());
        assert!(handle.visible(), "fade handle at {:?}", w.viewport_size());
        let min = w.rem_size() * 1.5;
        assert!(
            handle.bounds().size.width >= min && handle.bounds().size.height >= min,
            "{:?}",
            handle.bounds()
        );
    });
}

#[gpui_kit::test]
async fn responsive_assistant_review_and_failure_keep_decisions_reachable(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(folder.path(), cx);
    let (h, view, _) = open_manual(cx).await;
    choose_view(cx, h, "Assistant").await;
    act(cx, h, |w, cx| {
        w.click(
            (
                "assistant-mode",
                foil_ai::tools::PermissionMode::Agent as usize,
            ),
            cx,
        )
    });

    let prompt = "Compose a piano note";
    send_prompt(cx, h, prompt);
    fixture.receive(cx, h).await.reply(proposal("create_instrument_clip", json!({
        "start_pulse":0, "length_pulses":MIDI_PPQ, "cc":[],
        "notes":[{"channel":0,"pitch":62,"start_pulse":0,"duration_pulses":MIDI_PPQ,"velocity":96}],
    })));
    audition_ready(cx, h).await;
    resize_surfaces(cx, h, |w, cx| {
        transport_reaches(w);
        for id in [
            "assistant-apply",
            "assistant-discard",
            "assistant-keep",
            "assistant-confirm-scope",
        ] {
            reaches(w, id);
        }
        reveal(w, "audition-listen", cx);
        reaches(w, "audition-listen");
    });
    act(cx, h, |w, cx| w.click("assistant-discard", cx));

    send_prompt(cx, h, prompt);
    fixture
        .receive(cx, h)
        .await
        .reply(proposal("unknown_tool", json!({})));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("assistant-status").label() == Some("Request failed")
    })
    .await;
    assert!(notes(cx, &view).is_empty());
    resize_surfaces(cx, h, |w, cx| {
        transport_reaches(w);
        reaches(w, "assistant-confirm-scope");
        assert!(w.try_find("assistant-apply").is_none());
        reveal(w, "assistant-notice", cx);
        assert!(w.find("assistant-notice").visible());
    });
}
