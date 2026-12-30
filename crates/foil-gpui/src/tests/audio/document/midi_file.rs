use foil_project::session::midi::smf::read_smf_file;

use super::*;
use crate::messages::{Locale, midi_file as midi};

const MIDI: &[u8] = b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk\0\0\0\x13\0\xff\x51\x03\x09\xeb\x10\0\x90\x3c\x60\x30\x80\x3c\0\0\xff\x2f\0";

/// 650,000 µs per quarter note, which is not a whole BPM.
const FILE_BPM: f64 = 92.307_692_308;

/// A conductor-only file at 100 BPM.
const TEMPO_ONLY: &[u8] =
    b"MThd\0\0\0\x06\0\x01\0\x01\x01\xe0MTrk\0\0\0\x0b\0\xff\x51\x03\x09\x27\xc0\0\xff\x2f\0";

/// A 3/4 change one beat into the first bar, which no song map can hold.
const MID_BAR_METER: &[u8] = b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk\0\0\0\x15\0\x90\x3c\x60\x83\x60\xff\x58\x04\x03\x02\x18\x08\0\x80\x3c\0\0\xff\x2f\0";

async fn wait_for_dialog(cx: &mut TestAppContext, h: AnyWindowHandle) {
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("confirm-midi-import").is_some()
    })
    .await;
}

fn assert_bpm(cx: &mut TestAppContext, view: &Entity<FoilApp>, bpm: f64) {
    cx.update(|cx| {
        let actual = view.read(cx).session.tempo().initial_rate().bpm();
        assert!((actual - bpm).abs() < 1e-9, "{actual} BPM, expected {bpm}");
    });
}

fn pick_midi(cx: &mut TestAppContext, path: &Path) {
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && !options.directories);
        Some(vec![path.to_path_buf()])
    });
}

#[gpui_kit::test]
async fn midi_file_menu_cancel_and_drop_commit_one_undo(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Keys.MiDi");
    fs::write(&path, MIDI).unwrap();
    let (h, view) = open(cx).await;
    project_menu(cx, h, midi::IMPORT_MENU.in_locale(Locale::En));
    pick_midi(cx, &path);
    wait_for_dialog(cx, h).await;
    act(cx, h, |w, cx| w.press("escape", cx));
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_eq!(session.tempo().initial_rate().bpm().round() as u16, 120);
        assert!(session.clips().is_empty());
        assert!(session.history().past().is_empty());
    });
    act(cx, h, |w, cx| {
        seek_ruler_beat(w, cx, &view, 4.);
        assert_eq!(view.read(cx).transport.beat, 4.);
        let at = ruler_at(w, beat_fraction(&view, cx, 4.));
        drop_files(w, cx, at, vec![path]);
    });
    wait_for_dialog(cx, h).await;
    act(cx, h, |w, cx| {
        assert_eq!(w.find("midi-timing").checked(), Some(true));
        w.click("confirm-midi-import", cx);
    });
    assert_bpm(cx, &view, FILE_BPM);
    cx.update(|cx| {
        let app = view.read(cx);
        let session = &app.session;
        // The playhead keeps its time, 2 s, not its beat, when the song adopts the file tempo.
        assert!((app.transport.beat - 2. * FILE_BPM / 60.).abs() < 1e-8);
        assert_eq!(session.history().past().len(), 1);
        let clip = &session.clips()[0];
        assert_eq!(clip.pulse_range(), Some(3840..3936));
        assert!(
            matches!(clip.material(), Material::Midi(phrase) if phrase.notes()[0].velocity == 96)
        );
    });
    act(cx, h, |w, cx| w.press(UNDO, cx));
    cx.update(|cx| {
        let app = view.read(cx);
        let session = &app.session;
        assert_eq!(session.tempo().initial_rate().bpm().round() as u16, 120);
        assert!(session.clips().is_empty());
        assert!(session.history().past().is_empty());
        assert_eq!(session.history().future().len(), 1);
        // Undo does not restore the playhead: it is clamped to the end of the now empty song.
        assert_eq!(app.transport.beat, 0.);
    });
    act(cx, h, |w, cx| w.press(REDO, cx));
    assert_bpm(cx, &view, FILE_BPM);
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_eq!(session.clips()[0].pulse_range(), Some(3840..3936));
        assert_eq!(session.history().past().len(), 1);
        assert!(session.history().future().is_empty());
    });
}

#[gpui_kit::test]
async fn midi_file_declined_tempo_map_keeps_the_song_timing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Keys.mid");
    fs::write(&path, MIDI).unwrap();
    let (h, view) = open(cx).await;
    project_menu(cx, h, midi::IMPORT_MENU.in_locale(Locale::En));
    pick_midi(cx, &path);
    wait_for_dialog(cx, h).await;
    act(cx, h, |w, cx| {
        assert_eq!(w.find("midi-timing").checked(), Some(true));
        w.click("midi-timing", cx);
        w.render_frame(cx);
        assert_eq!(w.find("midi-timing").checked(), Some(false));
        w.click("confirm-midi-import", cx);
    });
    assert_bpm(cx, &view, 120.);
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_eq!(session.clips()[0].pulse_range(), Some(0..96));
        assert_eq!(session.history().past().len(), 1);
    });
}

#[gpui_kit::test]
async fn midi_file_multiple_files_adopt_at_most_one_tempo_map(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let keys = dir.path().join("Keys.mid");
    let tempo = dir.path().join("Tempo.mid");
    fs::write(&keys, MIDI).unwrap();
    fs::write(&tempo, TEMPO_ONLY).unwrap();
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        let at = ruler_at(w, 0.);
        drop_files(w, cx, at, vec![keys, tempo]);
    });
    wait_for_dialog(cx, h).await;
    let checked =
        |w: &Window| [0_usize, 1].map(|ix| w.find(("midi-timing", ix)).checked() == Some(true));
    act(cx, h, |w, cx| {
        assert_eq!(checked(w), [false, false]);
        w.click(("midi-timing", 0_usize), cx);
        w.render_frame(cx);
        assert_eq!(checked(w), [true, false]);
        w.click(("midi-timing", 1_usize), cx);
        w.render_frame(cx);
        assert_eq!(checked(w), [false, true]);
        w.click("confirm-midi-import", cx);
    });
    assert_bpm(cx, &view, 100.);
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_eq!(session.clips().len(), 1);
        assert_eq!(session.clips()[0].pulse_range(), Some(0..96));
        assert_eq!(session.history().past().len(), 1);
    });
}

#[gpui_kit::test]
async fn midi_file_tempo_map_without_tracks_needs_adoption(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Tempo.mid");
    fs::write(&path, TEMPO_ONLY).unwrap();
    let (h, view) = open(cx).await;
    project_menu(cx, h, midi::IMPORT_MENU.in_locale(Locale::En));
    pick_midi(cx, &path);
    wait_for_dialog(cx, h).await;
    act(cx, h, |w, cx| {
        w.click("midi-timing", cx);
        w.render_frame(cx);
        assert_eq!(w.find("confirm-midi-import").disabled(), Some(true));
        w.click("midi-timing", cx);
        w.render_frame(cx);
        w.click("confirm-midi-import", cx);
    });
    assert_bpm(cx, &view, 100.);
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert!(session.clips().is_empty());
        assert_eq!(session.history().past().len(), 1);
    });
}

#[gpui_kit::test]
async fn midi_file_unsupported_tempo_map_still_imports_notes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Keys.mid");
    fs::write(&path, MID_BAR_METER).unwrap();
    let file = read_smf_file(&path).unwrap();
    let reason = midi::timing_error(Locale::En, file.conductor().unwrap_err()).to_string();
    let (h, view) = open(cx).await;
    project_menu(cx, h, midi::IMPORT_MENU.in_locale(Locale::En));
    pick_midi(cx, &path);
    wait_for_dialog(cx, h).await;
    act(cx, h, |w, cx| {
        assert_eq!(
            w.find("midi-timing-unsupported").label(),
            Some(reason.as_str())
        );
        assert!(w.try_find("midi-timing").is_none());
        w.click("confirm-midi-import", cx);
    });
    assert_bpm(cx, &view, 120.);
    cx.update(|cx| assert_eq!(view.read(cx).session.clips().len(), 1));
}

#[gpui_kit::test]
async fn midi_file_export_cancel_and_confirm_replace(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("Keys.mid");
    let destination = dir.path().join("Output.MIDI");
    fs::write(&source, MIDI).unwrap();
    fs::write(&destination, MIDI).unwrap();
    let (h, view) = open(cx).await;
    project_menu(cx, h, midi::IMPORT_MENU.in_locale(Locale::En));
    pick_midi(cx, &source);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("confirm-midi-import").is_some()
    })
    .await;
    act(cx, h, |w, cx| w.click("confirm-midi-import", cx));
    let prompt_replace = |cx: &mut TestAppContext| {
        project_menu(cx, h, midi::EXPORT_MENU.in_locale(Locale::En));
        choose_save_path(cx, &destination);
        cx.run_until_parked();
    };
    for replace in [false, true] {
        prompt_replace(cx);
        cx.simulate_prompt_answer(if replace {
            midi::REPLACE.in_locale(Locale::En)
        } else {
            m::CANCEL.in_locale(Locale::En)
        });
        cx.wait_for(h, TIMEOUT, |_, cx| !view.read(cx).exporting())
            .await;
        let bytes = fs::read(&destination).unwrap();
        if replace {
            act(cx, h, |w, _| {
                let expected = midi::exported(Locale::En, &destination, false);
                assert_eq!(w.find("export-status").label(), Some(expected.as_str()));
            });
            assert_eq!(&bytes[8..14], &[0, 1, 0, 2, 0x03, 0xc0]); // Format 1, conductor + track, 960 PPQ.
            let imported = read_smf_file(&destination).unwrap();
            assert_eq!(imported.summary().note_count, 1);
            let conductor = imported.conductor().unwrap().unwrap();
            let bpm = conductor.tempo().initial_rate().bpm();
            assert!((bpm - FILE_BPM).abs() < 1e-9);
        } else {
            assert_eq!(bytes, MIDI);
        }
    }
    prompt_replace(cx);
    fs::write(&destination, MIDI).unwrap();
    cx.simulate_prompt_answer(midi::REPLACE.in_locale(Locale::En));
    cx.wait_for(h, TIMEOUT, |_, cx| !view.read(cx).exporting())
        .await;
    act(cx, h, |w, _| {
        let message = midi::TARGET_CHANGED.in_locale(Locale::En);
        assert!(
            w.find_all_by_role(gpui_kit::Role::Alert)
                .iter()
                .any(|status| status
                    .label()
                    .is_some_and(|label| label.starts_with(message)))
        );
    });
    assert_eq!(fs::read(destination).unwrap(), MIDI);
    assert_eq!(fs::read(source).unwrap(), MIDI);
    cx.update(|cx| assert_eq!(view.read(cx).session.history().past().len(), 1));
}

#[gpui_kit::test]
async fn midi_file_import_into_existing_song_uses_cursor_and_keeps_tempo(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Keys.mid");
    fs::write(&path, MIDI).unwrap();
    let (h, view) = open(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Voice.wav", 48_000, 480)).await;
    act(cx, h, |w, cx| seek_ruler_beat(w, cx, &view, 4.));
    project_menu(cx, h, midi::IMPORT_MENU.in_locale(Locale::En));
    pick_midi(cx, &path);
    wait_for_dialog(cx, h).await;
    act(cx, h, |w, cx| {
        assert_eq!(w.find("midi-timing").checked(), Some(false));
        assert!(w.try_find("midi-timing-replace").is_none());
        w.click("confirm-midi-import", cx);
    });
    assert_bpm(cx, &view, 120.);
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_eq!(session.clips()[0].time_range().unwrap().start.seconds(), 0.);
        assert_eq!(session.clips()[1].pulse_range(), Some(3840..3936));
    });
}

#[gpui_kit::test]
async fn midi_file_replacing_the_tempo_map_of_a_song_is_one_undo(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Keys.mid");
    fs::write(&path, MIDI).unwrap();
    let (h, view) = open(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Voice.wav", 48_000, 480)).await;
    act(cx, h, |w, cx| seek_ruler_beat(w, cx, &view, 4.));
    project_menu(cx, h, midi::IMPORT_MENU.in_locale(Locale::En));
    pick_midi(cx, &path);
    wait_for_dialog(cx, h).await;
    act(cx, h, |w, cx| {
        w.click("midi-timing", cx);
        w.render_frame(cx);
        assert!(w.try_find("midi-timing-replace").is_some());
        w.click("confirm-midi-import", cx);
    });
    assert_bpm(cx, &view, FILE_BPM);
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_eq!(session.clips()[0].time_range().unwrap().start.seconds(), 0.);
        assert_eq!(session.clips()[1].pulse_range(), Some(3840..3936));
        assert_eq!(session.history().past().len(), 2);
    });
    act(cx, h, |w, cx| w.press(UNDO, cx));
    assert_bpm(cx, &view, 120.);
    cx.update(|cx| assert_eq!(view.read(cx).session.clips().len(), 1));
}

#[gpui_kit::test]
async fn midi_file_stale_picker_never_publishes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("Keys.mid");
    let destination = dir.path().join("Stale.mid");
    fs::write(&source, MIDI).unwrap();
    let (h, view) = open(cx).await;
    project_menu(cx, h, midi::IMPORT_MENU.in_locale(Locale::En));
    pick_midi(cx, &source);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("confirm-midi-import").is_some()
    })
    .await;
    act(cx, h, |w, cx| w.click("confirm-midi-import", cx));
    project_menu(cx, h, midi::EXPORT_MENU.in_locale(Locale::En));
    act(cx, h, mute_master);
    cx.update(|cx| assert!(view.read(cx).session.muted(ChannelId::Master)));
    choose_save_path(cx, &destination);
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("export-status")
            .is_some_and(|status| status.label() == Some(midi::EXPORT_STALE.in_locale(Locale::En)))
    })
    .await;
    assert!(!destination.exists());
}

#[gpui_kit::test]
async fn midi_file_tempo_map_stale_picker_adopts_nothing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Keys.mid");
    fs::write(&path, MIDI).unwrap();
    let (h, view) = open(cx).await;
    project_menu(cx, h, midi::IMPORT_MENU.in_locale(Locale::En));
    act(cx, h, mute_master);
    cx.update(|cx| assert!(view.read(cx).session.muted(ChannelId::Master)));
    pick_midi(cx, &path);
    cx.run_until_parked();
    act(cx, h, |w, _| {
        assert!(w.try_find("confirm-midi-import").is_none());
        assert_eq!(
            w.find("import-status").label(),
            Some(crate::messages::import::EDIT_CANCELLED.in_locale(Locale::En))
        );
    });
    assert_bpm(cx, &view, 120.);
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert!(session.clips().is_empty());
        assert_eq!(session.history().past().len(), 1);
    });
}

#[gpui_kit::test]
async fn midi_file_mixed_drop_requires_separate_requests(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let midi = dir.path().join("Keys.mid");
    fs::write(&midi, MIDI).unwrap();
    let audio = wav(dir.path(), "Voice.wav", 48_000, 480);
    let (h, view) = open(cx).await;
    act(cx, h, |w, cx| {
        let at = ruler_at(w, 0.);
        drop_files(w, cx, at, vec![midi, audio]);
        w.render_frame(cx);
        assert_eq!(
            w.find("import-status").label(),
            Some(crate::messages::midi_file::MIXED_DROP.in_locale(Locale::En))
        );
    });
    cx.update(|cx| assert!(view.read(cx).session.clips().is_empty()));
}
