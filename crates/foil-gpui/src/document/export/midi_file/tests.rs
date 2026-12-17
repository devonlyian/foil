use std::{
    fs,
    io::{self, Write},
};

use foil_project::session::midi::smf::MidiFileError;

use super::{Destination, DestinationError, ProtectedPaths};

const MIDI: &[u8] =
    b"MThd\0\0\0\x06\0\0\0\x01\x01\xe0MTrk\0\0\0\x0c\0\x90\x3c\x60\x30\x80\x3c\0\0\xff\x2f\0";

#[test]
fn midi_file_failed_write_preserves_existing_destination() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Song.midi");
    fs::write(&path, MIDI).unwrap();
    let target = Destination::inspect(path.clone(), ProtectedPaths::default()).unwrap();
    let error = target.stage(|file| {
        file.write_all(b"completed MIDI header, partial track")?;
        Err(MidiFileError::Io(io::Error::other("disk write failed")))
    });
    assert!(
        matches!(error, Err(DestinationError::File(MidiFileError::Io(error))) if error.to_string() == "disk write failed")
    );
    assert_eq!(fs::read(&path).unwrap(), MIDI);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn midi_file_publish_never_replaces_an_unconfirmed_or_changed_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Song.mid");
    for existing in [false, true] {
        if existing {
            fs::write(&path, MIDI).unwrap();
        }
        let target = Destination::inspect(path.clone(), ProtectedPaths::default()).unwrap();
        let staged = target
            .stage(|file| {
                file.write_all(MIDI)?;
                Ok(())
            })
            .unwrap();
        let mut changed = MIDI.to_vec();
        changed[25] = 48;
        fs::write(&path, &changed).unwrap();
        assert!(matches!(staged.publish(), Err(DestinationError::Changed)));
        assert_eq!(fs::read(&path).unwrap(), changed);
        fs::remove_file(&path).unwrap();
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn midi_file_rejects_aliases_to_protected_destinations() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("Song.mid");
    for original in ["Song.foil", "Voice.wav", "Song.foil-recovery"] {
        let original = dir.path().join(original);
        // A hard link must be rejected by identity, not extension, content or canonical path.
        fs::write(&original, MIDI).unwrap();
        fs::hard_link(&original, &target).unwrap();
        let guarded = ProtectedPaths {
            files: vec![original.clone()],
            directories: Vec::new(),
        };
        assert!(matches!(
            Destination::inspect(target.clone(), guarded),
            Err(DestinationError::Collision)
        ));
        assert_eq!(fs::read(original).unwrap(), MIDI);
        fs::remove_file(&target).unwrap();
    }
    let recovery = dir.path().join("Recovery");
    fs::create_dir(&recovery).unwrap();
    let guarded = ProtectedPaths {
        files: Vec::new(),
        directories: vec![recovery.clone()],
    };
    assert!(matches!(
        Destination::inspect(recovery.join("new.mid"), guarded),
        Err(DestinationError::Collision)
    ));
}
