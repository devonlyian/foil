use super::*;
use crate::{
    review::music::{ChannelProperty, MusicChangeKey, compare},
    session::{
        automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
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
