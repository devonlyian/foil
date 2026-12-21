use super::*;
use crate::session::{
    editing::{ClipEdit, Operation, Selection},
    fixtures::{NEW_TRACK, add, media, source},
};

fn apply(session: &mut Session, op: VersionOp) {
    let prepared = session.prepare_version(op).unwrap();
    session.commit_version(prepared).unwrap();
}

#[test]
fn versions_restore_preserves_the_checkpoint_tree_and_is_one_edit() {
    let mut session = Session::empty();
    let gain = Param::Gain(ChannelId::Master);
    apply(
        &mut session,
        VersionOp::Checkpoint {
            label: "Original".into(),
            reason: VersionReason::Manual,
        },
    );
    let original = session.versions().current().head().unwrap();
    session.execute(Command::Set(gain, -6.)).unwrap();
    apply(
        &mut session,
        VersionOp::Checkpoint {
            label: "Quieter".into(),
            reason: VersionReason::Manual,
        },
    );
    let later = session.versions().current().head().unwrap();
    let before = session.history().past().len();
    apply(&mut session, VersionOp::Restore(original));
    assert_eq!(session.value(gain), Some(0.));
    assert_eq!(session.history().past().len(), before + 1);
    assert_eq!(session.versions().current().head(), Some(later));
    assert_eq!(
        session.versions().checkpoint(later).unwrap().parent(),
        Some(original)
    );
    let safety = session.versions().checkpoints().next_back().unwrap();
    assert_eq!(safety.reason(), VersionReason::BeforeRestore);
    assert_eq!(safety.song().value(gain), Some(-6.));
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.value(gain), Some(-6.));
    session.execute(Command::Redo).unwrap();
    assert_eq!(session.value(gain), Some(0.));
}

#[test]
fn automation_restore_and_undo_move_curve_and_base_together() {
    use crate::session::automation::{
        AutomationEdit, AutomationOp, AutomationPoint, Interpolation,
    };
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let gain = Param::Gain(session.channels()[0].id());
    session.execute(Command::Set(gain, -3.)).unwrap();
    let insert = |session: &mut Session, db| {
        let point = AutomationPoint::new(960, db, Interpolation::Smooth);
        session
            .execute(Command::Automation(AutomationEdit::new(
                session,
                gain,
                AutomationOp::Insert(point),
            )))
            .unwrap();
    };
    insert(&mut session, -12.);
    apply(
        &mut session,
        VersionOp::Checkpoint {
            label: "Verse".into(),
            reason: VersionReason::Manual,
        },
    );
    let original = session.versions().current().head().unwrap();
    session
        .execute(Command::Automation(AutomationEdit::new(
            &session,
            gain,
            AutomationOp::Remove { pulse: 960 },
        )))
        .unwrap();
    session.execute(Command::Set(gain, -7.)).unwrap();
    insert(&mut session, 2.);
    apply(&mut session, VersionOp::Restore(original));
    assert_eq!(session.value(gain), Some(-3.));
    assert_eq!(session.effective_value(gain, 1.), Some(-12.));
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.value(gain), Some(-7.));
    assert_eq!(session.effective_value(gain, 1.), Some(2.));
}
#[test]
fn versions_forks_reuse_the_current_checkpoint_and_reject_duplicate_names() {
    let mut session = Session::empty();
    apply(
        &mut session,
        VersionOp::Checkpoint {
            label: "Original".into(),
            reason: VersionReason::Manual,
        },
    );
    let root = session.versions().current().head().unwrap();
    for name in ["A", "B"] {
        apply(
            &mut session,
            VersionOp::CreateBranch {
                name: name.into(),
                from: VersionFrom::Working,
                switch: false,
            },
        );
        let branch = session.versions().branches().next_back().unwrap();
        assert_eq!(branch.base(), Some(root));
        assert_eq!(branch.head(), Some(root));
    }
    assert_eq!(session.versions().checkpoints().len(), 1);
    assert!(matches!(
        session.prepare_version(VersionOp::CreateBranch {
            name: " A ".into(),
            from: VersionFrom::Working,
            switch: true
        }),
        Err(VersionError::DuplicateBranch)
    ));
    let pending = session
        .prepare_version(VersionOp::Switch(
            session.versions().branches().next_back().unwrap().id(),
        ))
        .unwrap();
    session.execute(Command::Mute(ChannelId::Master)).unwrap();
    let main = session.versions().active_branch();
    assert_eq!(session.commit_version(pending), Err(VersionError::Stale));
    assert_eq!(session.versions().active_branch(), main);
}

#[test]
fn versions_save_point_covers_later_changes_on_inactive_branches() {
    let mut session = Session::empty();
    let main = session.versions().active_branch();
    apply(
        &mut session,
        VersionOp::CreateBranch {
            name: "Alternate".into(),
            from: VersionFrom::Working,
            switch: true,
        },
    );
    let alternate = session.versions().active_branch();
    let point = session.save_point();
    session.execute(Command::Mute(ChannelId::Master)).unwrap();
    apply(&mut session, VersionOp::Switch(main));
    session.mark_saved(point);
    assert!(session.dirty());
    assert!(
        session
            .versions()
            .branch(alternate)
            .unwrap()
            .working()
            .unwrap()
            .muted(ChannelId::Master)
    );
    assert!(
        !session.checkpoint_is_saved(session.versions().checkpoints().next_back().unwrap().id())
    );
    apply(&mut session, VersionOp::Switch(alternate));
    session.execute(Command::Undo).unwrap();
    assert!(!session.muted(ChannelId::Master));
    session.mark_saved(session.save_point());
    assert!(!session.dirty());
}

#[test]
fn versions_safety_checkpoints_are_deduplicated_without_dirtying_music() {
    let mut session = Session::empty();
    for _ in 0..2 {
        apply(
            &mut session,
            VersionOp::Checkpoint {
                label: "Safety".into(),
                reason: VersionReason::BeforeAgent,
            },
        );
        assert!(!session.dirty());
        assert_eq!(session.versions().current().head(), None);
    }
    assert_eq!(session.versions().checkpoints().len(), 1);
    assert!(!session.checkpoint_is_saved(session.versions().checkpoints().next().unwrap().id()));
}

#[test]
fn versions_switch_and_undo_keep_media_needed_by_deleted_clips() {
    let mut session = Session::empty();
    let source = source("take.wav", 48_000, 48_000);
    add(&mut session, vec![source.clone()], Time::ZERO, NEW_TRACK);
    let id = session.clips()[0].id();
    let media_id = media(&session.clips()[0]);
    let main = session.versions().active_branch();
    session
        .execute(Command::EditClips(ClipEdit::new(
            &session,
            Operation::Delete(Selection::Clips(vec![id])),
        )))
        .unwrap();
    apply(
        &mut session,
        VersionOp::CreateBranch {
            name: "Fork".into(),
            from: VersionFrom::Working,
            switch: true,
        },
    );
    assert!(session.clips().is_empty());
    apply(&mut session, VersionOp::Switch(main));
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.clip(id).map(|clip| media(clip)), Some(media_id));
    assert_eq!(session.media(media_id).unwrap().fingerprint(), &source);
}
