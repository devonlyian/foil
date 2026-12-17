use crate::session::{Automation, ChangeId, ChannelId, DeviceId, RANGE, Session};

pub mod music;
pub mod proposal {
    pub use crate::session::proposal::{
        Approval, ApprovalAuthor, ApprovalRecord, ApprovedChange, ApprovedMidiDelta, ApprovedValue,
        EditScope, GroupId, GroupStatus, MidiProposal, MidiProposalBase, MidiProposalFollowUp,
        ProposalBranchError, ProposalGroup, ProposalOperation, ProposalRow, ProposalRowId,
        RequestScope, Revalidation, last_onset_notes,
    };
}

pub const REQUEST: &str = "보컬이 반주에 묻혀. 고음은 덜 쏘게 해 줘.";
pub const PROPOSAL_BRANCH: &str = "ai/vocal-mix";

const CHANGES: [ChangeId; 2] = [ChangeId::VocalEq, ChangeId::PianoEq];
const DEFAULT_DB: f32 = 0.;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Proposal {
    pub id: ChangeId,
    pub origin: u64,
    pub proposed: Automation,
    pub expected_db: f32,
    pub decision: Decision,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Decision {
    pub status: Status,
    pub checked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pending,
    Applied,
    Discarded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Block {
    EqBypassed,
    ChannelMuted,
    MasterMuted,
    OtherSolo,
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preview {
    Before,
    NoSelection,
    Blocked,
    Ready,
    Active,
    OutsideRange,
}

#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct Row {
    pub id: ChangeId,
    pub proposed: Automation,
    pub expected_db: f32,
    pub status: Status,
    pub checked: bool,
    pub block: Option<Block>,
    /// Whether B includes this pending proposal, independent of the playhead.
    pub included: bool,
    /// Whether the playhead is inside the included proposal's range.
    pub active: bool,
    pub working: Option<Automation>,
    /// The effective A/B range curve, omitted when its path is blocked.
    pub curve: Option<Automation>,
    /// The stored value of the segment being reviewed.
    pub working_db: f32,
    /// The value at the playhead, including an active B proposal.
    pub current_db: f32,
}

#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct ReviewState {
    pub rows: [Row; 2],
    pub selected: usize,
    pub pending: usize,
    pub can_apply: bool,
    pub preview: bool,
    pub phase: Preview,
}

fn target(id: ChangeId) -> Automation {
    let (channel, hz, db) = match id {
        ChangeId::VocalEq => (ChannelId::Vocal, 3200, -1.5),
        ChangeId::PianoEq => (ChannelId::Piano, 2800, -2.),
    };
    Automation {
        channel,
        hz,
        start: RANGE.start,
        end: RANGE.end,
        db,
    }
}

pub(crate) fn proposals(origin: u64) -> [Proposal; 2] {
    CHANGES.map(|id| Proposal {
        id,
        origin,
        proposed: target(id),
        expected_db: DEFAULT_DB,
        decision: Decision {
            status: Status::Pending,
            checked: id == ChangeId::VocalEq,
        },
    })
}

fn same_target(left: Automation, right: Automation) -> bool {
    left.channel == right.channel
        && left.hz == right.hz
        && left.start == right.start
        && left.end == right.end
}

impl Session {
    pub fn review(&self, beat: f64) -> Option<ReviewState> {
        let proposals = self.proposals.as_ref()?;
        let has_solo = self.has_solo();
        let rows = std::array::from_fn(|i| {
            let id = CHANGES[i];
            let Proposal {
                id: proposal_id,
                origin,
                proposed,
                expected_db,
                decision: Decision { status, checked },
            } = proposals[i];
            let target = target(id);
            let working = self.automation(id);
            let working_db = working.map_or(DEFAULT_DB, |automation| automation.db);
            let pending = status == Status::Pending;
            let block = if pending
                && (proposal_id != id
                    || origin != self.origin()
                    || !same_target(proposed, target)
                    || working.is_some_and(|automation| !same_target(automation, target))
                    || expected_db != working_db)
            {
                Some(Block::Conflict)
            } else if status != Status::Discarded {
                self.route_block(target.channel, has_solo)
            } else {
                None
            };
            let included = self.preview && pending && checked && block.is_none();
            let active = included && (proposed.start..proposed.end).contains(&beat);
            let curve = if block.is_some() {
                None
            } else if included {
                Some(proposed)
            } else {
                working
            };
            let current_db = if active {
                proposed.db
            } else {
                working
                    .filter(|automation| (automation.start..automation.end).contains(&beat))
                    .map_or(DEFAULT_DB, |automation| automation.db)
            };
            Row {
                id,
                proposed,
                expected_db,
                status,
                checked,
                block,
                included,
                active,
                working,
                curve,
                working_db,
                current_db,
            }
        });
        let mut pending = 0;
        let mut selected = 0;
        let mut eligible = 0;
        for row in &rows {
            if row.status == Status::Pending {
                pending += 1;
                if row.checked {
                    selected += 1;
                    eligible += usize::from(row.block.is_none());
                }
            }
        }
        let phase = if !self.preview {
            Preview::Before
        } else if selected == 0 {
            Preview::NoSelection
        } else if eligible == 0 {
            Preview::Blocked
        } else if beat < RANGE.start {
            Preview::Ready
        } else if RANGE.contains(&beat) {
            Preview::Active
        } else {
            Preview::OutsideRange
        };
        Some(ReviewState {
            rows,
            selected,
            pending,
            can_apply: selected > 0 && selected == eligible,
            preview: self.preview,
            phase,
        })
    }

    pub(crate) fn proposal_mut(&mut self, id: ChangeId) -> Option<&mut Proposal> {
        let slot = match id {
            ChangeId::VocalEq => 0,
            ChangeId::PianoEq => 1,
        };
        Some(&mut self.proposals.as_mut()?[slot])
    }

    pub fn set_checked(&mut self, id: ChangeId, checked: bool) {
        if let Some(proposal) = self.proposal_mut(id)
            && proposal.decision.status == Status::Pending
        {
            proposal.decision.checked = checked;
        }
    }

    pub fn set_preview(&mut self, preview: bool) {
        if self.is_demo() {
            self.preview = preview;
        }
    }

    fn route_block(&self, channel: ChannelId, has_solo: bool) -> Option<Block> {
        if self.bypassed(channel, DeviceId::Eq) {
            Some(Block::EqBypassed)
        } else {
            self.route_gate(channel, has_solo)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{Command, Param};

    fn demo_review(session: &Session, beat: f64) -> ReviewState {
        session.review(beat).expect("demo review")
    }

    fn both_selected() -> Session {
        let mut session = Session::demo();
        session.set_checked(ChangeId::PianoEq, true);
        session
    }

    #[test]
    fn eq_bypass_excludes_only_its_route_and_rejects_the_batch() {
        let mut session = both_selected();
        let bypass = Command::Bypass(ChannelId::Vocal, DeviceId::Eq);
        session.execute(bypass).unwrap();
        let review = demo_review(&session, 17.);
        let [vocal, piano] = review.rows;
        assert_eq!(review.selected, 2);
        assert_eq!(review.phase, Preview::Active);
        assert_eq!(vocal.block, Some(Block::EqBypassed));
        assert!(vocal.checked);
        assert!(!vocal.active);
        assert_eq!(vocal.curve, None);
        assert_eq!(vocal.current_db, 0.);
        assert_eq!(vocal.proposed.db, -1.5);
        assert!(piano.active);
        assert_eq!(piano.curve, Some(piano.proposed));
        assert_eq!(piano.current_db, -2.);
        assert!(!review.can_apply);
        assert!(session.execute(Command::ApplySelected).is_err());
        assert!(
            demo_review(&session, 17.)
                .rows
                .iter()
                .all(|row| { row.status == Status::Pending && row.working.is_none() })
        );

        // Rejected approval must not take the place of the last real edit in history.
        session.execute(Command::Undo).unwrap();
        let review = demo_review(&session, 17.);
        assert!(review.can_apply);
        assert!(review.rows.iter().all(|row| row.checked && row.active));
        session.execute(Command::Redo).unwrap();
        session.execute(Command::Undo).unwrap();
        session
            .execute(Command::Bypass(ChannelId::Vocal, DeviceId::Comp))
            .unwrap();
        let review = demo_review(&session, 17.);
        assert!(review.can_apply);
        assert!(review.rows.iter().all(|row| row.active));
    }

    #[test]
    fn mute_outweighs_solo_and_master_mute_blocks_both_routes() {
        let mut session = both_selected();
        session.execute(Command::Solo(ChannelId::Vocal)).unwrap();
        let [vocal, piano] = demo_review(&session, 17.).rows;
        assert!(vocal.active);
        assert_eq!(piano.block, Some(Block::OtherSolo));
        session.execute(Command::Mute(ChannelId::Vocal)).unwrap();
        let review = demo_review(&session, 17.);
        assert_eq!(review.rows[0].block, Some(Block::ChannelMuted));
        assert_eq!(review.rows[1].block, Some(Block::OtherSolo));
        assert_eq!(review.phase, Preview::Blocked);
        assert!(!review.can_apply);
        assert!(session.execute(Command::ApplySelected).is_err());

        session.execute(Command::Mute(ChannelId::Vocal)).unwrap();
        session.execute(Command::Mute(ChannelId::Master)).unwrap();
        let review = demo_review(&session, 17.);
        assert_eq!(review.phase, Preview::Blocked);
        assert!(review.rows.iter().all(|row| {
            row.checked && row.block == Some(Block::MasterMuted) && row.curve.is_none()
        }));
        assert!(session.execute(Command::ApplySelected).is_err());

        session.execute(Command::Mute(ChannelId::Master)).unwrap();
        session.execute(Command::Solo(ChannelId::Piano)).unwrap();
        let review = demo_review(&session, 17.);
        assert!(review.can_apply);
        assert!(review.rows.iter().all(|row| row.active));
    }

    #[test]
    fn before_and_mixer_history_preserve_checks_without_editing_mix() {
        let mut session = Session::demo();
        session.set_checked(ChangeId::VocalEq, false);
        let review = demo_review(&session, 17.);
        assert_eq!(review.phase, Preview::NoSelection);
        assert!(!review.can_apply);
        assert!(session.execute(Command::ApplySelected).is_err());
        assert!(session.execute(Command::Undo).is_err());

        session
            .execute(Command::Set(Param::Gain(ChannelId::Vocal), -4.))
            .unwrap();
        session.set_checked(ChangeId::PianoEq, true);
        session.set_preview(false);
        let review = demo_review(&session, 17.);
        assert_eq!(review.phase, Preview::Before);
        assert_eq!(review.selected, 1);
        assert!(review.can_apply);
        assert!(
            review
                .rows
                .iter()
                .all(|row| !row.active && row.curve.is_none())
        );
        session.execute(Command::Undo).unwrap();
        assert!(!session.dirty());
        assert_eq!(demo_review(&session, 17.).phase, Preview::Before);
        assert!(demo_review(&session, 17.).rows[1].checked);
        session.execute(Command::Redo).unwrap();

        session.set_preview(true);
        let [vocal, piano] = demo_review(&session, 17.).rows;
        assert!(!vocal.checked && !vocal.active);
        assert!(piano.checked && piano.active);
    }

    #[test]
    fn decision_history_preserves_later_checks_and_ab_mode() {
        let mut session = Session::demo();
        session.execute(Command::ApplySelected).unwrap();
        session.set_checked(ChangeId::PianoEq, true);
        session.set_preview(false);

        session.execute(Command::Undo).unwrap();
        let review = demo_review(&session, 17.);
        assert_eq!(review.phase, Preview::Before);
        assert_eq!(review.selected, 2);
        assert!(review.rows.iter().all(|row| row.status == Status::Pending));
        session.execute(Command::Redo).unwrap();
        let review = demo_review(&session, 17.);
        assert_eq!(review.phase, Preview::Before);
        assert_eq!(review.rows[0].status, Status::Applied);
        assert!(review.rows[1].checked);

        session.execute(Command::Discard).unwrap();
        session.set_checked(ChangeId::VocalEq, true);
        session.set_checked(ChangeId::PianoEq, true);
        let review = demo_review(&session, 17.);
        assert!(!review.can_apply);
        assert!(review.rows.iter().all(|row| !row.checked));
        session.execute(Command::Undo).unwrap();
        let [vocal, piano] = demo_review(&session, 17.).rows;
        assert_eq!(vocal.status, Status::Applied);
        assert_eq!(piano.status, Status::Pending);
        assert!(piano.checked);
    }

    #[test]
    fn preview_and_applied_values_use_the_same_half_open_range() {
        let mut session = Session::demo();
        let boundaries = [
            (15.75, Preview::Ready, 0.),
            (16., Preview::Active, -1.5),
            (31.75, Preview::Active, -1.5),
            (32., Preview::OutsideRange, 0.),
        ];
        for (beat, phase, db) in boundaries {
            let review = demo_review(&session, beat);
            let vocal = review.rows[0];
            assert_eq!(review.phase, phase);
            assert!(review.can_apply);
            assert_eq!(vocal.curve, Some(vocal.proposed));
            assert_eq!(vocal.active, phase == Preview::Active);
            assert_eq!(vocal.current_db, db);
            assert_eq!(vocal.working_db, 0.);
        }

        session.set_preview(false);
        assert!(demo_review(&session, 32.).can_apply);
        session.execute(Command::ApplySelected).unwrap();
        for preview in [false, true] {
            session.set_preview(preview);
            for (beat, _, db) in boundaries {
                let vocal = demo_review(&session, beat).rows[0];
                assert_eq!(vocal.status, Status::Applied);
                assert_eq!(vocal.working_db, -1.5);
                assert_eq!(vocal.current_db, db);
                assert_eq!(vocal.curve, Some(vocal.proposed));
                assert!(!vocal.included && !vocal.active);
            }
        }
        session
            .execute(Command::Bypass(ChannelId::Vocal, DeviceId::Eq))
            .unwrap();
        let vocal = demo_review(&session, 16.).rows[0];
        assert_eq!(vocal.block, Some(Block::EqBypassed));
        assert_eq!(vocal.curve, None);
        assert_eq!(vocal.working_db, -1.5);
    }

    #[test]
    fn stale_proposal_identity_or_baseline_never_partially_applies() {
        let edits: [fn(&mut Proposal); 6] = [
            |p| p.expected_db = 1.,
            |p| p.origin = p.origin.wrapping_add(1),
            |p| p.proposed.channel = ChannelId::Piano,
            |p| p.proposed.hz = 2800,
            |p| p.proposed.end = 31.,
            |p| p.id = ChangeId::PianoEq,
        ];
        for edit in edits {
            let mut session = both_selected();
            edit(&mut session.proposals.as_mut().expect("demo proposals")[0]);
            let review = demo_review(&session, 17.);
            let [vocal, piano] = review.rows;
            assert_eq!(vocal.block, Some(Block::Conflict));
            assert_eq!(vocal.working_db, 0.);
            assert_eq!(vocal.proposed.db, -1.5);
            assert!(!vocal.active);
            assert!(piano.active);
            assert!(!review.can_apply);
            assert!(session.execute(Command::ApplySelected).is_err());
            assert!(!session.dirty());
            assert!(
                demo_review(&session, 17.)
                    .rows
                    .iter()
                    .all(|row| { row.status == Status::Pending && row.working.is_none() })
            );

            session.set_checked(ChangeId::VocalEq, false);
            assert!(demo_review(&session, 17.).can_apply);
            session.execute(Command::ApplySelected).unwrap();
            let [vocal, piano] = demo_review(&session, 17.).rows;
            assert_eq!(vocal.status, Status::Pending);
            assert!(vocal.working.is_none());
            assert_eq!(piano.status, Status::Applied);
            assert_eq!(piano.working_db, -2.);
        }
    }
}
