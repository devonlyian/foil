use super::{
    super::super::{
        automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
        effects::eq::{self, EqBand, EqShape, band_parameter},
        routing::{PluginState, RoutingEdit, RoutingOp},
    },
    *,
};

const ALL: [ProposalOperation; 2] = [
    ProposalOperation::SetLevel,
    ProposalOperation::EditEqualizer,
];

fn tracks<const N: usize>() -> (Session, [ChannelId; N]) {
    let mut session = Session::empty();
    for _ in 0..N {
        session.execute(Command::AddAudioTrack).unwrap();
    }
    let ids = std::array::from_fn(|ix| session.channels()[ix].id());
    (session, ids)
}

fn mix_scope(session: &Session) -> EditScope {
    EditScope::new(request(session, 0..3_840), ALL)
}

fn propose_mix(session: &Session, operations: Vec<MixOp>) -> Result<EditProposal, EditError> {
    session
        .freeze_proposal_base(&mix_scope(session))?
        .propose_mix(operations)
}

fn gain(channel: ChannelId, value: f32) -> MixOp {
    MixOp::Level {
        param: Param::Gain(channel),
        value,
    }
}

fn bell(frequency_hz: f32, gain_db: f32) -> EqBand {
    EqBand {
        shape: EqShape::Bell,
        frequency_hz,
        gain_db,
        q: 1.,
    }
}

fn equalizer(
    channel: ChannelId,
    bands: impl IntoIterator<Item = (Option<usize>, EqBand)>,
) -> MixOp {
    let bands = bands
        .into_iter()
        .map(|(band, values)| EqBandEdit { band, values });
    MixOp::Equalizer {
        channel,
        bands: bands.collect(),
    }
}

fn route(session: &mut Session, operation: RoutingOp) {
    let edit = RoutingEdit::new(session, operation);
    session.execute(Command::Routing(edit)).unwrap();
}

#[test]
fn mix_proposals_cannot_change_mastering() {
    let mut session = Session::empty();
    route(&mut session, RoutingOp::Mastering(true));
    let op = equalizer(ChannelId::Mastering, [(None, bell(800., 2.))]);
    assert!(matches!(
        propose_mix(&session, vec![op]),
        Err(EditError::RoutingChannel(ChannelId::Mastering))
    ));
    for param in [Param::Gain(ChannelId::Mastering), Param::MasteringTarget] {
        let op = MixOp::Level { param, value: -9. };
        assert!(propose_mix(&session, vec![op]).is_err(), "{param:?}");
    }
}

fn insert(session: &mut Session, channel: ChannelId, unit: PluginState) -> Uuid {
    let index = session.channel(channel).unwrap().inserts().len();
    route(
        session,
        RoutingOp::Insert {
            channel,
            index,
            unit,
        },
    );
    let Some(&DeviceId::Plugin(id)) = session.channel(channel).unwrap().inserts().last() else {
        panic!("a plug-in was just inserted");
    };
    id
}

fn band(session: &Session, device: Uuid, band: usize) -> Option<EqBand> {
    EqBand::read(session.plugin_state(DeviceId::Plugin(device))?, band)
}

fn chain(session: &Session, channel: ChannelId) -> Vec<String> {
    let inserts = session.channel(channel).unwrap().inserts();
    let name = |&device| session.device_name(device).unwrap().to_owned();
    inserts.iter().map(name).collect()
}

fn approve(session: &mut Session, proposal: &EditProposal, groups: BTreeSet<GroupId>) {
    session
        .execute(Command::Approve(approval(proposal, groups)))
        .unwrap();
}

fn statuses(revalidation: &Revalidation) -> Vec<bool> {
    let safe = |status: &GroupStatus| matches!(status, GroupStatus::Safe);
    revalidation.statuses().values().map(safe).collect()
}

#[test]
fn a_mix_is_approved_by_group_in_one_undo_step() {
    let (mut session, [vocal, guitar]) = tracks();
    let proposal = propose_mix(
        &session,
        vec![
            gain(vocal, -2.04),
            MixOp::Level {
                param: Param::Pan(guitar),
                value: 20.,
            },
            equalizer(guitar, [(None, bell(3_200.4, -2.5))]),
        ],
    )
    .unwrap();
    assert!(proposal.is_mix());
    let [level, pan, eq] = proposal.groups() else {
        panic!("a group for each value and one for the EQ");
    };
    assert_eq!(
        level.edits(),
        [MixEdit::Level {
            param: Param::Gain(vocal),
            before: 0.,
            after: -2.
        }]
    );
    assert_eq!(pan.edits().len(), 1);
    assert!(matches!(
        eq.edits(),
        [MixEdit::EqBand { channel, band: 0, before: None, after, .. }]
            if *channel == guitar && *after == bell(3_200., -2.5)
    ));

    let before = session.song_snapshot();
    let past = session.history().past().len();
    let chosen = BTreeSet::from([eq.id()]);
    let candidate = proposal.candidate_with(&chosen).unwrap();
    approve(&mut session, &proposal, chosen.clone());
    assert_eq!(chain(&session, guitar), ["EQ"]);
    assert_eq!(
        session.channel(guitar).unwrap().inserts(),
        candidate.channel(guitar).unwrap().inserts()
    );
    assert_eq!(session.value(Param::Gain(vocal)), Some(0.));
    assert_eq!(session.value(Param::Pan(guitar)), Some(0.));
    assert_eq!(session.history().past().len(), past + 1);
    let applied = session.song_snapshot();

    // What was approved does not stand in the way of the rest.
    let remaining = proposal.remaining_after(&session, &chosen).unwrap();
    assert_eq!(statuses(&remaining), [true, true]);
    let remaining = remaining.into_proposal().unwrap();
    let both = remaining.candidate_with(&checked(&remaining)).unwrap();
    assert_eq!(both.value(Param::Gain(vocal)), Some(-2.));
    assert_eq!(both.value(Param::Pan(guitar)), Some(20.));
    assert_eq!(chain(&both, guitar), ["EQ"]);

    session.execute(Command::Undo).unwrap();
    assert!(before.matches(&session));
    session.execute(Command::Redo).unwrap();
    assert!(applied.matches(&session));
}

#[test]
fn several_edits_of_one_approval_are_undone_in_reverse() {
    let (mut session, [vocal, guitar]) = tracks();
    let before = session.song_snapshot();
    let proposal = propose_mix(
        &session,
        vec![
            equalizer(guitar, [(None, bell(1_000., -6.))]),
            gain(guitar, -3.),
            equalizer(vocal, [(None, bell(3_000., 2.))]),
            gain(ChannelId::Master, -1.),
        ],
    )
    .unwrap();
    approve(&mut session, &proposal, checked(&proposal));
    assert_eq!(session.value(Param::Gain(guitar)), Some(-3.));
    assert_eq!(chain(&session, vocal), ["EQ"]);
    let applied = session.song_snapshot();
    session.execute(Command::Undo).unwrap();
    assert!(before.matches(&session));
    session.execute(Command::Redo).unwrap();
    assert!(applied.matches(&session));
}

#[test]
fn a_new_eq_goes_before_a_limiter_and_keeps_its_identity() {
    let (mut session, [track]) = tracks();
    insert(&mut session, track, BuiltInEffect::Compressor.unit());
    for effect in [BuiltInEffect::Compressor, BuiltInEffect::Limiter] {
        insert(&mut session, ChannelId::Master, effect.unit());
    }
    let cut = EqBand {
        shape: EqShape::LowCut,
        // Ignored, even out of range.
        gain_db: 99.,
        ..bell(30., 0.)
    };
    let proposal = propose_mix(
        &session,
        vec![
            equalizer(ChannelId::Master, [(None, cut)]),
            equalizer(track, [(None, bell(200., -3.)), (None, bell(5_000., 1.))]),
        ],
    )
    .unwrap();
    let all = checked(&proposal);
    let [first, second] = [(); 2].map(|()| proposal.candidate_with(&all).unwrap());
    assert_eq!(
        chain(&first, ChannelId::Master),
        ["Compressor", "EQ", "Limiter"]
    );
    assert_eq!(chain(&first, track), ["Compressor", "EQ"]);
    for channel in [ChannelId::Master, track] {
        assert_eq!(
            first.channel(channel).unwrap().inserts(),
            second.channel(channel).unwrap().inserts()
        );
    }
    let DeviceId::Plugin(device) = first.channel(track).unwrap().inserts()[1] else {
        panic!("a plug-in");
    };
    assert_eq!(band(&first, device, 0), Some(bell(200., -3.)));
    assert_eq!(band(&first, device, 1), Some(bell(5_000., 1.)));
}

#[test]
fn an_eq_that_is_heard_is_changed_and_a_bypassed_one_left_alone() {
    let (mut session, [track]) = tracks();
    let bypassed = insert(&mut session, track, BuiltInEffect::Equalizer.unit());
    session
        .execute(Command::Bypass(track, DeviceId::Plugin(bypassed)))
        .unwrap();
    let new = propose_mix(
        &session,
        vec![equalizer(track, [(None, bell(1_000., -6.))])],
    )
    .unwrap();
    let candidate = new.candidate_with(&checked(&new)).unwrap();
    assert_eq!(chain(&candidate, track), ["EQ", "EQ"]);
    assert_eq!(band(&candidate, bypassed, 0), None);

    let device = insert(&mut session, track, BuiltInEffect::Equalizer.unit());
    let mut values = bell(400., -4.).fresh(1).unwrap();
    let range = band_parameter(1, eq::RANGE).unwrap();
    values.retain(|(parameter, _)| *parameter != range);
    values.push((range, 3.));
    session
        .execute(Command::SetEffect {
            device: DeviceId::Plugin(device),
            values,
        })
        .unwrap();
    // A curve on a value that stays as it is does not lock the others.
    let curve = Param::Effect {
        device,
        parameter: range,
    }
    .curve();
    let point = AutomationPoint::new(0, 0.5, Interpolation::Linear);
    let edit = AutomationEdit::plugin(
        &session,
        curve,
        Arc::new(range.description().unwrap()),
        AutomationOp::Insert(point),
    );
    session.execute(Command::Automation(edit)).unwrap();

    let proposal = propose_mix(
        &session,
        vec![equalizer(
            track,
            [(Some(1), bell(500., -4.)), (None, bell(8_000., 2.))],
        )],
    )
    .unwrap();
    assert!(matches!(
        proposal.groups()[0].edits(),
        [
            MixEdit::EqBand { band: 1, before: Some(before), after, .. },
            MixEdit::EqBand { band: 0, before: None, .. },
        ] if *before == bell(400., -4.) && *after == bell(500., -4.)
    ));
    approve(&mut session, &proposal, checked(&proposal));
    assert_eq!(chain(&session, track), ["EQ", "EQ"]);
    assert_eq!(band(&session, device, 1), Some(bell(500., -4.)));
    assert_eq!(band(&session, device, 0), Some(bell(8_000., 2.)));
    let dynamics = Param::Effect {
        device,
        parameter: range,
    };
    assert_eq!(session.value(dynamics), Some(3.));
}

#[test]
fn one_impossible_change_refuses_the_whole_mix() {
    let (mut session, [track, other]) = tracks();
    let device = insert(&mut session, track, BuiltInEffect::Equalizer.unit());
    let state = band_parameter(3, eq::STATE).unwrap();
    let mut values: Vec<_> = (0..24)
        .filter(|&band| band != 3)
        .map(|band| (band_parameter(band, eq::STATE).unwrap(), eq::ENABLED))
        .collect();
    values.push((state, eq::DISABLED));
    session
        .execute(Command::SetEffect {
            device: DeviceId::Plugin(device),
            values,
        })
        .unwrap();
    let point = AutomationPoint::new(0, -3., Interpolation::Linear);
    let automation = AutomationEdit::new(&session, Param::Gain(other), AutomationOp::Insert(point));
    session.execute(Command::Automation(automation)).unwrap();

    let missing = ChannelId::Track(99);
    let master = |values| equalizer(ChannelId::Master, [(None, values)]);
    let refused = [
        (vec![gain(other, -2.)], EditError::AutomationReadOnly),
        (vec![gain(track, 6.1)], EditError::Invalid),
        (vec![gain(track, f32::NAN)], EditError::Invalid),
        (vec![gain(missing, 0.)], EditError::RoutingChannel(missing)),
        (vec![gain(track, -1.), gain(track, -2.)], EditError::Invalid),
        (
            vec![MixOp::Level {
                param: Param::Pan(track),
                value: 0.5,
            }],
            EditError::Invalid,
        ),
        (
            vec![MixOp::Level {
                param: Param::Send(track, other),
                value: -6.,
            }],
            EditError::Invalid,
        ),
        (vec![master(bell(9., 0.))], EditError::Invalid),
        (vec![master(bell(30_001., 0.))], EditError::Invalid),
        (vec![master(bell(1_000., 30.1))], EditError::Invalid),
        (
            vec![master(EqBand {
                q: 0.02,
                ..bell(1_000., 0.)
            })],
            EditError::Invalid,
        ),
        (vec![equalizer(track, [])], EditError::Invalid),
        // Every place is taken, one of them by a band that is off.
        (
            vec![equalizer(track, [(None, bell(1_000., 1.))])],
            EditError::Invalid,
        ),
        (
            vec![equalizer(track, [(Some(3), bell(1_000., 1.))])],
            EditError::Invalid,
        ),
        (
            vec![equalizer(track, [(Some(24), bell(1_000., 1.))])],
            EditError::Invalid,
        ),
        (
            vec![equalizer(
                track,
                [(Some(0), bell(1_000., 1.)), (Some(0), bell(2_000., 1.))],
            )],
            EditError::Invalid,
        ),
        // There is no EQ whose band could be meant.
        (
            vec![equalizer(other, [(Some(0), bell(1_000., 1.))])],
            EditError::Invalid,
        ),
        (
            vec![master(bell(1_000., 1.)), master(bell(2_000., 1.))],
            EditError::Invalid,
        ),
    ];
    for (mut operations, expected) in refused {
        let label = format!("{operations:?}");
        operations.insert(
            0,
            MixOp::Level {
                param: Param::Pan(ChannelId::Master),
                value: 1.,
            },
        );
        assert_eq!(
            propose_mix(&session, operations).unwrap_err(),
            expected,
            "{label}"
        );
    }
    assert_eq!(
        propose_mix(&session, vec![gain(track, 0.)]).unwrap_err(),
        EditError::Unavailable
    );

    let only_levels = EditScope::new(request(&session, 0..3_840), [ProposalOperation::SetLevel]);
    let base = session.freeze_proposal_base(&only_levels).unwrap();
    assert_eq!(
        base.propose_mix(vec![master(bell(1_000., 1.))])
            .unwrap_err(),
        EditError::ProposalPermission
    );
    let locked = mix_scope(&session).with_locks([track], [], []);
    let base = session.freeze_proposal_base(&locked).unwrap();
    assert_eq!(
        base.propose_mix(vec![gain(track, -1.)]).unwrap_err(),
        EditError::ProposalLocked
    );
}

#[test]
fn a_group_can_change_while_a_member_is_muted_but_not_a_muted_channel() {
    let (mut session, [muted, _heard]) = tracks();
    let members = session.channels()[..2].iter().map(Channel::id).collect();
    route(
        &mut session,
        RoutingOp::AddGroup {
            name: "Band".into(),
            members,
        },
    );
    let group = session.channels()[2].id();
    assert!(group.is_group());
    session.execute(Command::Mute(muted)).unwrap();
    let proposal = propose_mix(
        &session,
        vec![
            gain(group, -3.),
            gain(ChannelId::Master, -1.),
            gain(muted, 1.),
        ],
    )
    .unwrap();
    let ids: Vec<_> = proposal.groups().iter().map(ProposalGroup::id).collect();
    let token = approval(&proposal, checked(&proposal));
    assert_eq!(
        session.execute(Command::Approve(token)),
        Err(EditError::ProposalPermission)
    );
    approve(&mut session, &proposal, BTreeSet::from([ids[0], ids[1]]));
    assert_eq!(session.value(Param::Gain(group)), Some(-3.));
    assert_eq!(session.value(Param::Gain(muted)), Some(0.));
}

#[test]
fn only_edits_of_the_same_values_conflict_with_a_mix() {
    let (mut session, id) = existing();
    let keys = session.clip(id).unwrap().channel();
    session.execute(Command::AddAudioTrack).unwrap();
    let guitar = session.channels()[1].id();
    let proposal = propose_mix(
        &session,
        vec![
            gain(keys, -2.),
            equalizer(guitar, [(None, bell(1_000., -6.))]),
        ],
    )
    .unwrap();

    let first = phrase(&session, id).notes()[0].id;
    execute(&mut session, patch(id, vec![MidiChange::Delete(first)]));
    session.execute(Command::SetTempo(90)).unwrap();
    for param in [Param::Pan(keys), Param::Gain(guitar)] {
        session.execute(Command::Set(param, 5.)).unwrap();
    }
    session.execute(Command::Solo(keys)).unwrap();
    session.execute(Command::Solo(keys)).unwrap();
    let revalidated = proposal.revalidate_against(&session).unwrap();
    assert_eq!(statuses(&revalidated), [true, true]);
    let current = revalidated.into_proposal().unwrap();
    let candidate = current.candidate_with(&checked(&current)).unwrap();
    assert_eq!(candidate.value(Param::Pan(keys)), Some(5.));
    assert_eq!(chain(&candidate, guitar), ["EQ"]);

    session
        .execute(Command::Set(Param::Gain(keys), -1.))
        .unwrap();
    let changed = proposal.revalidate_against(&session).unwrap();
    assert_eq!(statuses(&changed), [false, true]);
    insert(&mut session, guitar, BuiltInEffect::Compressor.unit());
    let changed = proposal.revalidate_against(&session).unwrap();
    assert_eq!(statuses(&changed), [false, false]);
    assert!(changed.proposal().is_none());
}

#[test]
fn approved_and_kept_mixes_survive_saving() {
    let (mut session, [vocal, guitar]) = tracks();
    let device = insert(&mut session, vocal, BuiltInEffect::Equalizer.unit());
    session
        .execute(Command::SetEffect {
            device: DeviceId::Plugin(device),
            values: bell(300., 0.1).fresh(0).unwrap(),
        })
        .unwrap();
    let base = checkpoint(&mut session);
    let proposal = propose_mix(
        &session,
        vec![
            gain(ChannelId::Master, -1.3),
            equalizer(vocal, [(Some(0), bell(302., -2.7))]),
            equalizer(guitar, [(None, bell(1_234., 1.1))]),
        ],
    )
    .unwrap();
    let token = approval(&proposal, checked(&proposal));
    let transition = session
        .prepare_keep_proposal("Kept mix".into(), base, &token)
        .unwrap();
    session.commit_version(transition).unwrap();
    assert!(session.approvals().is_empty());
    let kept = |session: &Session| {
        let mut branches = session.versions().branches();
        let kept = branches.find(|branch| branch.name() == "Kept mix").unwrap();
        kept.working().unwrap().open()
    };
    assert_eq!(chain(&kept(&session), guitar), ["EQ"]);
    assert!(chain(&session, guitar).is_empty());

    let proposal = proposal
        .revalidate_against(&session)
        .unwrap()
        .into_proposal()
        .unwrap();
    approve(&mut session, &proposal, checked(&proposal));
    let approved = checkpoint(&mut session);
    let [level, changed, added] = session.approvals()[0].changes() else {
        panic!("one change for each value");
    };
    assert!(matches!(
        level.after(),
        Some(ApprovedValue::Level { control: LevelControl::Gain, value, .. }) if *value == -1.3
    ));
    assert!(matches!(
        changed.before(),
        Some(ApprovedValue::EqBand { band: 0, gain_db, .. }) if *gain_db == 0.1
    ));
    assert_eq!(added.before(), None);

    let root = tempfile::tempdir().unwrap();
    let path = save_project(
        session.to_project_file().unwrap(),
        SaveTarget::New(root.path().join("mix.foil")),
    )
    .unwrap();
    let reloaded =
        Session::from_project_file(read_project(&path).unwrap(), path.parent(), vec![]).unwrap();
    assert!(session.song_snapshot().matches(&reloaded));
    let checkpoint = reloaded.versions().checkpoint(approved).unwrap();
    assert_eq!(checkpoint.song().approvals(), session.approvals());
    assert_eq!(kept(&reloaded).approvals(), kept(&session).approvals());
    assert_eq!(chain(&kept(&reloaded), guitar), ["EQ"]);
}
