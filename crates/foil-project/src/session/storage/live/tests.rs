use super::*;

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
        .save_as(&dir.path().join("Saturday"), &locked)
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
    value["format_version"] = 2.into();
    for bytes in [serde_json::to_vec(&value).unwrap(), b"{".to_vec()] {
        fs::write(&path, &bytes).unwrap();
        assert!(LiveFile::open(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}
