//! Effects that listen to another channel, playing and exported.

use std::f32::consts::TAU;

use foil_dsp::equalizer::linear_latency;
use foil_project::session::{
    ChannelId, Command, DeviceId, Session, effects::BuiltInEffect, routing::RoutingOp,
};

use super::RATE;
use super::effects::{
    DYNAMIC_THRESHOLD, FREQUENCY, KNEE, PHASE, RANGE, RATIO, RELEASE, STATE, THRESHOLD,
    assert_live_matches_export, compress, set,
};
use super::groups::{group, insert, route, tracks};

const FRAMES: usize = 48_000;
/// The compressor's address for it.
const ATTACK: u64 = 2;
/// How long the kick sounds, and how long it is silent.
const BURST: usize = 12_000;
/// 0.1 after 18 dB of reduction: the kick is 24 dB over a threshold of -30 dB at a ratio of 4.
const DUCKED: f32 = 0.012_612;

fn bass(_: usize) -> f32 {
    0.1
}

fn kick(frame: usize) -> f32 {
    if (frame / BURST).is_multiple_of(2) {
        0.5
    } else {
        0.
    }
}

/// A kick that only starts at `BURST`.
fn step(frame: usize) -> f32 {
    if frame < BURST { 0. } else { 0.5 }
}

fn silence(_: usize) -> f32 {
    0.
}

fn key(session: &mut Session, channel: ChannelId, device: DeviceId, source: ChannelId) {
    let operation = RoutingOp::SetSidechain {
        channel,
        device,
        source: Some(source),
    };
    route(session, operation);
}

/// Inserts a compressor on `channel` that listens to `source`.
fn duck(session: &mut Session, channel: ChannelId, source: ChannelId) -> DeviceId {
    let device = insert(session, channel, BuiltInEffect::Compressor);
    let settings = [
        (THRESHOLD, -30.),
        (RATIO, 4.),
        (KNEE, 0.),
        (ATTACK, 0.05),
        (RELEASE, 5.),
    ];
    compress(session, device, &settings);
    key(session, channel, device, source);
    device
}

fn left(samples: &[f32]) -> impl Iterator<Item = (usize, f32)> {
    samples.iter().copied().step_by(2).enumerate()
}

/// The left channel is `ducked` under the kick and `open` between its bursts, once settled.
#[track_caller]
fn assert_pumps(exported: &[f32], ducked: f32, open: f32) {
    for (frame, sample) in left(exported).filter(|(frame, _)| frame % BURST >= 6_000) {
        let expected = if kick(frame) == 0. { open } else { ducked };
        assert!(
            (sample - expected).abs() <= 1e-4,
            "frame {frame}: {sample}, expected {expected}"
        );
    }
}

#[test]
fn a_muted_kick_still_ducks_the_bass() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("export.wav");
    let (mut session, [low, drum]) = tracks(directory.path(), [bass, kick]);
    duck(&mut session, low, drum);
    session.execute(Command::Mute(drum)).unwrap();
    let (muted, _) = assert_live_matches_export(&session, &path, 0);
    assert_pumps(&muted, DUCKED, 0.1);

    session.execute(Command::Mute(drum)).unwrap();
    session.execute(Command::Solo(low)).unwrap();
    let (soloed, _) = assert_live_matches_export(&session, &path, 0);
    assert_eq!(muted, soloed);
}

#[test]
fn a_look_ahead_opens_the_gate_before_the_sound_arrives() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, [low, drum]) = tracks(directory.path(), [bass, step]);
    let gate = insert(&mut session, low, BuiltInEffect::Gate);
    key(&mut session, low, gate, drum);
    session.execute(Command::Mute(drum)).unwrap();
    let change = |session: &mut Session, address, value| {
        let parameter = BuiltInEffect::Gate.parameter(address).unwrap();
        session
            .execute(Command::SetEffect {
                device: gate,
                values: vec![(parameter, value)],
            })
            .unwrap();
    };

    // Attack and look-ahead.
    change(&mut session, 2, 1.);
    let (exported, _) =
        assert_live_matches_export(&session, &directory.path().join("ahead.wav"), 96);
    let at = |frame: usize| exported[frame * 2];
    assert!((at(BURST) - 0.1).abs() <= 1e-6, "{}", at(BURST));
    assert!((at(BURST - 100) - 0.001).abs() <= 1e-6);

    change(&mut session, 7, 0.);
    let (exported, _) = assert_live_matches_export(&session, &directory.path().join("late.wav"), 0);
    assert!(exported[BURST * 2] < 0.01, "{}", exported[BURST * 2]);
}

#[test]
fn the_duck_starts_with_the_kick_across_latency() {
    let directory = tempfile::tempdir().unwrap();
    for late_kick in [true, false] {
        let (mut session, [low, drum]) = tracks(directory.path(), [bass, step]);
        let late = if late_kick { drum } else { low };
        let eq = insert(&mut session, late, BuiltInEffect::Equalizer);
        set(&mut session, eq, &[(PHASE, 1.)]);
        duck(&mut session, low, drum);
        session.execute(Command::Mute(drum)).unwrap();

        let path = directory.path().join(format!("late-kick-{late_kick}.wav"));
        let (exported, _) =
            assert_live_matches_export(&session, &path, linear_latency(RATE) as u64);
        let before = exported[(BURST - 1) * 2];
        let after = exported[(BURST + 48) * 2];
        assert!((before - 0.1).abs() <= 1e-5, "{late_kick}: {before} before");
        assert!(after < 0.05, "{late_kick}: {after} after");
    }
}

/// How loud 1 kHz is in the left channel over `frames`, in dB.
fn level_db(exported: &[f32], frames: std::ops::Range<usize>) -> f32 {
    let count = frames.len() as f32;
    let [sin, cos] = left(exported)
        .filter(|(frame, _)| frames.contains(frame))
        .fold([0.; 2], |[sin, cos], (frame, sample)| {
            let phase = TAU * (frame % 48) as f32 / 48.;
            [sin + sample * phase.sin(), cos + sample * phase.cos()]
        });
    20. * (2. * f32::hypot(sin, cos) / count).log10()
}

#[test]
fn a_dynamic_eq_band_follows_the_vocal() {
    fn tone(frame: usize) -> f32 {
        (TAU * (frame % 48) as f32 / 48.).sin()
    }
    let directory = tempfile::tempdir().unwrap();
    for (phase, latency) in [(0., 0), (1., linear_latency(RATE) as u64)] {
        // The vocal comes in halfway.
        let (mut session, [backing, vocal]) = tracks(
            directory.path(),
            [
                |frame| 0.01 * tone(frame),
                |frame| {
                    if frame < FRAMES / 2 {
                        0.
                    } else {
                        0.5 * tone(frame)
                    }
                },
            ],
        );
        let eq = insert(&mut session, backing, BuiltInEffect::Equalizer);
        let settings = [
            (PHASE, phase),
            (STATE, 1.),
            (FREQUENCY, 1_000.),
            (RANGE, -12.),
            (DYNAMIC_THRESHOLD, -40.),
        ];
        set(&mut session, eq, &settings);
        key(&mut session, backing, eq, vocal);
        session.execute(Command::Mute(vocal)).unwrap();

        let path = directory.path().join(format!("phase-{phase}.wav"));
        let (exported, _) = assert_live_matches_export(&session, &path, latency);
        let without = level_db(&exported, 9_600..19_200);
        let with = level_db(&exported, 38_400..43_200);
        assert!((without + 40.).abs() < 0.1, "phase {phase}: {without} dB");
        assert!((with + 52.).abs() < 0.3, "phase {phase}: {with} dB");
    }
}

#[test]
fn a_missing_source_is_silence() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("export.wav");
    let (mut session, [low, drum]) = tracks(directory.path(), [bass, silence]);
    let bus = group(&mut session, "Drums", &[drum]);
    let device = duck(&mut session, low, bus);
    route(&mut session, RoutingOp::RemoveGroup(bus));
    let unit = session.plugin_state(device).unwrap();
    assert_eq!(unit.sidechain(), Some(bus));
    let (exported, _) = assert_live_matches_export(&session, &path, 0);
    assert!(exported.iter().all(|&sample| (sample - 0.1).abs() < 1e-7));
}

#[test]
fn a_group_can_key_a_later_bus() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("export.wav");
    let (mut session, [pad, drum]) = tracks(directory.path(), [bass, kick]);
    let bus = group(&mut session, "Drums", &[drum]);
    let operation = RoutingOp::AddReturn {
        source: Some(pad),
        unit: BuiltInEffect::Equalizer.unit(),
    };
    route(&mut session, operation);
    let effect = session
        .channels()
        .iter()
        .map(|channel| channel.id())
        .find(|id| matches!(id, ChannelId::Fx(_)))
        .unwrap();
    duck(&mut session, effect, bus);
    session.execute(Command::Mute(bus)).unwrap();
    let (exported, _) = assert_live_matches_export(&session, &path, 0);
    assert_pumps(&exported, 0.1 + DUCKED, 0.2);
}
