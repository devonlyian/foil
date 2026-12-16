use foil_dsp::wav::RecordingWriter;
use foil_project::{
    session::{MediaId, RecordedPass, RecordedTrack, Session, SourceInfo, TakeKind},
    time::Time,
};

use super::*;
use crate::import::check_file;

const RATE: u32 = 48_000;
const FRAMES: usize = 4096;

fn recorded_wav(dir: &Path, name: &str, level: f32) -> SourceInfo {
    let path = dir.join(name);
    let mut writer = RecordingWriter::new(fs::File::create(&path).unwrap(), RATE, 1).unwrap();
    let mut samples = [level; FRAMES];
    samples[..768].fill(level * 0.5);
    writer.write_interleaved(&samples).unwrap();
    drop(writer.finish().unwrap());
    check_file(&path).unwrap()
}

fn add_recorded_takes(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    sources: &[SourceInfo],
) -> Vec<MediaId> {
    act(cx, h, |window, cx| {
        view.update(cx, |app, cx| {
            app.execute(Command::AddAudioTrack, window, cx);
            let track = app.selected;
            let time = Time::ZERO..Time::from_frames(FRAMES as u64, RATE).unwrap();
            for (ix, source) in sources.iter().enumerate() {
                let pass = RecordedPass::new(
                    app.session.origin(),
                    app.session.revision(),
                    time.clone(),
                    vec![RecordedTrack::new(track, source.clone(), Time::ZERO)],
                )
                .with_activation(ix == 0);
                app.execute(Command::RecordPass(pass), window, cx);
            }
            app.session
                .takes()
                .iter()
                .map(|take| take.media())
                .collect()
        })
    })
}

async fn finish_save(cx: &mut TestAppContext, h: AnyWindowHandle) {
    cx.wait_for(h, TIMEOUT, |w, _| w.try_find("project-progress").is_none())
        .await;
}

fn reopen(path: &Path) -> Session {
    let file = storage::read_project(path).unwrap();
    let sources = file.resolve_media(path.parent(), |path| check_file(path).ok());
    Session::from_project_file(file, path.parent(), sources).unwrap()
}

#[gpui_kit::test]
async fn canceled_first_save_keeps_audio_and_saved_takes_travel_without_old_paths(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let originals = dir.path().join("app-recovery/recordings/run");
    fs::create_dir_all(&originals).unwrap();
    let inputs = [
        recorded_wav(&originals, "main.wav", 0.25),
        recorded_wav(&originals, "alternate.wav", -0.5),
    ];
    let bytes = inputs
        .each_ref()
        .map(|source| fs::read(source.path()).unwrap());
    let (h, view, mut output) = open_manual(cx).await;
    let ids = add_recorded_takes(cx, h, &view, &inputs);
    act(cx, h, |w, cx| w.press(SAVE, cx));
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    cx.update(|cx| {
        let app = view.read(cx);
        assert!(app.document.path.is_none() && app.session.dirty());
        assert_eq!(app.session.media(ids[0]).unwrap().fingerprint(), &inputs[0]);
    });

    act(cx, h, |w, cx| w.click("play", cx));
    let first_sample = render(&mut output, 256);
    let running_sample = render(&mut output, 768);
    assert!(first_sample > 0. && running_sample > first_sample);
    let saved = save_untitled(cx, h, dir.path()).await;
    assert_eq!(render(&mut output, 256), running_sample);
    let first_project = saved.parent().unwrap().canonicalize().unwrap();
    cx.update(|cx| {
        let app = view.read(cx);
        assert!(!app.session.dirty());
        for (&id, original) in ids.iter().zip(&inputs) {
            let source = app.session.media(id).unwrap().fingerprint();
            assert!(storage::is_collected(&first_project, source.path()));
            assert_ne!(source.path(), original.path());
        }
    });
    act(cx, h, |w, cx| {
        w.click("stop", cx);
        w.press(UNDO, cx);
        assert!(view.read(cx).session.media(ids[1]).is_none());
        w.press(REDO, cx);
        let app = view.read(cx);
        assert!(!app.session.dirty());
        assert!(storage::is_collected(
            &first_project,
            app.session.media(ids[1]).unwrap().fingerprint().path(),
        ));
    });

    project_menu(cx, h, m::SAVE_AS.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    let copy = dir.path().join("Copy");
    choose_save_path(cx, &copy);
    cx.wait_for(h, TIMEOUT, |w, _| {
        copy.join("Copy.foil").is_file() && w.try_find("project-progress").is_none()
    })
    .await;
    // Windows cannot move a folder while a reader holds a file in it, so close the project
    // first. The manual backend applies disk updates only when pumped; the threaded disk worker
    // drops the readers on its own.
    act(cx, h, |w, cx| w.press(NEW, cx));
    cx.run_until_parked();
    output.pump();
    let archived = dir.path().join("Archived Recordings");
    fs::rename(&originals, &archived).unwrap();
    fs::rename(first_project, dir.path().join("Archived Project")).unwrap();
    let moved = dir.path().join("Moved Copy");
    fs::rename(copy, &moved).unwrap();
    let path = moved.join("Copy.foil");
    act(cx, h, |w, cx| w.press(OPEN, cx));
    choose_open_path(cx, &path);
    wait_for_clips(cx, h, &view, 1).await;
    cx.update(|cx| {
        let session = &view.read(cx).session;
        let [active, inactive] = session.takes() else {
            panic!("expected an active and inactive recording");
        };
        assert_eq!(session.clips()[0].take_id(), Some(active.id()));
        for (ix, take) in [active, inactive].into_iter().enumerate() {
            let source = session.media(take.media()).unwrap();
            assert_eq!(take.kind(), TakeKind::Recorded);
            assert!(!source.is_offline());
            assert!(storage::is_collected(
                &moved.canonicalize().unwrap(),
                source.fingerprint().path()
            ));
            assert_eq!(fs::read(source.fingerprint().path()).unwrap(), bytes[ix]);
            assert_eq!(
                fs::read(archived.join(inputs[ix].path().file_name().unwrap())).unwrap(),
                bytes[ix]
            );
        }
    });
    act(cx, h, |w, cx| w.click("play", cx));
    assert_eq!(render(&mut output, 256), first_sample);
    assert_eq!(render(&mut output, 768), running_sample);
}

#[gpui_kit::test]
async fn recording_save_failure_keeps_the_document_and_recovery_until_retry(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view) = open(cx).await;
    let file = save_untitled(cx, h, dir.path()).await;
    let saved = fs::read(&file).unwrap();
    let source = recorded_wav(dir.path(), "preserve.wav", 0.25);
    let original = fs::read(source.path()).unwrap();
    let ids = add_recorded_takes(cx, h, &view, std::slice::from_ref(&source));
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    let recovery_path = storage::recovery_path(&file);
    let recovery = fs::read(&recovery_path).unwrap();
    let blocked = file.parent().unwrap().join(storage::MEDIA_DIR);
    fs::write(&blocked, b"not a directory").unwrap();
    act(cx, h, |w, cx| w.press(SAVE, cx));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find("project-status").is_some_and(|status| {
            status
                .label()
                .is_some_and(|label| label.starts_with("Could not save"))
        })
    })
    .await;
    cx.update(|cx| {
        let app = view.read(cx);
        assert!(app.session.dirty());
        assert_eq!(app.session.media(ids[0]).unwrap().fingerprint(), &source);
        assert_eq!(
            app.document.path.as_deref(),
            Some(file.canonicalize().unwrap().as_path())
        );
    });
    assert_eq!(fs::read(&file).unwrap(), saved);
    assert_eq!(fs::read(&recovery_path).unwrap(), recovery);
    assert_eq!(fs::read(source.path()).unwrap(), original);
    assert_eq!(fs::read(&blocked).unwrap(), b"not a directory");

    let candidate = file.with_file_name("Recovery candidate.foil");
    fs::copy(&file, &candidate).unwrap();
    let candidate_recovery = storage::recovery_path(&candidate);
    fs::copy(&recovery_path, &candidate_recovery).unwrap();
    let origin = cx.update(|cx| view.read(cx).session.origin());
    act(cx, h, |w, cx| w.press(OPEN, cx));
    cx.simulate_prompt_answer(m::DONT_SAVE.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    choose_open_path(cx, &candidate);
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer(m::CANCEL.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert!(session.dirty());
        assert_eq!(session.origin(), origin);
    });
    assert_eq!(fs::read(&recovery_path).unwrap(), recovery);
    assert_eq!(fs::read(candidate_recovery).unwrap(), recovery);

    fs::remove_file(blocked).unwrap();
    act(cx, h, |w, cx| w.press(SAVE, cx));
    finish_save(cx, h).await;
    assert!(!recovery_path.exists());
    assert_eq!(reopen(&file).takes().len(), 1);

    // Collect still collects ordinary imports, without generating a second copy of the take.
    let external = wav(dir.path(), "external.wav", RATE, FRAMES as u32);
    act(cx, h, |w, cx| {
        drop_files(w, cx, ruler_at(w, 0.), vec![external.clone()])
    });
    wait_for_clips(cx, h, &view, 2).await;
    project_menu(cx, h, m::COLLECT.in_locale(crate::messages::Locale::En));
    finish_save(cx, h).await;
    let collected = reopen(&file);
    let project = file.parent().unwrap().canonicalize().unwrap();
    assert!(
        collected
            .media_in_use()
            .all(|media| storage::is_collected(&project, media.fingerprint().path()))
    );
    assert_eq!(
        fs::read_dir(project.join("media/recordings"))
            .unwrap()
            .count(),
        1
    );
    assert!(external.is_file());

    let new_take = recorded_wav(dir.path(), "not-yet-saved.wav", -0.5);
    let new_bytes = fs::read(new_take.path()).unwrap();
    add_recorded_takes(cx, h, &view, std::slice::from_ref(&new_take));
    act(cx, h, |w, cx| w.press(NEW, cx));
    cx.simulate_prompt_answer(m::DONT_SAVE.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    assert_eq!(fs::read(source.path()).unwrap(), original);
    assert_eq!(fs::read(new_take.path()).unwrap(), new_bytes);
}

#[gpui_kit::test]
async fn recording_save_does_not_rebase_later_edits_and_reschedules_autosave(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let source = recorded_wav(dir.path(), "app-recovery.wav", 0.25);
    let (h, view) = open(cx).await;
    let saved = save_untitled(cx, h, dir.path()).await;
    let ids = add_recorded_takes(cx, h, &view, std::slice::from_ref(&source));
    act(cx, h, |w, cx| {
        w.press(SAVE, cx);
        assert_eq!(
            w.find("project-progress").label(),
            Some(m::SAVING.in_locale(crate::messages::Locale::En))
        );
        w.click("mix-mute-Master", cx);
    });
    finish_save(cx, h).await;
    let snapshot = reopen(&saved);
    assert!(!snapshot.muted(ChannelId::Master));
    assert_ne!(
        snapshot.media(ids[0]).unwrap().fingerprint().path(),
        source.path()
    );
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert!(session.dirty() && session.muted(ChannelId::Master));
        assert_eq!(session.media(ids[0]).unwrap().fingerprint(), &source);
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    let recovered = reopen(&storage::recovery_path(&saved));
    assert!(recovered.muted(ChannelId::Master));
    assert_eq!(recovered.media(ids[0]).unwrap().fingerprint(), &source);
    act(cx, h, |w, cx| w.press(UNDO, cx));
    cx.update(|cx| assert!(!view.read(cx).session.dirty()));
}
