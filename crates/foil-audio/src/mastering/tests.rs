use std::{f64::consts::TAU, path::Path, time::Instant};

use foil_dsp::loudness::{LoudnessMeasurement, LoudnessMeter};
use foil_project::session::{
    Command, DeviceId,
    effects::{BuiltInEffect, MASTERING_LIMITER},
    routing::{RoutingEdit, RoutingOp},
};

use super::*;
use crate::{
    ExportDepth, ExportJob,
    export::tests::{read_wav, session_with, settings},
    project::tests::*,
};

/// A 1 kHz stereo sine whose peak is `dbfs`, which is also its loudness in LUFS.
fn sine(dbfs: f64) -> impl Fn(u32) -> [i16; 2] {
    let amplitude = 10f64.powf(dbfs / 20.) * 32_767.;
    move |frame| {
        let phase = TAU * 1_000. * f64::from(frame) / f64::from(RATE_HZ);
        [(phase.sin() * amplitude).round() as i16; 2]
    }
}

/// A song with mastering on, its target and its ceiling.
fn mastered(
    directory: &Path,
    seconds: u32,
    signal: impl Fn(u32) -> [i16; 2],
    target: f32,
    ceiling: f32,
) -> Session {
    let source = write_wav(&directory.join("a.wav"), RATE_HZ, seconds * RATE_HZ, signal);
    let mut session = session_with(vec![source]);
    let edit = RoutingEdit::new(&session, RoutingOp::Mastering(true));
    session.execute(Command::Routing(edit)).unwrap();
    session
        .execute(Command::Set(Param::MasteringTarget, target))
        .unwrap();
    set_limiter(&mut session, &[(1, ceiling)]);
    session
}

fn set_limiter(session: &mut Session, values: &[(u64, f32)]) {
    session
        .execute(Command::SetEffect {
            device: DeviceId::Plugin(MASTERING_LIMITER),
            values: values
                .iter()
                .map(|&(address, value)| {
                    (BuiltInEffect::Limiter.parameter(address).unwrap(), value)
                })
                .collect(),
        })
        .unwrap();
}

fn matched(session: &Session) -> MasteringMatch {
    MasteringJob::prepare(session, RATE_HZ)
        .unwrap()
        .run(|| false, |_| {})
        .unwrap()
}

fn exported(session: &Session, path: &Path) -> LoudnessMeasurement {
    let job = ExportJob::prepare(session, &settings(None, RATE_HZ, ExportDepth::Float32)).unwrap();
    let mut run = job.start(path, None).unwrap();
    while !run.is_complete() {
        run = run.advance(u64::from(RATE_HZ)).unwrap();
    }
    run.finish().unwrap();
    let mut meter = LoudnessMeter::new(RATE_HZ).unwrap();
    meter.add_frames(read_wav(path).1.as_flattened()).unwrap();
    meter.finish().unwrap()
}

fn lufs(measurement: LoudnessMeasurement) -> f64 {
    measurement.integrated_lufs().unwrap()
}

#[test]
fn matched_gain_brings_the_export_to_the_target_under_the_ceiling() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = mastered(directory.path(), 8, sine(-30.), -14., -1.);
    let mut progress = Vec::new();
    let found = MasteringJob::prepare(&session, RATE_HZ)
        .unwrap()
        .run(|| false, |done| progress.push(done))
        .unwrap();
    assert!(found.reached(), "{found:?}");
    assert!(progress.is_sorted() && progress.iter().all(|done| (0.0..=1.).contains(done)));

    set_limiter(
        &mut session,
        &[(0, found.gain_db.max(0.)), (4, found.gain_db.min(0.))],
    );
    let file = exported(&session, &directory.path().join("mix.wav"));
    assert!((lufs(file) + 14.).abs() <= 0.1, "{file:?}");
    assert!(file.true_peak_dbtp() <= -1., "{file:?}");
}

#[test]
fn a_mix_louder_than_the_target_is_turned_down() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = mastered(directory.path(), 8, sine(-6.), -20., -1.);
    let found = matched(&session);
    assert!(found.reached() && found.gain_db < 0., "{found:?}");

    set_limiter(&mut session, &[(4, found.gain_db)]);
    let file = exported(&session, &directory.path().join("mix.wav"));
    assert!((lufs(file) + 20.).abs() <= 0.1, "{file:?}");
}

#[test]
fn the_ceiling_keeps_a_target_out_of_reach() {
    let directory = tempfile::tempdir().unwrap();
    let found = matched(&mastered(directory.path(), 8, sine(-30.), -6., -12.));
    assert!(!found.reached(), "{found:?}");
    assert!(lufs(found.output) < -6., "{found:?}");
    assert!(found.output.true_peak_dbtp() <= -12., "{found:?}");
    assert!(found.reduction_db > 0., "{found:?}");
}

#[test]
fn the_gain_stops_at_the_limit_of_the_limiter() {
    let directory = tempfile::tempdir().unwrap();
    let found = matched(&mastered(directory.path(), 8, sine(-43.), -14., -1.));
    assert!(!found.reached(), "{found:?}");
    assert_eq!(found.gain_db, 24.);
    assert!(found.output.true_peak_dbtp() <= -1., "{found:?}");
}

#[test]
fn silence_cannot_be_measured() {
    let directory = tempfile::tempdir().unwrap();
    let session = mastered(directory.path(), 8, |_| [0; 2], -14., -1.);
    let result = MasteringJob::prepare(&session, RATE_HZ)
        .unwrap()
        .run(|| false, |_| {});
    assert!(
        matches!(result, Err(AnalysisError::Unmeasurable)),
        "{result:?}"
    );
}

#[test]
fn a_cancelled_match_gives_no_result() {
    let directory = tempfile::tempdir().unwrap();
    let session = mastered(directory.path(), 8, sine(-30.), -14., -1.);
    let job = MasteringJob::prepare(&session, RATE_HZ).unwrap();
    let result = job.run(|| true, |_| {});
    assert!(
        matches!(result, Err(AnalysisError::Cancelled)),
        "{result:?}"
    );
}

#[test]
#[ignore = "manual timing: cargo test --release -p foil-audio --lib four_minute -- --ignored --nocapture"]
fn four_minute_match_time() {
    let directory = tempfile::tempdir().unwrap();
    // A tone with a short burst twice a second, so that the limiter has work to do.
    let (tone, burst) = (sine(-20.), sine(-3.));
    let signal = move |frame: u32| {
        if frame % (RATE_HZ / 2) < RATE_HZ / 100 {
            burst(frame)
        } else {
            tone(frame)
        }
    };
    let session = mastered(directory.path(), 240, signal, -9., -1.);
    let started = Instant::now();
    let found = matched(&session);
    println!(
        "matched four minutes in {:.2?}: {found:?}",
        started.elapsed()
    );
}
