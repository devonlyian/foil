use std::f64::consts::TAU;

use foil_project::session::{
    Command, DeviceId, Param,
    effects::{BuiltInEffect, MASTERING_LIMITER},
    routing::{RoutingEdit, RoutingOp},
};

use super::*;
use crate::{
    ExportDepth, ExportJob,
    export::tests::{read_wav, session_with, settings, sources},
    project::tests::*,
};

fn analyze(session: &Session, range: &ExportRange, step: u64) -> AnalysisReport {
    run(
        AnalysisJob::prepare(session, range, RATE_HZ, true).unwrap(),
        step,
    )
}

fn run(job: AnalysisJob, step: u64) -> AnalysisReport {
    let mut run = job.start().unwrap();
    while !run.is_complete() {
        run = run.advance(step).unwrap();
    }
    run.finish().unwrap()
}

fn refused(session: &Session, range: &ExportRange, rate_hz: u32) -> AnalysisError {
    AnalysisJob::prepare(session, range, rate_hz, true)
        .err()
        .expect("the analysis must be refused")
}

fn measure(path: &std::path::Path) -> MixMeasurement {
    let mut meter = MixMeter::new(RATE_HZ).unwrap();
    meter.add_frames(&read_wav(path).1).unwrap();
    meter.finish().unwrap()
}

fn ids(report: &AnalysisReport) -> Vec<ChannelId> {
    report.channels.iter().map(|channel| channel.id).collect()
}

fn channel(report: &AnalysisReport, id: ChannelId) -> &ChannelAnalysis {
    let mut channels = report.channels.iter();
    channels.find(|channel| channel.id == id).unwrap()
}

fn masking(report: &AnalysisReport, id: ChannelId) -> &Masking<ChannelId> {
    channel(report, id).masking.as_ref().unwrap()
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
    assert_eq!(report.channels[0].mix, measure(&mix));

    let chosen = expected[1..].iter().copied().collect();
    let stems = ExportJob::prepare_stems(&session, &settings, &chosen, "Song").unwrap();
    let folder = finish(stems, directory.path());
    for channel in &report.channels[1..] {
        let name = session.channel(channel.id).unwrap().name();
        assert!(channel.mix.integrated_lufs.is_some(), "{name}");
        let stem = folder.join(format!("Song - {name}.wav"));
        assert_eq!(channel.mix, measure(&stem), "{name}");
    }
}

#[test]
fn mastering_is_measured_before_master_only_when_asked_for() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = routed(directory.path());
    let dry = analyze(&session, &ExportRange::SONG, u64::MAX);
    route(&mut session, RoutingOp::Mastering(true));
    let input = BuiltInEffect::Limiter.parameter(4).unwrap();
    session
        .execute(Command::SetEffect {
            device: DeviceId::Plugin(MASTERING_LIMITER),
            values: vec![(input, -12.)],
        })
        .unwrap();

    let job = AnalysisJob::prepare(&session, &ExportRange::SONG, RATE_HZ, false).unwrap();
    assert_eq!(run(job, u64::MAX), dry);

    let mastered = analyze(&session, &ExportRange::SONG, u64::MAX);
    let mut expected = vec![ChannelId::Mastering];
    expected.extend(ids(&dry));
    assert_eq!(ids(&mastered), expected);
    assert_eq!(mastered.channels[1..], dry.channels[..]);
    assert_eq!(mastered.channels[0].masking, None);

    let settings = settings(None, RATE_HZ, ExportDepth::Float32);
    let export = ExportJob::prepare(&session, &settings).unwrap();
    let export = export
        .start(&directory.path().join("mastered.wav"), None)
        .unwrap();
    let export = export.advance(u64::MAX).unwrap().finish().unwrap().path;
    assert_eq!(mastered.channels[0].mix, measure(&export));
    assert_ne!(mastered.channels[0].mix, mastered.channels[1].mix);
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
    let peak = report.channels[0].mix.true_peak.unwrap();
    let seconds = report.time_at(peak.frame).seconds();
    assert!((seconds - 1.5).abs() <= 0.1, "{seconds}");
    for step in [1, 4_097] {
        assert_eq!(analyze(&session, &range, step), report, "{step}");
    }
}

#[test]
fn channels_are_compared_with_those_that_play_into_the_same_output() {
    let directory = tempfile::tempdir().unwrap();
    let write = |name: &str, gain| {
        let path = directory.path().join(name);
        let sample = move |frame| [tone(1_000., gain)(frame)[0]; 2];
        write_wav(&path, RATE_HZ, 4 * RATE_HZ, sample)
    };
    let mut session = session_with(vec![
        write("a.wav", 0.01),
        write("b.wav", 0.1),
        write("c.wav", 0.1),
    ]);
    let [a, b, c] = sources(&session)[..] else {
        panic!("three tracks");
    };
    route(
        &mut session,
        RoutingOp::AddGroup {
            name: "Group".into(),
            members: vec![a, b],
        },
    );
    let group = session.channel(a).unwrap().output();
    assert_ne!(group, ChannelId::Master);

    let before = analyze(&session, &ExportRange::SONG, u64::MAX);
    let covered = masking(&before, a);
    assert!(covered.percent.unwrap() >= 95., "{covered:?}");
    assert_eq!(covered.maskers.len(), 1);
    assert_eq!(covered.maskers[0].0, b);
    assert!(masking(&before, group).percent.unwrap() <= 1.);

    let lower = Command::Set(Param::Gain(group), -20.);
    session.execute(lower).unwrap();
    let after = analyze(&session, &ExportRange::SONG, u64::MAX);
    let lowered = masking(&after, group);
    assert!(lowered.percent.unwrap() >= 95., "{lowered:?}");
    assert_eq!(lowered.maskers[0].0, c);
    // Its members are measured before the fader of the group.
    assert_eq!(masking(&after, a), covered);
}

#[test]
fn a_channel_without_others_at_its_output_is_not_compared() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = routed(directory.path());
    let tracks = sources(&session);
    let report = analyze(&session, &ExportRange::SONG, u64::MAX);
    for channel in &report.channels {
        let is_master = channel.id == ChannelId::Master;
        assert_eq!(channel.masking.is_none(), is_master, "{:?}", channel.id);
    }

    session.execute(Command::Mute(tracks[1])).unwrap();
    let report = analyze(&session, &ExportRange::SONG, u64::MAX);
    assert_eq!(channel(&report, tracks[0]).masking, None);

    let info = write_wav(
        &directory.path().join("alone.wav"),
        RATE_HZ,
        RATE_HZ,
        tone(300., 0.1),
    );
    let report = analyze(&session_with(vec![info]), &ExportRange::SONG, u64::MAX);
    assert_eq!(report.channels.len(), 2);
    assert!(
        report
            .channels
            .iter()
            .all(|channel| channel.masking.is_none())
    );
}

#[test]
fn a_covered_passage_in_a_range_is_project_time_whatever_the_steps() {
    let directory = tempfile::tempdir().unwrap();
    let quiet = tone(1_000., 0.01);
    let loud = tone(1_000., 0.1);
    let session = session_with(vec![
        write_wav(
            &directory.path().join("quiet.wav"),
            RATE_HZ,
            8 * RATE_HZ,
            &quiet,
        ),
        write_wav(
            &directory.path().join("loud.wav"),
            RATE_HZ,
            8 * RATE_HZ,
            |frame| {
                if (3 * RATE_HZ..6 * RATE_HZ).contains(&frame) {
                    loud(frame)
                } else {
                    [0; 2]
                }
            },
        ),
    ]);
    let rate = u64::from(RATE_HZ);
    let range = ExportRange::Span(time(rate)..time(7 * rate));
    let report = analyze(&session, &range, u64::MAX);
    let tracks = sources(&session);
    let covered = masking(&report, tracks[0]);
    let [passage] = &covered.passages[..] else {
        panic!("{covered:?}");
    };
    assert_eq!(passage.masker, tracks[1]);
    for (frame, expected) in [(passage.frames.start, 3.), (passage.frames.end, 6.)] {
        let seconds = report.time_at(frame).seconds();
        assert!((seconds - expected).abs() <= 0.15, "{seconds}");
    }
    assert_eq!(analyze(&session, &range, 4_097), report);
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
