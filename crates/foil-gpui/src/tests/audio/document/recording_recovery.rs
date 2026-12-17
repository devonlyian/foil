use foil_audio::recording::{RecordingJournal, RecordingLayout, RecordingTrack, TakeStore};
use foil_project::{session::Session, time::Time};

use super::*;
use crate::{
    document::RecoveryDir,
    import::check_file,
    messages::{display_path, recording as r},
};

const RATE: u32 = 48_000;
const PASS: u64 = 256;
const FRAMES: usize = 2 * PASS as usize + 64;

fn take_store(root: &Path) -> TakeStore {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    session.execute(Command::AddAudioTrack).unwrap();
    let layout = RecordingLayout::new(
        RATE,
        session.channels()[..2]
            .iter()
            .enumerate()
            .map(|(ix, channel)| RecordingTrack::new(channel, ix as u16 + 1).unwrap())
            .collect(),
        128,
        Some(PASS),
        true,
    )
    .unwrap();
    let journal = RecordingJournal::new(root.to_owned());
    let mut store =
        TakeStore::new(&journal, None, session.to_project_file().unwrap(), layout).unwrap();
    for mono in [0.25; FRAMES].chunks(256) {
        let stereo = [0.5, -0.5].repeat(mono.len());
        store.write_block(&[mono, &stereo]).unwrap();
    }
    store
}

fn registry_entry(root: &Path, directory: &Path) -> PathBuf {
    root.join("recordings")
        .join(directory.file_name().unwrap())
        .with_extension("json")
}

fn startup(cx: &mut TestAppContext, h: AnyWindowHandle, view: &Entity<FoilApp>, root: &Path) {
    cx.update(|cx| cx.set_global(RecoveryDir(Some(root.to_owned()))));
    act(cx, h, |window, cx| {
        view.update(cx, |app, cx| app.offer_startup_recovery(window, cx))
    });
    cx.run_until_parked();
}

fn recording_offer(cx: &mut TestAppContext, h: AnyWindowHandle, action: &str) -> String {
    assert!(
        !cx.has_pending_prompt(),
        "recording offer must not overlap a document prompt"
    );
    act(cx, h, |window, _| {
        assert!(window.find("ok").visible());
        assert!(window.find("cancel").visible());
        assert_eq!(window.find("ok").label(), Some(action));
        window
            .find("recording-recovery-detail")
            .label()
            .unwrap()
            .to_owned()
    })
}

fn choose_recording(cx: &mut TestAppContext, h: AnyWindowHandle, action: &str) {
    act(cx, h, |window, cx| {
        let button = if action == r::LATER.in_locale(crate::messages::Locale::En) {
            "cancel"
        } else {
            "ok"
        };
        assert_eq!(window.find(button).label(), Some(action));
        window.click(button, cx);
    });
    cx.run_until_parked();
}

fn assert_recovered(session: &Session) {
    let start = Time::from_frames(128, RATE).unwrap();
    for track in &session.channels()[..2] {
        let takes: Vec<_> = session.recorded_takes(track.id()).collect();
        assert_eq!(
            takes
                .iter()
                .map(|take| take.source_start().frame_at(RATE).unwrap())
                .collect::<Vec<_>>(),
            [0, PASS, 2 * PASS]
        );
        let active = session
            .clips()
            .iter()
            .find(|clip| clip.channel() == track.id())
            .unwrap();
        assert_eq!(active.take_id(), Some(takes[1].id()));
        assert_eq!(
            takes[2].time_range(),
            start..Time::from_frames(128 + 64, RATE).unwrap()
        );
        assert!(!session.media(takes[2].media()).unwrap().is_offline());
    }
    assert_eq!(session.clips().len(), 2);
}

fn reopen(path: &Path) -> Session {
    let file = storage::read_project(path).unwrap();
    let sources = file.resolve_media(None, |path| check_file(path).ok());
    Session::from_project_file(file, None, sources).unwrap()
}

#[gpui_kit::test]
async fn offers_untitled_first_and_later_keeps_unlocked_recordings(cx: &mut TestAppContext) {
    let temp = tempfile::Builder::new()
        .prefix(&"studio-".repeat(24))
        .tempdir()
        .unwrap();
    let root = temp.path().canonicalize().unwrap();
    let locked = take_store(&root);
    let mut abandoned = std::array::from_fn::<_, 2, _>(|_| {
        let finished = take_store(&root).finish().unwrap();
        finished.directory().to_owned()
    });
    abandoned.sort();
    let snapshot = root.join("untitled.foil-recovery");
    storage::write_recovery(Session::empty().to_project_file().unwrap(), &snapshot, None).unwrap();

    let (h, view, _) = open_manual(cx).await;
    cx.simulate_window_resize(h, gpui_kit::size(gpui_kit::px(640.), gpui_kit::px(480.)));
    startup(cx, h, &view, &root);
    assert_eq!(
        cx.pending_prompt().unwrap().0,
        m::RECOVER_UNTITLED.in_locale(crate::messages::Locale::En)
    );
    assert!(act(cx, h, |w, _| w
        .try_find("recording-recovery-detail")
        .is_none()));
    cx.simulate_prompt_answer(m::DISCARD.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    let detail = recording_offer(cx, h, r::RECOVER.in_locale(crate::messages::Locale::En));
    assert!(detail.contains("Audio 1, Audio 2"));
    assert!(detail.contains("00:00.012 · 576 frames"));
    assert!(detail.contains(&display_path(&abandoned[0]).to_string()));
    choose_recording(cx, h, r::LATER.in_locale(crate::messages::Locale::En));
    let detail = recording_offer(cx, h, r::RECOVER.in_locale(crate::messages::Locale::En));
    assert!(detail.contains(&display_path(&abandoned[1]).to_string()));
    act(cx, h, |window, cx| window.press("escape", cx));
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert!(act(cx, h, |w, _| w
        .try_find("recording-recovery-detail")
        .is_none()));
    let candidates = RecordingJournal::new(root).leftovers();
    assert_eq!(
        candidates
            .into_iter()
            .map(|entry| entry.unwrap().directory().to_owned())
            .collect::<Vec<_>>(),
        abandoned
    );
    assert!(locked.directory().is_dir());
}

#[gpui_kit::test]
async fn dirty_confirmation_preserves_the_current_document_until_recovery_succeeds(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let abandoned = take_store(&root);
    let directory = abandoned.directory().to_owned();
    drop(abandoned);
    let entry = registry_entry(&root, &directory);
    let snapshot = root.join("untitled.foil-recovery");
    let originals: Vec<_> = RecordingJournal::new(root.clone())
        .leftovers()
        .pop()
        .unwrap()
        .unwrap()
        .summary()
        .unwrap()
        .files
        .into_iter()
        .map(|file| (fs::read(&file.path).unwrap(), file.path))
        .collect();
    let (h, view, _) = open_manual(cx).await;
    act(cx, h, |w, cx| w.click("mix-mute-Master", cx));
    let origin = cx.update(|cx| view.read(cx).session.origin());

    startup(cx, h, &view, &root);
    choose_recording(cx, h, r::RECOVER.in_locale(crate::messages::Locale::En));
    assert_eq!(
        cx.pending_prompt().unwrap().0,
        m::save_changes_title(
            crate::messages::Locale::En,
            m::UNTITLED.in_locale(crate::messages::Locale::En)
        )
    );
    cx.simulate_prompt_answer(m::CANCEL.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    let detail = recording_offer(cx, h, r::RETRY.in_locale(crate::messages::Locale::En));
    assert!(detail.contains(r::CANCELED.in_locale(crate::messages::Locale::En)));
    assert!(detail.contains(&display_path(&directory).to_string()));
    assert!(entry.is_file());
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_eq!(session.origin(), origin);
        assert!(session.dirty() && session.muted(ChannelId::Master));
    });

    choose_recording(cx, h, r::RETRY.in_locale(crate::messages::Locale::En));
    cx.simulate_prompt_answer(m::DONT_SAVE.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    assert!(!entry.exists());
    assert_recovered(&reopen(&snapshot));
    cx.update(|cx| {
        let app = view.read(cx);
        assert_ne!(app.session.origin(), origin);
        assert!(app.document.path.is_none());
        assert!(app.session.dirty() && !app.session.muted(ChannelId::Master));
        assert_recovered(&app.session);
    });

    act(cx, h, |w, cx| w.press(UNDO, cx));
    act(cx, h, |w, cx| w.press(NEW, cx));
    let (_, detail) = cx.pending_prompt().unwrap();
    assert!(detail.contains(&display_path(&root.join("recordings")).to_string()));
    cx.simulate_prompt_answer(m::DONT_SAVE.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    for (bytes, path) in originals {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
}

#[gpui_kit::test]
async fn damaged_audio_and_failed_snapshot_write_keep_the_registration_for_retry(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let store = take_store(&root).finish().unwrap();
    let directory = store.directory().to_owned();
    let path = store.summary().files[1].path.clone();
    drop(store);
    let original = fs::read(&path).unwrap();
    fs::write(&path, b"not a WAV").unwrap();
    let snapshot = root.join("untitled.foil-recovery");
    fs::create_dir(&snapshot).unwrap();
    let entry = registry_entry(&root, &directory);
    let (h, view, _) = open_manual(cx).await;
    let origin = cx.update(|cx| view.read(cx).session.origin());
    startup(cx, h, &view, &root);
    let detail = recording_offer(cx, h, r::RETRY.in_locale(crate::messages::Locale::En));
    assert!(detail.contains(path.to_str().unwrap()));
    fs::write(&path, &original).unwrap();
    choose_recording(cx, h, r::RETRY.in_locale(crate::messages::Locale::En));
    let detail = recording_offer(cx, h, r::RETRY.in_locale(crate::messages::Locale::En));
    assert!(detail.contains(&display_path(&snapshot).to_string()));
    assert!(entry.is_file());
    assert_eq!(cx.update(|cx| view.read(cx).session.origin()), origin);

    fs::remove_dir(&snapshot).unwrap();
    choose_recording(cx, h, r::RETRY.in_locale(crate::messages::Locale::En));
    assert_recovered(&reopen(&snapshot));
    assert!(!entry.exists());
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[gpui_kit::test]
async fn durable_snapshot_and_unreleased_registration_open_as_separate_copies(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let store = take_store(&root).finish().unwrap();
    let entry = registry_entry(&root, store.directory());
    let (_, snapshot, registration) =
        crate::recording::recover(store.into_registration().unwrap()).unwrap();
    storage::write_recovery(snapshot, &root.join("untitled.foil-recovery"), None).unwrap();
    drop(registration); // Simulate a crash after publishing the snapshot, before releasing the run.

    let (h, view, _) = open_manual(cx).await;
    startup(cx, h, &view, &root);
    assert_eq!(
        cx.pending_prompt().unwrap().0,
        m::RECOVER_UNTITLED.in_locale(crate::messages::Locale::En)
    );
    cx.simulate_prompt_answer(m::RECOVER.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    let first = cx.update(|cx| {
        let session = &view.read(cx).session;
        assert_recovered(session);
        session.origin()
    });
    recording_offer(cx, h, r::RECOVER.in_locale(crate::messages::Locale::En));
    choose_recording(cx, h, r::RECOVER.in_locale(crate::messages::Locale::En));
    cx.simulate_prompt_answer(m::DONT_SAVE.in_locale(crate::messages::Locale::En));
    cx.run_until_parked();
    assert!(!entry.exists());
    cx.update(|cx| {
        let app = view.read(cx);
        assert!(app.session.dirty() && app.document.path.is_none());
        assert_ne!(app.session.origin(), first);
        assert_recovered(&app.session);
    });
}
