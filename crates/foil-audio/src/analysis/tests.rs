use std::f64::consts::TAU;

use foil_project::session::{
    Command, Param,
    effects::BuiltInEffect,
    routing::{RoutingEdit, RoutingOp},
};

use super::*;
use crate::{
    ExportDepth, ExportJob,
    export::tests::{read_wav, session_with, settings, sources},
    project::tests::*,
};

fn analyze(session: &Session, range: &ExportRange, step: u64) -> AnalysisReport {
    let mut run = AnalysisJob::prepare(session, range, RATE_HZ)
        .unwrap()
        .start()
        .unwrap();
    while !run.is_complete() {
        run = run.advance(step).unwrap();
    }
    run.finish().unwrap()
}

fn refused(session: &Session, range: &ExportRange, rate_hz: u32) -> AnalysisError {
    AnalysisJob::prepare(session, range, rate_hz)
        .err()
        .expect("the analysis must be refused")
}

fn measure(path: &std::path::Path) -> MixMeasurement {
    let mut meter = MixMeter::new(RATE_HZ).unwrap();
    meter.add_frames(&read_wav(path).1).unwrap();
    meter.finish().unwrap()
}

fn ids(report: &AnalysisReport) -> Vec<ChannelId> {
    report.channels.iter().map(|(id, _)| *id).collect()
}

fn route(session: &mut Session, operation: RoutingOp) {
    let edit = RoutingEdit::new(session, operation);
    session.execute(Command::Routing(edit)).unwrap();
}

fn tone(hz: f64, gain: f64) -> impl Fn(u32) -> [i16; 2] {
    move |frame| {
        let phase = TAU * hz * f64::from(frame) / f64::from(RATE_HZ);
        [phase.sin(), (phase * 1.5).sin()].map(|sample| (sample * gain * 32_767.) as i16)
    }
}

/// Two tracks with effects in a group, one of which also feeds a reverb return.
fn routed(directory: &std::path::Path) -> Session {
    let mut session = session_with(vec![
        write_wav(
            &directory.join("a.wav"),
            RATE_HZ,
            4 * RATE_HZ,
            tone(220., 0.5),
        ),
        write_wav(
            &directory.join("b.wav"),
            RATE_HZ,
            4 * RATE_HZ,
            tone(1_500., 0.3),
        ),
    ]);
    let tracks = sources(&session);
    route(
        &mut session,
        RoutingOp::Insert {
            channel: tracks[0],
            index: 0,
            unit: BuiltInEffect::Compressor.unit(),
        },
    );
    route(
        &mut session,
        RoutingOp::AddReturn {
            source: Some(tracks[1]),
            unit: BuiltInEffect::Reverb.unit(),
        },
    );
    route(
        &mut session,
        RoutingOp::AddGroup {
            name: "Group".into(),
            members: tracks.clone(),
        },
    );
    for (param, value) in [
        (Param::Gain(tracks[0]), -6.),
        (Param::Pan(tracks[1]), 40.),
        (Param::Gain(ChannelId::Master), -3.),
    ] {
        session.execute(Command::Set(param, value)).unwrap();
    }
    session
}

#[test]
fn every_channel_measures_like_its_stem_and_master_like_the_mix() {
    let directory = tempfile::tempdir().unwrap();
    let session = routed(directory.path());
    let report = analyze(&session, &ExportRange::SONG, u64::MAX);
    assert_eq!(report.frames, 0..u64::from(4 * RATE_HZ));
    let mut expected = vec![ChannelId::Master];
    let channels = session.channels().iter().map(|channel| channel.id());
    expected.extend(channels.filter(|&id| id != ChannelId::Master));
    assert_eq!(expected.len(), 5);
    assert_eq!(ids(&report), expected);

    let settings = settings(None, RATE_HZ, ExportDepth::Float32);
    let finish = |job: ExportJob, path: &std::path::Path| {
        let run = job.start(path, None).unwrap();
        run.advance(u64::MAX).unwrap().finish().unwrap().path
    };
    let mix = ExportJob::prepare(&session, &settings).unwrap();
    let mix = finish(mix, &directory.path().join("mix.wav"));
    assert_eq!(report.channels[0].1, measure(&mix));

    let chosen = expected[1..].iter().copied().collect();
    let stems = ExportJob::prepare_stems(&session, &settings, &chosen, "Song").unwrap();
    let folder = finish(stems, directory.path());
    for (id, measured) in &report.channels[1..] {
        let name = session.channel(*id).unwrap().name();
        assert!(measured.integrated_lufs.is_some(), "{name}");
        let stem = folder.join(format!("Song - {name}.wav"));
        assert_eq!(*measured, measure(&stem), "{name}");
    }
}

#[test]
fn only_channels_that_are_heard_are_measured() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = routed(directory.path());
    let tracks = sources(&session);
    let all = ids(&analyze(&session, &ExportRange::SONG, u64::MAX));

    session.execute(Command::Mute(tracks[0])).unwrap();
    let heard = ids(&analyze(&session, &ExportRange::SONG, u64::MAX));
    let expected: Vec<_> = all.iter().copied().filter(|&id| id != tracks[0]).collect();
    assert_eq!(heard, expected);

    session.execute(Command::Mute(tracks[0])).unwrap();
    session.execute(Command::Solo(tracks[0])).unwrap();
    let heard = ids(&analyze(&session, &ExportRange::SONG, u64::MAX));
    assert_eq!(heard[..2], [ChannelId::Master, tracks[0]]);
    assert!(!heard.contains(&tracks[1]));
    for id in all.into_iter().filter(|&id| id != ChannelId::Master) {
        assert_eq!(heard.contains(&id), session.heard_in_solo(id), "{id:?}");
    }
}

#[test]
fn a_position_in_a_range_is_project_time_whatever_the_steps() {
    let directory = tempfile::tempdir().unwrap();
    let quiet = tone(300., 0.1);
    let info = write_wav(
        &directory.path().join("peak.wav"),
        RATE_HZ,
        4 * RATE_HZ,
        |frame| {
            if frame == RATE_HZ * 3 / 2 {
                [30_000; 2]
            } else {
                quiet(frame)
            }
        },
    );
    let session = session_with(vec![info]);
    let rate = u64::from(RATE_HZ);
    let range = ExportRange::Span(time(rate)..time(3 * rate));
    let report = analyze(&session, &range, u64::MAX);
    assert_eq!(report.frames, rate..3 * rate);
    let peak = report.channels[0].1.true_peak.unwrap();
    let seconds = report.time_at(peak.frame).seconds();
    assert!((seconds - 1.5).abs() <= 0.1, "{seconds}");
    for step in [1, 4_097] {
        assert_eq!(analyze(&session, &range, step), report, "{step}");
    }
}

#[test]
fn what_cannot_be_measured_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let info = write_wav(
        &directory.path().join("source.wav"),
        RATE_HZ,
        4_800,
        tone(300., 0.1),
    );
    let song = ExportRange::SONG;
    assert!(matches!(
        refused(&Session::empty(), &song, RATE_HZ),
        AnalysisError::Empty
    ));
    let mut muted = session_with(vec![info.clone()]);
    muted.execute(Command::Mute(ChannelId::Master)).unwrap();
    assert!(matches!(
        refused(&muted, &song, RATE_HZ),
        AnalysisError::MasterMuted
    ));
    let session = session_with(vec![info]);
    assert!(matches!(
        refused(&session, &ExportRange::Span(time(9)..time(9)), RATE_HZ),
        AnalysisError::EmptyRange
    ));
    assert!(matches!(
        refused(&session, &song, 22_050),
        AnalysisError::Rate(22_050)
    ));
    let missing =
        Session::from_project_file(session.to_project_file().unwrap(), None, vec![None]).unwrap();
    assert!(matches!(
        refused(&missing, &song, RATE_HZ),
        AnalysisError::MissingMedia { count: 1 }
    ));
}
