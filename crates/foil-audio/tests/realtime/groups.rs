//! Groups in a playing and exported mix. Every signal is constant or a single impulse, so each
//! sample has a known value.

use std::path::Path;

use foil_dsp::equalizer::linear_latency;
use foil_project::{
    session::{
        ChannelId, Command, DeviceId, Param, Session,
        automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
        effects::BuiltInEffect,
        routing::{RoutingEdit, RoutingOp},
    },
    time::MIDI_PPQ,
};

use super::RATE;
use super::effects::{OUTPUT_GAIN, PHASE, assert_live_matches_export, import, set};

const FRAMES: usize = 48_000;
/// Where the impulses are.
pub(super) const IMPULSE: usize = 1_000;

pub(super) fn route(session: &mut Session, operation: RoutingOp) {
    session
        .execute(Command::Routing(RoutingEdit::new(session, operation)))
        .unwrap();
}

/// A session at 120 BPM with one track for each signal.
pub(super) fn tracks<const N: usize>(
    directory: &Path,
    signals: [fn(usize) -> f32; N],
) -> (Session, [ChannelId; N]) {
    let mut session = Session::empty();
    for (index, signal) in signals.into_iter().enumerate() {
        let path = directory.join(format!("track-{index}.wav"));
        import(&mut session, &path, FRAMES, signal);
    }
    session.execute(Command::SetTempo(120)).unwrap();
    let ids = std::array::from_fn(|index| session.channels()[index].id());
    (session, ids)
}

pub(super) fn group(session: &mut Session, name: &str, members: &[ChannelId]) -> ChannelId {
    let operation = RoutingOp::AddGroup {
        name: name.into(),
        members: members.to_vec(),
    };
    route(session, operation);
    session
        .channels()
        .iter()
        .map(|channel| channel.id())
        .rfind(|id| id.is_group())
        .unwrap()
}

pub(super) fn insert(session: &mut Session, channel: ChannelId, effect: BuiltInEffect) -> DeviceId {
    let index = session.channel(channel).unwrap().inserts().len();
    let operation = RoutingOp::Insert {
        channel,
        index,
        unit: effect.unit(),
    };
    route(session, operation);
    session.channel(channel).unwrap().inserts()[index]
}

/// What every sample of `session` is, playing and exported.
#[track_caller]
fn assert_constant(session: &Session, directory: &Path, expected: f32, step: &str) {
    let path = directory.join("constant.wav");
    let (exported, _) = assert_live_matches_export(session, &path, 0);
    for (sample, &value) in exported.iter().enumerate() {
        assert!(
            (value - expected).abs() <= 1e-5,
            "{step}: sample {sample} is {value}, expected {expected}"
        );
    }
}

pub(super) fn impulse(frame: usize) -> f32 {
    if frame == IMPULSE { 0.25 } else { 0. }
}

#[test]
fn a_group_sums_processes_and_fades_its_members() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (mut session, [a, b]) = tracks(path, [|_| 0.25, |_| 0.125]);
    let bus = group(&mut session, "Both", &[a, b]);
    assert_constant(&session, path, 0.375, "unity");

    session
        .execute(Command::Set(Param::Gain(bus), -6.))
        .unwrap();
    assert_constant(&session, path, 0.187_945, "the fader");

    let eq = insert(&mut session, bus, BuiltInEffect::Equalizer);
    set(&mut session, eq, &[(OUTPUT_GAIN, 6.)]);
    assert_constant(&session, path, 0.375, "the insert");

    session.execute(Command::Mute(bus)).unwrap();
    assert_constant(&session, path, 0., "muted");
}

#[test]
fn delays_inside_a_group_line_up_with_everything_else() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, [a, b, _]) = tracks(directory.path(), [impulse; 3]);
    group(&mut session, "Late", &[a, b]);
    let eq = insert(&mut session, a, BuiltInEffect::Equalizer);
    set(&mut session, eq, &[(PHASE, 1.)]);

    let path = directory.path().join("export.wav");
    let (exported, early) =
        assert_live_matches_export(&session, &path, linear_latency(RATE) as u64);
    assert!(early <= 1e-6, "early audio: {early}");
    for (frame, &[left, right]) in exported.as_chunks::<2>().0.iter().enumerate() {
        let expected = 3. * impulse(frame);
        assert!(
            (left - expected).abs() <= 1e-6 && (right - expected).abs() <= 1e-6,
            "frame {frame}: {left}, {right}, expected {expected}"
        );
    }
}

#[test]
fn solo_reaches_into_and_out_of_groups() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (mut session, [a, _]) = tracks(path, [|_| 0.25, |_| 0.125]);
    let inner = group(&mut session, "Inner", &[a]);
    let outer = group(&mut session, "Outer", &[inner]);
    assert_eq!(session.channel(inner).unwrap().output(), outer);
    assert_constant(&session, path, 0.375, "no solo");

    session.execute(Command::Solo(outer)).unwrap();
    assert_constant(&session, path, 0.25, "the outer group");
    session.execute(Command::Solo(outer)).unwrap();
    session.execute(Command::Solo(a)).unwrap();
    assert_constant(&session, path, 0.25, "the track");
}

#[test]
fn a_muted_group_mutes_what_its_members_send() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (mut session, [a, b]) = tracks(path, [|_| 0.25, |_| 0.125]);
    let inner = group(&mut session, "Inner", &[a]);
    let outer = group(&mut session, "Outer", &[inner]);
    let add_return = |session: &mut Session, source| {
        let operation = RoutingOp::AddReturn {
            source: Some(source),
            unit: BuiltInEffect::Equalizer.unit(),
        };
        route(session, operation);
        let mut channels = session.channels().iter().map(|channel| channel.id());
        channels.rfind(|id| matches!(id, ChannelId::Fx(_))).unwrap()
    };
    let target = add_return(&mut session, a);
    let operation = RoutingOp::SendMode {
        source: a,
        target,
        enabled: true,
        pre_fader: true,
        pan_locked: false,
    };
    route(&mut session, operation);
    let echo = add_return(&mut session, inner);
    assert_constant(&session, path, 0.875, "open");

    for bus in [inner, outer] {
        session.execute(Command::Mute(bus)).unwrap();
        assert_constant(&session, path, 0.125, "muted");
        session.execute(Command::Solo(a)).unwrap();
        assert_constant(&session, path, 0.75, "lifted by solo");
        session.execute(Command::Solo(a)).unwrap();
        assert_constant(&session, path, 0.125, "muted again");
        session.execute(Command::Mute(a)).unwrap();
        assert_constant(&session, path, 0.375, "opened by hand");
        session.execute(Command::Mute(bus)).unwrap();
        assert_constant(&session, path, 0.875, "unmuted");
    }
    session.execute(Command::Mute(outer)).unwrap();
    session.execute(Command::Mute(inner)).unwrap();
    assert_constant(&session, path, 0.625, "a group opened by hand");
    session.execute(Command::Mute(outer)).unwrap();

    // A soloed return sounds without the direct signal of what feeds it. Other returns stay
    // open, so `target` still sounds with `echo`, which needs `a` to play into its group.
    for (soloed, expected) in [(target, 0.25), (echo, 0.5)] {
        session.execute(Command::Solo(soloed)).unwrap();
        assert_constant(&session, path, expected, "a soloed return");
        session.execute(Command::Solo(soloed)).unwrap();
    }

    // Solo opens a return, but not the group it plays into.
    let wet = group(&mut session, "Wet", &[target]);
    session.execute(Command::Solo(a)).unwrap();
    assert_constant(&session, path, 0.5, "a return in a group");
    session.execute(Command::Solo(wet)).unwrap();
    assert_constant(&session, path, 0.75, "with that group soloed");
    session.execute(Command::Mute(ChannelId::Master)).unwrap();
    assert!(!session.has_solo());
    session.execute(Command::Mute(ChannelId::Master)).unwrap();
    session.execute(Command::Mute(b)).unwrap();
    assert_constant(&session, path, 0.75, "without solo");
}

#[test]
fn a_group_fader_curve_follows_the_audio() {
    let directory = tempfile::tempdir().unwrap();
    let [grouped, single] = [true, false].map(|grouped| {
        let (mut session, [track]) = tracks(directory.path(), [|_| 0.25]);
        let eq = insert(&mut session, track, BuiltInEffect::Equalizer);
        set(&mut session, eq, &[(PHASE, 1.)]);
        let channel = if grouped {
            group(&mut session, "Fading", &[track])
        } else {
            track
        };
        for (pulse, db) in [(0, -12.), (2 * MIDI_PPQ, 0.)] {
            let point = AutomationPoint::new(pulse, db, Interpolation::Linear);
            let edit =
                AutomationEdit::new(&session, Param::Gain(channel), AutomationOp::Insert(point));
            session.execute(Command::Automation(edit)).unwrap();
        }
        let path = directory.path().join(format!("grouped-{grouped}.wav"));
        assert_live_matches_export(&session, &path, linear_latency(RATE) as u64).0
    });
    // A quarter of the way the curve is at -9 dB.
    let quarter = grouped[FRAMES / 4 * 2];
    assert!((quarter - 0.25 * 0.354_813).abs() < 1e-3, "{quarter}");
    for (sample, (grouped, single)) in grouped.iter().zip(&single).enumerate() {
        assert!(
            (grouped - single).abs() <= 1e-5,
            "sample {sample}: {grouped} in a group, {single} on the track"
        );
    }
}

#[test]
fn a_return_plays_into_its_group() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let (mut session, [track]) = tracks(path, [|_| 0.25]);
    let operation = RoutingOp::AddReturn {
        source: Some(track),
        unit: BuiltInEffect::Equalizer.unit(),
    };
    route(&mut session, operation);
    let effect = session
        .channels()
        .iter()
        .map(|channel| channel.id())
        .find(|id| matches!(id, ChannelId::Fx(_)))
        .unwrap();
    let bus = group(&mut session, "Wet", &[effect]);
    assert_constant(&session, path, 0.5, "dry and send");
    session.execute(Command::Mute(bus)).unwrap();
    assert_constant(&session, path, 0.25, "the group is muted");
}
