use super::*;
use crate::session::{
    effects::BuiltInEffect,
    fixtures::{NEW_TRACK, add, at, recording_source, source},
    midi::{MidiClipInput, MidiEdit, MidiOp, NoteInput},
    routing::RoutingOp,
};

const RATE: u32 = 48_000;

fn route(session: &mut Session, op: RoutingOp) {
    session
        .execute(Command::Routing(RoutingEdit::new(session, op)))
        .unwrap();
}

fn insert(session: &mut Session, channel: ChannelId, effect: BuiltInEffect) -> DeviceId {
    let index = session.channel(channel).unwrap().inserts().len();
    let unit = effect.unit();
    route(
        session,
        RoutingOp::Insert {
            channel,
            index,
            unit,
        },
    );
    session.channel(channel).unwrap().inserts()[index]
}

fn listen(session: &mut Session, channel: ChannelId, source: ChannelId) -> DeviceId {
    let device = insert(session, channel, BuiltInEffect::Compressor);
    route(
        session,
        RoutingOp::SetSidechain {
            channel,
            device,
            source: Some(source),
        },
    );
    device
}

fn piano(session: &mut Session) -> ChannelId {
    let clip = MidiClipInput::new(
        "Part",
        0,
        1_920,
        vec![NoteInput::new(0, 60, 0, 960, 100)],
        vec![],
    );
    let edit = MidiEdit::new(
        session,
        vec![MidiOp::AddTrack {
            name: "Piano".into(),
            clips: vec![clip],
        }],
    );
    session.execute(Command::Midi(edit)).unwrap();
    session.clips().last().unwrap().channel()
}

/// Audio tracks with one clip of two seconds each.
fn tracks(count: usize) -> (Session, Vec<ChannelId>) {
    let mut session = Session::empty();
    for index in 0..count {
        let wav = source(&format!("{index}.wav"), RATE, 96_000);
        add(&mut session, vec![wav], at(1), NEW_TRACK);
    }
    let ids = session.clips().iter().map(|clip| clip.channel()).collect();
    (session, ids)
}

fn plan(session: &Session, tracks: &[ChannelId]) -> Result<PrintPlan, EditError> {
    PrintPlan::tracks(session, PrintKind::Freeze, tracks, RATE, Tail::Auto(10))
}

#[test]
fn a_print_plan_follows_the_song_and_goes_stale_with_it() {
    let (mut session, ids) = tracks(2);
    add(
        &mut session,
        vec![source("earlier.wav", RATE, 4_800)],
        Time::ZERO,
        Placement::Sequence {
            target: Some(ids[0]),
        },
    );
    let plan = plan(&session, &[ids[1], ids[0]]).unwrap();
    let parts = plan.parts();
    assert_eq!([parts[0].track(), parts[1].track()], [ids[0], ids[1]]);
    let first: Vec<_> = parts[0]
        .clips()
        .iter()
        .map(|&id| session.clip(id).unwrap().name())
        .collect();
    assert_eq!(first, ["earlier", "0"]);
    assert_eq!(parts[0].span(), Time::ZERO..at(3));
    assert_eq!(parts[1].span(), at(1)..at(3));
    assert!(plan.is_current(&session));
    session.execute(Command::Mute(ids[0])).unwrap();
    assert!(!plan.is_current(&session));
    session.execute(Command::Undo).unwrap();
    assert!(!plan.is_current(&session), "the revision moved on");
}

#[test]
fn a_print_plan_refuses_what_it_cannot_render() {
    let (mut session, ids) = tracks(1);
    let track = ids[0];
    let reject = |session: &Session, tracks: &[ChannelId], rate, tail| {
        PrintPlan::tracks(session, PrintKind::Freeze, tracks, rate, tail).unwrap_err()
    };
    let off = Tail::Off;
    assert_eq!(reject(&session, &[], RATE, off), EditError::EmptySelection);
    assert_eq!(
        reject(&session, &[track, track], RATE, off),
        EditError::Invalid
    );
    assert_eq!(
        reject(&session, &[ChannelId::Master], RATE, off),
        EditError::Invalid
    );
    assert_eq!(
        reject(&session, &[ChannelId::Track(99)], RATE, off),
        EditError::Invalid
    );
    assert_eq!(reject(&session, &[track], 44_000, off), EditError::Invalid);
    for tail in [Tail::Auto(3), Tail::Fixed(0), Tail::Auto(31)] {
        assert_eq!(reject(&session, &[track], RATE, tail), EditError::Invalid);
    }
    session.execute(Command::AddAudioTrack).unwrap();
    let empty = session.channels()[1].id();
    assert_eq!(
        reject(&session, &[track, empty], RATE, off),
        EditError::EmptySelection
    );
    let demo = Session::demo();
    assert_eq!(
        reject(&demo, &[ChannelId::Vocal], RATE, off),
        EditError::Unavailable
    );
    for _ in session.channels().len() - 1..MAX_SOURCE_TRACKS {
        session.execute(Command::AddAudioTrack).unwrap();
    }
    assert!(plan(&session, &[track]).is_ok());
    assert_eq!(
        PrintPlan::tracks(&session, PrintKind::BounceTracks, &[track], RATE, off).unwrap_err(),
        EditError::TrackLimit {
            required: MAX_SOURCE_TRACKS + 1,
            limit: MAX_SOURCE_TRACKS
        }
    );
}

#[test]
fn a_print_keeps_mono_only_while_the_fader_still_pans_it() {
    let mut session = Session::empty();
    add(
        &mut session,
        vec![recording_source("mono.wav", 48_000)],
        Time::ZERO,
        NEW_TRACK,
    );
    let track = session.clips()[0].channel();
    let keys = piano(&mut session);
    let channels =
        |session: &Session, track| plan(session, &[track]).map(|plan| plan.parts()[0].channels());
    assert_eq!(channels(&session, track), Ok(1));
    assert_eq!(channels(&session, keys), Ok(1));
    let effect = insert(&mut session, track, BuiltInEffect::Compressor);
    assert_eq!(channels(&session, track), Ok(2));
    session.execute(Command::Bypass(track, effect)).unwrap();
    assert_eq!(channels(&session, track), Ok(1));
    add(
        &mut session,
        vec![source("wide.wav", RATE, 48_000)],
        at(2),
        Placement::Sequence {
            target: Some(track),
        },
    );
    assert_eq!(
        channels(&session, track),
        Err(EditError::MixedPrintChannels(track))
    );
    session.execute(Command::Bypass(track, effect)).unwrap();
    assert_eq!(channels(&session, track), Ok(2));
}

#[test]
fn print_dependencies_follow_active_keys_only() {
    let (mut session, ids) = tracks(5);
    let [track, key, member, sender, bystander] = ids[..] else {
        unreachable!()
    };
    route(
        &mut session,
        RoutingOp::AddGroup {
            name: "Bus".into(),
            members: vec![member],
        },
    );
    let group = session
        .channels()
        .iter()
        .map(Channel::id)
        .find(|id| id.is_group())
        .unwrap();
    // The track hears `key`, which hears the group; `sender` only reaches a return.
    let device = listen(&mut session, track, key);
    listen(&mut session, key, group);
    route(
        &mut session,
        RoutingOp::AddReturn {
            source: Some(sender),
            unit: BuiltInEffect::Delay.unit(),
        },
    );
    let fx = session
        .channels()
        .iter()
        .map(Channel::id)
        .find(|id| matches!(id, ChannelId::Fx(_)))
        .unwrap();
    listen(&mut session, member, fx);
    let all = BTreeSet::from([track, key, group, member, sender, fx]);
    assert_eq!(session.print_dependencies(track), all);
    assert_eq!(
        session.print_dependencies(bystander),
        BTreeSet::from([bystander])
    );

    let mode = SendMode::default();
    route(
        &mut session,
        RoutingOp::SendMode {
            source: sender,
            target: fx,
            enabled: false,
            pre_fader: mode.pre_fader,
            pan_locked: mode.pan_locked,
        },
    );
    assert!(!session.print_dependencies(track).contains(&sender));
    session.execute(Command::Bypass(track, device)).unwrap();
    assert_eq!(session.print_dependencies(track), BTreeSet::from([track]));
}

#[test]
fn print_padding_covers_the_ticks_that_rounding_loses() {
    let mut session = Session::empty();
    // 588 ticks are one frame at 48 kHz.
    for (start, end, frames, padding) in [
        (0, 588, 1, 0),
        (293, 588 + 293, 1, 0),
        (293, 588 * 2 + 200, 2, 0),
        (294, 588 * 2 + 293, 1, 1),
        (0, 588 + 100, 1, 1),
    ] {
        let part = PrintPart {
            track: ChannelId::Track(0),
            clips: Vec::new(),
            span: Time::from_ticks(start)..Time::from_ticks(end),
            point: PrintPoint::Inserts,
            channels: 2,
        };
        let range = part.frames(RATE).unwrap();
        assert_eq!(
            (range.end - range.start, part.padding(RATE).unwrap()),
            (frames, padding),
            "{start}..{end}"
        );
    }
    add(
        &mut session,
        vec![source("late.wav", RATE, 48_000)],
        Time::from_ticks(u64::MAX - TICKS_PER_SECOND),
        NEW_TRACK,
    );
    let track = session.clips()[0].channel();
    assert_eq!(plan(&session, &[track]).unwrap_err(), EditError::ClipBounds);
    assert!(PrintPlan::tracks(&session, PrintKind::Freeze, &[track], RATE, Tail::Off).is_ok());
}
