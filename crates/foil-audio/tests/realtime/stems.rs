//! What an export writes beyond the length of the song, and one channel at a time.

use std::{collections::BTreeSet, f32::consts::TAU, fs::File, path::Path};

use foil_audio::{ExportDepth, ExportError, ExportJob, ExportRange, ExportSettings, probe_wav};
use foil_dsp::wav::{RecordingWriter, WavReader};
use foil_project::{
    session::{
        ChannelId, Command, ImportBatch, Param, Placement, Session, effects::BuiltInEffect,
        routing::RoutingOp,
    },
    time::Time,
};

use super::effects::{FREQUENCY, GAIN, PHASE, Q, RELEASE, STATE, THRESHOLD, compress, set};
use super::groups::{IMPULSE, group, impulse, insert, route, tracks};
use super::{RATE, time};

const FRAMES: usize = 48_000;
/// -90 dBFS.
const TAIL_FLOOR: f32 = 3.162_277_7e-5;

fn settings(range: ExportRange) -> ExportSettings {
    ExportSettings {
        mastering: true,
        range,
        rate_hz: RATE,
        depth: ExportDepth::Float32,
    }
}

fn read(path: &Path) -> Vec<[f32; 2]> {
    let mut reader = WavReader::open(path).unwrap();
    let mut frames = vec![[0.; 2]; reader.info().frame_count as usize];
    let read = reader.read_at(0, frames.as_flattened_mut()).unwrap();
    assert_eq!(read, frames.len());
    frames
}

/// The WAV export of `range`.
fn mix(session: &Session, directory: &Path, range: ExportRange) -> Vec<[f32; 2]> {
    let path = directory.join("mix.wav");
    ExportJob::prepare(session, &settings(range))
        .unwrap()
        .start(&path, None)
        .unwrap()
        .advance(u64::MAX)
        .unwrap()
        .finish()
        .unwrap();
    read(&path)
}

/// The stem of each of `channels` over the whole song.
fn stems<const N: usize>(
    session: &Session,
    directory: &Path,
    channels: [ChannelId; N],
) -> [Vec<[f32; 2]>; N] {
    let chosen = BTreeSet::from(channels);
    let folder = ExportJob::prepare_stems(session, &settings(ExportRange::SONG), &chosen, "Song")
        .unwrap()
        .start(directory, None)
        .unwrap()
        .advance(u64::MAX)
        .unwrap()
        .finish()
        .unwrap()
        .path;
    channels.map(|id| {
        let name = session.channel(id).unwrap().name();
        read(&folder.join(format!("Song - {name}.wav")))
    })
}

/// Adds a return with `effect` that `source` feeds.
pub(super) fn add_return(
    session: &mut Session,
    source: ChannelId,
    effect: BuiltInEffect,
) -> ChannelId {
    let operation = RoutingOp::AddReturn {
        source: Some(source),
        unit: effect.unit(),
    };
    route(session, operation);
    session
        .channels()
        .iter()
        .map(|channel| channel.id())
        .find(|id| matches!(id, ChannelId::Fx(_)))
        .unwrap()
}

#[track_caller]
fn assert_sum(mix: &[[f32; 2]], stems: &[Vec<[f32; 2]>]) {
    assert!(mix.iter().any(|frame| frame[0].abs() > 0.1), "a silent mix");
    for stem in stems {
        assert_eq!(stem.len(), mix.len());
    }
    for (frame, mixed) in mix.iter().enumerate() {
        for side in 0..2 {
            let sum: f32 = stems.iter().map(|stem| stem[frame][side]).sum();
            assert!(
                (sum - mixed[side]).abs() <= 1e-6,
                "frame {frame}: the stems add up to {sum}, the mix is {}",
                mixed[side]
            );
        }
    }
}

#[track_caller]
fn assert_constant(stem: &[[f32; 2]], expected: f32, name: &str) {
    for (frame, sample) in stem.iter().flatten().enumerate() {
        assert!(
            (sample - expected).abs() <= 1e-6,
            "{name}, sample {frame}: {sample}, expected {expected}"
        );
    }
}

/// One second of `signal` through a narrow EQ bell that keeps ringing.
fn ringing(directory: &Path, signal: fn(usize) -> f32, hz: f32, gain_db: f32) -> Session {
    let (mut session, [track]) = tracks(directory, [signal]);
    let eq = insert(&mut session, track, BuiltInEffect::Equalizer);
    set(
        &mut session,
        eq,
        &[(STATE, 1.), (FREQUENCY, hz), (GAIN, gain_db), (Q, 40.)],
    );
    session
}

#[test]
fn a_tail_lasts_until_the_sound_has_gone() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let tone = |frame: usize| 0.1 * (TAU * (frame % 48) as f32 / 48.).sin();
    let session = ringing(directory, tone, 1_000., 24.);

    let song = mix(&session, directory, ExportRange::SONG);
    assert_eq!(song.len(), FRAMES);
    let tailed = mix(&session, directory, ExportRange::Song { tail_seconds: 5 });
    let span = mix(
        &session,
        directory,
        ExportRange::Span(Time::ZERO..time(6 * FRAMES as u64)),
    );
    assert!(
        (FRAMES + 1..6 * FRAMES).contains(&tailed.len()),
        "{} frames",
        tailed.len()
    );
    let (kept, cut) = span.split_at(tailed.len());
    assert!(
        tailed == kept,
        "the tail differs from the same project time"
    );
    let heard = |frame: &[f32; 2]| frame.iter().any(|sample| sample.abs() > TAIL_FLOOR);
    assert!(heard(kept.last().unwrap()));
    assert!(!cut.iter().any(heard));
}

#[test]
fn a_tail_stops_at_its_limit() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let tone = |frame: usize| 0.1 * (TAU * (frame % 2_400) as f32 / 2_400.).sin();
    let session = ringing(directory, tone, 20., 30.);
    let tailed = mix(&session, directory, ExportRange::Song { tail_seconds: 2 });
    assert_eq!(tailed.len(), 3 * FRAMES);
}

#[test]
fn a_tail_holds_what_a_reverb_leaves() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let (mut session, [track]) = tracks(directory, [kick]);
    add_return(&mut session, track, BuiltInEffect::Reverb);
    let song = mix(&session, directory, ExportRange::SONG);
    assert_eq!(song.len(), FRAMES);
    let tailed = mix(&session, directory, ExportRange::Song { tail_seconds: 5 });
    // Longer than the reverb's pre-delay and first reflections, and short of the limit.
    assert!(
        (2 * FRAMES..6 * FRAMES).contains(&tailed.len()),
        "{} frames",
        tailed.len()
    );
}

/// A 60 Hz thump four times a second.
pub(super) fn kick(frame: usize) -> f32 {
    let at = (frame % 12_000) as f32 / RATE as f32;
    0.5 * (-at * 20.).exp() * (TAU * 60. * at).sin()
}

fn snare(frame: usize) -> f32 {
    let at = ((frame + 6_000) % 12_000) as f32 / RATE as f32;
    0.3 * (-at * 30.).exp() * (TAU * 3_100. * at).sin()
}

fn bass(frame: usize) -> f32 {
    0.3 * (TAU * 110. * (frame % 4_800) as f32 / RATE as f32).sin()
}

/// Imports `bass` as a mono file on a new track.
fn import_mono(session: &mut Session, directory: &Path) -> ChannelId {
    let path = directory.join("mono.wav");
    let samples: Vec<f32> = (0..FRAMES).map(bass).collect();
    let mut writer = RecordingWriter::new(File::create(&path).unwrap(), RATE, 1).unwrap();
    writer.write_interleaved(&samples).unwrap();
    drop(writer.finish().unwrap());
    session
        .execute(Command::Import(ImportBatch::new(
            session.origin(),
            session.revision(),
            vec![probe_wav(&path).unwrap()],
            Time::ZERO,
            Placement::SeparateTracks,
        )))
        .unwrap();
    session.clips().last().unwrap().channel()
}

#[test]
fn stems_into_master_add_up_to_the_mix() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();

    let (mut session, [a, b]) = tracks(directory, [kick, snare]);
    let mono = import_mono(&mut session, directory);
    for id in [a, b, mono] {
        for (param, value) in [(Param::Gain(id), -6.), (Param::Pan(id), 40.)] {
            session.execute(Command::Set(param, value)).unwrap();
        }
    }
    let plain = mix(&session, directory, ExportRange::SONG);
    assert_sum(&plain, &stems(&session, directory, [a, b, mono]));

    let (mut session, [kick, snare, bass]) = tracks(directory, [kick, snare, bass]);
    let drums = group(&mut session, "Drums", &[kick, snare]);
    let compressor = insert(&mut session, drums, BuiltInEffect::Compressor);
    compress(&mut session, compressor, &[(THRESHOLD, -12.)]);
    let eq = insert(&mut session, bass, BuiltInEffect::Equalizer);
    set(&mut session, eq, &[(PHASE, 1.)]);
    let ducker = insert(&mut session, bass, BuiltInEffect::Compressor);
    compress(&mut session, ducker, &[(THRESHOLD, -30.), (RELEASE, 60.)]);
    let operation = RoutingOp::SetSidechain {
        channel: bass,
        device: ducker,
        source: Some(kick),
    };
    route(&mut session, operation);
    let ambience = add_return(&mut session, bass, BuiltInEffect::Equalizer);
    let routed = mix(&session, directory, ExportRange::SONG);
    assert_sum(
        &routed,
        &stems(&session, directory, [drums, bass, ambience]),
    );
}

#[test]
fn stems_line_up_whatever_delays_them() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let (mut session, [a, b]) = tracks(directory, [impulse; 2]);
    let late = group(&mut session, "Late", &[a]);
    let eq = insert(&mut session, a, BuiltInEffect::Equalizer);
    set(&mut session, eq, &[(PHASE, 1.)]);
    for (index, stem) in stems(&session, directory, [a, b, late]).iter().enumerate() {
        assert_eq!(stem.len(), FRAMES);
        for (frame, sample) in stem.iter().enumerate() {
            let expected = impulse(frame);
            assert!(
                sample
                    .iter()
                    .all(|sample| (sample - expected).abs() <= 1e-6),
                "stem {index}, frame {frame} (impulse at {IMPULSE}): {sample:?}"
            );
        }
    }
}

/// Which files hold sound, hold silence or are missing follows exports from Studio Pro 8.1.1.
/// The exception is a soloed return: Studio Pro plays it, but exports silence.
#[test]
fn mute_and_solo_shape_stems_as_in_studio_pro() {
    use Command::{Mute, Solo, SoloSafe};
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let (mut session, [a, b, c, d]) =
        tracks(directory, [|_| 0.25, |_| 0.125, |_| 0.0625, |_| 0.03125]);
    let inner = group(&mut session, "Inner", &[a, b]);
    let outer = group(&mut session, "Outer", &[inner]);
    let effect = add_return(&mut session, c, BuiltInEffect::Equalizer);
    let master = ChannelId::Master;
    let all = [master, a, b, c, d, inner, outer, effect];
    let chosen = BTreeSet::from(all);

    // What each file holds, in the order of `all`. `None` is no file.
    type Files = [Option<f32>; 8];
    let cases: [(&[Command], Files); 17] = [
        (
            &[SoloSafe(d), Solo(c)],
            [
                Some(0.15625),
                None,
                None,
                Some(0.0625),
                Some(0.03125),
                None,
                None,
                Some(0.0625),
            ],
        ),
        (
            &[SoloSafe(effect), Solo(c)],
            [
                Some(0.0625),
                None,
                None,
                Some(0.0625),
                None,
                None,
                None,
                None,
            ],
        ),
        (
            &[Solo(effect)],
            [
                Some(0.0625),
                None,
                None,
                None,
                None,
                None,
                None,
                Some(0.0625),
            ],
        ),
        (
            &[Solo(master)],
            [0.53125, 0.25, 0.125, 0.0625, 0.03125, 0.375, 0.375, 0.0625].map(Some),
        ),
        (
            &[],
            [0.53125, 0.25, 0.125, 0.0625, 0.03125, 0.375, 0.375, 0.0625].map(Some),
        ),
        (
            &[Mute(b)],
            [0.40625, 0.25, 0., 0.0625, 0.03125, 0.25, 0.25, 0.0625].map(Some),
        ),
        (
            &[Mute(outer)],
            [0.15625, 0., 0., 0.0625, 0.03125, 0., 0., 0.0625].map(Some),
        ),
        (
            &[Mute(outer), Mute(a)],
            [0.15625, 0.25, 0., 0.0625, 0.03125, 0., 0., 0.0625].map(Some),
        ),
        (
            &[Solo(d), Mute(c)],
            [
                Some(0.15625),
                None,
                None,
                Some(0.0625),
                Some(0.03125),
                None,
                None,
                Some(0.0625),
            ],
        ),
        (
            &[Mute(effect)],
            [0.46875, 0.25, 0.125, 0.0625, 0.03125, 0.375, 0.375, 0.].map(Some),
        ),
        (
            &[Mute(master)],
            [0., 0.25, 0.125, 0.0625, 0.03125, 0.375, 0.375, 0.0625].map(Some),
        ),
        (
            &[Solo(a)],
            [
                Some(0.25),
                Some(0.25),
                None,
                None,
                None,
                Some(0.25),
                Some(0.25),
                Some(0.),
            ],
        ),
        (
            &[Mute(a), Mute(outer), Mute(master), Solo(a)],
            [
                Some(0.25),
                Some(0.25),
                None,
                None,
                None,
                Some(0.25),
                Some(0.25),
                Some(0.),
            ],
        ),
        (
            &[Solo(a), Mute(outer)],
            [0.15625, 0., 0., 0.0625, 0.03125, 0., 0., 0.0625].map(Some),
        ),
        (
            &[Mute(effect), Solo(c)],
            [
                Some(0.125),
                None,
                None,
                Some(0.0625),
                None,
                None,
                None,
                Some(0.0625),
            ],
        ),
        (
            &[Solo(d)],
            [
                Some(0.03125),
                None,
                None,
                None,
                Some(0.03125),
                None,
                None,
                Some(0.),
            ],
        ),
        (
            &[Mute(b), Solo(inner)],
            [
                Some(0.25),
                Some(0.25),
                None,
                None,
                None,
                Some(0.25),
                Some(0.25),
                Some(0.),
            ],
        ),
    ];
    for (switches, expected) in cases {
        for switch in switches {
            session.execute(switch.clone()).unwrap();
        }
        let folder =
            ExportJob::prepare_stems(&session, &settings(ExportRange::SONG), &chosen, "Song")
                .unwrap()
                .start(directory, None)
                .unwrap()
                .advance(u64::MAX)
                .unwrap()
                .finish()
                .unwrap()
                .path;
        for (id, expected) in all.into_iter().zip(expected) {
            let name = session.channel(id).unwrap().name();
            let file = folder.join(format!("Song - {name}.wav"));
            let name = format!("{switches:?}: {name}");
            assert_eq!(file.exists(), expected.is_some(), "{name}");
            if let Some(expected) = expected {
                assert_constant(&read(&file), expected, &name);
            }
        }
        for _ in switches {
            session.execute(Command::Undo).unwrap();
        }
    }
}

#[test]
fn a_stem_keeps_its_sidechain() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let (mut session, [low, drum]) = tracks(directory, [bass, kick]);
    let unducked = mix(&session, directory, ExportRange::SONG);
    let ducker = insert(&mut session, low, BuiltInEffect::Compressor);
    compress(&mut session, ducker, &[(THRESHOLD, -30.), (RELEASE, 60.)]);
    let operation = RoutingOp::SetSidechain {
        channel: low,
        device: ducker,
        source: Some(drum),
    };
    route(&mut session, operation);
    session.execute(Command::Mute(drum)).unwrap();
    let ducked = mix(&session, directory, ExportRange::SONG);
    assert!(ducked != unducked);
    let [stem] = stems(&session, directory, [low]);
    assert!(
        stem == ducked,
        "the stem differs from the only channel heard"
    );
}

#[test]
fn the_master_stem_is_the_mix() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let (mut session, _) = tracks(directory, [kick, bass]);
    let limiter = insert(&mut session, ChannelId::Master, BuiltInEffect::Limiter);
    let push = BuiltInEffect::Limiter.parameter(0).unwrap();
    session
        .execute(Command::SetEffect {
            device: limiter,
            values: vec![(push, 9.)],
        })
        .unwrap();
    mix(&session, directory, ExportRange::SONG);
    let expected = std::fs::read(directory.join("mix.wav")).unwrap();
    let name = session.channel(ChannelId::Master).unwrap().name();
    let name = format!("Song - {name}.wav");
    let file = |folder: &str| std::fs::read(directory.join(folder).join(&name)).unwrap();
    stems(&session, directory, [ChannelId::Master]);
    assert!(file("Song Stems") == expected);

    session.execute(Command::Mute(ChannelId::Master)).unwrap();
    assert!(matches!(
        ExportJob::prepare(&session, &settings(ExportRange::SONG)),
        Err(ExportError::MasterMuted)
    ));
    let [silence] = stems(&session, directory, [ChannelId::Master]);
    assert_constant(&silence, 0., "a muted Master");
}
