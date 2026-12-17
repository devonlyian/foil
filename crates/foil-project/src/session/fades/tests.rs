use std::sync::Arc;

use super::*;
use crate::session::{
    Command, CompSelection, Placement, RecordedPass, RecordedTrack,
    editing::{ClipEdit, Edge, Operation, Selection},
    fixtures::{NEW_TRACK, add, recording_source, source},
    storage::{SaveTarget, read_project, save_project},
};

fn frame(frame: u64) -> Time {
    Time::from_frames(frame, 48_000).unwrap()
}

fn edit(session: &mut Session, operation: Operation) {
    session
        .execute(Command::EditClips(ClipEdit::new(session, operation)))
        .unwrap();
}

fn cross(left: ClipId, right: ClipId, duration: Time) -> Operation {
    Operation::SetCrossfade {
        left,
        right,
        duration,
    }
}

fn pair(left_slack: u64, right_slack: u64) -> (Session, ClipId, ClipId, ChannelId) {
    let mut session = Session::empty();
    add(
        &mut session,
        vec![source("left.wav", 48_000, 2_000 + left_slack)],
        Time::ZERO,
        NEW_TRACK,
    );
    let left = session.clips()[0].id();
    let track = session.clips()[0].channel();
    edit(
        &mut session,
        Operation::Trim {
            clip: left,
            edge: Edge::End,
            at: frame(2_000),
        },
    );
    add(
        &mut session,
        vec![source("right.wav", 48_000, 2_000 + right_slack)],
        frame(2_000),
        Placement::Sequence {
            target: Some(track),
        },
    );
    let right = session.clips()[1].id();
    if right_slack != 0 {
        edit(
            &mut session,
            Operation::Trim {
                clip: right,
                edge: Edge::Start,
                at: frame(2_000 + right_slack),
            },
        );
        edit(
            &mut session,
            Operation::Move {
                selection: Selection::Clips(vec![right]),
                at: frame(2_000),
                track,
            },
        );
    }
    (session, left, right, track)
}

#[test]
fn fade_competing_edges_preview_and_undo_restore_both_sides() {
    let (mut session, left, right, _) = pair(500, 500);
    for (clip, fade_in, fade_out) in [(left, frame(5), frame(6)), (right, frame(3), frame(4))] {
        edit(
            &mut session,
            Operation::SetFades {
                clip,
                fade_in,
                fade_out,
            },
        );
    }
    let set = ClipEdit::new(
        &session,
        cross(left, right, Time::from_ticks(frame(240).ticks() + 1)),
    );
    assert_eq!(
        session.preview_clips(&set).unwrap().fade_changes(),
        [left, right]
    );
    session.execute(Command::EditClips(set)).unwrap();
    let [fade] = session.crossfades() else {
        panic!("expected a crossfade")
    };
    assert_eq!(
        (fade.before_ticks, fade.after_ticks),
        (frame(120).ticks(), frame(120).ticks() + 1)
    );
    assert_eq!(
        session.clip(left).unwrap().fades(),
        Some((frame(5), Time::ZERO))
    );
    assert_eq!(
        session.clip(right).unwrap().fades(),
        Some((Time::ZERO, frame(4)))
    );
    session.execute(Command::Undo).unwrap();
    assert_eq!(
        session.clip(left).unwrap().fades(),
        Some((frame(5), frame(6)))
    );
    assert_eq!(
        session.clip(right).unwrap().fades(),
        Some((frame(3), frame(4)))
    );
    session.execute(Command::Redo).unwrap();

    let set = ClipEdit::new(
        &session,
        Operation::SetFades {
            clip: left,
            fade_in: frame(5),
            fade_out: frame(8),
        },
    );
    assert_eq!(
        session.preview_clips(&set).unwrap().fade_changes(),
        [left, right]
    );
    session.execute(Command::EditClips(set)).unwrap();
    assert!(session.crossfades().is_empty());
    session.execute(Command::Undo).unwrap();
    assert_eq!(
        session.crossfades()[0].duration().ticks(),
        frame(240).ticks() + 1
    );
}

#[test]
fn fade_bounds_shift_to_available_source_and_report_precise_maximum() {
    for (left_slack, right_slack, duration, expected) in [
        (0, 0, 0, [0, 0]),
        (500, 1, 240, [1, 239]),
        (1, 0, 1, [0, 1]),
        (0, 1, 1, [1, 0]),
    ] {
        let (mut session, left, right, _) = pair(left_slack, right_slack);
        let maximum = frame(left_slack + right_slack);
        assert_eq!(session.crossfade_limit(left, right), Ok(maximum));
        let invalid = ClipEdit::new(
            &session,
            cross(left, right, frame(left_slack + right_slack + 1)),
        );
        let revision = session.revision();
        assert_eq!(
            session.preview_clips(&invalid),
            Err(EditError::CrossfadeLimit { maximum })
        );
        assert_eq!(
            session.execute(Command::EditClips(invalid)),
            Err(EditError::CrossfadeLimit { maximum })
        );
        assert_eq!(session.revision(), revision);
        edit(&mut session, cross(left, right, frame(duration)));
        if duration == 0 {
            assert!(session.crossfades().is_empty());
            assert_eq!(session.revision(), revision);
        } else {
            let fade = session.crossfades()[0];
            assert_eq!(
                [fade.before_ticks, fade.after_ticks],
                expected.map(|n| frame(n).ticks())
            );
        }
        assert_eq!(
            session.crossfade_limit(right, left),
            Err(EditError::CrossfadeBoundary)
        );
    }
}

#[test]
fn fade_outer_edges_survive_split_and_only_copied_pairs_keep_transitions() {
    let (mut session, left, right, track) = pair(500, 500);
    edit(
        &mut session,
        Operation::SetFades {
            clip: left,
            fade_in: frame(120),
            fade_out: Time::ZERO,
        },
    );
    edit(&mut session, cross(left, right, frame(240)));
    let both = Selection::Clips(vec![left, right]);
    let clipboard = Arc::new(session.copy_clips(&both).unwrap());
    edit(&mut session, Operation::Duplicate(both));
    let [original, duplicate] = session.crossfades() else {
        panic!("a transition per pair")
    };
    assert_eq!(original.pair(), (left, right));
    assert_eq!(duplicate.duration(), frame(240));
    assert_eq!(
        session.clip(duplicate.left).unwrap().fades(),
        Some((frame(120), Time::ZERO))
    );
    session.execute(Command::Undo).unwrap();
    edit(
        &mut session,
        Operation::Split {
            clips: vec![left],
            at: frame(1_900),
        },
    );
    // The surviving 100-frame tail is too short for the original 120-frame overlap.
    assert!(session.crossfades().is_empty());
    assert_eq!(
        session.clip(left).unwrap().fades(),
        Some((frame(120), Time::ZERO))
    );
    session.execute(Command::Undo).unwrap();
    edit(
        &mut session,
        Operation::Split {
            clips: vec![left],
            at: frame(1_800),
        },
    );
    let [fade] = session.crossfades() else {
        panic!("keep surviving join")
    };
    assert_ne!(fade.left, left);
    assert_eq!(fade.duration(), frame(240));
    let move_right = ClipEdit::new(
        &session,
        Operation::Move {
            selection: Selection::Clips(vec![right]),
            at: frame(2_001),
            track,
        },
    );
    assert_eq!(
        session.preview_clips(&move_right).unwrap().fade_changes(),
        [right, fade.left]
    );
    session.execute(Command::EditClips(move_right)).unwrap();
    assert!(session.crossfades().is_empty());
    // Clipboard remembers the copied transition even after it is gone from the source.
    edit(
        &mut session,
        Operation::Paste {
            content: clipboard,
            at: frame(5_000),
            track,
        },
    );
    assert_eq!(session.crossfades()[0].duration(), frame(240));
    session.execute(Command::Undo).unwrap();
    assert!(session.crossfades().is_empty());
}

#[test]
fn fades_reopen_and_reject_overlapping_persisted_effects() {
    let (mut session, left, right, _) = pair(500, 500);
    edit(
        &mut session,
        Operation::SetFades {
            clip: left,
            fade_in: frame(120),
            fade_out: Time::ZERO,
        },
    );
    edit(&mut session, cross(left, right, frame(240)));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fade.foil");
    save_project(
        session.to_project_file().unwrap(),
        SaveTarget::Existing(path.clone()),
    )
    .unwrap();
    let file = read_project(&path).unwrap();
    let reopened = Session::from_project_file(file, Some(dir.path()), vec![None; 2]).unwrap();
    assert_eq!(reopened.crossfades(), session.crossfades());
    assert_eq!(
        reopened.clip(left).unwrap().fades(),
        Some((frame(120), Time::ZERO))
    );
    let mut invalid: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    invalid["clips"][0]["fade_out_ticks"] = frame(1).ticks().into();
    std::fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
    let invalid = read_project(&path).unwrap();
    assert!(Session::from_project_file(invalid, Some(dir.path()), vec![None; 2]).is_err());
}

fn recorded(session: &mut Session, track: ChannelId, path: &str, range: Range<u64>, active: bool) {
    let pass = RecordedPass::new(
        session.origin(),
        session.revision(),
        frame(range.start)..frame(range.end),
        vec![RecordedTrack::new(
            track,
            recording_source(path, 6_000),
            Time::ZERO,
        )],
    )
    .with_activation(active);
    session.execute(Command::RecordPass(pass)).unwrap();
}

#[test]
fn linked_comp_fades_use_shared_slack_and_leave_takes_unchanged() {
    let mut session = Session::empty();
    for _ in 0..2 {
        session.execute(Command::AddAudioTrack).unwrap();
    }
    let tracks = [session.channels()[0].id(), session.channels()[1].id()];
    for (i, track) in tracks.into_iter().enumerate() {
        recorded(&mut session, track, &format!("old-{i}.wav"), 0..5_000, true);
        recorded(
            &mut session,
            track,
            &format!("new-{i}.wav"),
            (i as u64 * 1_999)..5_000,
            false,
        );
    }
    assert!(session.crossfades().is_empty());
    let lanes = session.takes().to_vec();
    let take = session.recorded_takes(tracks[0]).nth(1).unwrap().id();
    let select = |session: &Session| {
        CompSelection::new(session, take, frame(2_000)..frame(3_500))
            .with_linked_tracks(tracks.to_vec())
    };
    session.execute(Command::Comp(select(&session))).unwrap();
    assert_eq!(session.crossfades().len(), 4);
    for fade in session.crossfades() {
        let join = session.clip(fade.left).unwrap().time_range().unwrap().end;
        assert_eq!(fade.duration(), frame(240));
        assert_eq!(
            fade.before_ticks,
            frame(if join == frame(2_000) { 1 } else { 120 }).ticks()
        );
    }
    for before in &lanes {
        assert_eq!(session.take(before.id()), Some(before));
    }
    let serial = session.revision();
    session.execute(Command::Comp(select(&session))).unwrap();
    assert_eq!(session.revision(), serial);
    session.execute(Command::Undo).unwrap();
    assert!(session.crossfades().is_empty());
    assert_eq!(session.takes(), lanes);
}

#[test]
fn continuous_wav_slices_do_not_get_automatic_comp_fades() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    recorded(&mut session, track, "same-pass.wav", 0..5_000, true);
    recorded(&mut session, track, "same-pass.wav", 0..5_000, false);
    let second = session.recorded_takes(track).nth(1).unwrap().id();
    let comp = CompSelection::new(&session, second, frame(2_000)..frame(3_500));
    assert_eq!(session.preview_comp_fades(&comp), Ok((0, 0)));
    session.execute(Command::Comp(comp)).unwrap();
    assert!(session.crossfades().is_empty());
    assert_eq!(
        session
            .clips()
            .iter()
            .filter(|clip| clip.take_id() == Some(second))
            .count(),
        1
    );
}

#[test]
fn comp_fade_preserves_hard_cut_if_take_bounds_have_no_slack() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    recorded(&mut session, track, "left-fade.wav", 0..2_000, true);
    recorded(&mut session, track, "right-fade.wav", 2_000..4_000, false);
    let second = session.recorded_takes(track).nth(1).unwrap().id();
    let comp = CompSelection::new(&session, second, frame(2_000)..frame(4_000));
    assert_eq!(session.preview_comp_fades(&comp), Ok((1, 0)));
    session.execute(Command::Comp(comp)).unwrap();
    assert!(session.crossfades().is_empty());
    assert_eq!(
        session.crossfade_limit(session.clips()[0].id(), session.clips()[1].id()),
        Ok(Time::ZERO)
    );
}
