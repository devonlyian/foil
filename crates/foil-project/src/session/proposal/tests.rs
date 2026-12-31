use super::{
    super::{
        fixtures::recording_source,
        midi::{CcInput, MidiClipInput, NoteInput},
        storage::{SaveTarget, read_project, save_project},
        versions::{VersionFrom, VersionOp},
    },
    *,
};
use crate::time::{MeterChange, TempoMap, TempoPoint, TempoRate, Transition};

mod mix;
mod transpose;

fn instrument(name: &str) -> MidiOp {
    MidiOp::AddTrack {
        name: Arc::from(name),
        clips: vec![MidiClipInput::new(
            name,
            0,
            1_920,
            vec![note(100, 60, 90), note(500, 64, 100), note(500, 67, 96)],
            vec![CcInput::new(0, 7, 0, 90), CcInput::new(0, 7, 1_600, 110)],
        )],
    }
}

fn note(at: u64, pitch: u8, velocity: u8) -> NoteInput {
    NoteInput::new(0, pitch, at, 90, velocity)
}

fn execute(session: &mut Session, op: MidiOp) {
    session
        .execute(Command::Midi(MidiEdit::new(session, vec![op])))
        .unwrap();
}

fn patch(id: ClipId, changes: Vec<MidiChange>) -> MidiOp {
    MidiOp::Patch { clip: id, changes }
}

fn phrase(session: &Session, id: ClipId) -> &MidiPhrase {
    match session.clip(id).unwrap().material() {
        Material::Midi(phrase) => phrase,
        _ => panic!("expected editable MIDI"),
    }
}

fn existing() -> (Session, ClipId) {
    let mut session = Session::empty();
    execute(&mut session, instrument("Keys"));
    let id = session.clips()[0].id();
    (session, id)
}

fn request(session: &Session, pulses: Range<u64>) -> RequestScope {
    RequestScope::new(session, Uuid::new_v4(), Time::ZERO, pulses)
}

fn scope(session: &Session, id: ClipId, pulses: Range<u64>) -> EditScope {
    let req =
        request(session, pulses).with_selection([session.clip(id).unwrap().channel()], [id], []);
    EditScope::new(req, [ProposalOperation::EditEvents])
}

fn propose(
    session: &Session,
    scope: &EditScope,
    operations: Vec<MidiOp>,
) -> Result<EditProposal, EditError> {
    session.propose_midi(scope, MidiEdit::new(session, operations))
}

fn attribution() -> ApprovalAuthor {
    ApprovalAuthor::new("Assistant", "codex", "fixture-model")
}

fn checked(proposal: &EditProposal) -> BTreeSet<GroupId> {
    proposal.groups().iter().map(ProposalGroup::id).collect()
}

fn approval(proposal: &EditProposal, checked: BTreeSet<GroupId>) -> Approval {
    proposal.approval(checked, attribution()).unwrap()
}

fn checkpoint(session: &mut Session) -> CheckpointId {
    let transition = session
        .prepare_version(VersionOp::Checkpoint {
            label: "Before assistant".into(),
            reason: VersionReason::BeforeAgent,
        })
        .unwrap();
    session.commit_version(transition).unwrap();
    session.versions().checkpoints().next_back().unwrap().id()
}

#[test]
fn proposal_readonly_lock_and_duplicate_requests_never_change_working() {
    let (session, id) = existing();
    let last = last_onset_notes(&session, &BTreeSet::from([id]), 0..900);
    assert_eq!(
        last.iter()
            .map(|(_, n, pulse)| (n.pitch, *pulse))
            .collect::<Vec<_>>(),
        [(64, 500), (67, 500)]
    );
    let locked =
        scope(&session, id, 0..900).with_locks([], [], last.iter().map(|(_, note, _)| note.id));
    let readonly = EditScope::new(locked.request().clone(), []);
    let target = last[0].1.id;
    assert_eq!(
        propose(
            &session,
            &readonly,
            vec![patch(id, vec![MidiChange::Delete(target)])]
        )
        .unwrap_err(),
        EditError::ProposalPermission
    );
    assert_eq!(
        propose(
            &session,
            &locked,
            vec![patch(
                id,
                vec![
                    MidiChange::Delete(target),
                    MidiChange::InsertNote(note(500, 64, 90))
                ]
            )]
        )
        .unwrap_err(),
        EditError::ProposalLocked
    );
    assert_eq!(
        propose(
            &session,
            &locked,
            vec![patch(id, vec![MidiChange::InsertNote(note(500, 64, 90))])]
        )
        .unwrap_err(),
        EditError::ProposalLocked
    );
    let first = phrase(&session, id).notes()[0];
    assert_eq!(
        propose(
            &session,
            &locked,
            vec![
                patch(
                    id,
                    vec![MidiChange::UpdateNote(first.id, note(100, 60, 32))]
                ),
                patch(id, vec![MidiChange::Delete(first.id)])
            ]
        )
        .unwrap_err(),
        EditError::InvalidMidi
    );
    assert_eq!(phrase(&session, id).notes()[0], first);
    assert_eq!(session.history().past().len(), 1);
}

#[test]
fn proposal_rejects_cross_boundary_notes_and_unrepresentable_controller_resets() {
    let (session, id) = existing();
    let scope = scope(&session, id, 100..900);
    let first = phrase(&session, id).notes()[0];
    for change in [
        MidiChange::UpdateNote(first.id, note(880, 60, 50)),
        MidiChange::InsertNote(note(99, 65, 70)),
        MidiChange::InsertCc(CcInput::new(0, 7, 900, 50)),
        MidiChange::InsertCc(CcInput::new(0, 10, 210, 100)),
        MidiChange::InsertCc(CcInput::new(0, 120, 110, 0)),
    ] {
        assert_eq!(
            propose(&session, &scope, vec![patch(id, vec![change])]).unwrap_err(),
            EditError::ProposalBounds
        );
    }
    let scope = EditScope::new(
        request(&session, 105..900).with_selection([], [id], []),
        [ProposalOperation::EditEvents],
    );
    assert_eq!(
        propose(
            &session,
            &scope,
            vec![patch(
                id,
                vec![MidiChange::UpdateNote(first.id, note(150, 60, 50))]
            )]
        )
        .unwrap_err(),
        EditError::ProposalBounds
    );
}

#[test]
fn proposal_repairs_cc_state_in_the_same_group_and_leaves_later_points() {
    let (session, id) = existing();
    let scope = scope(&session, id, 90..900);
    let proposal = propose(
        &session,
        &scope,
        vec![patch(
            id,
            vec![
                MidiChange::InsertCc(CcInput::new(0, 7, 300, 30)),
                MidiChange::InsertCc(CcInput::new(0, 7, 400, 60)),
            ],
        )],
    )
    .unwrap();
    assert_eq!(proposal.groups().len(), 1);
    let candidate = session
        .candidate_with(&proposal, &checked(&proposal))
        .unwrap();
    assert_eq!(
        phrase(&candidate, id)
            .cc()
            .iter()
            .map(|p| (p.pulse, p.value))
            .collect::<Vec<_>>(),
        [(0, 90), (300, 30), (400, 60), (900, 90), (1_600, 110)]
    );
    assert_eq!(phrase(&session, id).cc()[1], phrase(&candidate, id).cc()[4]);
    let a = proposal.candidate_with(&BTreeSet::new()).unwrap();
    assert_eq!(phrase(&a, id), phrase(&session, id));
}

#[test]
fn proposal_rejects_pedal_releases_of_protected_or_outside_notes() {
    let (mut session, id) = existing();
    execute(
        &mut session,
        patch(
            id,
            vec![
                MidiChange::InsertCc(CcInput::new(0, 64, 40, 127)),
                MidiChange::InsertCc(CcInput::new(0, 64, 1_100, 0)),
            ],
        ),
    );
    let first = phrase(&session, id).notes()[0];
    let locked = scope(&session, id, 90..1_200).with_locks([], [], [first.id]);
    assert_eq!(
        propose(
            &session,
            &locked,
            vec![patch(
                id,
                vec![MidiChange::InsertCc(CcInput::new(0, 64, 200, 0))]
            )]
        )
        .unwrap_err(),
        EditError::ProposalLocked
    );
    let bounded = scope(&session, id, 600..900);
    assert_eq!(
        propose(
            &session,
            &bounded,
            vec![patch(
                id,
                vec![MidiChange::InsertCc(CcInput::new(0, 64, 650, 0))]
            )]
        )
        .unwrap_err(),
        EditError::ProposalBounds
    );
}

#[test]
fn proposal_partial_approval_updates_one_event_and_one_undo_entry() {
    let (mut session, id) = existing();
    let original = phrase(&session, id).notes().to_vec();
    let proposal = propose(
        &session,
        &scope(&session, id, 90..900),
        vec![patch(
            id,
            vec![
                MidiChange::UpdateNote(original[0].id, note(110, 61, 60)),
                MidiChange::UpdateNote(original[1].id, note(500, 64, 55)),
            ],
        )],
    )
    .unwrap();
    let first = BTreeSet::from([proposal.groups()[0].id()]);
    let candidate = proposal.candidate_with(&first).unwrap();
    assert_eq!(phrase(&candidate, id).notes()[1], original[1]);
    let token = approval(&proposal, first.clone());
    session.execute(Command::Approve(token.clone())).unwrap();
    assert_eq!(phrase(&session, id).notes(), phrase(&candidate, id).notes());
    assert_eq!(session.history().past().len(), 2);
    let record = session.approvals()[0].clone();
    assert_eq!(record.groups(), first.iter().copied().collect::<Vec<_>>());
    assert_eq!(record.changes().len(), 1);
    assert!(
        matches!(record.changes()[0].after(), Some(ApprovedValue::Note { note, .. }) if note.pitch == 61 && note.velocity == 60)
    );
    assert_eq!(
        session.execute(Command::Approve(token)),
        Err(EditError::StaleProposal)
    );
    let remaining = proposal
        .remaining_after(&session, &first)
        .unwrap()
        .into_proposal()
        .unwrap();
    assert_eq!(
        remaining.groups()[0].rows()[0].id(),
        proposal.groups()[1].rows()[0].id()
    );
    assert_eq!(
        phrase(&remaining.candidate_with(&checked(&remaining)).unwrap(), id).notes()[1].velocity,
        55
    );
    session.execute(Command::Undo).unwrap();
    assert_eq!(phrase(&session, id).notes(), original);
    assert!(session.approvals().is_empty());
    session.execute(Command::Redo).unwrap();
    assert_eq!(session.approvals(), &[record]);
    assert_eq!(phrase(&session, id).notes()[1], original[1]);
}

#[test]
fn proposal_remaining_chord_notes_do_not_conflict_with_our_own_approval() {
    let (mut session, id) = existing();
    let a = phrase(&session, id).notes()[1];
    let b = phrase(&session, id).notes()[2];
    let proposal = propose(
        &session,
        &scope(&session, id, 300..900),
        vec![patch(
            id,
            vec![
                MidiChange::UpdateNote(a.id, note(500, 64, 55)),
                MidiChange::UpdateNote(b.id, note(500, 67, 50)),
            ],
        )],
    )
    .unwrap();
    let first = BTreeSet::from([proposal.groups()[0].id()]);
    session
        .execute(Command::Approve(approval(&proposal, first.clone())))
        .unwrap();
    let remaining = proposal
        .remaining_after(&session, &first)
        .unwrap()
        .into_proposal()
        .unwrap();
    let (b, _) = remaining.preview_with(&checked(&remaining)).unwrap();
    assert_eq!(
        phrase(&b, id)
            .notes()
            .iter()
            .map(|n| n.velocity)
            .collect::<Vec<_>>(),
        [90, 55, 50]
    );
}

#[test]
fn proposal_follow_up_edits_provisional_music_and_keeps_original_checkpoint() {
    let mut session = Session::empty();
    let base_id = checkpoint(&mut session);
    let scope = EditScope::new(
        request(&session, 0..1_920),
        [ProposalOperation::CreateInstrument],
    )
    .with_empty_tempo(92);
    let frozen = session.freeze_proposal_base(&scope).unwrap();
    let checkpoint = session.versions().checkpoint(base_id).unwrap();
    assert!(frozen.matches_checkpoint(checkpoint));
    let first = frozen
        .propose_midi(vec![MidiOp::SetTempo(92), instrument("Ballad")])
        .unwrap();
    let request_id = Uuid::new_v4();
    let follow = first
        .freeze_follow_up(&checked(&first), request_id)
        .unwrap();
    let b = follow.song().open();
    let clip = b.clips()[0].id();
    let id = phrase(&b, clip).notes()[0].id;
    assert!(follow.scope().provisional_clips().contains(&clip));
    let cumulative = follow
        .propose_midi(vec![patch(
            clip,
            vec![MidiChange::UpdateNote(id, note(100, 60, 36))],
        )])
        .unwrap();
    assert!(cumulative.matches_checkpoint(checkpoint));
    assert!(session.clips().is_empty());
    let ready = cumulative.candidate_with(&checked(&cumulative)).unwrap();
    assert_eq!(
        phrase(&ready, ready.clips()[0].id())
            .notes()
            .iter()
            .map(|n| n.velocity)
            .collect::<Vec<_>>(),
        [36, 100, 96]
    );
    session
        .execute(Command::Approve(approval(
            &cumulative,
            checked(&cumulative),
        )))
        .unwrap();
    assert_eq!(session.approvals()[0].request_id(), request_id);
    assert_eq!(session.tempo().initial_rate().bpm(), 92.);
}

#[test]
fn proposal_follow_up_revalidates_cc_restoration_and_locked_notes_from_original_a() {
    let (session, id) = existing();
    let locked = phrase(&session, id).notes()[2].id;
    let scope = scope(&session, id, 90..900).with_locks([], [], [locked]);
    let first = propose(
        &session,
        &scope,
        vec![patch(
            id,
            vec![MidiChange::InsertCc(CcInput::new(1, 7, 300, 30))],
        )],
    )
    .unwrap();
    let follow = first
        .freeze_follow_up(&checked(&first), Uuid::new_v4())
        .unwrap();
    assert_eq!(
        follow
            .propose_midi(vec![patch(id, vec![MidiChange::Delete(locked)])])
            .unwrap_err(),
        EditError::ProposalLocked
    );
    let before = follow.song().open();
    let points = phrase(&before, id).cc();
    let inserted = points.iter().find(|p| p.pulse == 300).unwrap().id;
    let restoration = points.iter().find(|p| p.pulse == 900).unwrap().id;
    assert_eq!(
        follow
            .propose_midi(vec![patch(id, vec![MidiChange::Delete(restoration)])])
            .unwrap_err(),
        EditError::ProposalBounds
    );
    let next = follow
        .propose_midi(vec![patch(
            id,
            vec![MidiChange::UpdateCc(inserted, CcInput::new(1, 7, 320, 40))],
        )])
        .unwrap();
    let b = next.candidate_with(&checked(&next)).unwrap();
    assert_eq!(
        phrase(&b, id)
            .cc()
            .iter()
            .filter(|p| p.channel == 1)
            .map(|p| (p.pulse, p.value))
            .collect::<Vec<_>>(),
        [(320, 40), (900, 127)]
    );
}

#[test]
fn proposal_conflicts_show_both_values_while_unrelated_recording_survives_apply_and_undo() {
    let (mut session, id) = existing();
    session.execute(Command::AddAudioTrack).unwrap();
    let audio = session.channels()[1].id();
    let original = phrase(&session, id).notes().to_vec();
    let frozen = session
        .freeze_proposal_base(&scope(&session, id, 90..900))
        .unwrap();
    let range = Time::ZERO..Time::from_frames(480, 48_000).unwrap();
    session
        .execute(Command::RecordPass(RecordedPass::new(
            session.origin(),
            session.revision(),
            range,
            vec![RecordedTrack::new(
                audio,
                recording_source("proposal-recording.wav", 480),
                Time::ZERO,
            )],
        )))
        .unwrap();
    let recorded = session
        .clips()
        .iter()
        .find(|clip| clip.channel() == audio)
        .unwrap()
        .id();
    execute(
        &mut session,
        patch(
            id,
            vec![MidiChange::UpdateNote(original[0].id, note(100, 60, 72))],
        ),
    );
    let proposal = frozen
        .propose_midi(vec![patch(
            id,
            vec![
                MidiChange::UpdateNote(original[0].id, note(100, 60, 32)),
                MidiChange::UpdateNote(original[1].id, note(500, 64, 43)),
            ],
        )])
        .unwrap();
    let correct = proposal.revalidate_against(&session).unwrap();
    let rejected = proposal.groups()[0].id();
    let safe = proposal.groups()[1].id();
    let GroupStatus::Conflict {
        current, proposed, ..
    } = &correct.statuses()[&rejected]
    else {
        panic!("expected note conflict");
    };
    assert!(
        matches!(current[0].after().map(|s| &s.value), Some(MusicValue::Note { note, .. }) if note.velocity == 72)
    );
    assert!(
        matches!(proposed[0].change().after().map(|s| &s.value), Some(MusicValue::Note { note, .. }) if note.velocity == 32)
    );
    assert!(matches!(correct.statuses()[&safe], GroupStatus::Safe));
    let rebased = correct.into_proposal().unwrap();
    session
        .execute(Command::Approve(approval(&rebased, BTreeSet::from([safe]))))
        .unwrap();
    assert_eq!(
        phrase(&session, id)
            .notes()
            .iter()
            .map(|note| note.velocity)
            .collect::<Vec<_>>(),
        [72, 43, 96]
    );
    session.execute(Command::Undo).unwrap();
    assert!(session.clip(recorded).is_some());
    assert_eq!(
        phrase(&session, id)
            .notes()
            .iter()
            .map(|note| note.velocity)
            .collect::<Vec<_>>(),
        [72, 100, 96]
    );
}

#[test]
fn proposal_kept_branch_reissues_only_new_ids_and_round_trips_active_and_checkpoint_approvals() {
    let (mut session, id) = existing();
    let base_id = checkpoint(&mut session);
    let original = phrase(&session, id).notes()[0];
    let scope = EditScope::new(
        scope(&session, id, 0..1_920).request().clone(),
        [
            ProposalOperation::EditEvents,
            ProposalOperation::CreateInstrument,
        ],
    );
    let proposal = propose(
        &session,
        &scope,
        vec![
            instrument("New keys"),
            patch(
                id,
                vec![
                    MidiChange::UpdateNote(original.id, note(100, 60, 55)),
                    MidiChange::InsertNote(note(250, 63, 50)),
                ],
            ),
        ],
    )
    .unwrap();
    let token = approval(&proposal, checked(&proposal));
    let old_branch = session.versions().active_branch();
    // Allocate IDs on a different branch, then return to the request branch.
    let transition = session
        .prepare_version(VersionOp::CreateBranch {
            name: "Elsewhere".into(),
            from: VersionFrom::Checkpoint(base_id),
            switch: true,
        })
        .unwrap();
    session.commit_version(transition).unwrap();
    execute(&mut session, instrument("Elsewhere keys"));
    let occupied_track = session.channels()[1].id();
    let occupied_clip = session.clips()[1].id();
    let occupied_event = phrase(&session, occupied_clip).notes().last().unwrap().id;
    let transition = session
        .prepare_version(VersionOp::Switch(old_branch))
        .unwrap();
    session.commit_version(transition).unwrap();
    let transition = session
        .prepare_keep_proposal("Keep proposal".into(), base_id, &token)
        .unwrap();
    session.commit_version(transition).unwrap();
    assert_eq!(session.versions().active_branch(), old_branch);
    assert_eq!(phrase(&session, id).notes()[0], original);
    assert!(session.approvals().is_empty());
    let kept = session
        .versions()
        .branches()
        .find(|b| b.name() == "Keep proposal")
        .unwrap();
    assert_eq!(kept.base(), Some(base_id));
    let branch = kept.id();
    let kept_song = kept.working().unwrap().open();
    assert!(kept_song.channels()[1].id() > occupied_track);
    assert!(kept_song.clips()[1].id() > occupied_clip);
    assert!(phrase(&kept_song, id).notes()[1].id > occupied_event);
    assert_eq!(phrase(&kept_song, id).notes()[0].id, original.id);
    assert_eq!(phrase(&kept_song, id).notes()[0].velocity, 55);
    let transition = session.prepare_version(VersionOp::Switch(branch)).unwrap();
    session.commit_version(transition).unwrap();
    let approved_checkpoint = checkpoint(&mut session);
    let root = tempfile::tempdir().unwrap();
    let path = save_project(
        session.to_project_file().unwrap(),
        SaveTarget::New(root.path().join("proposal.foil")),
    )
    .unwrap();
    let reloaded =
        Session::from_project_file(read_project(&path).unwrap(), path.parent(), vec![]).unwrap();
    assert_eq!(reloaded.approvals(), kept_song.approvals());
    assert_eq!(
        reloaded.approvals()[0].request_id(),
        scope.request().request_id()
    );
    assert_eq!(
        reloaded
            .versions()
            .checkpoint(approved_checkpoint)
            .unwrap()
            .song()
            .approvals(),
        kept_song.approvals()
    );
    assert_eq!(phrase(&reloaded, id), phrase(&kept_song, id));
}

#[test]
fn proposal_revocation_and_mute_block_approval_even_when_a_candidate_exists() {
    let (mut session, id) = existing();
    let track = session.clip(id).unwrap().channel();
    session.execute(Command::Mute(track)).unwrap();
    let make = |session: &Session| {
        propose(
            session,
            &scope(session, id, 90..900),
            vec![patch(id, vec![MidiChange::InsertNote(note(300, 72, 61))])],
        )
        .unwrap()
    };
    let proposal = make(&session);
    assert_eq!(
        session.execute(Command::Approve(approval(&proposal, checked(&proposal)))),
        Err(EditError::ProposalPermission)
    );
    session.execute(Command::Mute(track)).unwrap();
    let proposal = make(&session);
    session.revoke_approvals().unwrap();
    assert_eq!(
        session.execute(Command::Approve(approval(&proposal, checked(&proposal)))),
        Err(EditError::ProposalPermission)
    );
    assert!(session.approvals().is_empty());
}

#[test]
fn tempo_map_proposal_cannot_flatten_tempo_changes_or_a_fractional_tempo() {
    let point =
        |pulse, bpm| TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), Transition::Hold);
    for points in [
        vec![point(0, 120.), point(3_840, 90.)],
        vec![point(0, 92.5)],
    ] {
        let mut session = Session::empty();
        session.tempo = TempoMap::new(points, session.tempo.meters().to_vec()).unwrap();
        let scope = EditScope::new(
            request(&session, 0..1_920),
            [ProposalOperation::CreateInstrument],
        )
        .with_empty_tempo(92);
        assert_eq!(
            propose(
                &session,
                &scope,
                vec![MidiOp::SetTempo(92), instrument("Verse")],
            )
            .unwrap_err(),
            EditError::ProposalPermission
        );
        // Without a tempo change the instrument itself is still allowed.
        assert!(propose(&session, &scope, vec![instrument("Verse")]).is_ok());
    }
}

#[test]
fn tempo_map_change_of_time_signature_conflicts_with_a_pending_proposal() {
    let mut session = Session::empty();
    let scope = EditScope::new(
        request(&session, 0..1_920),
        [ProposalOperation::CreateInstrument],
    );
    let proposal = propose(&session, &scope, vec![instrument("Verse")]).unwrap();
    let meters = session
        .tempo
        .with_meter(Some(1), MeterChange::new(1, 3, 4).unwrap())
        .unwrap();
    session.tempo = meters;
    session.revision += 1;
    let revalidation = proposal.revalidate_against(&session).unwrap();
    assert!(revalidation.proposal.is_none());
}

#[test]
fn proposal_new_track_and_tempo_are_one_group_and_keep_row_identity_in_subset_preview() {
    let mut session = Session::empty();
    let scope = EditScope::new(
        request(&session, 0..1_920),
        [ProposalOperation::CreateInstrument],
    )
    .with_empty_tempo(92);
    let proposal = propose(
        &session,
        &scope,
        vec![
            MidiOp::SetTempo(92),
            instrument("Verse"),
            instrument("Chorus"),
        ],
    )
    .unwrap();
    let groups = proposal.groups();
    assert_eq!(groups.len(), 2);
    let subset = BTreeSet::from([groups[1].id()]);
    let (preview, rows) = proposal.preview_with(&subset).unwrap();
    assert_eq!(
        rows.iter().map(ProposalRow::id).collect::<BTreeSet<_>>(),
        groups[1]
            .rows()
            .iter()
            .map(ProposalRow::id)
            .collect::<BTreeSet<_>>()
    );
    assert_eq!(preview.channels()[0].name(), "Chorus");
    assert_eq!(preview.tempo(), session.tempo());
    session
        .execute(Command::Approve(approval(
            &proposal,
            BTreeSet::from([groups[0].id()]),
        )))
        .unwrap();
    assert_eq!(session.tempo().initial_rate().bpm(), 92.);
    assert_eq!(session.channels()[0].name(), "Verse");
    session.execute(Command::Undo).unwrap();
    assert!(session.clips().is_empty());
    assert_eq!(session.tempo(), preview.tempo());
}
