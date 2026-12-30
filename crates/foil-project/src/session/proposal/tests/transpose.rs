//! The restricted proposal an extension tool can make: transposing exactly the selected notes.

use super::*;

/// The clip starts away from zero, so request pulses differ from note pulses.
const START: u64 = 1_920;

fn song(notes: Vec<NoteInput>) -> (Session, ClipId) {
    let mut session = Session::empty();
    execute(
        &mut session,
        MidiOp::AddTrack {
            name: Arc::from("Keys"),
            clips: vec![MidiClipInput::new(
                "Keys",
                START,
                1_920,
                notes,
                vec![CcInput::new(0, 7, 0, 90), CcInput::new(0, 7, 1_600, 110)],
            )],
        },
    );
    let id = session.clips()[0].id();
    (session, id)
}

fn chord() -> (Session, ClipId) {
    song(vec![
        note(100, 60, 90),
        NoteInput::new(3, 64, 500, 120, 100),
        note(500, 67, 96),
    ])
}

fn event(session: &Session, clip: ClipId, pitch: u8) -> EventId {
    phrase(session, clip)
        .notes()
        .iter()
        .find(|note| note.pitch == pitch)
        .unwrap()
        .id
}

fn selection(
    session: &Session,
    clip: ClipId,
    notes: impl IntoIterator<Item = EventId>,
) -> EditScope {
    let request = request(session, START..START + 1_920).with_selection(
        [session.clip(clip).unwrap().channel()],
        [clip],
        notes,
    );
    EditScope::new(request, [ProposalOperation::EditEvents])
}

fn transpose(
    session: &Session,
    scope: &EditScope,
    shifts: &[(EventId, i16)],
) -> Result<EditProposal, EditError> {
    session
        .freeze_proposal_base(scope)?
        .propose_transpose(shifts)
}

fn refusal(session: &Session, scope: &EditScope, shifts: &[(EventId, i16)]) -> EditError {
    transpose(session, scope, shifts).unwrap_err()
}

fn extension_author() -> ApprovalAuthor {
    ApprovalAuthor::new("studio.transpose/upOctave", "foil-extension", "1.0.0")
}

fn extension_approval(proposal: &EditProposal) -> Approval {
    proposal
        .approval(checked(proposal), extension_author())
        .unwrap()
}

#[test]
fn extension_transpose_changes_only_pitch_and_is_one_undo_entry() {
    let (mut session, clip) = chord();
    let original = phrase(&session, clip).clone();
    let low = event(&session, clip, 60);
    let high = event(&session, clip, 64);
    let scope = selection(&session, clip, [low, high]);
    let proposal = transpose(&session, &scope, &[(low, 12), (high, 12)]).unwrap();

    let expected: Vec<MidiNote> = original
        .notes()
        .iter()
        .map(|note| {
            let mut note = *note;
            if note.id == low || note.id == high {
                note.pitch += 12;
            }
            note
        })
        .collect();
    let by_id = |notes: &[MidiNote]| {
        let mut notes = notes.to_vec();
        notes.sort_by_key(|note| note.id);
        notes
    };
    let b = session
        .candidate_with(&proposal, &checked(&proposal))
        .unwrap();
    assert_eq!(by_id(phrase(&b, clip).notes()), by_id(&expected));
    assert_eq!(phrase(&b, clip).cc(), original.cc());
    assert_eq!(phrase(&session, clip), &original);

    let history = session.history().past().len();
    session
        .execute(Command::Approve(extension_approval(&proposal)))
        .unwrap();
    assert_eq!(session.history().past().len(), history + 1);
    assert_eq!(by_id(phrase(&session, clip).notes()), by_id(&expected));
    assert_eq!(
        session.approvals()[0].request_id(),
        scope.request().request_id()
    );
    let record = session.approvals()[0].clone();

    session.execute(Command::Undo).unwrap();
    assert_eq!(phrase(&session, clip), &original);
    assert!(session.approvals().is_empty());
    session.execute(Command::Redo).unwrap();
    assert_eq!(by_id(phrase(&session, clip).notes()), by_id(&expected));
    assert_eq!(phrase(&session, clip).cc(), original.cc());
    assert_eq!(session.approvals(), &[record]);
}

#[test]
fn extension_transpose_approval_and_attribution_survive_reopening() {
    let (mut session, clip) = chord();
    let id = event(&session, clip, 60);
    let proposal = transpose(&session, &selection(&session, clip, [id]), &[(id, -12)]).unwrap();
    session
        .execute(Command::Approve(extension_approval(&proposal)))
        .unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = save_project(
        session.to_project_file().unwrap(),
        SaveTarget::New(root.path().join("transpose.foil")),
    )
    .unwrap();
    let reloaded =
        Session::from_project_file(read_project(&path).unwrap(), path.parent(), vec![]).unwrap();
    assert_eq!(reloaded.approvals(), session.approvals());
    assert_eq!(phrase(&reloaded, clip), phrase(&session, clip));
    assert_eq!(event(&reloaded, clip, 48), id);
}

#[test]
fn extension_transpose_reaches_both_ends_of_the_pitch_range_and_no_further() {
    let (session, clip) = song(vec![note(100, 60, 90), note(500, 120, 90)]);
    let low = event(&session, clip, 60);
    let high = event(&session, clip, 120);
    let scope = selection(&session, clip, [low, high]);

    let proposal = transpose(&session, &scope, &[(low, -60), (high, 7)]).unwrap();
    let b = proposal.candidate_with(&checked(&proposal)).unwrap();
    assert_eq!(event(&b, clip, 0), low);
    assert_eq!(event(&b, clip, 127), high);

    for shifts in [
        // One valid note must not get through beside an invalid one.
        &[(low, 12), (high, 12)][..],
        &[(low, -61)],
        &[(low, 0)],
        &[(low, 12), (high, 0)],
        &[(low, 128)],
        &[(high, -128)],
        &[(low, i16::MAX)],
        &[(high, i16::MIN)],
    ] {
        assert_eq!(
            refusal(&session, &scope, shifts),
            EditError::ProposalBounds,
            "{shifts:?}"
        );
    }
}

#[test]
fn extension_transpose_never_reaches_beyond_the_selected_notes() {
    let (session, clip) = chord();
    let selected = event(&session, clip, 60);
    let other = event(&session, clip, 67);
    let cc = phrase(&session, clip).cc()[0].id;
    let missing = EventId(u64::MAX);
    let scope = selection(&session, clip, [selected]);
    for shifts in [
        &[][..],
        &[(other, 1)],
        &[(selected, 1), (other, 1)],
        &[(cc, 1)],
        &[(missing, 1)],
        &[(selected, 1), (selected, 1)],
        &[(selected, 1), (selected, -1)],
    ] {
        assert_eq!(
            refusal(&session, &scope, shifts),
            EditError::ProposalPermission,
            "{shifts:?}"
        );
    }

    // An empty selection must not widen to the whole clip.
    let empty = selection(&session, clip, []);
    for shifts in [&[][..], &[(selected, 1)]] {
        assert_eq!(
            refusal(&session, &empty, shifts),
            EditError::ProposalPermission,
            "{shifts:?}"
        );
    }

    for stray in [cc, missing] {
        let scope = selection(&session, clip, [selected, stray]);
        assert_eq!(
            refusal(&session, &scope, &[(selected, 1)]),
            EditError::InvalidMidi
        );
    }
}

#[test]
fn extension_transpose_requires_edit_permission_one_matching_clip_and_no_lock() {
    let (mut session, clip) = chord();
    execute(&mut session, instrument("Other"));
    let other_track = session.channels()[1].id();
    let other_clip = session.clips()[1].id();
    let track = session.clip(clip).unwrap().channel();
    let first = event(&session, clip, 60);
    let second = event(&session, clip, 64);
    let shifts = [(first, 1), (second, 1)];
    let scope = selection(&session, clip, [first, second]);

    let readonly = EditScope::new(scope.request().clone(), []);
    assert_eq!(
        refusal(&session, &readonly, &shifts),
        EditError::ProposalPermission
    );

    for locked in [
        scope.clone().with_locks([], [], [second]),
        scope.clone().with_locks([], [clip], []),
        scope.clone().with_locks([track], [], []),
    ] {
        assert_eq!(
            refusal(&session, &locked, &shifts),
            EditError::ProposalLocked
        );
    }

    for (tracks, clips) in [
        (vec![other_track], vec![clip]),
        (vec![track, other_track], vec![clip]),
        (vec![track], vec![clip, other_clip]),
        (vec![track], vec![]),
        (vec![], vec![clip]),
    ] {
        let request = request(&session, START..START + 1_920).with_selection(
            tracks.clone(),
            clips.clone(),
            [first, second],
        );
        let scope = EditScope::new(request, [ProposalOperation::EditEvents]);
        assert_eq!(
            refusal(&session, &scope, &shifts),
            EditError::ProposalPermission,
            "{tracks:?} {clips:?}"
        );
    }
}

#[test]
fn extension_transpose_request_range_counts_from_the_start_of_the_song() {
    let (session, clip) = chord();
    let id = event(&session, clip, 60);
    let scope = |pulses| {
        let request = request(&session, pulses).with_selection(
            [session.clip(clip).unwrap().channel()],
            [clip],
            [id],
        );
        EditScope::new(request, [ProposalOperation::EditEvents])
    };
    // The note is 100..190 in its clip.
    assert!(transpose(&session, &scope(START + 100..START + 190), &[(id, 1)]).is_ok());
    for pulses in [100..190, START + 101..START + 190, START + 100..START + 189] {
        assert_eq!(
            refusal(&session, &scope(pulses), &[(id, 1)]),
            EditError::ProposalBounds
        );
    }
}

#[test]
fn extension_transpose_takes_at_most_256_notes() {
    let (session, clip) = song(
        (0..257)
            .map(|at| NoteInput::new(0, 60, at * 7, 5, 90))
            .collect(),
    );
    let ids: Vec<EventId> = phrase(&session, clip)
        .notes()
        .iter()
        .map(|note| note.id)
        .collect();
    let shifts: Vec<(EventId, i16)> = ids.iter().map(|&id| (id, 1)).collect();

    let scope = selection(&session, clip, ids[..256].iter().copied());
    assert!(transpose(&session, &scope, &shifts[..256]).is_ok());

    let scope = selection(&session, clip, ids.iter().copied());
    assert!(transpose(&session, &scope, &shifts).is_err());
    // The selection itself is over the limit, however few notes are shifted.
    assert!(transpose(&session, &scope, &shifts[..1]).is_err());
}

#[test]
fn extension_transpose_cannot_be_applied_after_the_song_moved_on() {
    let (mut session, clip) = chord();
    let base = checkpoint(&mut session);
    let id = event(&session, clip, 60);
    let scope = selection(&session, clip, [id]);
    let frozen = session.freeze_proposal_base(&scope).unwrap();
    let proposal = frozen.propose_transpose(&[(id, 12)]).unwrap();
    let approval = extension_approval(&proposal);
    let original = phrase(&session, clip).clone();

    let transition = session
        .prepare_version(VersionOp::CreateBranch {
            name: "Elsewhere".into(),
            from: VersionFrom::Checkpoint(base),
            switch: true,
        })
        .unwrap();
    session.commit_version(transition).unwrap();
    assert_eq!(
        session.execute(Command::Approve(approval.clone())),
        Err(EditError::StaleProposal)
    );
    assert_eq!(phrase(&session, clip), &original);

    let (mut session, clip) = chord();
    let id = event(&session, clip, 60);
    let scope = selection(&session, clip, [id]);
    let frozen = session.freeze_proposal_base(&scope).unwrap();
    execute(&mut session, instrument("Unrelated"));
    assert_eq!(
        session.freeze_proposal_base(&scope).unwrap_err(),
        EditError::StaleProposal
    );
    // A late answer is still built from the frozen song, and still cannot be applied.
    let late = frozen.propose_transpose(&[(id, 12)]).unwrap();
    assert_eq!(
        session
            .candidate_with(&late, &checked(&late))
            .map(|_| ())
            .unwrap_err(),
        EditError::StaleProposal
    );
    assert_eq!(
        session.execute(Command::Approve(extension_approval(&late))),
        Err(EditError::StaleProposal)
    );
    assert_eq!(event(&session, clip, 60), id);
    assert!(session.approvals().is_empty());
}

#[test]
fn extension_transpose_is_applied_once_and_not_after_revocation() {
    let (mut session, clip) = chord();
    let id = event(&session, clip, 60);
    let scope = selection(&session, clip, [id]);
    let proposal = transpose(&session, &scope, &[(id, 12)]).unwrap();
    let approval = extension_approval(&proposal);
    session.execute(Command::Approve(approval.clone())).unwrap();
    let history = session.history().past().len();
    assert_eq!(
        session.execute(Command::Approve(approval)),
        Err(EditError::StaleProposal)
    );
    assert_eq!(session.history().past().len(), history);
    assert_eq!(event(&session, clip, 72), id);

    let scope = selection(&session, clip, [id]);
    let proposal = transpose(&session, &scope, &[(id, -12)]).unwrap();
    session.revoke_approvals().unwrap();
    assert_eq!(
        session.execute(Command::Approve(extension_approval(&proposal))),
        Err(EditError::ProposalPermission)
    );
    assert_eq!(event(&session, clip, 72), id);
    assert_eq!(session.approvals().len(), 1);
}
