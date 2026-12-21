use super::*;
use foil_audio::{MidiInputSource, MidiPort};
use foil_project::session::{TakeKind, midi::MidiNote};

fn add_piano(w: &mut Window, cx: &mut App) {
    show_browser(w, cx);
    w.click("browser-tab-instruments", cx);
    w.click("browser-foil-piano", cx);
    w.press("enter", cx);
    w.press("f2", cx);
}

fn notes(app: &FoilApp) -> Vec<MidiNote> {
    app.session
        .clips()
        .iter()
        .flat_map(|clip| match clip.material() {
            Material::Midi(phrase) => phrase.notes(),
            _ => &[],
        })
        .copied()
        .collect()
}

fn open_keys(cx: &mut TestAppContext, h: AnyWindowHandle) {
    act(cx, h, |w, cx| {
        add_piano(w, cx);
        w.press("r", cx);
        assert!(w.find("midi-source").visible());
    });
    act(cx, h, |w, cx| {
        menu_item(w, cx, "midi-source", "Computer keyboard")
    });
    cx.run_until_parked();
    apply_setup(cx, h);
    act(cx, h, |w, cx| {
        w.press("r", cx);
        w.click("piano-performance", cx);
        assert_eq!(w.find("piano-grid").focused(), Some(true));
    });
}

struct MidiDrive {
    output: ManualOutput,
    frame: usize,
}

impl MidiDrive {
    fn advance(&mut self, to: usize) -> bool {
        pump_record(&mut self.output);
        let mut samples = [0.; 1024];
        let mut heard = false;
        while self.frame < to {
            let n = (to - self.frame).min(samples.len() / 2);
            self.output
                .render_at(&mut samples[..n * 2], 2, ns(self.frame));
            heard |= samples[..n * 2].iter().any(|sample| sample.abs() > 0.0001);
            self.frame += n;
            pump_record(&mut self.output);
        }
        heard
    }
}

#[gpui_kit::test]
async fn midi_record_keyboard_mapping_then_loop_takes_and_range_undo(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, output) = open_recording(cx, dir.path()).await;
    set_access(cx, &view, Err(InputAccessError::Denied));
    open_keys(cx, h);
    act(cx, h, |w, cx| {
        assert_eq!(
            w.find("midi-recording-mode").label(),
            Some("MIDI: Computer keyboard · Merge")
        );
        w.click("record", cx);
        assert_eq!(w.find("piano-grid").focused(), Some(true));
    });
    let mut drive = MidiDrive { output, frame: 0 };
    drive.advance(250);
    act(cx, h, |w, cx| {
        w.key_down("a", false, cx);
        w.key_down("a", true, cx);
        w.key_down("shift-s", false, cx);
        w.key_up("shift-s", cx);
        w.press("x", cx);
        w.key_down("x", true, cx);
    });
    assert!(drive.advance(750));
    act(cx, h, |w, cx| {
        w.key_up("a", cx);
        w.key_down("k", false, cx);
        w.press("z", cx);
        for key in ["w", "s", "e", "d", "f", "t", "g", "y", "h", "u", "j"] {
            w.key_down(key, false, cx);
        }
    });
    drive.advance(1250);
    act(cx, h, |w, cx| {
        for key in ["k", "w", "s", "e", "d", "f", "t", "g", "y", "h", "u", "j"] {
            w.key_up(key, cx);
        }
    });
    drive.advance(2000);
    act(cx, h, |w, cx| w.click("stop", cx));
    pump_record(&mut drive.output);
    wait_finished(cx, h, &view).await;
    assert_eq!(drive.output.input_starts(), 0);
    let merged = cx.update(|cx| notes(view.read(cx)));
    let mut pitches = merged.iter().map(|note| note.pitch).collect::<Vec<_>>();
    pitches.sort_unstable();
    assert_eq!(pitches, (60..72).chain([84]).collect::<Vec<_>>());
    assert!(
        merged
            .iter()
            .all(|note| note.velocity == 96 && note.duration_pulses == 20)
    );

    act(cx, h, |w, cx| w.click("return", cx));
    choose_view(cx, h, "Recording setup…").await;
    act(cx, h, |w, cx| {
        w.click("midi-key-velocity", cx);
        w.press("secondary-a", cx);
        w.input("83", cx);
        if !w.find("loop-takes").visible() {
            w.scroll(
                "recording-setup-scroll",
                ScrollDelta::Pixels(point(px(0.), px(-450.))),
                cx,
            );
        }
        w.click("loop-takes", cx);
        w.scroll(
            "recording-setup-scroll",
            ScrollDelta::Pixels(point(px(0.), px(-450.))),
            cx,
        );
        w.click("record-loop-end", cx);
        w.press("secondary-a", cx);
        w.input("1.2.1", cx);
    });
    apply_setup(cx, h);
    act(cx, h, |w, cx| {
        assert_eq!(
            w.find("midi-recording-mode").label(),
            Some("MIDI: Computer keyboard · Takes")
        );
        w.click("record", cx);
        assert_eq!(w.find("piano-grid").focused(), Some(true));
    });
    let start = drive.frame;
    for (ix, key) in ["s", "f", "h"].into_iter().enumerate() {
        let at = start + ix * BEAT_FRAMES;
        drive.advance(at + 1000);
        act(cx, h, |w, cx| w.key_down(key, false, cx));
        drive.advance(at + 2000);
        act(cx, h, |w, cx| w.key_up(key, cx));
        drive.advance(at + 3000);
    }
    act(cx, h, |w, cx| w.click("stop", cx));
    pump_record(&mut drive.output);
    wait_finished(cx, h, &view).await;
    let (first, history) = cx.update(|cx| {
        let app = view.read(cx);
        let recorded = app
            .session
            .midi_takes()
            .iter()
            .filter(|take| take.kind() == TakeKind::Recorded)
            .collect::<Vec<_>>();
        assert_eq!(
            recorded
                .iter()
                .map(|take| take.pulse_range())
                .collect::<Vec<_>>(),
            [0..960, 0..960, 0..120]
        );
        assert_eq!(
            notes(app)
                .iter()
                .map(|note| (note.pitch, note.velocity))
                .collect::<Vec<_>>(),
            [(65, 83)]
        );
        (recorded[0].id(), app.session.history().past().len())
    });
    let reported = act(cx, h, |w, cx| {
        w.click("recording-report", cx);
        let label = w.find("recording-stop-detail");
        let detail = label.label().unwrap();
        assert!(detail.contains("Computer keyboard · Takes") && detail.contains("Passes: 3"));
        let path = detail
            .split_once("Original recording folder:\n")
            .and_then(|(_, rest)| rest.lines().next())
            .expect("the recording report names the original folder");
        assert!(!path.starts_with(r"\\?\"), "{detail}");
        w.click("recording-stop-done", cx);
        std::path::PathBuf::from(path)
    });
    let registry = dir.path().join("recordings").canonicalize().unwrap();
    assert_eq!(
        reported.canonicalize().unwrap().parent(),
        Some(registry.as_path())
    );
    choose_view(cx, h, "Show takes").await;
    act(cx, h, |w, cx| {
        assert!(w.try_find("link-tracks").is_none());
        let lane = w.find(format!("take-notes-{}", first.get()));
        // Start at the left boundary; a quarter-beat range includes the new note.
        w.click_at(
            format!("take-notes-{}", first.get()),
            point(px(1.), lane.bounds().size.height / 2.),
            cx,
        );
        w.press("shift-right", cx);
        w.press("enter", cx);
        let app = view.read(cx);
        assert_eq!(
            notes(app).iter().map(|note| note.pitch).collect::<Vec<_>>(),
            [62]
        );
        assert_eq!(app.session.history().past().len(), history + 1);
        w.press(UNDO, cx);
        assert_eq!(
            notes(view.read(cx))
                .iter()
                .map(|note| note.pitch)
                .collect::<Vec<_>>(),
            [65]
        );
    });
}

#[gpui_kit::test]
async fn midi_record_focus_ime_gutter_and_panic(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, output) = open_recording(cx, dir.path()).await;
    act(cx, h, |w, _| w.activate_window());
    cx.run_until_parked();
    act(cx, h, |w, _| assert!(w.is_window_active()));
    open_keys(cx, h);
    let mut drive = MidiDrive { output, frame: 0 };
    drive.advance(128);
    act(cx, h, |w, cx| w.key_down("a", false, cx));
    assert!(drive.advance(1024));
    act(cx, h, |w, cx| {
        show_browser(w, cx);
        focus_browser_search(w, cx);
        let input = view.read(cx).browser.input.clone();
        let bounds = w.find("search").bounds();
        TestInput::new(ElementInputHandler::new(bounds, input.clone()), w).compose_text(
            None,
            "한",
            Some(1..1),
            cx,
        );
        w.key_down("d", false, cx);
        w.key_up("d", cx);
        assert!(input.read(cx).is_composing());
        assert_eq!(w.find("search").focused(), Some(true));
    });
    cx.run_until_parked();
    assert!(!drive.advance(2048));
    let gutter = act(cx, h, |w, cx| {
        let input = view.read(cx).browser.input.clone();
        let bounds = w.find("search").bounds();
        TestInput::new(ElementInputHandler::new(bounds, input), w).unmark_text(cx);
        w.key_up("a", cx);
        let grid = w.find("piano-grid").bounds();
        let center = point(grid.left() + px(12.), grid.center().y);
        w.pointer_down(center, MouseButton::Left, cx);
        center
    });
    assert!(drive.advance(3072));
    act(cx, h, |w, cx| {
        w.dispatch_event(
            PlatformInput::MouseExited(gpui_kit::MouseExitEvent {
                position: gutter,
                ..Default::default()
            }),
            cx,
        );
    });
    assert!(!drive.advance(3584));
    act(cx, h, |w, cx| w.key_down("g", false, cx));
    assert!(drive.advance(4096));
    act(cx, h, |w, cx| w.press("ctrl-shift-.", cx));
    let mut block = [f32::NAN; 128];
    drive.output.render_at(&mut block, 2, ns(drive.frame));
    drive.frame += 64;
    assert!(block.into_iter().all(|sample| sample == 0.));
    act(cx, h, |w, cx| {
        w.key_down("g", false, cx);
        assert!(view.read(cx).audio.as_ref().unwrap().status.panic_latched);
        w.click("resume-output", cx);
        assert!(!view.read(cx).keyboard_performance());
    });
    assert!(!drive.advance(5120));
    assert!(cx.update(|cx| notes(view.read(cx)).is_empty()));
}

#[gpui_kit::test]
async fn midi_record_port_reconnect_requires_explicit_reselection(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_recording(cx, dir.path()).await;
    let port = MidiPort {
        id: "usb-1".to_owned(),
        name: "Keys".to_owned(),
    };
    output.set_midi_ports(vec![port.clone()]);
    pump_record(&mut output);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
        add_piano(w, cx);
        w.press("i", cx);
        menu_item(w, cx, "midi-source", "MIDI port");
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| menu_item(w, cx, "midi-port", "Keys (usb-1)"));
    cx.run_until_parked();
    act(cx, h, |w, cx| menu_item(w, cx, "midi-channel", "4"));
    cx.run_until_parked();
    apply_setup(cx, h);
    pump_record(&mut output);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
        w.press("i", cx);
    });
    pump_record(&mut output);
    output.set_midi_ports(vec![]);
    pump_record(&mut output);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
        w.render_frame(cx);
        assert!(
            w.find("arrange-status")
                .label()
                .unwrap()
                .contains("reselect the port")
        );
    });
    output.set_midi_ports(vec![port.clone()]);
    pump_record(&mut output);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
        assert!(
            view.read(cx)
                .audio
                .as_ref()
                .unwrap()
                .status
                .midi_input
                .is_none()
        );
        w.press("i", cx);
        w.click("refresh-inputs", cx);
        w.click("apply-recording-setup", cx);
        assert!(
            w.find("recording-setup-error")
                .label()
                .unwrap()
                .contains("reselect the port")
        );
        menu_item(w, cx, "midi-port", "Keys (usb-1)");
    });
    cx.run_until_parked();
    apply_setup(cx, h);
    pump_record(&mut output);
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| app.audio_update(w, cx));
        let app = view.read(cx);
        let route = app
            .audio
            .as_ref()
            .unwrap()
            .status
            .midi_input
            .as_ref()
            .unwrap();
        assert_eq!(route.source, MidiInputSource::Port(port));
        assert_eq!(route.channel, Some(3));
        assert!(!route.monitor);
    });
}
