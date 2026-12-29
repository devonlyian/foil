use std::{cell::Cell, f64::consts::TAU, path::Path, time::Instant};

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
fn the_quietest_setting_is_returned_when_the_mix_needs_more_than_24_db_of_cut() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = mastered(dir.path(), 1, sine(-2.), -30., -1.);
    let found = matched(&session);
    assert_eq!(found.gain_db, -24.);
    assert!(!found.reached());
    set_limiter(&mut session, &[(4, found.gain_db)]);
    let file = exported(&session, &dir.path().join("quietest.wav"));
    assert!((lufs(file) + 26.).abs() < 0.1, "{file:?}");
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
fn a_match_cancelled_at_its_last_step_gives_no_result() {
    // Both searches end after one trial: on the target, and at the limiter's largest gain.
    for (dbfs, gain_db) in [(-30., 16.), (-43., 24.)] {
        let directory = tempfile::tempdir().unwrap();
        let session = mastered(directory.path(), 1, sine(dbfs), -14., -1.);
        assert_eq!(matched(&session).gain_db, gain_db);

        let cancel = Cell::new(false);
        let result = MasteringJob::prepare(&session, RATE_HZ)
            .unwrap()
            .run(|| cancel.get(), |done| cancel.set(done > RENDERED));
        assert!(
            matches!(result, Err(AnalysisError::Cancelled)),
            "{dbfs} dBFS: {result:?}"
        );
    }
}

/// Full-scale clicks and bursts at the Nyquist frequency over a quiet tone.
fn transients(frame: u32) -> [i16; 2] {
    let sign = if frame.is_multiple_of(2) { 1 } else { -1 };
    match frame % 4_800 {
        0 => [i16::MAX, -i16::MAX],
        500..600 => [sign * i16::MAX; 2],
        _ => sine(-20.)(frame),
    }
}

/// A quarter of the sample rate, sampled 45 degrees off its crests, so that every peak falls
/// between samples, swelling to full scale twice a second.
fn intersample_swells(frame: u32) -> [i16; 2] {
    let at = f64::from(frame % (RATE_HZ / 2)) / f64::from(RATE_HZ / 10);
    let swell = if at < 1. {
        0.5 - 0.5 * (TAU * at).cos()
    } else {
        0.
    };
    let phase = TAU * (f64::from(frame % 4) / 4. + 0.125);
    [(phase.sin() * (0.1 + 0.9 * swell) * 32_767.).round() as i16; 2]
}

#[test]
fn the_exported_match_stays_under_the_ceiling_in_both_qualities() {
    const CEILING: f32 = -3.;
    type Signal = fn(u32) -> [i16; 2];
    let cases: [(&str, Signal, f32); 4] = [
        ("swells, standard", intersample_swells, 0.),
        ("swells, high", intersample_swells, 1.),
        ("transients, standard", transients, 0.),
        ("transients, high", transients, 1.),
    ];
    for (name, signal, quality) in cases {
        let directory = tempfile::tempdir().unwrap();
        let mut session = mastered(directory.path(), 1, signal, -6., CEILING);
        set_limiter(&mut session, &[(3, quality)]);
        let found = matched(&session);
        set_limiter(
            &mut session,
            &[(0, found.gain_db.max(0.)), (4, found.gain_db.min(0.))],
        );
        let path = directory.path().join("mix.wav");
        let file = exported(&session, &path);
        let sample_peak = read_wav(&path)
            .1
            .as_flattened()
            .iter()
            .fold(0_f32, |peak, sample| peak.max(sample.abs()));
        assert!(
            sample_peak <= 10_f32.powf(CEILING / 20.),
            "{name}: {sample_peak}"
        );
        assert!(
            file.true_peak_dbtp() <= f64::from(CEILING),
            "{name}: {file:?}"
        );
        // What was measured while matching is what gets exported.
        assert!(
            (lufs(file) - lufs(found.output)).abs() <= 0.05,
            "{name}: {file:?} {found:?}"
        );
        assert!(
            (file.true_peak_dbtp() - found.output.true_peak_dbtp()).abs() <= 0.05,
            "{name}: {file:?} {found:?}"
        );
    }
}

/// A short noise burst whose intersample crest the Standard detector under-reads.
fn noise_burst(frame: u32) -> [i16; 2] {
    const BURST: [i16; 16] = [
        184, 1469, -2325, 1984, 89, -51, 716, -3173, -3045, -739, -2111, -1701, 1615, -3040, -849,
        -1006,
    ];
    [BURST.get((frame % 1000) as usize).copied().unwrap_or(0) * 3; 2]
}

#[test]
fn an_unavoidable_peak_reports_failure_instead_of_applying_an_unsafe_gain() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = mastered(dir.path(), 1, noise_burst, -6., -24.);
    set_limiter(&mut session, &[(3, 0.)]);
    for id in [session.clips()[0].channel(), ChannelId::Master] {
        session.execute(Command::Set(Param::Gain(id), 6.)).unwrap();
    }
    let result = MasteringJob::prepare(&session, RATE_HZ)
        .unwrap()
        .run(|| false, |_| {});
    assert!(
        matches!(result, Err(AnalysisError::PeakCeiling)),
        "{result:?}"
    );
}

#[test]
fn a_gain_whose_peak_is_over_the_ceiling_is_not_accepted() {
    const CEILING: f32 = -12.;
    let directory = tempfile::tempdir().unwrap();
    let mut session = mastered(directory.path(), 2, noise_burst, -6., CEILING);
    set_limiter(&mut session, &[(3, 0.)]);

    // The gain that the loudness alone asks for does go over.
    let job = MasteringJob::prepare(&session, RATE_HZ).unwrap();
    let mut bytes = Box::new([0; PAGE_FRAMES * FRAME_BYTES]);
    let audio = job.render(&mut bytes, &|| false, &mut |_| {}).unwrap();
    let asked = f64::from(tenths(-6. - lufs(audio.measurement))) / 10.;
    let unsafe_trial = job
        .limit(&audio, asked as f32, &mut bytes, &|| false)
        .unwrap();
    assert!(
        unsafe_trial.output.true_peak_dbtp() > f64::from(CEILING),
        "{unsafe_trial:?}"
    );

    let mut attempts = 0;
    let mut last = 0.;
    let found = MasteringJob::prepare(&session, RATE_HZ)
        .unwrap()
        .run(
            || false,
            |progress| {
                assert!((last..=1.).contains(&progress));
                last = progress;
                if progress > RENDERED {
                    attempts += 1;
                    if attempts == 1 {
                        // Further candidates must use the cached mix even if the source disappears.
                        std::fs::rename(
                            directory.path().join("a.wav"),
                            directory.path().join("moved.wav"),
                        )
                        .unwrap();
                    }
                }
            },
        )
        .unwrap();
    assert!((2..=8).contains(&attempts));
    assert_eq!(found.gain_db, (found.gain_db * 10.).round() / 10.);
    std::fs::rename(
        directory.path().join("moved.wav"),
        directory.path().join("a.wav"),
    )
    .unwrap();
    assert!(
        found.output.true_peak_dbtp() <= f64::from(CEILING),
        "{found:?}"
    );
    assert!(f64::from(found.gain_db) < asked, "{found:?}");

    set_limiter(
        &mut session,
        &[(0, found.gain_db.max(0.)), (4, found.gain_db.min(0.))],
    );
    let file = exported(&session, &directory.path().join("mix.wav"));
    assert!(file.true_peak_dbtp() <= f64::from(CEILING), "{file:?}");

    // Cancelling once the unsafe trial is done stops the search for a safe one.
    let cancel = Cell::new(false);
    let result = MasteringJob::prepare(&session, RATE_HZ)
        .unwrap()
        .run(|| cancel.get(), |done| cancel.set(done > RENDERED));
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
