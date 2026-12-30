use std::{cell::Cell, f64::consts::TAU, fs, io::Write, path::Path};

use foil_project::session::{
    Command,
    editing::{ClipEdit, Edge, Operation},
};

use super::*;
use crate::{
    export::tests::session_with,
    project::tests::{RATE_HZ, time, write_wav},
};

const FRAMES: u32 = 12 * RATE_HZ;
const FIRST_BEAT: u64 = 12_000;
/// 120 BPM.
const BEAT: u64 = 24_000;
const TOLERANCE: u64 = 720;

/// A 120 BPM click in 4/4, the first of each bar stronger and lower.
fn clicks(frame: u32) -> [i16; 2] {
    let Some(since) = u64::from(frame).checked_sub(FIRST_BEAT) else {
        return [0; 2];
    };
    let at = (since % BEAT) as f64 / f64::from(RATE_HZ);
    if at >= 0.012 {
        return [0; 2];
    }
    let decay = 1. - at / 0.012;
    let value = if (since / BEAT).is_multiple_of(4) {
        0.5 * (TAU * 100. * at).sin() + 0.4 * (TAU * 1_000. * at).sin()
    } else {
        0.35 * (TAU * 1_000. * at).sin()
    };
    [(value * decay * 32_767.) as i16; 2]
}

fn song(path: &Path) -> (Session, ClipId) {
    let source = write_wav(path, RATE_HZ, FRAMES, clicks);
    let session = session_with(vec![source]);
    let clip = session.clips()[0].id();
    (session, clip)
}

fn job(session: &Session, clip: ClipId, operation: TempoOperation) -> TempoJob {
    TempoJob::prepare(session, clip, operation).unwrap()
}

fn assert_on_grid(estimate: &BeatEstimate) {
    assert!((estimate.bpm() - 120.).abs() < 2., "{}", estimate.bpm());
    for &frame in estimate.frames() {
        let from_grid = (frame + BEAT - FIRST_BEAT) % BEAT;
        assert!(from_grid.min(BEAT - from_grid) <= TOLERANCE, "{frame}");
    }
}

#[test]
fn tempo_map_detect_reads_the_whole_file_and_reports_progress() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("click.wav");
    let (session, clip) = song(&path);
    let original = fs::read(&path).unwrap();
    let job = job(&session, clip, TempoOperation::Detect);
    assert_eq!(job.rate_hz(), RATE_HZ);
    let mut progress = Vec::new();
    let estimate = job.run(|| false, |value| progress.push(value)).unwrap();
    assert_on_grid(&estimate);
    assert!(estimate.frames().len() >= 20);
    let downbeat = estimate.frames()[estimate.first_downbeat()];
    let from_bar = (downbeat + 4 * BEAT - FIRST_BEAT) % (4 * BEAT);
    assert!(from_bar.min(4 * BEAT - from_bar) <= TOLERANCE, "{downbeat}");
    assert!(progress.len() > 2);
    assert!(progress.is_sorted());
    assert_eq!(progress.last(), Some(&1.));
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn tempo_map_extract_reports_file_positions_of_the_clips_part() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, clip) = song(&directory.path().join("click.wav"));
    let start = u64::from(2 * RATE_HZ);
    let edit = ClipEdit::new(
        &session,
        Operation::Trim {
            clip,
            edge: Edge::Start,
            at: time(start),
        },
    );
    session.execute(Command::EditClips(edit)).unwrap();
    let estimate = job(&session, clip, TempoOperation::Extract)
        .run(|| false, |_| {})
        .unwrap();
    assert_on_grid(&estimate);
    let first = estimate.frames()[0];
    assert!(
        first >= start && first < start + BEAT + TOLERANCE,
        "{first}"
    );
}

#[test]
fn tempo_map_analysis_stops_when_cancelled() {
    let directory = tempfile::tempdir().unwrap();
    let (session, clip) = song(&directory.path().join("click.wav"));
    let cancelled = Cell::new(false);
    let mut reports = 0;
    let result = job(&session, clip, TempoOperation::Detect).run(
        || cancelled.get(),
        |_| {
            reports += 1;
            cancelled.set(true);
        },
    );
    assert_eq!(result.err(), Some(TempoError::Cancelled));
    assert_eq!(reports, 1);
}

#[test]
fn tempo_map_review_source_check_tells_changed_from_missing() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("click.wav");
    let (session, _) = song(&path);
    let source = session.media_sources()[0].fingerprint().clone();
    assert_eq!(TempoJob::verify_source(&source), Ok(()));
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&[0; 4])
        .unwrap();
    assert!(matches!(
        TempoJob::verify_source(&source),
        Err(TempoError::Source(_))
    ));
    fs::remove_file(&path).unwrap();
    assert_eq!(TempoJob::verify_source(&source), Err(TempoError::Missing));
}

#[test]
fn tempo_map_analysis_reports_a_missing_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("click.wav");
    let (session, clip) = song(&path);
    let job = job(&session, clip, TempoOperation::Detect);
    fs::remove_file(&path).unwrap();
    assert_eq!(job.run(|| false, |_| {}).err(), Some(TempoError::Missing));
}

#[test]
fn tempo_map_analysis_refuses_a_file_changed_before_or_during_reading() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("click.wav");
    let (session, clip) = song(&path);
    let append = || {
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(&[0; 4]).unwrap();
    };
    let during = job(&session, clip, TempoOperation::Detect);
    let mut changed = false;
    let result = during.run(
        || false,
        |_| {
            if !changed {
                append();
                changed = true;
            }
        },
    );
    assert!(matches!(result, Err(TempoError::Source(_))));
    let before = job(&session, clip, TempoOperation::Detect).run(|| false, |_| {});
    assert!(matches!(before, Err(TempoError::Source(_))));
}
