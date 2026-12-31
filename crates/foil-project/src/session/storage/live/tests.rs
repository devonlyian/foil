use super::*;
use crate::session::effects::BuiltInEffect;

#[test]
fn reopening_preserves_the_writer_until_the_candidate_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let set = LiveSet::new("Set").unwrap();
    let writer = LiveFile::create(&dir.path().join("Set"), &set).unwrap();
    let (candidate, draft) = writer.reopen().unwrap();
    assert!(!draft.is_read_only());
    drop(writer);
    assert!(LiveFile::open(candidate.path()).unwrap().1.is_read_only());
    fs::write(candidate.path(), b"{").unwrap();
    assert!(candidate.reopen().is_err());
    assert_eq!(fs::read(candidate.path()).unwrap(), b"{");
}

#[test]
fn empty_bundle_lock_and_portable_copy() {
    let dir = tempfile::tempdir().unwrap();
    let set = LiveSet::new("Friday").unwrap();
    let file = LiveFile::create(&dir.path().join("Friday.foil-live"), &set).unwrap();
    assert!(file.path().ends_with("Friday/Friday.foil-live"));
    let (second, mut locked) = LiveFile::open(file.path()).unwrap();
    assert!(second.is_read_only());
    assert!(
        locked
            .execute(LiveChange::Rename("Saturday".into()))
            .is_err()
    );
    assert!(matches!(second.save_recovery(&locked), Err(ReadOnly)));
    let copy = second
        .save_as(&dir.path().join("Saturday"), &locked, &|| false)
        .unwrap();
    let mut editable = copy.writable_copy(&locked).unwrap();
    editable
        .execute(LiveChange::Rename("Saturday".into()))
        .unwrap();
    assert!(LiveFile::create(&dir.path().join("Friday"), &set).is_err());
    drop(copy);
    fs::rename(dir.path().join("Saturday"), dir.path().join("Tour")).unwrap();
    let (_, moved) = LiveFile::open(&dir.path().join("Tour/Saturday.foil-live")).unwrap();
    assert_eq!(moved.id(), set.id());
    assert_eq!(moved.name(), "Friday");
}
#[test]
fn external_edit_preserves_draft_and_disk() {
    let dir = tempfile::tempdir().unwrap();
    let mut set = LiveSet::new("Set").unwrap();
    let mut file = LiveFile::create(&dir.path().join("Set"), &set).unwrap();
    set.execute(LiveChange::Rename("Draft".into())).unwrap();
    file.save_recovery(&set).unwrap();
    let recovery = file.recovery().unwrap().unwrap();
    assert!(recovery.matches_base);
    assert_eq!(recovery.draft.name(), "Draft");
    let mut bytes = fs::read(file.path()).unwrap();
    bytes.push(b' ');
    fs::write(file.path(), &bytes).unwrap();
    assert!(matches!(file.save(&set), Err(Conflict)));
    assert!(matches!(file.save_recovery(&set), Err(Conflict)));
    assert_eq!(fs::read(file.path()).unwrap(), bytes);
    let path = file.path().to_owned();
    drop(file);
    let (file, disk) = LiveFile::open(&path).unwrap();
    assert_eq!(disk.name(), "Set");
    let mut recovery = file.recovery().unwrap().unwrap();
    assert!(!recovery.matches_base);
    assert!(
        recovery
            .draft
            .execute(LiveChange::Rename("Wrong".into()))
            .is_err()
    );
    assert_eq!(recovery.draft.name(), "Draft");
}
/// A preset that differs from every other one by its only insert and its scene level.
fn preset(effect: BuiltInEffect, mic_db: f32) -> SongPreset {
    let mut scene = Scene::new("Scene").unwrap();
    scene.mic_db = mic_db;
    SongPreset::new(
        vec![RackSlot::built_in(effect).unwrap()],
        BuiltInEffect::Reverb.unit(),
        BuiltInEffect::Delay.unit(),
        scene.id,
        vec![scene],
    )
    .unwrap()
}

/// A song whose backing file was never copied into any bundle.
fn song(name: &str) -> LiveSong {
    let media = LiveMedia::new(
        MediaDigest([7; 32]),
        MediaKind::Wav,
        48_000,
        48_000,
        Analysis::default(),
    )
    .unwrap();
    LiveSong::new(name, media).unwrap()
}

#[test]
fn editing_one_song_preset_leaves_the_others_and_talk_alone() {
    let dir = tempfile::tempdir().unwrap();
    let mut set = LiveSet::new("Set").unwrap();
    let mut file = LiveFile::create(&dir.path().join("Set"), &set).unwrap();
    let first = song("A").with_preset(preset(BuiltInEffect::Compressor, -3.));
    let second = song("B").with_preset(preset(BuiltInEffect::Gate, -6.));
    set.execute(LiveChange::Add(vec![first.clone(), second.clone()]))
        .unwrap();
    file.save(&set).unwrap();
    let path = file.path().to_owned();
    drop(file);
    let (mut file, mut read) = LiveFile::open(&path).unwrap();
    assert_eq!(read.songs()[0].preset(), first.preset());
    assert_eq!(read.songs()[1].preset(), second.preset());
    let talk = read.talk().clone();
    let edited = preset(BuiltInEffect::DeEsser, 1.);
    read.execute(LiveChange::ReplaceSong(
        read.songs()[0].clone().with_preset(edited.clone()),
    ))
    .unwrap();
    file.save(&read).unwrap();
    drop(file);
    let read = LiveFile::open(&path).unwrap().1;
    assert_eq!(read.songs()[0].preset(), &edited);
    assert_eq!(read.songs()[1].preset(), second.preset());
    assert_eq!(read.talk(), &talk);
}

#[test]
fn failed_save_as_leaves_the_name_free_for_a_retry() {
    let dir = tempfile::tempdir().unwrap();
    let mut set = LiveSet::new("Set").unwrap();
    let file = LiveFile::create(&dir.path().join("Set"), &set).unwrap();
    set.execute(LiveChange::Add(vec![song("A")])).unwrap();
    let copy = dir.path().join("Copy");
    // The backing file is missing, so the copy fails after the folder was made.
    assert!(matches!(
        file.save_as(&copy, &set, &|| false),
        Err(LiveStorageError::Io(_))
    ));
    assert!(!copy.exists());
    set.execute(LiveChange::Remove(set.songs()[0].id()))
        .unwrap();
    assert!(matches!(
        file.save_as(&copy, &set, &|| true),
        Err(LiveStorageError::Cancelled)
    ));
    assert!(!copy.exists());
    file.save_as(&copy, &set, &|| false).unwrap();
}

#[test]
fn a_save_that_cannot_remove_the_recovery_copy_still_counts() {
    let dir = tempfile::tempdir().unwrap();
    let mut set = LiveSet::new("Set").unwrap();
    let mut file = LiveFile::create(&dir.path().join("Set"), &set).unwrap();
    // A folder in the recovery copy's place cannot be removed as a file.
    fs::create_dir(file.path().with_file_name("Set.foil-live-recovery")).unwrap();
    set.execute(LiveChange::Rename("Draft".into())).unwrap();
    assert!(matches!(
        file.save(&set),
        Err(LiveStorageError::RecoveryCleanup(_))
    ));
    assert_eq!(LiveFile::open(file.path()).unwrap().1.name(), "Draft");
    // The saved bytes are the new base, so the next save is not a conflict.
    set.execute(LiveChange::Rename("Final".into())).unwrap();
    assert!(matches!(
        file.save(&set),
        Err(LiveStorageError::RecoveryCleanup(_))
    ));
    assert_eq!(LiveFile::open(file.path()).unwrap().1.name(), "Final");
}

#[test]
fn save_retires_recovery_and_late_work() {
    let dir = tempfile::tempdir().unwrap();
    let mut set = LiveSet::new("Set").unwrap();
    let mut file = LiveFile::create(&dir.path().join("Set"), &set).unwrap();
    set.execute(LiveChange::Rename("Draft".into())).unwrap();
    file.save_recovery(&set).unwrap();
    let old = set.clone();
    set.execute(LiveChange::Rename("Final".into())).unwrap();
    file.save(&set).unwrap();
    file.save_recovery(&old).unwrap();
    assert!(file.recovery().unwrap().is_none());
    assert_eq!(LiveFile::open(file.path()).unwrap().1.name(), "Final");
}
/// Rewrites a saved manifest without pitch correction as version 1 had it.
fn downgrade(path: &std::path::Path) -> Vec<u8> {
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    value["format_version"] = 1.into();
    for song in value["songs"].as_array_mut().unwrap() {
        let preset = song["preset"].as_object_mut().unwrap();
        preset.remove("pitch_engine").unwrap();
        for scene in preset["scenes"].as_array_mut().unwrap() {
            scene.as_object_mut().unwrap().remove("pitch").unwrap();
        }
    }
    let bytes = serde_json::to_vec(&value).unwrap();
    fs::write(path, &bytes).unwrap();
    bytes
}

fn version(bytes: &[u8]) -> u64 {
    let value: serde_json::Value = serde_json::from_slice(bytes).unwrap();
    value["format_version"].as_u64().unwrap()
}

#[test]
fn version_1_is_rewritten_only_by_saving() {
    let dir = tempfile::tempdir().unwrap();
    let mut set = LiveSet::new("Set").unwrap();
    let mut file = LiveFile::create(&dir.path().join("Set"), &set).unwrap();
    set.execute(LiveChange::Add(vec![song("A")])).unwrap();
    file.save(&set).unwrap();
    let path = file.path().to_owned();
    drop(file);
    let old = downgrade(&path);
    let (mut file, mut read) = LiveFile::open(&path).unwrap();
    assert_eq!(read.revision(), 0);
    assert_eq!(fs::read(&path).unwrap(), old);
    read.execute(LiveChange::Rename("Draft".into())).unwrap();
    file.save_recovery(&read).unwrap();
    let recovery = file.recovery().unwrap().unwrap();
    assert!(recovery.matches_base);
    assert_eq!(recovery.draft.songs(), read.songs());
    // The recovery copy has a 48-byte header before the manifest.
    let copy = fs::read(path.with_file_name("Set.foil-live-recovery")).unwrap();
    assert_eq!(version(&copy[48..]), 2);
    file.save(&read).unwrap();
    assert_eq!(version(&fs::read(&path).unwrap()), 2);
}

#[test]
fn version_1_saves_as_version_2() {
    let dir = tempfile::tempdir().unwrap();
    let set = LiveSet::new("Set").unwrap();
    let file = LiveFile::create(&dir.path().join("Set"), &set).unwrap();
    let path = file.path().to_owned();
    drop(file);
    let old = downgrade(&path);
    let (file, read) = LiveFile::open(&path).unwrap();
    let copy = file
        .save_as(&dir.path().join("Copy"), &read, &|| false)
        .unwrap();
    assert_eq!(version(&fs::read(copy.path()).unwrap()), 2);
    assert_eq!(fs::read(&path).unwrap(), old);
}

#[test]
fn unsafe_destination_and_corrupt_manifest_are_not_rewritten() {
    let dir = tempfile::tempdir().unwrap();
    let set = LiveSet::new("Set").unwrap();
    for bad in ["CON", "Lpt1.foil-live", "x?", "..foil-live", "x."] {
        assert!(
            LiveFile::create(&dir.path().join(bad), &set).is_err(),
            "{bad}"
        );
    }
    let file = LiveFile::create(&dir.path().join("Set"), &set).unwrap();
    let path = file.path().to_owned();
    drop(file);
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    value["format_version"] = 3.into();
    for bytes in [serde_json::to_vec(&value).unwrap(), b"{".to_vec()] {
        fs::write(&path, &bytes).unwrap();
        assert!(LiveFile::open(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}
