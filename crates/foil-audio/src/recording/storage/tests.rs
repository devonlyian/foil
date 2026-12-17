use std::time::SystemTime;

use foil_project::session::{
    Command, ImportBatch, PcmFormat, Placement, Session, SourceInfo,
    midi::{MidiEdit, MidiOp},
};

use super::*;

pub(in crate::recording) fn fixture(root: &Path) -> (Session, RecordingLayout) {
    let root = fs::canonicalize(root).unwrap();
    let mut session = Session::empty();
    let sources = ["guide-1.wav", "guide-2.wav"].map(|name| {
        let path = root.join(name);
        let mut writer = RecordingWriter::new(File::create_new(&path).unwrap(), 48_000, 1).unwrap();
        writer.write_interleaved(&[0.125]).unwrap();
        let file = writer.finish().unwrap();
        let metadata = file.metadata().unwrap();
        SourceInfo::new(
            path,
            metadata.len(),
            SystemTime::UNIX_EPOCH,
            48_000,
            1,
            1,
            PcmFormat::F32,
        )
    });
    session
        .execute(Command::Import(ImportBatch::new(
            session.origin(),
            session.revision(),
            sources.into(),
            Time::ZERO,
            Placement::SeparateTracks,
        )))
        .unwrap();
    let tracks = session
        .channels()
        .iter()
        .filter(|channel| channel.is_audio_track())
        .zip([1, 2])
        .map(|(track, channels)| RecordingTrack::new(track, channels).unwrap())
        .collect();
    let layout = RecordingLayout::new(48_000, tracks, 24_000, Some(48), true).unwrap();
    (session, layout)
}

fn prepared(root: &Path) -> (RecordingJournal, TakeStore) {
    let journal = RecordingJournal::new(root.join("recovery"));
    let (session, layout) = fixture(root);
    let store = TakeStore::new(&journal, None, session.to_project_file().unwrap(), layout).unwrap();
    (journal, store)
}

fn samples(path: &Path) -> Vec<f32> {
    let mut reader = WavReader::open(path).unwrap();
    let info = *reader.info();
    let mut samples = vec![0.0; info.frame_count as usize * usize::from(info.channels)];
    assert_eq!(
        reader.read_at(0, &mut samples).unwrap() as u64,
        info.frame_count
    );
    samples
}

#[test]
fn rejects_an_instrument_with_a_matching_recording_track_id() {
    let temp = tempfile::tempdir().unwrap();
    let (_, layout) = fixture(temp.path());
    let mut session = Session::empty();
    session
        .execute(Command::Midi(MidiEdit::new(
            &session,
            vec![MidiOp::AddTrack {
                name: "Piano".into(),
                clips: Vec::new(),
            }],
        )))
        .unwrap();
    session.execute(Command::AddAudioTrack).unwrap();

    let piano = session.channel(layout.tracks()[0].track()).unwrap();
    assert!(matches!(
        RecordingTrack::new(piano, 1),
        Err(RecordingStorageError::Layout(_))
    ));
    assert!(matches!(
        validate_base(session.to_project_file().unwrap(), temp.path(), &layout),
        Err(RecordingStorageError::Invalid { .. }),
    ));
}

#[test]
fn finalizes_each_track_and_keeps_the_registration_until_explicit_release() {
    let temp = tempfile::tempdir().unwrap();
    let (journal, mut store) = prepared(temp.path());
    let expected_limit = recording_max_frames(2).unwrap();
    assert_eq!(store.remaining_frames(), expected_limit);
    let mono = (0..97).map(|i| i as f32 / 128.0).collect::<Vec<_>>();
    let stereo = mono.iter().flat_map(|&x| [-x, x]).collect::<Vec<_>>();
    store.write_block(&[&mono[..31], &stereo[..62]]).unwrap();
    store.write_block(&[&mono[31..], &stereo[62..]]).unwrap();
    assert!(journal.leftovers().is_empty());
    let finalized = store.finish().unwrap();
    let summary = finalized.summary();
    assert_eq!(summary.common_frames, 97);
    assert_eq!(samples(&summary.files[0].path), mono);
    assert_eq!(samples(&summary.files[1].path), stereo);
    assert_eq!(fs::read_dir(finalized.directory()).unwrap().count(), 3);
    let registration = finalized.into_registration().unwrap();
    assert!(journal.leftovers().is_empty());
    let paths = registration
        .layout()
        .tracks()
        .iter()
        .map(|track| track.path(registration.directory(), true))
        .collect::<Vec<_>>();
    registration.release().unwrap();
    assert!(journal.leftovers().is_empty());
    assert!(paths.iter().all(|path| path.is_file()));
}

#[test]
fn a_short_write_uses_only_the_common_whole_frames_and_does_not_trim_originals() {
    let temp = tempfile::tempdir().unwrap();
    let (journal, mut store) = prepared(temp.path());
    let paths = store
        .registration
        .layout()
        .tracks()
        .iter()
        .map(|track| track.path(store.directory(), false))
        .collect::<Vec<_>>();
    store.write_block(&[&[0.25; 97], &[-0.5; 194]]).unwrap();
    File::options()
        .append(true)
        .open(&paths[0])
        .unwrap()
        .write_all(&[0; 12])
        .unwrap();
    File::options()
        .append(true)
        .open(&paths[1])
        .unwrap()
        .write_all(&[3, 4, 5])
        .unwrap();
    let preserved = store.abandon().unwrap();
    assert_eq!(preserved.summary().common_frames, 97);
    assert_eq!(preserved.summary().files[0].frames, 100);
    drop(preserved);
    let originals = paths
        .iter()
        .map(|path| fs::read(path).unwrap())
        .collect::<Vec<_>>();
    let orphan = journal.leftovers().pop().unwrap().unwrap();
    let restored = orphan.recover().unwrap();
    let registration = restored.registration().unwrap();
    assert_ne!(registration.directory(), restored.directory());
    assert_eq!(restored.summary().common_frames, 97);
    for (i, (original, copy)) in paths.iter().zip(&restored.summary().files).enumerate() {
        assert_eq!(fs::read(original).unwrap(), originals[i]);
        assert_eq!(copy.frames, 97);
        let expected = if i == 0 { 0.25 } else { -0.5 };
        assert_eq!(
            samples(&copy.path),
            vec![expected; 97 * usize::from(copy.track.channels())]
        );
    }
    let passes = registration
        .layout()
        .passes(97)
        .unwrap()
        .collect::<Vec<_>>();
    assert_eq!(
        passes
            .iter()
            .map(|p| (
                p.project_start_frame,
                p.source_start_frame,
                p.frames,
                p.complete
            ))
            .collect::<Vec<_>>(),
        [
            (24_000, 0, 48, true),
            (24_000, 48, 48, true),
            (24_000, 96, 1, false)
        ]
    );
}

#[test]
fn copy_fallback_and_duplicate_publication_do_not_replace_data() {
    let temp = tempfile::tempdir().unwrap();
    let (_journal, mut store) = prepared(temp.path());
    store.write_block(&[&[0.25], &[-0.75, 0.5]]).unwrap();
    let layout = store.registration.layout();
    let track = layout.tracks()[0];
    let part = track.path(store.directory(), false);
    let target = track.path(store.directory(), true);
    let rate_hz = layout.rate_hz();
    let file = store.writers.remove(0).finish().unwrap();
    file.sync_all().unwrap();
    drop(file);
    let expected = fs::read(&part).unwrap();
    fs::write(&target, b"do not overwrite").unwrap();
    let fail_link = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::Unsupported));
    assert!(publish(&part, &target, rate_hz, track, 1, fail_link).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"do not overwrite");
    assert_eq!(fs::read(&part).unwrap(), expected);
    fs::remove_file(&target).unwrap();
    publish(&part, &target, rate_hz, track, 1, fail_link).unwrap();
    assert_eq!(fs::read(&target).unwrap(), expected);
    assert!(!part.exists());
    fs::write(&part, &expected).unwrap();
    publish(&part, &target, rate_hz, track, 1, |from, to| {
        fs::hard_link(from, to)
    })
    .unwrap();
    assert!(!part.exists());
    assert_eq!(samples(&target), [0.25]);
}

#[test]
fn sync_failure_keeps_audio_and_recovery_space_failure_keeps_originals_and_entry() {
    let temp = tempfile::tempdir().unwrap();
    let (journal, mut store) = prepared(temp.path());
    store.next_sync_frame = 50;
    let error = store
        .write_block_with_sync(&[&[0.25; 55], &[-0.5; 110]], |_| {
            Err(io::Error::from(io::ErrorKind::StorageFull))
        })
        .unwrap_err();
    assert!(
        matches!(error, RecordingStorageError::Io { source, .. } if source.kind() == io::ErrorKind::StorageFull)
    );
    assert!(matches!(
        store.write_block(&[&[0.25], &[-0.5; 2]]),
        Err(RecordingStorageError::WriteStopped)
    ));
    let originals = store.abandon().unwrap();
    let bytes = originals
        .summary()
        .files
        .iter()
        .map(|file| (file.path.clone(), fs::read(&file.path).unwrap()))
        .collect::<Vec<_>>();
    let registration = originals.into_registration().unwrap();
    let root = registration.registry().to_owned();
    let error = registration
        .recover_with(|source, target, rate_hz, track, frames| {
            if track.channels() == 1 {
                copy_recovered(source, target, rate_hz, track, frames)
            } else {
                fs::write(target, [0; 13]).unwrap();
                Err(RecordingStorageError::io(
                    target,
                    io::Error::from(io::ErrorKind::StorageFull),
                ))
            }
        })
        .unwrap_err();
    assert!(error.to_string().contains("Retry recovery"));
    assert!(
        error
            .to_string()
            .contains(&bytes[0].0.parent().unwrap().display().to_string())
    );
    assert!(fs::read_dir(root).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("recovered-")
    }));
    for (path, bytes) in bytes {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    let registration = journal.leftovers().pop().unwrap().unwrap();
    let retry = registration.recover().unwrap();
    assert_eq!(retry.summary().common_frames, 50);
}

#[test]
fn first_invalid_frame_stops_every_track_and_zero_cancellation_is_local() {
    let temp = tempfile::tempdir().unwrap();
    let (journal, mut store) = prepared(temp.path());
    assert!(matches!(
        store.write_block(&[
            &[0.25; 5],
            &[0.5, 0.5, 0.5, 0.5, f32::INFINITY, 0.5, 0.5, 0.5, 0.5, 0.5]
        ]),
        Err(RecordingStorageError::Wav {
            source: WavError::NonFinite {
                frame: 2,
                channel: 0
            },
            ..
        })
    ));
    assert!(matches!(
        store.write_block(&[&[0.25], &[0.5; 2]]),
        Err(RecordingStorageError::WriteStopped)
    ));
    let stopped = store.finish().unwrap_err();
    assert!(matches!(stopped.cause, RecordingStorageError::WriteStopped));
    assert_eq!(
        stopped.preserved.as_ref().unwrap().summary().common_frames,
        2
    );
    let stranded = stopped.directory.clone();
    drop(stopped);
    let sub = tempfile::tempdir_in(temp.path()).unwrap();
    let (session, layout) = fixture(sub.path());
    let store = TakeStore::new(&journal, None, session.to_project_file().unwrap(), layout).unwrap();
    let directory = store.directory().to_owned();
    let empty = store.finish().unwrap();
    assert_eq!(empty.summary().common_frames, 0);
    assert!(empty.registration().is_none());
    assert!(!directory.exists());
    assert!(stranded.exists());
    assert_eq!(journal.leftovers().len(), 1);
}

#[test]
fn finalization_conflict_preserves_every_track_and_the_existing_destination() {
    let temp = tempfile::tempdir().unwrap();
    let (journal, mut store) = prepared(temp.path());
    store.write_block(&[&[0.25; 2], &[-0.5; 4]]).unwrap();
    let stereo = store.registration.layout().tracks()[1];
    let target = stereo.path(store.directory(), true);
    let part = stereo.path(store.directory(), false);
    fs::write(&target, b"unrelated destination").unwrap();
    let stopped = store.finish().unwrap_err();
    assert!(stopped.cause.to_string().contains("different contents"));
    assert!(stopped.inspection_error.is_some());
    assert_eq!(fs::read(&target).unwrap(), b"unrelated destination");
    assert_eq!(samples(&part), [-0.5; 4]);
    assert!(journal.leftovers().pop().unwrap().is_err());
    fs::remove_file(target).unwrap();
    let recovered = journal
        .leftovers()
        .pop()
        .unwrap()
        .unwrap()
        .recover()
        .unwrap();
    assert_eq!(recovered.summary().common_frames, 2);
    assert_eq!(samples(&recovered.summary().files[0].path), [0.25; 2]);
    assert_eq!(samples(&recovered.summary().files[1].path), [-0.5; 4]);
}

#[test]
fn an_incomplete_audio_tail_is_not_treated_as_an_empty_cancellation() {
    let temp = tempfile::tempdir().unwrap();
    let (journal, store) = prepared(temp.path());
    let format = store.registration.layout().tracks()[0];
    let part = format.path(store.directory(), false);
    File::options()
        .append(true)
        .open(&part)
        .unwrap()
        .write_all(&[0x42])
        .unwrap();
    let bytes = fs::read(&part).unwrap();
    let stopped = store.finish().unwrap_err();
    assert_eq!(
        stopped.preserved.as_ref().unwrap().summary().common_frames,
        0
    );
    assert_eq!(fs::read(&part).unwrap(), bytes);
    drop(stopped);
    assert_eq!(journal.leftovers().len(), 1);
}

#[test]
fn stops_all_tracks_at_the_shortest_wav_limit_without_discarding_the_prefix() {
    let temp = tempfile::tempdir().unwrap();
    let (_journal, mut store) = prepared(temp.path());
    // The DSP tests exercise the real RIFF boundary with a virtual sink.
    store.frame_limit = 3;
    assert!(matches!(
        store.write_block(&[&[0.25; 4], &[-0.5; 8]]),
        Err(RecordingStorageError::SizeLimitReached)
    ));
    let stored = store.finish().unwrap();
    assert_eq!(stored.summary().common_frames, 3);
    assert_eq!(samples(&stored.summary().files[0].path), [0.25; 3]);
    assert_eq!(samples(&stored.summary().files[1].path), [-0.5; 6]);
}

#[test]
fn recovery_classifies_fixed_and_open_pass_boundaries_without_rounding() {
    let temp = tempfile::tempdir().unwrap();
    let (_, layout) = fixture(temp.path());
    for (pass_frames, looping, stored, expected) in [
        (None, false, 10, vec![(0, 10, true)]),
        (Some(10), false, 9, vec![(0, 9, false)]),
        (Some(10), false, 0, vec![]),
        (Some(10), true, 20, vec![(0, 10, true), (10, 10, true)]),
        (
            Some(10),
            true,
            21,
            vec![(0, 10, true), (10, 10, true), (20, 1, false)],
        ),
    ] {
        let layout =
            RecordingLayout::new(44_100, layout.tracks().to_vec(), 13, pass_frames, looping)
                .unwrap();
        let passes = layout
            .passes(stored)
            .unwrap()
            .map(|pass| {
                assert_eq!(pass.project_start_frame, 13);
                (pass.source_start_frame, pass.frames, pass.complete)
            })
            .collect::<Vec<_>>();
        assert_eq!(passes, expected);
    }
    assert!(
        RecordingLayout::new(48_000, layout.tracks().to_vec(), u64::MAX, Some(1), true).is_err()
    );
}
