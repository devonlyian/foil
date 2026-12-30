use foil_audio::AuditionSide;
use foil_dsp::wav::WavReader;
use foil_project::{
    review::music::{MusicChangeKey, NoteProperty},
    session::{ClipId, Session, midi::MidiNote, versions::CheckpointId},
    time::MIDI_PPQ,
};
use gpui_kit::test::ClickOptions;
use serde_json::{Value, json};

use super::{
    document::{NEW, OPEN, choose_open_path, choose_save_path, project_menu, save_untitled},
    history::{checkpoint, pick_branch},
    recording::{apply_setup, menu_item, pump_record, wait_finished},
    *,
};
use crate::{
    assistant::tests::{Fixture, reveal, tool_reply},
    comparison::music_id,
    document::RecoveryDir,
    layout::{
        PANEL_HEADER_HEIGHT, PIANO_CONTROLLER_FRACTION, PIANO_CONTROLLER_HEIGHT,
        PIANO_CONTROLLER_TAB_HEIGHT, PIANO_KEY_ROW, PIANO_KEY_WIDTH,
    },
    messages::{Locale, midi_file},
};

const BPM: u16 = 92;
const END: u64 = 32 * MIDI_PPQ;
const SECOND_HALF: u64 = END / 2;
const SIXTEENTH: u64 = MIDI_PPQ / 4;
const RATE: u32 = 48_000;
const COMPOSE: &str = "B♭ major piano ballad, 8 bars";
const SOFTEN: &str = "softer here only, keep last note";
const EXPORT: &str = if cfg!(target_os = "macos") {
    "cmd-e"
} else {
    "ctrl-e"
};

fn ballad() -> [(u64, u8); 8] {
    let pitches = [62, 63, 65, 60, 62, 63, 65, 58];
    std::array::from_fn(|bar| {
        let pulse = if bar == 7 {
            END - SIXTEENTH
        } else {
            bar as u64 * 4 * MIDI_PPQ
        };
        (pulse, pitches[bar])
    })
}

fn note_json(note: MidiNote) -> Value {
    json!({
        "channel": note.channel, "pitch": note.pitch, "start_pulse": note.start_pulse,
        "duration_pulses": note.duration_pulses, "velocity": note.velocity,
    })
}

pub(super) fn proposal(tool: &str, args: Value) -> Value {
    tool_reply("B-flat piano ballad.", [(tool, args)])
}

fn set_input(w: &mut Window, cx: &mut App, id: &'static str, text: &str) {
    w.click(id, cx);
    w.press("secondary-a", cx);
    w.input(text, cx);
}

fn midi_notes(session: &Session) -> Vec<MidiNote> {
    let mut notes = Vec::new();
    for clip in session.clips() {
        if let Material::Midi(phrase) = clip.material() {
            let start = clip.pulse_range().unwrap().start;
            notes.extend(phrase.notes().iter().copied().map(|mut note| {
                note.start_pulse += start;
                note
            }));
        }
    }
    notes.sort_by_key(|note| (note.start_pulse, note.channel, note.pitch));
    notes
}

pub(super) fn notes(cx: &mut TestAppContext, view: &Entity<FoilApp>) -> Vec<MidiNote> {
    cx.update(|cx| midi_notes(&view.read(cx).session))
}

fn assert_ballad(notes: &[MidiNote]) {
    assert_eq!(
        notes
            .iter()
            .map(|n| (n.start_pulse, n.pitch, n.duration_pulses, n.velocity))
            .collect::<Vec<_>>(),
        ballad().map(|(pulse, pitch)| (pulse, pitch, SIXTEENTH, 96))
    );
}

fn set_tempo(cx: &mut TestAppContext, h: AnyWindowHandle, view: &Entity<FoilApp>) {
    act(cx, h, |w, cx| {
        w.click("tempo", cx);
        w.input(&BPM.to_string(), cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert!(session.clips().is_empty());
        assert_eq!(session.tempo().initial_rate().bpm(), f64::from(BPM));
    });
}

fn assistant_setup(w: &mut Window, cx: &mut App) {
    if w.try_find("assistant-target").is_none() {
        reveal(w, "assistant-request-settings", cx);
        w.click("assistant-request-settings", cx);
    }
}

pub(super) fn send_prompt(cx: &mut TestAppContext, h: AnyWindowHandle, text: &str) {
    act(cx, h, |w, cx| {
        let at = w.find_by_label("Your request").bounds().center();
        w.pointer_down(at, MouseButton::Left, cx);
        w.pointer_up(at, MouseButton::Left, cx);
        w.press("secondary-a", cx);
        w.input(text, cx);
        w.click("assistant-confirm-scope", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(
            w.find("assistant-disclosure-provider")
                .label()
                .unwrap()
                .contains("fixture-piano")
        );
        if w.try_find("assistant-cost-consent").is_some() {
            w.click("assistant-cost-consent", cx);
        }
        w.click("assistant-send", cx);
    });
}

pub(super) async fn audition_ready(cx: &mut TestAppContext, h: AnyWindowHandle) {
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("audition-match").is_some())
        .await;
}

pub(super) fn audition_block(output: &mut ManualOutput) -> [f32; 2048] {
    pump(output);
    let mut samples = [0.; 2048];
    output.render(&mut samples, 2);
    samples
}

pub(super) fn audible(samples: &[f32]) -> bool {
    samples.iter().any(|x| x.abs() > 0.001)
}

fn listen(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    output: &mut ManualOutput,
    silent_a: bool,
) {
    act(cx, h, |w, cx| {
        assert_eq!(w.find("assistant-apply").disabled(), Some(true));
        reveal(w, "audition-a", cx);
        w.click("audition-a", cx);
        assert!(w.find("audition-listen").visible());
        w.click("audition-listen", cx);
        assert_eq!(w.find("audition-listen").label(), Some("Stop"));
    });
    // A previous audition can still have pages queued. The manual callback
    // must recycle them before the new generation can fill its preroll.
    let a = (0..4)
        .find_map(|_| {
            let samples = audition_block(output);
            advance_meter(cx);
            cx.update(|cx| {
                view.read(cx)
                    .audio
                    .as_ref()
                    .unwrap()
                    .status
                    .audition
                    .as_ref()
                    .filter(|status| status.offset_frames != 0)
                    .map(|_| samples)
            })
        })
        .expect("comparison never consumed a block of A");
    let before = act(cx, h, |w, cx| {
        let before = view
            .read(cx)
            .audio
            .as_ref()
            .unwrap()
            .status
            .audition
            .clone()
            .unwrap();
        assert_eq!(before.side, AuditionSide::A);
        assert_eq!(before.offset_frames, 1024);
        let range = w.find("audition-range-a");
        assert_eq!(range.label(), w.find("audition-range-b").label());
        assert!(range.label().unwrap().contains(if silent_a {
            "0.000–20.870"
        } else {
            "10.435–20.870"
        }));
        if silent_a {
            assert!(a.iter().all(|&sample| sample == 0.));
        } else {
            assert!(
                audible(&a),
                "{before:?}, range {:?}, peak {}",
                range.label(),
                a.into_iter().map(f32::abs).fold(0., f32::max)
            );
        }
        w.click("audition-b", cx);
        assert_eq!(w.find("assistant-apply").disabled(), Some(true));
        before
    });
    assert!(audible(&audition_block(output)));
    advance_meter(cx);
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        let after = app
            .audio
            .as_ref()
            .unwrap()
            .status
            .audition
            .as_ref()
            .unwrap();
        assert_eq!(after.generation, before.generation);
        assert_eq!(after.offset_frames, before.offset_frames + 1024);
        assert_eq!(after.side, AuditionSide::B);
        assert_ne!(w.find("assistant-apply").disabled(), Some(true));
    });
}

pub(super) async fn switch_branch(cx: &mut TestAppContext, h: AnyWindowHandle, branch: &str) {
    act(cx, h, |w, cx| pick_branch(w, cx, branch));
    cx.run_until_parked();
    act(cx, h, |w, cx| w.click("history-switch", cx));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.find("active-branch").label() == Some(branch)
    })
    .await;
}

pub(super) async fn branch_from_original(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
) -> CheckpointId {
    choose_view(cx, h, "History").await;
    let original = checkpoint(cx, h, view, "Original").await;
    act(cx, h, |w, cx| {
        w.click(("history-checkpoint-row", original.get()), cx);
        w.click("history-new-branch", cx);
        w.click("history-from-checkpoint", cx);
        w.click("history-name", cx);
        w.input("Quiet", cx);
        w.press("enter", cx);
    });
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("history-dialog").is_none())
        .await;
    switch_branch(cx, h, "Quiet").await;
    cx.update(|cx| {
        assert_eq!(
            view.read(cx).session.versions().current().base(),
            Some(original)
        )
    });
    original
}

fn open_roll(w: &mut Window, cx: &mut App, clip: ClipId) {
    w.double_click(format!("timeline-clip-{clip:?}"), cx);
    assert!(w.find("piano-grid").visible());
}

fn edit_last_note(w: &mut Window, cx: &mut App) {
    w.click("piano-next-event", cx);
    w.press("end", cx);
    w.press("enter", cx);
    set_input(w, cx, "midi-number-3", "97");
    w.click("midi-numeric-confirm", cx);
}

async fn reopen_and_export(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    folder: &Path,
    original: &[MidiNote],
    edited: &[MidiNote],
) {
    let file = save_untitled(cx, h, folder).await;
    let saved_origin = cx.update(|cx| view.read(cx).session.origin());
    act(cx, h, |w, cx| w.press(NEW, cx));
    cx.update(|cx| {
        let fresh = &view.read(cx).session;
        assert_ne!(fresh.origin(), saved_origin);
        assert!(fresh.clips().is_empty());
    });
    act(cx, h, |w, cx| w.press(OPEN, cx));
    choose_open_path(cx, &file);
    wait_for_clips(cx, h, view, 1).await;
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_eq!(session.versions().current().name(), "Quiet");
        assert_eq!(session.clips()[0].pulse_range(), Some(0..END));
        assert_eq!(session.tempo().initial_rate().bpm(), f64::from(BPM));
        assert_eq!(
            session.end_time(),
            session.tempo().time_at_pulse(END).unwrap()
        );
        assert!(session.history().past().is_empty());
    });
    assert_eq!(notes(cx, view), edited);
    choose_view(cx, h, "History").await;
    switch_branch(cx, h, "main").await;
    assert_eq!(notes(cx, view), original);
    switch_branch(cx, h, "Quiet").await;
    assert_eq!(notes(cx, view), edited);

    let wav_path = folder.join("Ballad.wav");
    act(cx, h, |w, cx| {
        w.press(EXPORT, cx);
        w.click("export-start", cx);
    });
    choose_save_path(cx, &wav_path);
    cx.wait_for(h, TIMEOUT, |_, cx| {
        wav_path.is_file() && !view.read(cx).exporting()
    })
    .await;
    let mut wav = WavReader::open(&wav_path).unwrap();
    assert_eq!(wav.info().sample_rate_hz, RATE);
    let end_frame = cx.update(|cx| view.read(cx).session.end_time().frame_at(RATE).unwrap());
    assert_eq!(wav.info().frame_count, end_frame);
    let mut pcm = [0.; 2048];
    wav.read_at(0, &mut pcm).unwrap();
    assert!(audible(&pcm));

    let midi_path = folder.join("Ballad.mid");
    project_menu(cx, h, midi_file::EXPORT_MENU.in_locale(Locale::En));
    choose_save_path(cx, &midi_path);
    cx.wait_for(h, TIMEOUT, |_, cx| {
        midi_path.is_file() && !view.read(cx).exporting()
    })
    .await;
    save_after_switch(cx, h, view).await;
    act(cx, h, |w, cx| w.press(NEW, cx));
    assert!(notes(cx, view).is_empty());
    project_menu(cx, h, midi_file::IMPORT_MENU.in_locale(Locale::En));
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && !options.directories);
        Some(vec![midi_path])
    });
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("confirm-midi-import").is_some()
    })
    .await;
    act(cx, h, |w, cx| w.click("confirm-midi-import", cx));
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_eq!(session.tempo().initial_rate().bpm(), f64::from(BPM));
        assert_eq!(session.clips()[0].pulse_range(), Some(0..END));
        let events = |notes: &[MidiNote]| notes.iter().copied().map(note_json).collect::<Vec<_>>();
        assert_eq!(events(&midi_notes(session)), events(edited));
    });
}

async fn save_after_switch(cx: &mut TestAppContext, h: AnyWindowHandle, view: &Entity<FoilApp>) {
    // Branch switches can publish safety checkpoints; save the already-named project again.
    if cx.update(|cx| view.read(cx).session.dirty()) {
        project_menu(cx, h, crate::messages::project::SAVE.in_locale(Locale::En));
        cx.wait_for(h, TIMEOUT, |_, cx| !view.read(cx).session.dirty())
            .await;
    }
}

#[gpui_kit::test]
async fn music_workflow_agent_compose_branch_partial_approval_and_round_trip(
    cx: &mut TestAppContext,
) {
    let folder = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(folder.path(), cx);
    let (h, view, mut output) = open_manual(cx).await;
    set_tempo(cx, h, &view);
    choose_view(cx, h, "Assistant").await;
    act(cx, h, |w, cx| {
        w.click(
            (
                "assistant-mode",
                foil_ai::tools::PermissionMode::Agent as usize,
            ),
            cx,
        );
        assistant_setup(w, cx);
        reveal(w, "assistant-tempo", cx);
        assert_eq!(w.find("assistant-tempo").value(), Some("92"));
        reveal(w, "assistant-key", cx);
        set_input(w, cx, "assistant-key", "B♭ major");
    });
    send_prompt(cx, h, COMPOSE);
    let request = fixture.receive(cx, h).await;
    let payload = request.user_payload();
    let payload: Value = serde_json::from_str(payload).unwrap();
    assert!(payload["request"].as_str().unwrap().starts_with(COMPOSE));
    assert_eq!(payload["music"]["range"]["end"], END);
    assert_eq!(payload["music"]["tempo_bpm"], f64::from(BPM));
    request.reply(proposal(
        "create_instrument_clip",
        json!({
            "start_pulse":0, "length_pulses":END, "cc":[],
            "notes":ballad().map(|(start_pulse, pitch)| json!({
                "channel":0, "pitch":pitch, "start_pulse":start_pulse,
                "duration_pulses":SIXTEENTH, "velocity":96,
            })),
        }),
    ));
    audition_ready(cx, h).await;
    cx.update(|cx| assert!(view.read(cx).session.clips().is_empty()));
    listen(cx, h, &view, &mut output, true);
    let (clip, track) = act(cx, h, |w, cx| {
        assert!(view.read(cx).session.clips().is_empty());
        w.click("assistant-apply", cx);
        let clip = &view.read(cx).session.clips()[0];
        assert_eq!(clip.pulse_range(), Some(0..END));
        (clip.id(), clip.channel())
    });
    assert_ballad(&notes(cx, &view));
    act(cx, h, |w, cx| menu_item(w, cx, "view", "Arrange"));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        open_roll(w, cx, clip);
        edit_last_note(w, cx);
    });
    let original = notes(cx, &view);
    assert_eq!(original.last().unwrap().velocity, 97);
    branch_from_original(cx, h, &view).await;
    assert_eq!(notes(cx, &view), original);

    choose_view(cx, h, "Assistant").await;
    let name = cx.update(|cx| {
        view.read(cx)
            .session
            .channel(track)
            .unwrap()
            .name()
            .to_owned()
    });
    act(cx, h, |w, cx| {
        assistant_setup(w, cx);
        reveal(w, "assistant-target", cx);
        menu_item(w, cx, "assistant-target", &name);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        reveal(w, "assistant-range-start", cx);
        set_input(w, cx, "assistant-range-start", "15360");
        reveal(w, "assistant-range-end", cx);
        set_input(w, cx, "assistant-range-end", "30720");
        reveal(w, "assistant-locks", cx);
        w.click("assistant-locks", cx);
        reveal(w, "assistant-protect-last", cx);
        w.click("assistant-protect-last", cx);
        assert_eq!(w.find("assistant-protect-last").checked(), Some(true));
    });
    let revision = cx.update(|cx| view.read(cx).session.revision());
    let ClipId::Project(clip_id) = clip else {
        unreachable!()
    };
    let held_back = music_id(
        "music-check",
        MusicChangeKey::Note(original[5].id, NoteProperty::Velocity),
    );
    for apply in [false, true] {
        send_prompt(cx, h, SOFTEN);
        let request = fixture.receive(cx, h).await;
        let payload = request.user_payload();
        assert!(payload.contains(SOFTEN));
        assert!(payload.contains("15360") && payload.contains("30720"));
        assert!(
            payload.contains(&format!("\"locked_events\":[\"{}\"]", original[7].id.0)),
            "{payload}"
        );
        let update_notes = original[4..7]
            .iter()
            .copied()
            .map(|mut note| {
                note.velocity = 62;
                let mut value = note_json(note);
                value["id"] = json!(note.id.0.to_string());
                value
            })
            .collect::<Vec<_>>();
        request.reply(proposal(
            "edit_midi",
            json!({
                "clip_id":clip_id.to_string(), "update_notes":update_notes,
                "insert_notes":[], "insert_cc":[], "update_cc":[], "delete_ids":[],
            }),
        ));
        audition_ready(cx, h).await;
        act(cx, h, |w, cx| {
            reveal(w, held_back.clone(), cx);
            assert_eq!(w.find(held_back.clone()).checked(), Some(true));
            w.click(held_back.clone(), cx);
            assert_eq!(w.find(held_back.clone()).checked(), Some(false));
        });
        audition_ready(cx, h).await;
        listen(cx, h, &view, &mut output, false);
        assert_eq!(notes(cx, &view), original);
        assert_eq!(cx.update(|cx| view.read(cx).session.revision()), revision);
        act(cx, h, |w, cx| {
            if apply {
                w.click("assistant-apply", cx);
            }
            w.click("assistant-discard", cx);
            assert!(w.try_find("assistant-apply").is_none());
        });
        if !apply {
            assert_eq!(notes(cx, &view), original);
            assert_eq!(cx.update(|cx| view.read(cx).session.revision()), revision);
        }
    }
    let mut edited = original.clone();
    assert_eq!(edited[4].start_pulse, SECOND_HALF);
    edited[4].velocity = 62;
    edited[6].velocity = 62;
    assert_eq!(notes(cx, &view), edited);
    choose_view(cx, h, "History").await;
    act(cx, h, |w, cx| w.click("history-undo", cx));
    assert_eq!(notes(cx, &view), original);
    act(cx, h, |w, cx| w.click("history-redo", cx));
    assert_eq!(notes(cx, &view), edited);
    reopen_and_export(cx, h, &view, folder.path(), &original, &edited).await;
}

#[gpui_kit::test]
async fn music_workflow_offline_keyboard_roll_branch_and_export(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    cx.update(|cx| {
        assert!(
            crate::preferences::Preferences::connections(cx)
                .selected()
                .is_none()
        );
        cx.set_global(RecoveryDir(Some(folder.path().join("recovery"))));
    });
    set_tempo(cx, h, &view);
    cx.simulate_window_resize(h, size(px(1440.), px(1000.)));
    act(cx, h, |w, cx| {
        show_browser(w, cx);
        w.click("browser-tab-instruments", cx);
        w.click("browser-foil-piano", cx);
        w.press("enter", cx);
        w.press("f2", cx);
        w.press("r", cx);
        menu_item(w, cx, "midi-source", "Computer keyboard");
    });
    cx.run_until_parked();
    apply_setup(cx, h);
    act(cx, h, |w, cx| {
        w.press("r", cx);
        w.click("piano-performance", cx);
        assert_eq!(w.find("piano-grid").focused(), Some(true));
        w.click("record", cx);
    });
    audition_block(&mut output);
    pump_record(&mut output);
    act(cx, h, |w, cx| w.key_down("s", false, cx));
    assert!(audible(&audition_block(&mut output)));
    pump_record(&mut output);
    act(cx, h, |w, cx| w.key_up("s", cx));
    audition_block(&mut output);
    pump_record(&mut output);
    act(cx, h, |w, cx| w.click("stop", cx));
    pump_record(&mut output);
    wait_finished(cx, h, &view).await;
    let recorded = notes(cx, &view);
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].pitch, 62);
    assert_eq!(output.input_starts(), 0);
    act(cx, h, |w, cx| {
        w.click("piano-next-event", cx);
        w.press("end", cx);
        w.press("enter", cx);
        set_input(w, cx, "midi-number-1", "0");
        set_input(w, cx, "midi-number-2", "240");
        w.click("midi-numeric-confirm", cx);
        w.click("piano-zoom-out", cx);
        w.click("piano-zoom-out", cx);
        for (pulse, pitch) in ballad().into_iter().skip(1) {
            let grid = w.find("piano-grid").bounds();
            let scale = w.rem_size() / px(16.);
            let gutter = px(PIANO_KEY_WIDTH * scale);
            let body = grid.size.width - gutter;
            let lane = px(PIANO_CONTROLLER_HEIGHT * scale)
                .min(grid.size.height * PIANO_CONTROLLER_FRACTION);
            let middle = (grid.size.height
                + px((PANEL_HEADER_HEIGHT - PIANO_CONTROLLER_TAB_HEIGHT) * scale)
                - lane)
                / 2.;
            let offset = point(
                gutter + body * (pulse as f32 / END as f32),
                middle - px((f32::from(pitch) - 60.) * PIANO_KEY_ROW * scale),
            );
            w.click_with_options(
                "piano-grid",
                ClickOptions::new().with_offset(offset).with_count(2),
                cx,
            );
        }
    });
    let original = notes(cx, &view);
    assert_ballad(&original);
    let original_id = branch_from_original(cx, h, &view).await;
    act(cx, h, |w, cx| menu_item(w, cx, "view", "Arrange"));
    cx.run_until_parked();
    let id = cx.update(|cx| view.read(cx).session.clips()[0].id());
    act(cx, h, |w, cx| {
        open_roll(w, cx, id);
        edit_last_note(w, cx);
    });
    let mut edited = original.clone();
    edited.last_mut().unwrap().velocity = 97;
    assert_eq!(notes(cx, &view), edited);
    choose_view(cx, h, "History").await;
    act(cx, h, |w, cx| {
        w.click(("history-checkpoint-row", original_id.get()), cx);
        w.click("history-compare-checkpoint", cx);
    });
    audition_ready(cx, h).await;
    act(cx, h, |w, cx| {
        let changed = MusicChangeKey::Note(edited.last().unwrap().id, NoteProperty::Velocity);
        assert!(w.find(music_id("music-locate", changed)).visible());
        w.click("audition-listen", cx);
    });
    assert!(audible(&audition_block(&mut output)));
    act(cx, h, |w, cx| w.click("audition-b", cx));
    assert!(audible(&audition_block(&mut output)));
    advance_meter(cx);
    assert!(cx.update(|cx| view.read(cx).comparison_heard_b()));
    act(cx, h, |w, cx| w.click("music-comparison-close", cx));
    reopen_and_export(cx, h, &view, folder.path(), &original, &edited).await;
}
