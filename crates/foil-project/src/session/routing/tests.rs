use super::*;
use crate::{
    review::music::{ChannelProperty, MusicChangeKey, compare},
    session::{
        automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
        effects::MASTERING_LIMITER,
        fixtures::{add, source},
        midi::{
            CcInput, MidiClipInput, MidiEdit, MidiOp, MidiRecordMode, MidiRecordedPass, NoteInput,
        },
    },
};

fn unit() -> PluginState {
    PluginState::new(
        PluginKey::AudioUnit {
            component: AuKey::new(
                u32::from_be_bytes(*b"aufx"),
                u32::from_be_bytes(*b"dely"),
                u32::from_be_bytes(*b"appl"),
            ),
            version: 1,
        },
        "Delay",
        Arc::from([11, 13]),
    )
}

fn route(session: &mut Session, op: RoutingOp) -> Result<(), EditError> {
    session.execute(Command::Routing(RoutingEdit::new(session, op)))
}

#[test]
fn independent_inserts_and_shared_send_round_trip_in_undo_and_review() {
    let mut session = Session::empty();
    for _ in 0..2 {
        session.execute(Command::AddAudioTrack).unwrap();
    }
    let left = session.channels()[0].id();
    let right = session.channels()[1].id();
    for index in 0..2 {
        route(
            &mut session,
            RoutingOp::Insert {
                channel: left,
                index,
                unit: unit(),
            },
        )
        .unwrap();
    }
    let [first, second] = session.channel(left).unwrap().inserts().try_into().unwrap();
    assert_ne!(first, second);
    route(
        &mut session,
        RoutingOp::AddReturn {
            source: Some(left),
            unit: unit(),
        },
    )
    .unwrap();
    let fx = session.channels()[2].id();
    let send = Param::Send(right, fx);
    let pan = Param::SendPan(right, fx);
    route(
        &mut session,
        RoutingOp::Connect {
            source: right,
            target: fx,
        },
    )
    .unwrap();
    assert_eq!(session.value(send), Some(0.));
    assert_eq!(session.send_mode(right, fx), Some(SendMode::default()));
    let base = session.song_snapshot();
    let structure = session.structure_revision();
    session.execute(Command::Bypass(left, first)).unwrap();
    route(
        &mut session,
        RoutingOp::State {
            channel: left,
            device: first,
            state: Arc::from([41, 43]),
            own: Arc::default(),
            version: None,
        },
    )
    .unwrap();
    route(
        &mut session,
        RoutingOp::SendMode {
            source: right,
            target: fx,
            enabled: false,
            pre_fader: true,
            pan_locked: false,
        },
    )
    .unwrap();
    session
        .execute(Command::Set(send, SEND_SILENCE_DB))
        .unwrap();
    session.execute(Command::Set(pan, -35.)).unwrap();
    assert_eq!(session.structure_revision(), structure);
    route(
        &mut session,
        RoutingOp::Move {
            channel: left,
            device: first,
            index: 1,
        },
    )
    .unwrap();
    assert!(session.structure_revision() > structure);
    assert_eq!(session.channel(left).unwrap().inserts(), &[second, first]);
    assert!(session.bypassed(left, first));
    assert!(!session.bypassed(left, second));
    assert_eq!(session.plugin_state(second), Some(&unit()));
    assert!(send.is_silent_send(session.value(send).unwrap()));
    assert_eq!(session.reset_value(send), Some(0.));
    assert_eq!(session.reset_value(pan), Some(0.));
    assert_eq!(session.value(Param::Send(left, fx)), Some(0.));
    let changed = session.song_snapshot();
    let changes = compare(&base, &changed);
    for (id, property) in [
        (left, ChannelProperty::InsertOrder(first)),
        (left, ChannelProperty::InsertBypass(first)),
        (left, ChannelProperty::InsertState(first)),
        (right, ChannelProperty::Value(send)),
        (right, ChannelProperty::Value(pan)),
        (right, ChannelProperty::SendMode(fx)),
    ] {
        assert!(
            changes
                .iter()
                .any(|row| row.key() == MusicChangeKey::Channel(id, property))
        );
    }
    assert!(!format!("{:?}", session.plugin_state(first)).contains("41, 43"));

    for _ in 0..6 {
        session.execute(Command::Undo).unwrap();
    }
    assert!(base.matches(&session));
    assert!(compare(&base, &session.song_snapshot()).is_empty());
    for _ in 0..6 {
        session.execute(Command::Redo).unwrap();
    }
    assert!(changed.matches(&session));

    let return_device = session.channel(fx).unwrap().inserts()[0];
    session.execute(Command::Bypass(fx, return_device)).unwrap();
    session.execute(Command::Mute(fx)).unwrap();
    session.execute(Command::Set(Param::Gain(fx), -4.)).unwrap();
    let with_return = session.song_snapshot();
    route(&mut session, RoutingOp::RemoveReturn(fx)).unwrap();
    assert!(session.channel(fx).is_none());
    assert!(!session.bypassed(fx, return_device));
    assert!(!session.muted(fx));
    assert_eq!(session.value(Param::Gain(fx)), None);
    assert!(session.plugin_state(return_device).is_none());
    assert_eq!(session.value(send), None);
    assert_eq!(session.value(pan), None);
    assert!(session.channel(left).unwrap().sends().is_empty());
    assert!(session.channel(right).unwrap().sends().is_empty());
    session.execute(Command::Undo).unwrap();
    assert!(with_return.matches(&session));
    session.execute(Command::Redo).unwrap();
    assert!(session.channel(fx).is_none());
}

#[test]
fn stale_unsupported_and_noop_edits_do_not_touch_history_or_state() {
    let mut session = Session::empty();
    let master = ChannelId::Master;
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    let op = || RoutingOp::AddReturn {
        source: Some(track),
        unit: unit(),
    };
    let stale = RoutingEdit::new(&session, op());
    route(&mut session, op()).unwrap();
    let fx = session.channels()[1].id();
    let insert = session.channel(fx).unwrap().inserts()[0];
    let base = session.song_snapshot();
    let stamp = (
        session.revision(),
        session.structure_revision(),
        session.history().head(),
    );
    assert_eq!(
        session.execute(Command::Routing(stale)),
        Err(EditError::StaleRouting)
    );
    let other = Session::empty();
    assert_eq!(
        session.execute(Command::Routing(RoutingEdit::new(&other, op()))),
        Err(EditError::StaleRouting)
    );
    for (op, error) in [
        (
            RoutingOp::Connect {
                source: track,
                target: fx,
            },
            EditError::DuplicateSend,
        ),
        (
            RoutingOp::Connect {
                source: fx,
                target: fx,
            },
            EditError::InvalidSend,
        ),
        (
            RoutingOp::Connect {
                source: track,
                target: master,
            },
            EditError::InvalidSend,
        ),
        (
            RoutingOp::AddReturn {
                source: Some(master),
                unit: unit(),
            },
            EditError::InvalidSend,
        ),
        (
            RoutingOp::RemoveReturn(track),
            EditError::RoutingChannel(track),
        ),
        (
            RoutingOp::Insert {
                channel: fx,
                index: 2,
                unit: unit(),
            },
            EditError::RoutingIndex,
        ),
        (
            RoutingOp::Remove {
                channel: track,
                device: insert,
            },
            EditError::RoutingDevice,
        ),
    ] {
        assert_eq!(route(&mut session, op), Err(error));
    }
    for command in [
        Command::Set(Param::Send(track, fx), f32::NEG_INFINITY),
        Command::Set(Param::Send(track, fx), f32::NAN),
        Command::Set(Param::Send(track, fx), 10.1),
        Command::Set(Param::SendPan(track, fx), 0.5),
    ] {
        assert_eq!(session.execute(command), Err(EditError::Invalid));
    }
    for op in [
        RoutingOp::Move {
            channel: fx,
            device: insert,
            index: 0,
        },
        RoutingOp::State {
            channel: fx,
            device: insert,
            state: Arc::clone(unit().state()),
            own: Arc::default(),
            version: None,
        },
        RoutingOp::SendMode {
            source: track,
            target: fx,
            enabled: true,
            pre_fader: false,
            pan_locked: true,
        },
    ] {
        route(&mut session, op).unwrap();
    }
    assert!(base.matches(&session));
    assert_eq!(
        stamp,
        (
            session.revision(),
            session.structure_revision(),
            session.history().head()
        )
    );
    route(
        &mut session,
        RoutingOp::Disconnect {
            source: track,
            target: fx,
        },
    )
    .unwrap();
    assert_eq!(session.reset_value(Param::Send(track, fx)), None);
    assert_eq!(
        route(
            &mut session,
            RoutingOp::Disconnect {
                source: track,
                target: fx
            }
        ),
        Err(EditError::MissingSend)
    );
    session.execute(Command::Undo).unwrap();
    assert!(base.matches(&session));
}

#[test]
fn imports_and_midi_insert_before_fx_without_consuming_source_or_return_slots() {
    let mut session = Session::empty();
    route(
        &mut session,
        RoutingOp::AddReturn {
            source: None,
            unit: unit(),
        },
    )
    .unwrap();
    let first_fx = session.channels()[0].id();
    for _ in 0..MAX_SOURCE_TRACKS - 2 {
        session.execute(Command::AddAudioTrack).unwrap();
    }
    let before = session.song_snapshot();
    add(
        &mut session,
        vec![source("test.wav", 48_000, 480)],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let midi = MidiEdit::new(
        &session,
        vec![MidiOp::AddTrack {
            name: "Instrument".into(),
            clips: Vec::new(),
        }],
    );
    session.execute(Command::Midi(midi)).unwrap();
    assert!(session.channels()[MAX_SOURCE_TRACKS - 2].is_audio_track());
    assert!(session.channels()[MAX_SOURCE_TRACKS - 1].is_instrument());
    assert_eq!(session.channels()[MAX_SOURCE_TRACKS].id(), first_fx);
    assert_eq!(session.channels().last().unwrap().id(), ChannelId::Master);
    assert!(matches!(
        session.execute(Command::AddAudioTrack),
        Err(EditError::TrackLimit { .. })
    ));
    session.execute(Command::Undo).unwrap();
    session.execute(Command::Undo).unwrap();
    assert!(before.matches(&session));
    session.execute(Command::Redo).unwrap();
    session.execute(Command::Redo).unwrap();
    for _ in 1..MAX_FX_RETURNS {
        route(
            &mut session,
            RoutingOp::AddReturn {
                source: None,
                unit: unit(),
            },
        )
        .unwrap();
    }
    assert_eq!(
        route(
            &mut session,
            RoutingOp::AddReturn {
                source: None,
                unit: unit()
            }
        ),
        Err(EditError::ReturnLimit(MAX_FX_RETURNS))
    );
    assert_eq!(session.channels()[MAX_SOURCE_TRACKS].id(), first_fx);
}

fn synth(version: u32, state: Arc<[u8]>) -> PluginState {
    PluginState::new(
        PluginKey::AudioUnit {
            component: AuKey::new(
                u32::from_be_bytes(*b"aumu"),
                u32::from_be_bytes(*b"samp"),
                u32::from_be_bytes(*b"appl"),
            ),
            version,
        },
        "Sampler",
        state,
    )
}

fn piano_track(session: &mut Session) -> ChannelId {
    let track_index = session.source_count();
    let edit = MidiEdit::new(
        session,
        vec![MidiOp::AddTrack {
            name: "Keyboard".into(),
            clips: vec![MidiClipInput::new(
                "Phrase",
                0,
                MIDI_PPQ,
                vec![NoteInput::new(0, 60, 0, 240, 96)],
                vec![CcInput::new(0, 64, 0, 127)],
            )],
        }],
    );
    session.execute(Command::Midi(edit)).unwrap();
    session.channels()[track_index].id()
}

fn set_instrument(
    session: &mut Session,
    channel: ChannelId,
    unit: Option<PluginState>,
) -> Result<(), EditError> {
    route(session, RoutingOp::SetInstrument { channel, unit })
}

#[test]
fn au_instrument_replacement_and_state_undo_preserve_track_content() {
    let mut session = Session::empty();
    let track = piano_track(&mut session);
    let take = MidiEdit::new(
        &session,
        vec![MidiOp::Record {
            track,
            mode: MidiRecordMode::Takes,
            pass: MidiRecordedPass::new(
                MIDI_PPQ,
                MIDI_PPQ,
                vec![NoteInput::new(0, 62, 0, 240, 80)],
                vec![],
            )
            .with_activation(false),
        }],
    );
    session.execute(Command::Midi(take)).unwrap();
    route(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: unit(),
        },
    )
    .unwrap();
    route(
        &mut session,
        RoutingOp::AddReturn {
            source: Some(track),
            unit: unit(),
        },
    )
    .unwrap();
    let ret = session.channels()[1].id();
    session
        .execute(Command::Set(Param::Send(track, ret), -12.))
        .unwrap();
    let automation = AutomationEdit::new(
        &session,
        Param::Gain(track),
        AutomationOp::Insert(AutomationPoint::new(0, -8., Interpolation::Linear)),
    );
    session.execute(Command::Automation(automation)).unwrap();

    let piano = session.song_snapshot();
    let structure = session.structure_revision();
    let first = synth(1, Arc::from([1, 2]));
    set_instrument(&mut session, track, Some(first.clone())).unwrap();
    let channel = session.channel(track).unwrap();
    assert_eq!(channel.instrument(), Some("Sampler"));
    let device = channel.instrument_device().unwrap();
    assert_eq!(session.plugin_state(device), Some(&first));
    assert!(!channel.inserts().contains(&device));
    assert!(session.structure_revision() > structure);
    let installed = session.song_snapshot();
    let rows = compare(&piano, &installed);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].key(),
        MusicChangeKey::Channel(track, ChannelProperty::Instrument)
    );

    let structure = session.structure_revision();
    let state = Arc::<[u8]>::from([3, 4]);
    route(
        &mut session,
        RoutingOp::State {
            channel: track,
            device,
            state: Arc::clone(&state),
            own: Arc::default(),
            version: None,
        },
    )
    .unwrap();
    assert_eq!(session.structure_revision(), structure);
    assert_eq!(
        session.channel(track).unwrap().instrument_device(),
        Some(device)
    );
    assert_eq!(session.plugin_state(device).unwrap().state(), &state);
    assert!(matches!(
        session.history().past().last(),
        Some(Edit::Routing(delta)) if delta.is_instrument_state()
    ));
    let edited = session.song_snapshot();

    let stamp = (session.revision(), session.history().head());
    route(
        &mut session,
        RoutingOp::State {
            channel: track,
            device,
            state: Arc::clone(&state),
            own: Arc::default(),
            version: None,
        },
    )
    .unwrap();
    set_instrument(
        &mut session,
        track,
        Some(PluginState::new(
            first.key().clone(),
            "Sampler (renamed)",
            Arc::clone(&state),
        )),
    )
    .unwrap();
    assert_eq!(stamp, (session.revision(), session.history().head()));

    set_instrument(&mut session, track, Some(synth(2, state))).unwrap();
    let new = session.channel(track).unwrap().instrument_device().unwrap();
    assert_ne!(device, new);
    assert!(session.plugin_state(device).is_none());
    let replacement = session.song_snapshot();
    set_instrument(&mut session, track, None).unwrap();
    assert!(piano.matches(&session));
    assert!(session.plugin_state(new).is_none());
    let stamp = (session.revision(), session.history().head());
    set_instrument(&mut session, track, None).unwrap();
    assert_eq!(stamp, (session.revision(), session.history().head()));
    for snapshot in [&replacement, &edited, &installed, &piano] {
        session.execute(Command::Undo).unwrap();
        assert!(snapshot.matches(&session));
    }
    for snapshot in [&installed, &edited, &replacement, &piano] {
        session.execute(Command::Redo).unwrap();
        assert!(snapshot.matches(&session));
    }
}

#[test]
fn au_instrument_rejects_noninstrument_targets_invalid_units_and_insert_commands() {
    let mut session = Session::empty();
    let track = piano_track(&mut session);
    let other_track = piano_track(&mut session);
    session.execute(Command::AddAudioTrack).unwrap();
    let audio = session.channels()[2].id();
    route(
        &mut session,
        RoutingOp::AddReturn {
            source: None,
            unit: unit(),
        },
    )
    .unwrap();
    let ret = session.channels()[3].id();
    let empty_synth = || synth(1, Arc::from([]));
    let stale = RoutingEdit::new(
        &session,
        RoutingOp::SetInstrument {
            channel: track,
            unit: Some(empty_synth()),
        },
    );
    set_instrument(&mut session, track, Some(empty_synth())).unwrap();
    let device = session.channel(track).unwrap().instrument_device().unwrap();
    let stamp = (session.revision(), session.history().head());
    assert_eq!(
        session.execute(Command::Routing(stale)),
        Err(EditError::StaleRouting)
    );
    for channel in [audio, ret, ChannelId::Master] {
        for unit in [None, Some(empty_synth())] {
            assert_eq!(
                set_instrument(&mut session, channel, unit),
                Err(EditError::RoutingChannel(channel))
            );
        }
    }
    assert_eq!(
        set_instrument(&mut session, track, Some(unit())),
        Err(EditError::InvalidPlugin)
    );
    let oversized: Arc<[u8]> = vec![0; MAX_PLUGIN_STATE_BYTES + 1].into();
    for op in [
        RoutingOp::SetInstrument {
            channel: track,
            unit: Some(synth(1, Arc::clone(&oversized))),
        },
        RoutingOp::State {
            channel: track,
            device,
            state: oversized,
            own: Arc::default(),
            version: None,
        },
    ] {
        assert_eq!(route(&mut session, op), Err(EditError::PluginStateSize));
    }
    for op in [
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: empty_synth(),
        },
        RoutingOp::AddReturn {
            source: None,
            unit: empty_synth(),
        },
    ] {
        assert_eq!(route(&mut session, op), Err(EditError::InvalidPlugin));
    }
    for op in [
        RoutingOp::Move {
            channel: track,
            device,
            index: 0,
        },
        RoutingOp::Remove {
            channel: track,
            device,
        },
        RoutingOp::State {
            channel: other_track,
            device,
            state: Arc::from([5]),
            own: Arc::default(),
            version: None,
        },
    ] {
        assert_eq!(route(&mut session, op), Err(EditError::RoutingDevice));
    }
    assert_eq!(
        session.execute(Command::Bypass(track, device)),
        Err(EditError::Invalid)
    );
    assert_eq!(stamp, (session.revision(), session.history().head()));

    session.execute(Command::BypassAllInserts).unwrap();
    assert!(!session.bypassed(track, device));
    let effect = session.channel(ret).unwrap().inserts()[0];
    assert!(session.bypassed(ret, effect));
}

fn audio_tracks<const N: usize>(session: &mut Session) -> [ChannelId; N] {
    for _ in 0..N {
        session.execute(Command::AddAudioTrack).unwrap();
    }
    std::array::from_fn(|ix| session.channels()[ix].id())
}

fn add_group(session: &mut Session, name: &str, members: &[ChannelId]) -> ChannelId {
    route(
        session,
        RoutingOp::AddGroup {
            name: name.into(),
            members: members.to_vec(),
        },
    )
    .unwrap();
    session
        .channels()
        .iter()
        .find(|channel| channel.name() == name)
        .unwrap()
        .id()
}

fn add_return(session: &mut Session, source: Option<ChannelId>) -> ChannelId {
    route(
        session,
        RoutingOp::AddReturn {
            source,
            unit: unit(),
        },
    )
    .unwrap();
    session.channels()[session.channels().len() - 2].id()
}

fn output(session: &Session, channel: ChannelId) -> ChannelId {
    session.channel(channel).unwrap().output()
}

fn set_output(
    session: &mut Session,
    channel: ChannelId,
    output: ChannelId,
) -> Result<(), EditError> {
    route(session, RoutingOp::SetOutput { channel, output })
}

#[test]
fn groups_sit_before_returns_and_take_the_members_common_output() {
    let mut session = Session::empty();
    let [a, b, c] = audio_tracks(&mut session);
    let room = add_return(&mut session, Some(a));
    let base = session.song_snapshot();
    let drums = add_group(&mut session, "Drums", &[a, b]);
    let order: Vec<_> = session.channels().iter().map(Channel::id).collect();
    assert_eq!(order, [a, b, c, drums, room, ChannelId::Master]);
    assert_eq!(output(&session, a), drums);
    assert_eq!(output(&session, b), drums);
    assert_eq!(output(&session, c), ChannelId::Master);
    assert_eq!(output(&session, drums), ChannelId::Master);
    assert_eq!(session.value(Param::Gain(drums)), Some(0.));
    assert_eq!(session.value(Param::Pan(drums)), Some(0.));

    let inner = add_group(&mut session, "Kit", &[a, b]);
    assert_eq!(output(&session, inner), drums);
    assert_eq!(output(&session, a), inner);
    let mixed = add_group(&mut session, "Mixed", &[a, c]);
    assert_eq!(output(&session, mixed), ChannelId::Master);

    for _ in 0..3 {
        session.execute(Command::Undo).unwrap();
    }
    assert!(base.matches(&session));
}

#[test]
fn removing_a_group_moves_its_inputs_up_and_leaves_sidechains_dangling() {
    let mut session = Session::empty();
    let [a, b] = audio_tracks(&mut session);
    let inner = add_group(&mut session, "Inner", &[a]);
    let outer = add_group(&mut session, "Outer", &[inner]);
    let room = add_return(&mut session, Some(inner));
    route(
        &mut session,
        RoutingOp::Insert {
            channel: b,
            index: 0,
            unit: unit().with_sidechain(Some(inner)),
        },
    )
    .unwrap();
    let keyed = session.channel(b).unwrap().inserts()[0];
    route(
        &mut session,
        RoutingOp::Insert {
            channel: inner,
            index: 0,
            unit: unit(),
        },
    )
    .unwrap();
    let device = session.channel(inner).unwrap().inserts()[0];
    session.execute(Command::Bypass(inner, device)).unwrap();
    session.execute(Command::Mute(inner)).unwrap();
    session.execute(Command::Solo(inner)).unwrap();
    session
        .execute(Command::Set(Param::Gain(inner), -3.))
        .unwrap();
    let curve = AutomationPoint::new(0, -6., Interpolation::Linear);
    let edit = AutomationEdit::new(&session, Param::Gain(inner), AutomationOp::Insert(curve));
    session.execute(Command::Automation(edit)).unwrap();
    let grouped = session.song_snapshot();

    route(&mut session, RoutingOp::RemoveGroup(inner)).unwrap();
    assert!(session.channel(inner).is_none());
    assert_eq!(output(&session, a), outer);
    assert_eq!(session.value(Param::Gain(inner)), None);
    assert_eq!(session.value(Param::Send(inner, room)), None);
    assert!(session.send_mode(inner, room).is_none());
    assert!(session.envelope(Param::Gain(inner)).is_none());
    assert!(session.plugin_state(device).is_none());
    assert!(!session.muted(inner) && !session.solo(inner) && !session.bypassed(inner, device));
    assert_eq!(
        session.plugin_state(keyed).unwrap().sidechain(),
        Some(inner)
    );
    session.execute(Command::Undo).unwrap();
    assert!(grouped.matches(&session));
}

#[test]
fn routing_that_would_feed_back_is_refused_without_an_edit() {
    let mut session = Session::empty();
    let [t] = audio_tracks(&mut session);
    let inner = add_group(&mut session, "Inner", &[t]);
    let outer = add_group(&mut session, "Outer", &[inner]);
    let room = add_return(&mut session, None);
    set_output(&mut session, room, inner).unwrap();
    let base = session.song_snapshot();
    let stamp = (session.revision(), session.history().head());
    for op in [
        RoutingOp::SetOutput {
            channel: outer,
            output: inner,
        },
        RoutingOp::SetOutput {
            channel: inner,
            output: inner,
        },
        RoutingOp::Connect {
            source: outer,
            target: room,
        },
        RoutingOp::Connect {
            source: inner,
            target: room,
        },
        RoutingOp::Insert {
            channel: t,
            index: 0,
            unit: unit().with_sidechain(Some(outer)),
        },
    ] {
        assert_eq!(route(&mut session, op), Err(EditError::RoutingCycle));
    }
    assert!(base.matches(&session));
    assert_eq!(stamp, (session.revision(), session.history().head()));
    assert!(session.can_route(t, outer));
    assert!(!session.can_route(outer, inner));
    assert!(session.can_route(outer, ChannelId::Master));
    assert!(!session.can_route(ChannelId::Master, outer));
}

#[test]
fn group_edits_reject_bad_names_outputs_members_and_limits() {
    let mut session = Session::empty();
    let [a] = audio_tracks(&mut session);
    let room = add_return(&mut session, None);
    let add = |name: &str, members: Vec<ChannelId>| RoutingOp::AddGroup {
        name: name.into(),
        members,
    };
    for (op, error) in [
        (add("", vec![a]), EditError::Invalid),
        (add(" A", vec![a]), EditError::Invalid),
        (add("A", vec![a, a]), EditError::Invalid),
        (
            add("A", vec![ChannelId::Master]),
            EditError::RoutingChannel(ChannelId::Master),
        ),
        (RoutingOp::RemoveGroup(a), EditError::RoutingChannel(a)),
    ] {
        assert_eq!(route(&mut session, op), Err(error));
    }
    for output in [room, ChannelId::Group(Uuid::new_v4())] {
        assert_eq!(
            set_output(&mut session, a, output),
            Err(EditError::InvalidOutput)
        );
    }
    assert_eq!(
        set_output(&mut session, ChannelId::Master, ChannelId::Master),
        Err(EditError::InvalidOutput)
    );

    let group = add_group(&mut session, "Group", &[]);
    let revision = session.revision();
    set_output(&mut session, a, ChannelId::Master).unwrap();
    route(
        &mut session,
        RoutingOp::RenameGroup {
            channel: group,
            name: "Group".into(),
        },
    )
    .unwrap();
    assert_eq!(session.revision(), revision);
    for _ in 1..MAX_GROUPS {
        route(&mut session, add("Group", Vec::new())).unwrap();
    }
    assert_eq!(
        route(&mut session, add("Group", Vec::new())),
        Err(EditError::GroupLimit(64))
    );
}

#[test]
fn solo_follows_the_output_path_and_never_silences_groups() {
    let mut session = Session::empty();
    let [a, b] = audio_tracks(&mut session);
    let inner = add_group(&mut session, "Inner", &[a]);
    let outer = add_group(&mut session, "Outer", &[inner]);
    let room = add_return(&mut session, None);

    session.execute(Command::Solo(outer)).unwrap();
    assert!(session.has_solo());
    assert!(session.is_audible(a));
    assert!(!session.is_audible(b));
    assert!(session.is_audible(inner));
    assert!(session.is_audible(room));
    session.execute(Command::Mute(outer)).unwrap();
    assert!(!session.is_audible(a));
    assert!(session.source_audible(a));
    session.execute(Command::Mute(outer)).unwrap();

    session.execute(Command::ClearSolo).unwrap();
    assert!(!session.solo(outer));
    session.execute(Command::Solo(a)).unwrap();
    assert!(session.is_audible(a) && session.is_audible(inner) && session.is_audible(outer));
    assert!(!session.is_audible(b));
}

#[test]
fn a_channel_is_silenced_by_its_groups_and_by_solo_elsewhere() {
    let mut session = Session::empty();
    let [a, b, c] = audio_tracks(&mut session);
    let inner = add_group(&mut session, "Inner", &[a, b]);
    let outer = add_group(&mut session, "Outer", &[inner]);
    let room = add_return(&mut session, Some(c));
    let wet = add_group(&mut session, "Wet", &[room]);
    let all = [a, b, c, inner, outer, room, wet, ChannelId::Master];
    let mut check = |commands: &[Command], expected: &[ChannelId]| {
        for command in commands {
            session.execute(command.clone()).unwrap();
        }
        let silenced: Vec<_> = all.into_iter().filter(|&id| session.silenced(id)).collect();
        assert_eq!(silenced, expected, "{commands:?}");
        for _ in commands {
            session.execute(Command::Undo).unwrap();
        }
    };
    use Command::{Mute, Solo};
    check(&[], &[]);
    check(&[Mute(a)], &[a]);
    check(&[Mute(outer)], &[a, b, inner, outer]);
    check(&[Mute(ChannelId::Master)], &[ChannelId::Master]);
    check(&[Mute(wet)], &[room, wet]);
    // Solo leaves a return open, but not the group it plays into.
    check(&[Solo(a)], &[b, c, wet]);
    check(&[Solo(c)], &[a, b, inner, outer, wet]);
    check(&[Solo(inner)], &[c, wet]);
    check(&[Solo(outer)], &[c, wet]);
    check(&[Mute(b), Solo(inner)], &[b, c, wet]);
    // Solo lifts the mutes on its way, and only there.
    for muted in [a, inner, outer, room, wet, ChannelId::Master] {
        check(&[Mute(muted), Solo(a)], &[b, c, wet]);
    }
    check(&[Mute(inner), Solo(outer)], &[a, b, c, inner, wet]);
}

#[test]
fn muting_what_solo_holds_open_ends_those_solos() {
    let mut session = Session::empty();
    let [a, b, c] = audio_tracks(&mut session);
    let bus = add_group(&mut session, "Bus", &[a, b]);
    let room = add_return(&mut session, None);
    let master = ChannelId::Master;
    use Command::{Mute, Redo, Solo, Undo};
    // A mute that solo had lifted takes hold again instead of being switched off.
    for lifted in [false, true] {
        for (muted, solos) in [(a, vec![c]), (bus, vec![c]), (master, vec![])] {
            if lifted {
                session.execute(Mute(muted)).unwrap();
            }
            session.execute(Solo(a)).unwrap();
            session.execute(Solo(c)).unwrap();
            assert!(!session.silenced(muted));

            session.execute(Mute(muted)).unwrap();
            assert!(session.muted(muted) && session.silenced(muted));
            assert_eq!(session.soloed(), solos);
            session.execute(Undo).unwrap();
            assert_eq!(session.muted(muted), lifted);
            assert_eq!(session.soloed(), [a, c]);
            session.execute(Redo).unwrap();
            assert!(session.muted(muted));
            assert_eq!(session.soloed(), solos);

            for _ in 0..3 + usize::from(lifted) {
                session.execute(Undo).unwrap();
            }
            assert!(!session.muted(muted) && !session.has_solo());
        }
    }

    // Solo keeps returns open, so their mute waits for its end. Pressing again changes nothing.
    session.execute(Solo(a)).unwrap();
    for _ in 0..2 {
        session.execute(Mute(room)).unwrap();
        assert!(session.muted(room) && !session.silenced(room) && session.solo(a));
    }
    session.execute(Solo(a)).unwrap();
    assert!(session.silenced(room));
}

/// Presses of M and S, each with the channels whose button is lit after it and the soloed ones.
type Presses<'a> = &'a [(Command, &'a [ChannelId], &'a [ChannelId])];

/// Checks `session` after every press and again while undoing them.
fn assert_presses(
    session: &mut Session,
    channels: &[ChannelId],
    lit: fn(&Session, ChannelId) -> bool,
    presses: Presses,
) {
    let check = |session: &Session, step: usize| {
        let (_, expected, soloed) = presses[step];
        let channels = channels.iter().copied();
        let now: Vec<_> = channels.filter(|&id| lit(session, id)).collect();
        assert_eq!(now, expected, "step {step} of {presses:?}");
        assert_eq!(session.soloed(), soloed, "step {step} of {presses:?}");
    };
    let edits = session.history().past().len();
    for (step, (press, ..)) in presses.iter().enumerate() {
        session.execute(press.clone()).unwrap();
        check(session, step);
    }
    assert_eq!(session.history().past().len(), edits + presses.len());
    for step in (0..presses.len()).rev() {
        check(session, step);
        session.execute(Command::Undo).unwrap();
    }
    assert!(session.mix.muted.is_empty() && session.mix.solo.is_empty());
    assert!(session.mix.open.is_empty() && session.mix.safe_switched.is_empty());
}

/// What is lit after each press follows Studio Pro 8.1.1.
#[test]
fn solo_safe_keeps_a_channel_open_but_not_its_group() {
    let mut session = Session::empty();
    let [a, b, c, d] = audio_tracks(&mut session);
    let bus = add_group(&mut session, "Bus", &[a, b]);
    let room = add_return(&mut session, Some(a));
    let all = [a, b, c, d, bus, room];
    use Command::{Mute, Solo, SoloSafe};
    let cases: [Presses; 8] = [
        &[
            (SoloSafe(a), &[], &[]),
            (Solo(d), &[a, d, room], &[d]),
            (SoloSafe(a), &[d, room], &[d]),
        ],
        // Solo lifts the mute of a safe channel.
        &[
            (SoloSafe(a), &[], &[]),
            (Mute(a), &[], &[]),
            (Solo(d), &[a, d, room], &[d]),
        ],
        // A soloed channel leaves the solo when it becomes safe, and does not come back.
        &[
            (Solo(d), &[d, room], &[d]),
            (SoloSafe(d), &[], &[]),
            (SoloSafe(d), &[], &[]),
        ],
        &[
            (Solo(bus), &[a, b, bus, room], &[bus]),
            (SoloSafe(a), &[a, b, bus, room], &[b]),
            (SoloSafe(a), &[b, bus, room], &[b]),
        ],
        // A safe group does not open its members, and leaves their solos alone.
        &[(SoloSafe(bus), &[], &[]), (Solo(d), &[d, bus, room], &[d])],
        &[
            (Solo(a), &[a, bus, room], &[a]),
            (SoloSafe(bus), &[a, bus, room], &[a]),
        ],
        // A return starts safe. Without that, solo silences it like any other channel.
        &[
            (SoloSafe(room), &[], &[]),
            (Solo(a), &[a, bus], &[a]),
            (Solo(room), &[a, bus, room], &[a, room]),
        ],
        &[
            (Solo(room), &[room], &[room]),
            (SoloSafe(room), &[room], &[room]),
            (Solo(room), &[], &[]),
        ],
    ];
    for presses in cases {
        assert_presses(&mut session, &all, Session::heard_in_solo, presses);
    }
    assert_eq!(
        session.execute(SoloSafe(ChannelId::Master)),
        Err(EditError::Invalid)
    );
    assert!(!session.solo_safe(ChannelId::Master));
}

/// The presses and what is lit after each follow Studio Pro 8.1.1.
#[test]
fn pressing_s_takes_what_is_heard_out_of_the_solo() {
    let mut session = Session::empty();
    let [a, b, c, d] = audio_tracks(&mut session);
    let inner = add_group(&mut session, "Inner", &[a, b]);
    let outer = add_group(&mut session, "Outer", &[inner, c]);
    let all = [a, b, c, d, inner, outer];
    use Command::{Mute, Solo};
    let cases: [Presses; 5] = [
        // A group lit by a member takes its members out.
        &[
            (Solo(a), &[a, inner, outer], &[a]),
            (Solo(d), &[a, d, inner, outer], &[a, d]),
            (Solo(inner), &[d], &[d]),
            (Solo(inner), &[a, b, d, inner, outer], &[d, inner]),
            // A member leaves the solo of its group alone, and the last one ends it.
            (Solo(a), &[b, d, inner, outer], &[b, d]),
            (Solo(b), &[d], &[d]),
        ],
        // A muted member can join, and is muted again when it leaves.
        &[
            (Solo(inner), &[a, b, inner, outer], &[inner]),
            (Mute(a), &[b, inner, outer], &[inner]),
            (Solo(a), &[a, b, inner, outer], &[a, inner]),
            (Solo(b), &[a, inner, outer], &[a]),
            (Solo(a), &[], &[]),
        ],
        // Muted members do not take over the solo.
        &[
            (Mute(a), &[], &[]),
            (Solo(inner), &[b, inner, outer], &[inner]),
            (Solo(b), &[], &[]),
        ],
        &[
            (Solo(outer), &[a, b, c, inner, outer], &[outer]),
            (Solo(a), &[b, c, inner, outer], &[b, c]),
        ],
        &[
            (Solo(outer), &[a, b, c, inner, outer], &[outer]),
            (Solo(c), &[a, b, inner, outer], &[inner]),
        ],
    ];
    for presses in cases {
        assert_presses(&mut session, &all, Session::heard_in_solo, presses);
    }
}

/// What S and M show after each press follows Studio Pro 8.1.1. A channel that lights neither is
/// heard only through its sends.
#[test]
fn returns_and_master_solo_too() {
    let mut session = Session::empty();
    let [a, b, c, d] = audio_tracks(&mut session);
    let bus = add_group(&mut session, "Bus", &[a, b]);
    let room = add_return(&mut session, Some(a));
    let connect = |session: &mut Session, source| {
        let target = room;
        route(session, RoutingOp::Connect { source, target }).unwrap();
    };
    connect(&mut session, c);
    let master = ChannelId::Master;
    let all = [a, b, c, d, bus, room, master];
    use Command::{Mute, Solo};
    let heard: [Presses; 6] = [
        &[
            (Solo(room), &[room, master], &[room]),
            (Solo(b), &[b, bus, room, master], &[b, room]),
            (Solo(room), &[b, bus, room, master], &[b]),
            (Solo(b), &[], &[]),
        ],
        // A channel that feeds the return can be muted, and joins the solo when it is opened.
        &[
            (Solo(room), &[room, master], &[room]),
            (Mute(a), &[room, master], &[room]),
            (Mute(a), &[a, bus, room, master], &[a, room]),
            (Mute(room), &[a, bus, room, master], &[a]),
        ],
        // Master solos what is heard and ends every solo.
        &[
            (Mute(d), &[], &[]),
            (Solo(master), &[a, b, c, bus, room, master], &[c, bus, room]),
            (Solo(c), &[a, b, bus, room, master], &[bus, room]),
            (Solo(master), &[], &[]),
        ],
        &[
            (Solo(a), &[a, bus, room, master], &[a]),
            (Solo(master), &[], &[]),
        ],
        &[
            (Solo(room), &[room, master], &[room]),
            (Mute(master), &[], &[]),
        ],
        &[
            (Mute(bus), &[], &[]),
            (Solo(master), &[c, d, room, master], &[c, d, room]),
        ],
    ];
    for presses in heard {
        assert_presses(&mut session, &all, Session::heard_in_solo, presses);
    }
    let silenced: [Presses; 3] = [
        &[
            (Solo(room), &[b, d, bus], &[room]),
            (Solo(b), &[d], &[b, room]),
            (Solo(room), &[a, c, d], &[b]),
        ],
        &[
            (Solo(room), &[b, d, bus], &[room]),
            (Mute(a), &[a, b, d, bus], &[room]),
            (Mute(a), &[b, d], &[a, room]),
            (Mute(room), &[b, c, d], &[a]),
        ],
        &[
            (Mute(d), &[d], &[]),
            (Solo(master), &[d], &[c, bus, room]),
            (Solo(c), &[d], &[bus, room]),
        ],
    ];
    for presses in silenced {
        assert_presses(&mut session, &all, Session::silenced, presses);
    }

    // What plays into a sending group is heard there, but the group goes nowhere else.
    connect(&mut session, bus);
    session.execute(Solo(room)).unwrap();
    assert!(session.heard_in_solo(a) && session.heard_in_solo(b));
    assert!(session.send_only(bus) && session.send_only(c));
    assert!(
        [a, b, c, bus, room]
            .iter()
            .all(|&id| session.is_audible(id))
    );
    let mode = RoutingOp::SendMode {
        source: c,
        target: room,
        enabled: false,
        pre_fader: false,
        pan_locked: false,
    };
    route(&mut session, mode).unwrap();
    assert!(session.silenced(c));
    session.execute(Solo(room)).unwrap();

    // Soloing its group solos the return as well.
    let wet = add_group(&mut session, "Wet", &[room]);
    session.execute(Solo(wet)).unwrap();
    assert!(session.send_only(bus) && session.heard_in_solo(room));
    session.execute(Solo(room)).unwrap();
    assert!(!session.has_solo());

    // While something else is soloed, a return is open already and its S has nothing to change.
    session.execute(Solo(d)).unwrap();
    let edits = session.history().past().len();
    session.execute(Solo(room)).unwrap();
    assert_eq!(session.history().past().len(), edits);
    session.execute(Solo(d)).unwrap();

    session.execute(Solo(room)).unwrap();
    route(&mut session, RoutingOp::RemoveReturn(room)).unwrap();
    assert!(!session.has_solo());
}

/// The presses and what is lit after each follow Studio Pro 8.1.1.
#[test]
fn pressing_m_opens_what_is_silenced_and_mutes_what_is_heard() {
    let mut session = Session::empty();
    let [a, b, c, d] = audio_tracks(&mut session);
    let inner = add_group(&mut session, "Inner", &[a, b]);
    let outer = add_group(&mut session, "Outer", &[inner]);
    let room = add_return(&mut session, None);
    let all = [a, b, c, d, inner, outer, room];
    use Command::{Mute, Solo};
    let cases: [Presses; 9] = [
        // A silenced channel joins the solo and loses its own mute.
        &[
            (Mute(b), &[b], &[]),
            (Solo(a), &[b, c, d], &[a]),
            (Mute(b), &[c, d], &[a, b]),
            (Solo(a), &[a, c, d], &[b]),
            (Solo(b), &[], &[]),
        ],
        &[
            (Solo(d), &[a, b, c, inner, outer], &[d]),
            (Mute(inner), &[c], &[d, inner]),
            (Mute(a), &[a, c], &[d, inner]),
            (Mute(a), &[c], &[d, inner]),
            (Solo(d), &[c, d], &[inner]),
        ],
        // Muting all that a soloed group plays ends its solo.
        &[
            (Solo(inner), &[c, d], &[inner]),
            (Mute(a), &[a, c, d], &[inner]),
            (Mute(b), &[a, b], &[]),
            (Mute(a), &[b], &[]),
        ],
        &[
            (Solo(outer), &[c, d], &[outer]),
            (Mute(inner), &[a, b, inner], &[]),
        ],
        // A member of a muted group opens alone, until the group is pressed.
        &[
            (Mute(inner), &[a, b, inner], &[]),
            (Mute(a), &[b, inner], &[]),
            (Mute(a), &[a, b, inner], &[]),
            (Mute(a), &[b, inner], &[]),
            (Mute(inner), &[], &[]),
            (Mute(inner), &[a, b, inner], &[]),
        ],
        &[
            (Mute(a), &[a], &[]),
            (Mute(inner), &[a, b, inner], &[]),
            (Mute(a), &[b, inner], &[]),
            (Mute(inner), &[], &[]),
        ],
        &[
            (Mute(a), &[a], &[]),
            (Mute(inner), &[a, b, inner], &[]),
            (Mute(inner), &[a], &[]),
        ],
        // A group opens with its members.
        &[
            (Mute(outer), &[a, b, inner, outer], &[]),
            (Mute(inner), &[outer], &[]),
            (Mute(a), &[a, outer], &[]),
            (Mute(outer), &[], &[]),
        ],
        &[
            (Mute(room), &[room], &[]),
            (Solo(a), &[b, c, d], &[a]),
            (Solo(a), &[room], &[]),
        ],
    ];
    for presses in cases {
        assert_presses(&mut session, &all, Session::silenced, presses);
    }
}

#[test]
fn an_insert_cannot_claim_the_limiter_id_before_mastering_is_enabled() {
    let session = Session::empty();
    assert!(matches!(
        session.prepare_insert(ChannelId::Master, 0, unit(), MASTERING_LIMITER),
        Err(EditError::RoutingDevice)
    ));
}

#[test]
fn mastering_starts_with_its_limiter_and_keeps_its_chain_when_switched_off() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let channels = session.channels().len();
    let edits = session.history().past().len();
    let limiter = DeviceId::Plugin(MASTERING_LIMITER);

    route(&mut session, RoutingOp::Mastering(false)).unwrap();
    assert!(session.mastering().is_none());
    assert_eq!(session.history().past().len(), edits);

    route(&mut session, RoutingOp::Mastering(true)).unwrap();
    assert!(session.mastering_on());
    assert_eq!(session.mastering().unwrap().inserts(), [limiter]);
    assert_eq!(
        session.value(Param::MasteringTarget),
        Some(DEFAULT_TARGET_LUFS)
    );
    assert_eq!(session.history().past().len(), edits + 1);
    assert_eq!(session.channels().len(), channels);
    assert_eq!(session.channels().last().unwrap().id(), ChannelId::Master);
    session.execute(Command::Undo).unwrap();
    assert!(session.mastering().is_none() && !session.mastering_on());
    session.execute(Command::Redo).unwrap();
    // The limiter alone leaves nothing for "deactivate all".
    assert!(!session.has_inserts());

    route(
        &mut session,
        RoutingOp::Insert {
            channel: ChannelId::Mastering,
            index: 0,
            unit: BuiltInEffect::Compressor.unit(),
        },
    )
    .unwrap();
    let chain = session.mastering().unwrap().inserts().to_vec();
    assert_eq!(chain.len(), 2);
    assert_eq!(chain[1], limiter);
    route(&mut session, RoutingOp::Mastering(false)).unwrap();
    assert!(!session.mastering_on());
    route(&mut session, RoutingOp::Mastering(true)).unwrap();
    assert_eq!(session.mastering().unwrap().inserts(), chain);
    session.execute(Command::Undo).unwrap();
    assert!(!session.mastering_on());
    assert_eq!(session.mastering().unwrap().inserts(), chain);
    session.execute(Command::Redo).unwrap();
    assert!(session.mastering_on());
}

#[test]
fn mastering_keeps_its_limiter_last_and_takes_no_sidechain() {
    let mut session = Session::empty();
    let [track] = audio_tracks(&mut session);
    let mastering = ChannelId::Mastering;
    route(&mut session, RoutingOp::Mastering(true)).unwrap();
    let limiter = DeviceId::Plugin(MASTERING_LIMITER);
    let insert = |index, unit| RoutingOp::Insert {
        channel: mastering,
        index,
        unit,
    };
    assert_eq!(
        route(&mut session, insert(1, unit())),
        Err(EditError::RoutingIndex)
    );
    route(&mut session, insert(0, unit())).unwrap();
    let effect = session.mastering().unwrap().inserts()[0];
    let move_to = |device, index| RoutingOp::Move {
        channel: mastering,
        device,
        index,
    };

    let revision = session.revision();
    for op in [
        RoutingOp::Remove {
            channel: mastering,
            device: limiter,
        },
        move_to(limiter, 0),
        move_to(effect, 1),
    ] {
        assert_eq!(route(&mut session, op), Err(EditError::MasteringLimiter));
    }
    assert_eq!(
        session.execute(Command::Bypass(mastering, limiter)),
        Err(EditError::MasteringLimiter)
    );
    for op in [
        insert(0, unit().with_sidechain(Some(track))),
        RoutingOp::SetSidechain {
            channel: mastering,
            device: effect,
            source: Some(track),
        },
    ] {
        assert_eq!(route(&mut session, op), Err(EditError::InvalidSidechain));
    }
    assert_eq!(
        session.execute(Command::Mute(mastering)),
        Err(EditError::Invalid)
    );
    let switches = [
        Switch::Bypass(mastering, limiter),
        Switch::Mute(mastering),
        Switch::Solo(mastering),
    ];
    session
        .execute(Command::SetSwitches(switches.into(), true))
        .unwrap();
    let DeviceId::Plugin(limiter_unit) = limiter else {
        unreachable!()
    };
    for param in [
        Param::Plugin {
            device: limiter_unit,
            address: 0,
        },
        Param::MasteringTarget,
    ] {
        let point = AutomationPoint::new(0, 0.5, Interpolation::Linear);
        let edit = AutomationEdit::new(&session, param, AutomationOp::Insert(point));
        assert_eq!(
            session.execute(Command::Automation(edit)),
            Err(EditError::Invalid)
        );
    }
    assert_eq!(session.revision(), revision);
    assert_eq!(session.mastering().unwrap().inserts(), [effect, limiter]);

    session.execute(Command::BypassAllInserts).unwrap();
    assert!(!session.bypassed(mastering, limiter));
    assert_eq!(session.revision(), revision);

    route(
        &mut session,
        RoutingOp::Remove {
            channel: mastering,
            device: effect,
        },
    )
    .unwrap();
    assert_eq!(session.mastering().unwrap().inserts(), [limiter]);
}

#[test]
fn sidechain_edits_validate_the_source_and_survive_state_changes() {
    let mut session = Session::empty();
    let [a, b] = audio_tracks(&mut session);
    let master = ChannelId::Master;
    let insert = |session: &mut Session, channel, unit| {
        let index = session.channel(channel).unwrap().inserts().len();
        route(
            session,
            RoutingOp::Insert {
                channel,
                index,
                unit,
            },
        )
        .unwrap();
        session.channel(channel).unwrap().inserts()[index]
    };
    let effect = insert(&mut session, a, unit());
    let limiter = insert(&mut session, a, BuiltInEffect::Limiter.unit());
    let compressor = insert(&mut session, master, BuiltInEffect::Compressor.unit());
    let gate = insert(&mut session, master, BuiltInEffect::Gate.unit());
    let listen = |channel, device, source| RoutingOp::SetSidechain {
        channel,
        device,
        source,
    };
    let heard = |session: &Session, device| session.plugin_state(device).unwrap().sidechain();

    let gone = ChannelId::Track(99);
    for op in [
        listen(a, effect, Some(master)),
        listen(a, effect, Some(a)),
        listen(a, effect, Some(gone)),
        listen(a, limiter, Some(b)),
        RoutingOp::Insert {
            channel: a,
            index: 0,
            unit: BuiltInEffect::DeEsser.unit().with_sidechain(Some(b)),
        },
        RoutingOp::Insert {
            channel: a,
            index: 0,
            unit: BuiltInEffect::Limiter.unit().with_sidechain(Some(b)),
        },
        RoutingOp::Insert {
            channel: a,
            index: 0,
            unit: BuiltInEffect::Reverb.unit().with_sidechain(Some(b)),
        },
        RoutingOp::Insert {
            channel: a,
            index: 0,
            unit: BuiltInEffect::Delay.unit().with_sidechain(Some(b)),
        },
        RoutingOp::AddReturn {
            source: Some(a),
            unit: unit().with_sidechain(Some(master)),
        },
    ] {
        assert_eq!(route(&mut session, op), Err(EditError::InvalidSidechain));
    }

    let structure = session.structure_revision();
    route(&mut session, listen(a, effect, Some(b))).unwrap();
    route(&mut session, listen(master, compressor, Some(a))).unwrap();
    route(&mut session, listen(master, gate, Some(a))).unwrap();
    assert!(session.structure_revision() > structure);
    let revision = session.revision();
    route(&mut session, listen(a, effect, Some(b))).unwrap();
    assert_eq!(session.revision(), revision);

    route(
        &mut session,
        RoutingOp::State {
            channel: a,
            device: effect,
            state: Arc::from([41]),
            own: Arc::default(),
            version: None,
        },
    )
    .unwrap();
    let threshold = BuiltInEffect::Compressor.parameter(0).unwrap();
    session
        .execute(Command::SetEffect {
            device: compressor,
            values: vec![(threshold, -12.)],
        })
        .unwrap();
    assert_eq!(heard(&session, effect), Some(b));
    assert_eq!(heard(&session, compressor), Some(a));
    assert_eq!(heard(&session, gate), Some(a));

    let room = add_return(&mut session, None);
    route(&mut session, listen(a, effect, Some(room))).unwrap();
    route(&mut session, RoutingOp::RemoveReturn(room)).unwrap();
    let revision = session.revision();
    route(&mut session, listen(a, effect, Some(room))).unwrap();
    assert_eq!(session.revision(), revision);
    route(&mut session, listen(a, effect, None)).unwrap();
    assert_eq!(heard(&session, effect), None);
}
