use std::io::{Cursor, Write};

use tempfile::TempDir;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use super::*;

const ID: &str = "studio.transpose";

fn archive(id: &str, version: &str) -> Vec<u8> {
    let manifest = format!(
        r#"{{"id":"{id}","name":"Transpose","version":"{version}","apiVersion":1,"main":"main.js",
        "permissions":[],"contributes":{{"commands":[
        {{"id":"up","titleKey":"t"}},{{"id":"down","titleKey":"t"}}]}}}}"#
    );
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, contents) in [
        ("foil-extension.json", manifest.as_str()),
        ("main.js", "export function activate() {}"),
        ("l10n/en.json", r#"{"t":"Up"}"#),
    ] {
        writer
            .start_file(name, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(contents.as_bytes()).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn record(version: &str) -> ToolRecord {
    ToolRecord::new("transpose.foil-ext", archive(ID, version)).unwrap()
}

struct Fixture {
    root: TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
        }
    }

    fn store(&self) -> ToolStore {
        ToolStore::new(self.root.path().join("extensions/tools")).with_trust(self.trust_path())
    }

    fn trust_path(&self) -> PathBuf {
        self.root.path().join("config/extension-trust.json")
    }

    fn record_path(&self) -> PathBuf {
        self.root.path().join(format!("extensions/tools/{ID}.json"))
    }

    fn write_trust(&self, digests: &[Revision]) {
        let digests = serde_json::to_string(digests).unwrap();
        fs::write(
            self.trust_path(),
            format!(r#"{{"version":1,"tools":{{"{ID}":{digests}}}}}"#),
        )
        .unwrap();
    }
}

fn only(store: &ToolStore) -> StoredTool {
    let mut tools = store.list().unwrap();
    assert_eq!(tools.len(), 1);
    tools.remove(0)
}

fn version(tool: &StoredTool) -> &str {
    tool.record.as_ref().unwrap().package().version()
}

fn set_readonly(path: &Path, readonly: bool) {
    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_readonly(readonly);
    fs::set_permissions(path, permissions).unwrap();
}

#[test]
fn settings_survive_reopening_and_replacement_keeps_only_existing_commands() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let mut first = record("1.0.0");
    let chord = Chord::try_from("mod-shift-u".to_owned()).unwrap();
    first.set_shortcut("up", Some(chord.clone())).unwrap();
    assert_eq!(
        first.set_shortcut("down", Some(chord.clone())),
        Err(RecordError::Shortcut)
    );
    assert_eq!(
        first.set_shortcut("missing", Some(chord.clone())),
        Err(RecordError::Shortcut)
    );
    first.set_enabled(false);
    let revision = store.publish(&first, None).unwrap();
    drop(store);

    let store = fixture.store();
    let stored = only(&store);
    assert_eq!(
        (stored.revision, stored.trust),
        (revision, Trust::Confirmed)
    );
    let mut next = record("2.0.0");
    next.carry_over(stored.record.as_ref().unwrap());
    assert!(!next.enabled());
    assert_eq!(next.shortcuts().get("up"), Some(&chord));

    assert!(matches!(
        store.publish(&next, None),
        Err(StoreError::Changed)
    ));
    store.publish(&next, Some(revision)).unwrap();
    assert!(matches!(
        store.publish(&first, Some(revision)),
        Err(StoreError::Changed)
    ));
    assert_eq!(version(&only(&store)), "2.0.0");
}

#[test]
fn reserved_and_foreign_chords_are_rejected() {
    for chord in [
        "mod-shift-p",
        "mod-shift-q",
        "mod-shift-s",
        "mod-shift-z",
        "mod-shift-U",
        "mod-shift-.",
        "mod-u",
    ] {
        assert!(Chord::try_from(chord.to_owned()).is_err(), "{chord}");
    }
}

#[test]
fn only_one_store_writes_at_a_time() {
    let fixture = Fixture::new();
    let first = fixture.store();
    first.lock().unwrap();
    let second = fixture.store();
    assert!(matches!(
        second.publish(&record("1.0.0"), None),
        Err(StoreError::Busy)
    ));
    assert!(matches!(second.recovery_list(), Err(StoreError::Busy)));
    assert!(second.list().unwrap().is_empty());
    drop(first);
    second.publish(&record("1.0.0"), None).unwrap();
}

#[test]
fn an_id_used_by_a_resource_pack_is_refused() {
    let fixture = Fixture::new();
    let store = fixture.store();
    fs::create_dir_all(fixture.root.path().join("extensions")).unwrap();
    // Even a damaged pack keeps its ID.
    fs::write(
        fixture
            .root
            .path()
            .join(format!("extensions/{ID}.foil-ext")),
        b"damaged",
    )
    .unwrap();
    assert!(matches!(
        store.publish(&record("1.0.0"), None),
        Err(StoreError::Collision)
    ));
    assert!(!store.contains(ID).unwrap());
}

/// A new store that has taken the writer lock, as the application does at startup.
fn restart(fixture: &Fixture) -> ToolStore {
    let store = fixture.store();
    store.lock().unwrap();
    store
}

#[test]
fn a_crash_between_the_two_writes_keeps_only_the_digest_of_the_record_on_disk() {
    let fixture = Fixture::new();
    let (old, new) = (record("1.0.0"), record("2.0.0"));
    fixture.store().publish(&old, None).unwrap();
    let old_file = fs::read(fixture.record_path()).unwrap();
    let new_file = new.encode().unwrap();

    // Before the record was swapped, and after.
    for (survivor, other) in [(&old_file, &new_file), (&new_file, &old_file)] {
        fixture.write_trust(&[old.digest(), new.digest()]);
        fs::write(fixture.record_path(), survivor).unwrap();
        assert_eq!(only(&restart(&fixture)).trust, Trust::Confirmed);
        fs::write(fixture.record_path(), other).unwrap();
        assert_eq!(only(&restart(&fixture)).trust, Trust::Unconfirmed);
    }

    // Neither: both are retired.
    fixture.write_trust(&[old.digest(), new.digest()]);
    fs::write(fixture.record_path(), record("3.0.0").encode().unwrap()).unwrap();
    assert_eq!(only(&restart(&fixture)).trust, Trust::Unconfirmed);
    fs::write(fixture.record_path(), &old_file).unwrap();
    assert_eq!(only(&restart(&fixture)).trust, Trust::Unconfirmed);
}

#[test]
fn an_unsettled_entry_blocks_use_until_the_old_digest_can_be_struck() {
    let fixture = Fixture::new();
    let (old, new) = (record("1.0.0"), record("2.0.0"));
    fixture.store().publish(&new, None).unwrap();
    fixture.write_trust(&[old.digest(), new.digest()]);

    // Another store only looks: it may be watching a publish in progress.
    let writer = restart(&fixture);
    let reader = fixture.store();
    assert_eq!(only(&reader).trust, Trust::Unavailable);

    set_readonly(&fixture.trust_path(), true);
    let blocked = only(&writer).trust;
    set_readonly(&fixture.trust_path(), false);
    assert_eq!(blocked, Trust::Unavailable);

    assert_eq!(only(&writer).trust, Trust::Confirmed);
    fs::write(fixture.record_path(), old.encode().unwrap()).unwrap();
    assert_eq!(only(&writer).trust, Trust::Unconfirmed);
}

#[test]
fn listing_during_replacement_never_retires_the_digest_being_published() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let records = [record("1.0.0"), record("2.0.0")];
    let mut revision = store.publish(&records[0], None).unwrap();
    std::thread::scope(|scope| {
        let writes = scope.spawn(|| {
            for next in records.iter().cycle().skip(1).take(20) {
                revision = store.publish(next, Some(revision)).unwrap();
            }
        });
        while !writes.is_finished() {
            assert_eq!(only(&store).trust, Trust::Confirmed);
        }
    });
    assert_eq!(only(&store).trust, Trust::Confirmed);
}

#[cfg(unix)]
#[test]
fn links_and_special_files_are_damaged_records_that_can_be_removed() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let store = fixture.store();
    store.publish(&record("1.0.0"), None).unwrap();
    let path = fixture.record_path();
    let target = fixture.root.path().join("elsewhere.json");
    fs::rename(&path, &target).unwrap();
    let id: ToolId = ID.parse().unwrap();

    let link = |path: &Path| symlink(&target, path).unwrap();
    let dangling = |path: &Path| symlink("missing", path).unwrap();
    let pipe = |path: &Path| {
        let made = std::process::Command::new("mkfifo").arg(path).status();
        assert!(made.unwrap().success());
    };
    for make in [&link as &dyn Fn(&Path), &dangling, &pipe] {
        make(&path);
        let tool = only(&store);
        assert_eq!(tool.revision, Revision::of(b""));
        assert!(tool.record.is_err());
        store.remove(&id, tool.revision).unwrap();
        assert!(!exists(&path).unwrap());
    }
    assert!(target.exists());
}

#[cfg(unix)]
#[test]
fn a_record_swapped_for_a_link_while_being_read_is_not_followed() {
    let fixture = Fixture::new();
    let path = fixture.root.path().join("record.json");
    let target = fixture.root.path().join("target");
    fs::write(&target, b"target").unwrap();
    fs::write(&path, b"record").unwrap();
    std::thread::scope(|scope| {
        let swaps = scope.spawn(|| {
            let staged = fixture.root.path().join("staged");
            for _ in 0..500 {
                std::os::unix::fs::symlink(&target, &staged).unwrap();
                fs::rename(&staged, &path).unwrap();
                fs::write(&staged, b"record").unwrap();
                fs::rename(&staged, &path).unwrap();
            }
        });
        while !swaps.is_finished() {
            let read = read_record(&path).unwrap();
            assert!(read.is_empty() || read == b"record", "{read:?}");
        }
    });
}

#[test]
fn a_failed_replacement_keeps_the_record_and_its_trust() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let revision = store.publish(&record("1.0.0"), None).unwrap();
    let trust = fs::read(fixture.trust_path()).unwrap();

    set_readonly(&fixture.record_path(), true);
    let result = store.publish(&record("2.0.0"), Some(revision));
    set_readonly(&fixture.record_path(), false);
    assert!(matches!(result, Err(StoreError::Io(_))));
    assert_eq!(only(&store).revision, revision);
    assert_eq!(fs::read(fixture.trust_path()).unwrap(), trust);

    set_readonly(&fixture.trust_path(), true);
    let result = store.publish(&record("2.0.0"), Some(revision));
    set_readonly(&fixture.trust_path(), false);
    assert!(result.is_err());
    assert_eq!(only(&store).revision, revision);
}

#[test]
fn a_damaged_trust_file_blocks_publishing_but_not_removal() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let revision = store.publish(&record("1.0.0"), None).unwrap();
    fs::write(fixture.trust_path(), b"{").unwrap();
    assert_eq!(only(&store).trust, Trust::Unavailable);
    assert!(matches!(
        store.publish(&record("2.0.0"), Some(revision)),
        Err(StoreError::Trust)
    ));
    store.remove(&ID.parse().unwrap(), revision).unwrap();
    assert!(store.list().unwrap().is_empty());
    assert_eq!(fs::read(fixture.trust_path()).unwrap(), b"{");
}

#[test]
fn removal_forgets_trust() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let revision = store.publish(&record("1.0.0"), None).unwrap();
    let file = fs::read(fixture.record_path()).unwrap();
    let id = ID.parse().unwrap();
    assert!(matches!(
        store.remove(&id, Revision::of(b"other")),
        Err(StoreError::Changed)
    ));
    store.remove(&id, revision).unwrap();
    fs::write(fixture.record_path(), file).unwrap();
    assert_eq!(only(&store).trust, Trust::Unconfirmed);
}

#[test]
fn a_digest_left_behind_by_a_removal_is_not_trusted_again() {
    let fixture = Fixture::new();
    let store = fixture.store();
    let revision = store.publish(&record("1.0.0"), None).unwrap();
    let file = fs::read(fixture.record_path()).unwrap();
    let trust = fs::read(fixture.trust_path()).unwrap();
    fs::write(fixture.trust_path(), b"{").unwrap();
    store.remove(&ID.parse().unwrap(), revision).unwrap();
    // The trust file becomes readable again, still listing the removed tool.
    fs::write(fixture.trust_path(), &trust).unwrap();

    fs::write(fixture.record_path(), &file).unwrap();
    assert_eq!(only(&store).trust, Trust::Unconfirmed);

    // After a restart the entry is dropped while there is no record.
    drop(store);
    fs::remove_file(fixture.record_path()).unwrap();
    let store = restart(&fixture);
    assert!(store.list().unwrap().is_empty());
    fs::write(fixture.record_path(), &file).unwrap();
    assert_eq!(only(&store).trust, Trust::Unconfirmed);
}

#[test]
fn recovery_disables_a_broken_package_and_removes_a_broken_record() {
    let fixture = Fixture::new();
    let store = fixture.store();
    store.publish(&record("1.0.0"), None).unwrap();
    let id: ToolId = ID.parse().unwrap();
    let mut file: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.record_path()).unwrap()).unwrap();
    file["archive"] = "bm90IGEgemlw".into();
    fs::write(fixture.record_path(), file.to_string()).unwrap();
    assert!(only(&store).record.is_err());

    let entry = store.recovery_list().unwrap().remove(0);
    assert_eq!(entry.enabled, Some(true));
    store.disable(&id, entry.revision).unwrap();
    assert_eq!(store.recovery_list().unwrap()[0].enabled, Some(false));

    fs::write(fixture.record_path(), vec![b' '; MAX_RECORD_BYTES + 2]).unwrap();
    let entry = store.recovery_list().unwrap().remove(0);
    assert_eq!(entry.enabled, None);
    assert!(store.disable(&id, entry.revision).is_err());
    store.remove(&id, entry.revision).unwrap();
    assert!(store.list().unwrap().is_empty());
}

#[test]
fn a_record_under_another_name_is_not_loaded() {
    let fixture = Fixture::new();
    let store = fixture.store();
    store.publish(&record("1.0.0"), None).unwrap();
    let other = fixture.record_path().with_file_name("studio.other.json");
    fs::rename(fixture.record_path(), other).unwrap();
    assert!(matches!(only(&store).record, Err(RecordError::Damaged)));
}
