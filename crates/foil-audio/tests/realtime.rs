use std::{
    alloc::System,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::SystemTime,
};

use foil_audio::{
    AudioEngine, AudioError, ManualOutput, MediaKey, PlaybackState, SourceError, SourceOpener,
    SourceReader, TICKS_PER_SECOND,
};
use foil_project::{
    session::{
        Command, ImportBatch, PcmFormat, Placement, Session, SourceInfo,
        editing::{ClipEdit, Operation, Selection},
    },
    time::Time,
};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static ALLOCATOR: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[derive(Default)]
struct Source {
    bad: AtomicBool,
}

impl SourceOpener for Source {
    fn validate(&self, _: MediaKey) -> Result<(), SourceError> {
        if self.bad.load(Relaxed) {
            return Err(io::Error::other("Unusable original").into());
        }
        Ok(())
    }

    fn open(&self, media: MediaKey, _: u32) -> Result<Box<dyn SourceReader>, SourceError> {
        Ok(Box::new(Reader(if media.id == 0 { 0.25 } else { -0.5 })))
    }
}

struct Reader(f32);

impl SourceReader for Reader {
    fn read_at(&mut self, _: u64, out: &mut [[f32; 2]]) -> Result<usize, SourceError> {
        out.fill([self.0; 2]);
        Ok(out.len())
    }
}

fn import(session: &mut Session, path: std::path::PathBuf, frames: u64) {
    session
        .execute(Command::Import(ImportBatch::new(
            session.origin(),
            session.revision(),
            vec![SourceInfo::new(
                path,
                44 + frames * 4,
                SystemTime::UNIX_EPOCH,
                48_000,
                2,
                frames,
                PcmFormat::I16,
            )],
            Time::ZERO,
            Placement::SeparateTracks,
        )))
        .unwrap();
}

fn callback(device: &mut ManualOutput, out: &mut [f32], channels: usize) {
    let stats = {
        let region = Region::new(ALLOCATOR);
        device.render(out, channels);
        region.change()
    };
    assert_eq!(
        (stats.allocations, stats.reallocations, stats.deallocations),
        (0, 0, 0)
    );
}

#[test]
fn production_callback_does_not_allocate_reallocate_or_free() {
    let source = Arc::new(Source::default());
    let (mut engine, mut device) =
        AudioEngine::with_manual_source(48_000, Arc::clone(&source) as Arc<dyn SourceOpener>)
            .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    import(&mut session, directory.path().join("original.wav"), 48_000);
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    while device.pump() {}
    let mut out = [0.0; 4097 * 4];
    for frames in [1, 63, 128, 257, 4097] {
        callback(&mut device, &mut out[..frames * 4], 4);
        assert!(
            out[..frames * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .all(|frame| *frame == [0.25, 0.25, 0.0, 0.0])
        );
    }
    while device.pump() {}
    let clip = session.clips()[0].id();
    let track = session.clips()[0].channel();
    let at = engine.poll().position_frames.unwrap();
    let frame = |at| Time::from_frames(at, 48_000).unwrap();
    let edit = ClipEdit::new(
        &session,
        Operation::Move {
            selection: Selection::Clips(vec![clip]),
            at: frame(at + 1),
            track,
        },
    );
    session.execute(Command::EditClips(edit)).unwrap();
    for undo in [false, true] {
        if undo {
            session.execute(Command::Undo).unwrap();
        }
        engine.apply_clip_edit(&session, None).unwrap();
        out.fill(f32::NAN);
        // The callback returns the partially consumed old page and the full ready
        // queue without dropping their allocations on the audio thread.
        callback(&mut device, &mut out, 4);
        assert!(out.iter().all(|&sample| sample == 0.0));
        while device.pump() {}
        let resume = &mut out[..16];
        callback(&mut device, resume, 4);
        let sound = [0.25, 0.25, 0.0, 0.0];
        assert_eq!(&resume[..4], &if undo { sound } else { [0.; 4] });
        assert!(resume[4..].as_chunks::<4>().0.iter().all(|&f| f == sound));
    }
    assert_eq!(engine.poll().position_frames, Some(at + 8));
    assert_eq!(engine.poll().dropouts, 0);

    engine.seek(Time::from_ticks(TICKS_PER_SECOND / 2));
    callback(&mut device, &mut out, 4);
    assert!(out.iter().all(|&sample| sample == 0.0));
    while device.pump() {}
    for _ in 0..5 {
        callback(&mut device, &mut out, 4);
    }
    assert_eq!(engine.poll().dropouts, 1);
    assert!(out.iter().all(|&sample| sample == 0.0));
    engine.seek(Time::from_frames(47_999, 48_000).unwrap());
    callback(&mut device, &mut out, 4);
    while device.pump() {}
    callback(&mut device, &mut out, 4);
    assert_eq!(out[..4], [0.25, 0.25, 0.0, 0.0]);
    assert!(out[4..].iter().all(|&sample| sample == 0.0));
    assert_eq!(engine.poll().state, PlaybackState::Ended);
    engine.play().unwrap();
    while device.pump() {}
    let at = engine.poll().position();
    engine.panic_output();
    callback(&mut device, &mut out, 4);
    assert!(out.iter().all(|&sample| sample == 0.0));
    assert_eq!(engine.poll().position(), at);
    session.execute(Command::Undo).unwrap();
    engine.set_project(&session).unwrap();
    callback(&mut device, &mut out, 4);
    assert!(out.iter().all(|&sample| sample == 0.0));
    assert!(engine.poll().track_ids.is_empty());
    import(
        &mut session,
        directory.path().join("replacement.wav"),
        48_000,
    );
    engine.set_project(&session).unwrap();
    assert!(matches!(engine.play(), Err(AudioError::PanicLatched)));
    engine.resume_output();
    assert!(!device.pump());
    callback(&mut device, &mut out, 4);
    assert!(out.iter().all(|&sample| sample == 0.0));
    engine.play().unwrap();
    while device.pump() {}
    callback(&mut device, &mut out, 4);
    assert!(
        out.as_chunks::<4>()
            .0
            .iter()
            .all(|frame| *frame == [-0.5, -0.5, 0.0, 0.0])
    );

    engine.set_loop(Some(Time::ZERO..frame(24_000))).unwrap();
    engine.seek(frame(23_999));
    callback(&mut device, &mut out[..4], 4);
    while device.pump() {}
    callback(&mut device, &mut out[..16], 4);
    assert!(
        out[..16]
            .as_chunks::<4>()
            .0
            .iter()
            .all(|&f| f == [-0.5, -0.5, 0.0, 0.0])
    );
    assert_eq!(engine.poll().position_frames, Some(3));

    source.bad.store(true, Relaxed);
    engine.seek(frame(10));
    callback(&mut device, &mut out[..4], 4);
    assert!(!device.pump());
    assert_eq!(engine.poll().state, PlaybackState::Fault);
    callback(&mut device, &mut out, 4);
    assert!(out.iter().all(|&sample| sample == 0.0));
    assert_eq!(engine.poll().position_frames, Some(10));
    source.bad.store(false, Relaxed);

    let mut short = Session::empty();
    import(&mut short, directory.path().join("short.wav"), 3);
    engine.set_project(&short).unwrap();
    engine.set_loop(Some(Time::ZERO..frame(3))).unwrap();
    engine.seek(Time::ZERO);
    engine.play().unwrap();
    while device.pump() {}
    // Eight prepared 2,048-frame pages hold ten full meter windows. Do not poll or
    // pump between callbacks, so the final windows exercise the full meter queue.
    for _ in 0..4 {
        callback(&mut device, &mut out[..4096 * 4], 4);
        assert!(
            out[..4096 * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .all(|&f| f == [0.25, 0.25, 0.0, 0.0])
        );
    }
    let status = engine.poll();
    assert_eq!(status.position_frames, Some(16_384 % 3));
    assert_eq!(status.meters.unwrap().master().peak, [0.25; 2]);
}
