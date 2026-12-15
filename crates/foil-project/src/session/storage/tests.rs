use super::*;
use crate::session::{
    editing::{ClipEdit, Operation, Selection},
    fixtures::{NEW_TRACK, add, at, media, source},
};
use tempfile::tempdir;

fn song_sources() -> [SourceInfo; 2] {
    [
        source("Guitar.wav", 44_100, 132_300),
        source("Voice.wav", 48_000, 96_000),
    ]
}

fn song() -> Session {
    let mut session = Session::empty();
    add(
        &mut session,
        song_sources().into(),
        Time::ZERO,
        Placement::SeparateTracks,
    );
    session
}

#[test]
fn project_round_trip_restores_edits_mix_and_id_counters() {
    let mut session = song();
    session.tempo = TempoMap::with_bpm(97);
    let guitar = session.clips()[0].id();
    let track = session.clips()[0].channel();
    session
        .execute(Command::EditClips(ClipEdit::new(
            &session,
            Operation::Split {
                clips: vec![guitar],
                at: at(1),
            },
        )))
        .unwrap();
    let right = session
        .clips()
        .iter()
        .find(|clip| clip.channel() == track && clip.time_range().unwrap().start == at(1))
        .unwrap()
        .id();
    session
        .execute(Command::EditClips(ClipEdit::new(
            &session,
            Operation::Move {
                selection: Selection::Clips(vec![right]),
                at: at(4),
                track,
            },
        )))
        .unwrap();
    for command in [
        Command::Set(Param::ClipGain(right), -7.5),
        Command::Set(Param::Gain(track), -3.),
        Command::Set(Param::Pan(track), -25.),
        Command::Set(Param::Gain(ChannelId::Master), -1.),
        Command::Set(Param::Pan(ChannelId::Master), 14.),
        Command::Mute(ChannelId::Master),
        Command::Mute(track),
        Command::Solo(track),
    ] {
        session.execute(command).unwrap();
    }
    session.channels.swap(0, 1);

    let dir = tempdir().unwrap();
    let snapshot = session.to_project_file().unwrap();
    let path = save_project(
        snapshot.clone(),
        SaveTarget::New(dir.path().join("My Song")),
    )
    .unwrap();
    let file = read_project(&path).unwrap();
    let sources = song_sources();
    let restored_sources = file.resolve_media(path.parent(), |path| {
        sources.iter().find(|source| source.path() == path).cloned()
    });
    let mut restored = Session::from_project_file(file, path.parent(), restored_sources).unwrap();
    for (actual, expected) in restored.channels().iter().zip(session.channels()) {
        assert_eq!(
            (actual.id(), actual.name()),
            (expected.id(), expected.name())
        );
    }
    for (actual, expected) in restored.clips().iter().zip(session.clips()) {
        assert_eq!(
            (actual.id(), actual.channel(), actual.name()),
            (expected.id(), expected.channel(), expected.name())
        );
        assert_eq!(actual.time_range(), expected.time_range());
        assert_eq!(actual.source_time_range(), expected.source_time_range());
        assert_eq!(media(actual), media(expected));
    }
    assert_eq!(restored.to_project_file().unwrap(), snapshot);
    assert!(
        restored
            .media_sources()
            .iter()
            .all(|source| !source.is_offline())
    );
    assert_eq!(restored.end_time(), at(6));
    assert_eq!(restored.tempo(), session.tempo());
    assert!(restored.history().past().is_empty() && restored.history().future().is_empty());
    assert!(!restored.dirty());

    add(
        &mut restored,
        vec![source("Bass.wav", 48_000, 48_000)],
        Time::ZERO,
        NEW_TRACK,
    );
    let next = restored.clips().last().unwrap();
    assert_eq!(next.id(), ClipId::Audio(snapshot.next_clip_id));
    assert_eq!(next.channel(), ChannelId::Audio(snapshot.next_track_id));
    assert_eq!(media(next).get(), snapshot.next_media_id);
}

#[test]
fn saving_drops_media_that_no_clip_uses_but_undo_keeps_it() {
    let mut session = song();
    let [guitar, voice] = [&session.clips()[0], &session.clips()[1]].map(|clip| media(clip));
    let voice_clip = session.clips()[1].id();
    session
        .execute(Command::EditClips(ClipEdit::new(
            &session,
            Operation::Delete(Selection::Clips(vec![voice_clip])),
        )))
        .unwrap();
    let in_use = |session: &Session| {
        session
            .media_in_use()
            .map(MediaSource::id)
            .collect::<Vec<_>>()
    };
    assert!(session.media(voice).is_some());
    assert_eq!(in_use(&session), [guitar]);

    let file = session.to_project_file().unwrap();
    assert_eq!(
        file.media.iter().map(|entry| entry.id).collect::<Vec<_>>(),
        [guitar.get()]
    );
    let [guitar_source, voice_source] = song_sources();
    let mut reopened =
        Session::from_project_file(file.clone(), None, vec![Some(guitar_source)]).unwrap();
    assert_eq!(reopened.media_sources().len(), 1);
    add(&mut reopened, vec![voice_source], Time::ZERO, NEW_TRACK);
    assert_eq!(
        media(reopened.clips().last().unwrap()).get(),
        file.next_media_id
    );

    session.execute(Command::Undo).unwrap();
    assert_eq!(in_use(&session), [guitar, voice]);
}

#[test]
fn relative_media_follows_a_moved_project_and_checks_all_metadata() {
    let root = tempdir().unwrap();
    let root = fs::canonicalize(root.path()).unwrap();
    let original_dir = root.join("Song");
    let media_dir = original_dir.join(MEDIA_DIR);
    fs::create_dir_all(&media_dir).unwrap();
    let mut original = source("Take.wav", 48_000, 48_000);
    original.canonical_path = media_dir.join("Take.wav");
    fs::write(original.path(), b"fixture").unwrap();
    let mut session = Session::empty();
    add(&mut session, vec![original.clone()], Time::ZERO, NEW_TRACK);
    let path = save_project(
        session.to_project_file().unwrap(),
        SaveTarget::Existing(original_dir.join("Song.foil")),
    )
    .unwrap();
    let moved = root.join("Moved");
    fs::rename(&original_dir, &moved).unwrap();
    let file = read_project(&moved.join(path.file_name().unwrap())).unwrap();
    assert_eq!(
        file.media[0].relative_path.as_deref(),
        Some("media/Take.wav")
    );
    let mut relocated = original.clone();
    relocated.canonical_path = moved.join("media").join("Take.wav");
    let mut calls = Vec::new();
    let resolved = file.resolve_media(Some(&moved), |path| {
        calls.push(path.to_owned());
        path.is_file().then(|| relocated.clone())
    });
    assert_eq!(calls, [relocated.path()]);
    assert_eq!(resolved, [Some(relocated.clone())]);

    for change in [
        |info: &mut SourceInfo| info.byte_len += 1,
        |info: &mut SourceInfo| info.rate_hz = 44_100,
        |info: &mut SourceInfo| info.channels = 1,
        |info: &mut SourceInfo| info.total_frames -= 1,
        |info: &mut SourceInfo| info.format = PcmFormat::I24,
    ] {
        let resolved = file.resolve_media(Some(&moved), |path| {
            Some(if path == relocated.path() {
                let mut mismatched = relocated.clone();
                change(&mut mismatched);
                mismatched
            } else {
                assert_eq!(path, original.path());
                original.clone()
            })
        });
        assert_eq!(resolved, [Some(original.clone())]);
    }

    let mut calls = 0;
    assert_eq!(
        file.resolve_media(Some(&original_dir), |path| {
            calls += 1;
            assert_eq!(path, original.path());
            None
        }),
        [None]
    );
    assert_eq!(calls, 1);
}

#[test]
fn unsafe_relative_pieces_use_only_the_absolute_path() {
    let mut file = song().to_project_file().unwrap();
    file.media.truncate(1);
    let [original, _] = song_sources();
    let base = original.path().parent().unwrap();
    for relative in [
        "",
        "/Take.wav",
        "a//Take.wav",
        "a\\b",
        "C:",
        "a\0b",
        "../Take.wav",
    ] {
        file.media[0].relative_path = Some(relative.into());
        let mut paths = Vec::new();
        let resolved = file.resolve_media(Some(base), |path| {
            paths.push(path.to_owned());
            Some(original.clone())
        });
        assert_eq!(paths, [original.path()]);
        assert_eq!(resolved, [Some(original.clone())]);
    }
}

#[test]
fn read_classifies_bad_headers_unknown_fields_and_oversized_files() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("song.foil");
    fs::write(&path, b"{").unwrap();
    assert!(matches!(read_project(&path), Err(StorageError::Syntax(_))));
    fs::write(&path, br#"{"format":"some-other-file","format_version":2}"#).unwrap();
    assert!(matches!(read_project(&path), Err(StorageError::NotProject)));
    fs::write(
        &path,
        br#"{"format":"foil-project","format_version":2,"future_field":true}"#,
    )
    .unwrap();
    assert!(matches!(
        read_project(&path),
        Err(StorageError::NewerFormat(2))
    ));
    for body in [
        r#"{"format":"foil-project"}"#,
        r#"{"format":"foil-project","format_version":0}"#,
    ] {
        fs::write(&path, body).unwrap();
        assert!(matches!(
            read_project(&path),
            Err(StorageError::Invalid("unsupported format version"))
        ));
    }
    let mut value = serde_json::to_value(song().to_project_file().unwrap()).unwrap();
    value["media"][0]["modified"] = 0.into();
    fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(matches!(read_project(&path), Err(StorageError::Syntax(_))));
    File::create(&path)
        .unwrap()
        .set_len(MAX_PROJECT_BYTES + 1)
        .unwrap();
    assert!(matches!(
        read_project(&path),
        Err(StorageError::Invalid("the file is too large"))
    ));
}

#[test]
fn rejects_invalid_arrangement_in_validation_order() {
    let original = song().to_project_file().unwrap();
    let cases: [(_, fn(&mut ProjectFile)); 19] = [
        ("unsupported time base", |f| {
            f.ticks_per_second = 1;
            f.tempo_bpm = 0;
        }),
        ("tempo must be positive", |f| f.tempo_bpm = 0),
        ("too many tracks", |f| {
            f.tracks.resize(MAX_SOURCE_TRACKS + 1, f.tracks[0].clone())
        }),
        ("duplicate ID", |f| {
            f.tracks[1].id = f.tracks[0].id;
            f.next_track_id = 0;
        }),
        ("duplicate ID", |f| f.media[1].id = f.media[0].id),
        ("duplicate ID", |f| f.clips[1].id = f.clips[0].id),
        ("ID counter is behind an existing ID", |f| {
            f.next_track_id -= 1
        }),
        ("ID counter is behind an existing ID", |f| {
            f.next_media_id -= 1
        }),
        ("ID counter is behind an existing ID", |f| {
            f.next_clip_id -= 1
        }),
        ("invalid media entry", |f| {
            f.media[0].sample_rate_hz = 12_345
        }),
        ("invalid media entry", |f| f.media[0].channels = 3),
        ("invalid media entry", |f| f.media[0].frames = 0),
        ("mixer value out of range", |f| {
            f.master.gain_db = f32::INFINITY
        }),
        ("mixer value out of range", |f| f.tracks[0].pan = -100.5),
        ("mixer value out of range", |f| f.tracks[0].pan = 0.5),
        ("mixer value out of range", |f| f.clips[0].gain_db = -49.),
        ("clip refers to a missing track or media", |f| {
            f.clips[0].track = 99
        }),
        ("clip exceeds its source", |f| {
            f.clips[0].source_start_ticks = u64::MAX
        }),
        ("clips overlap on a track", |f| {
            f.clips[1].track = f.clips[0].track
        }),
    ];
    for (expected, change) in cases {
        let mut file = original.clone();
        change(&mut file);
        assert!(
            matches!(Session::from_project_file(file, None, vec![None, None]),
            Err(StorageError::Invalid(reason)) if reason == expected),
            "expected {expected}"
        );
    }
    assert!(matches!(
        Session::from_project_file(original, None, vec![None]),
        Err(StorageError::Invalid("media list does not match"))
    ));
}

#[test]
fn missing_and_mismatched_sources_keep_the_saved_metadata() {
    let file = song().to_project_file().unwrap();
    let mut wrong = song_sources()[1].clone();
    wrong.total_frames += 1;
    let restored = Session::from_project_file(file.clone(), None, vec![None, Some(wrong)]).unwrap();
    assert!(!restored.dirty());
    assert!(restored.media_sources().iter().all(MediaSource::is_offline));
    for media in restored.media_sources() {
        assert_eq!(media.fingerprint().modified(), SystemTime::UNIX_EPOCH);
    }
    assert_eq!(restored.to_project_file().unwrap(), file);
}

#[cfg(unix)]
#[test]
fn snapshot_rejects_non_unicode_media_names() {
    use std::os::unix::ffi::OsStringExt;

    let mut session = Session::empty();
    let mut media = source("valid.wav", 48_000, 48_000);
    let invalid = Path::new("/").join(OsString::from_vec(b"bad-\xff.wav".to_vec()));
    media.canonical_path = invalid.clone();
    add(&mut session, vec![media], Time::ZERO, NEW_TRACK);
    assert!(
        matches!(session.to_project_file(), Err(StorageError::PathEncoding(path)) if path == invalid)
    );
}

#[test]
fn save_as_accepts_empty_and_project_folders_but_protects_unrelated_folders() {
    let root = tempdir().unwrap();
    let root = fs::canonicalize(root.path()).unwrap();
    let occupied = root.join("Occupied");
    fs::create_dir(&occupied).unwrap();
    fs::write(occupied.join("keep.txt"), b"unrelated").unwrap();
    let file = song().to_project_file().unwrap();
    assert!(
        matches!(save_project(file.clone(), SaveTarget::New(occupied.clone())), Err(StorageError::Occupied(name)) if name == "Occupied")
    );
    assert_eq!(fs::read(occupied.join("keep.txt")).unwrap(), b"unrelated");
    assert!(!occupied.join("Occupied.foil").exists());

    let folder = root.join("Empty");
    fs::create_dir(&folder).unwrap();
    let path = save_project(file.clone(), SaveTarget::New(folder.clone())).unwrap();
    assert_eq!(path, folder.join("Empty.foil"));
    let another = save_project(file, SaveTarget::New(folder.with_extension("FOIL"))).unwrap();
    assert_eq!(path, another);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    assert!(fs::read(&path).unwrap().ends_with(b"\n"));
}

#[test]
fn recovery_is_a_separate_atomic_file_and_failed_replacement_cleans_up() {
    let root = tempdir().unwrap();
    let mut session = song();
    let path = save_project(
        session.to_project_file().unwrap(),
        SaveTarget::New(root.path().join("Song")),
    )
    .unwrap();
    let original = fs::read(&path).unwrap();
    session.execute(Command::Mute(ChannelId::Master)).unwrap();
    let recovery = recovery_path(&path);
    assert_eq!(recovery.file_name().unwrap(), "Song.foil-recovery");
    for _ in 0..2 {
        write_recovery(session.to_project_file().unwrap(), &recovery, path.parent()).unwrap();
    }
    assert!(read_project(&recovery).unwrap().master.muted);
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 2);
    remove_recovery(&recovery).unwrap();
    remove_recovery(&recovery).unwrap();
    fs::create_dir(&recovery).unwrap();
    fs::write(recovery.join("keep"), b"untouched").unwrap();
    assert!(matches!(
        write_recovery(session.to_project_file().unwrap(), &recovery, path.parent()),
        Err(StorageError::Io(_))
    ));
    assert_eq!(fs::read(recovery.join("keep")).unwrap(), b"untouched");
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 2);
}

#[test]
fn collection_deduplicates_bytes_and_never_changes_the_original() {
    let root = tempdir().unwrap();
    let original = root.path().join("source.wav");
    let original_dir = root.path().join("Other");
    let other = original_dir.join("source.wav");
    fs::create_dir(&original_dir).unwrap();
    fs::write(&original, b"abc").unwrap();
    fs::write(&other, b"def").unwrap();
    let modified = fs::metadata(&original).unwrap().modified().unwrap();
    let media = root.path().join(MEDIA_DIR);
    let canceled = AtomicBool::new(false);
    let collected = collect_media(&original, &media, &canceled).unwrap();
    assert_eq!(collected, media.join("source-ba7816bf.wav"));
    assert!(is_collected(root.path(), &collected));
    assert!(!is_collected(root.path(), &original));
    assert_eq!(
        collect_media(&original, &media, &canceled).unwrap(),
        collected
    );
    let other_collected = collect_media(&other, &media, &canceled).unwrap();
    assert_ne!(collected, other_collected);
    assert_eq!(fs::read(&collected).unwrap(), b"abc");
    assert_eq!(fs::read(other_collected).unwrap(), b"def");
    assert_eq!(fs::read_dir(&media).unwrap().count(), 2);
    assert_eq!(fs::read(&original).unwrap(), b"abc");
    assert_eq!(
        fs::metadata(&original).unwrap().modified().unwrap(),
        modified
    );
}

#[cfg(unix)]
#[test]
fn collected_names_with_colons_and_backslashes_resolve_relative_to_the_project() {
    let project = tempdir().unwrap();
    let project = fs::canonicalize(project.path()).unwrap();
    let source = project.join("take:one.w\\av");
    fs::write(&source, b"abc").unwrap();
    let collected =
        collect_media(&source, &project.join(MEDIA_DIR), &AtomicBool::new(false)).unwrap();
    let relative = relative_to(&project, &collected).unwrap();
    assert_eq!(resolve(&project, &relative), Some(collected));
}

#[test]
fn collection_preserves_colliding_names_and_removes_incomplete_copies() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    fs::write(&source, b"abc").unwrap();
    let media = root.path().join(MEDIA_DIR);
    let canceled = AtomicBool::new(true);
    assert!(matches!(
        collect_media(&source, &media, &canceled),
        Err(StorageError::Canceled)
    ));
    assert!(fs::read_dir(&media).unwrap().next().is_none());
    canceled.store(false, Ordering::Relaxed);

    let short = media.join("source-ba7816bf.wav");
    fs::write(&short, b"xyz").unwrap();
    let long = media.join("source-ba7816bf8f01cfea.wav");
    assert_eq!(collect_media(&source, &media, &canceled).unwrap(), long);
    assert_eq!(fs::read(&long).unwrap(), b"abc");
    fs::write(&long, b"123").unwrap();
    assert!(matches!(
        collect_media(&source, &media, &canceled),
        Err(StorageError::Invalid(
            "a different file already uses this media name"
        ))
    ));
    assert_eq!(fs::read(&short).unwrap(), b"xyz");
    assert_eq!(fs::read(&long).unwrap(), b"123");
    assert_eq!(fs::read_dir(&media).unwrap().count(), 2);
}
