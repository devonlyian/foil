mod remeasure;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use foil_ai::{
    coordinator::{MusicScope, Targets, TimingSummary},
    tools::ToolId,
};
use foil_project::{
    review::music::{
        ComparisonCacheKey, ComparisonMode, ComparisonSideKey, ComparisonVersion, MusicChange,
        MusicChangeKey, MusicRange, MusicValue,
    },
    review::proposal::{EditProposal, GroupId, GroupStatus, ProposalBranchError, ProposalGroup},
    session::{
        ChannelId, Command, Session,
        versions::{CheckpointId, SongSnapshot},
    },
    time::Time,
};
use gpui_kit::{Context, SharedString, Window};

use self::remeasure::Remeasured;
use super::{
    Authority, Publishing, Route, host::MixContext, proposal_error, scope::music_at, tools_ids,
};
use crate::{
    arrange::FoilApp,
    comparison::ComparisonInput,
    connections::ConnectionService,
    messages::{Notice, assistant as m},
};

pub(super) struct PendingReview {
    proposal: EditProposal,
    revalidation_base: EditProposal,
    original: EditProposal,
    route: Route,
    revoked: bool,
    checkpoint: CheckpointId,
    explanation: SharedString,
    checked: BTreeSet<GroupId>,
    available: BTreeSet<GroupId>,
    conflicts: BTreeMap<GroupId, GroupStatus>,
    excluded: BTreeSet<GroupId>,
    revalidated_at: Option<u64>,
    rows: Arc<[MusicChange]>,
    row_groups: BTreeMap<MusicChangeKey, GroupId>,
    preview_generation: u64,
    preview: Option<Preview>,
    /// What the request measured. `None` if it was not about the mix.
    mix: Option<MixContext>,
    remeasured: Remeasured,
}

struct Preview {
    /// B, with the checked changes.
    song: SongSnapshot,
    audible: bool,
    master_muted: bool,
    tracks: BTreeSet<ChannelId>,
    notes: [NoteStats; 2],
}

#[derive(Default)]
pub(super) struct NoteStats {
    pub(super) count: usize,
    pub(super) pitch: Option<(u8, u8)>,
    pub(super) velocity: Option<(u8, u8)>,
}

impl NoteStats {
    fn add(&mut self, pitch: u8, velocity: u8) {
        self.count += 1;
        for (range, value) in [(&mut self.pitch, pitch), (&mut self.velocity, velocity)] {
            *range = Some(range.map_or((value, value), |(min, max)| {
                (min.min(value), max.max(value))
            }));
        }
    }
}

impl PendingReview {
    pub(super) fn new(
        proposal: EditProposal,
        route: Route,
        checkpoint: CheckpointId,
        explanation: SharedString,
        mix: Option<MixContext>,
    ) -> Self {
        let groups: BTreeSet<_> = proposal.groups().iter().map(|group| group.id()).collect();
        let mut state = Self {
            original: proposal.clone(),
            revalidation_base: proposal.clone(),
            proposal,
            route,
            revoked: false,
            checkpoint,
            explanation,
            checked: groups.clone(),
            available: groups,
            conflicts: BTreeMap::new(),
            excluded: BTreeSet::new(),
            revalidated_at: None,
            rows: Arc::default(),
            row_groups: BTreeMap::new(),
            preview_generation: 0,
            preview: None,
            mix,
            remeasured: Remeasured::default(),
        };
        state.rebuild_rows();
        state
    }

    /// The groups that can still be chosen.
    pub(super) fn groups(&self) -> impl Iterator<Item = &ProposalGroup> {
        self.proposal.groups().iter().filter(|group| {
            self.available.contains(&group.id()) && !self.excluded.contains(&group.id())
        })
    }

    fn rebuild_rows(&mut self) {
        let rows: Vec<_> = self
            .groups()
            .flat_map(|group| {
                let id = group.id();
                group.rows().iter().map(move |row| (id, row.change()))
            })
            .collect();
        let row_groups = rows
            .iter()
            .map(|(id, change)| (change.key(), *id))
            .collect();
        self.rows = rows.into_iter().map(|(_, change)| change.clone()).collect();
        self.row_groups = row_groups;
    }

    pub(super) fn proposal(&self) -> &EditProposal {
        &self.proposal
    }
    pub(super) fn checked(&self) -> &BTreeSet<GroupId> {
        &self.checked
    }
    pub(super) fn count(&self) -> usize {
        self.available.len() - self.excluded.len()
    }
    pub(super) fn conflicts(&self) -> impl Iterator<Item = (&GroupId, &GroupStatus)> {
        self.conflicts
            .iter()
            .filter(|(group, _)| !self.excluded.contains(group))
    }
    pub(super) fn conflict_current(&self, revision: u64) -> bool {
        self.revalidated_at == Some(revision)
    }
    pub(super) fn stale(&self, revision: u64) -> bool {
        self.proposal.scope().request().revision() != revision || self.conflicts().next().is_some()
    }
    pub(super) fn can_follow(&self, revision: u64) -> bool {
        matches!(self.route.authority, Authority::Model { .. })
            && !self.proposal.is_mix()
            && !self.checked.is_empty()
            && !self.stale(revision)
    }
    pub(super) fn stats(&self) -> Option<&[NoteStats; 2]> {
        self.preview.as_ref().map(|preview| &preview.notes)
    }
    pub(super) fn authorized(&self, service: &ConnectionService) -> bool {
        !self.revoked && self.route.current(service)
    }

    pub(super) fn revoke_if_connection_changed(&mut self, service: &ConnectionService) -> bool {
        if self.revoked || self.route.current(service) {
            return false;
        }
        self.revoked = true;
        true
    }
    /// The external tool that sent this proposal.
    pub(super) fn client(&self) -> Option<&str> {
        matches!(self.route.authority, Authority::External(_)).then(|| self.route.author.author())
    }
    pub(super) fn explanation(&self) -> &SharedString {
        &self.explanation
    }

    pub(super) fn follow_music(
        &self,
        session: &Session,
        cursor: Time,
    ) -> Result<MusicScope, Notice> {
        let edit = self.proposal.scope();
        let scope = edit.request();
        let checked = self
            .proposal
            .candidate_with(&self.checked)
            .map_err(proposal_error)?;
        let mut track_ids = scope.tracks().clone();
        let mut clip_ids = scope.clips().clone();
        for clip in checked.clips() {
            if session.clip(clip.id()).is_none() {
                track_ids.insert(clip.channel());
                clip_ids.insert(clip.id());
            }
        }
        let (tracks, clips) = tools_ids(&track_ids, &clip_ids);
        let (locked_tracks, locked_clips) = tools_ids(edit.locked_tracks(), edit.locked_clips());
        let pulses = scope.pulses();
        let (cursor_pulse, tempo_bpm, meter) = music_at(checked.tempo(), cursor);
        Ok(MusicScope {
            tempo_bpm,
            meter,
            timing: TimingSummary::new(checked.tempo(), pulses.start, pulses.end),
            cursor_pulse,
            range: pulses,
            targets: Targets::Tracks(tracks),
            clips,
            notes: scope.notes().iter().map(|id| ToolId(id.0)).collect(),
            locked_tracks,
            locked_clips,
            locked_events: edit.locked_events().iter().map(|id| ToolId(id.0)).collect(),
        })
    }

    fn comparison(&mut self, session: &Session, rate_hz: u32) -> Result<ComparisonInput, Notice> {
        let proposal = &self.proposal;
        let a = proposal.base().clone();
        let (candidate, preview_rows) = proposal
            .preview_with(&self.checked)
            .map_err(proposal_error)?;
        let b = candidate.song_snapshot();
        let changes = || preview_rows.iter().map(|row| row.change());
        let tracks = proposal.targets(changes());
        let affected = changes()
            .filter(|change| change.key() != MusicChangeKey::Tempo)
            .flat_map(MusicChange::affected_tracks)
            .collect();
        let checked_rows = proposal
            .groups()
            .iter()
            .filter(|group| self.checked.contains(&group.id()))
            .flat_map(|group| group.rows())
            .map(|row| row.change().key())
            .collect();
        let mut notes: [NoteStats; 2] = Default::default();
        let mut counted = BTreeSet::new();
        for row in preview_rows.iter().map(|row| row.change()) {
            if let MusicChangeKey::Note(id, _) = row.key()
                && counted.insert(id)
            {
                for ((summary, side), song) in notes
                    .iter_mut()
                    .zip([row.before(), row.after()])
                    .zip([&a, &b])
                {
                    if let Some(MusicValue::Note { clip, note }) = side.map(|side| &side.value) {
                        let percent = song
                            .value(foil_project::session::Param::Velocity(*clip))
                            .unwrap_or(100.) as u16;
                        summary.add(
                            note.pitch,
                            foil_project::session::midi::effective_velocity(note.velocity, percent),
                        );
                    }
                }
            }
        }
        let audible = tracks.iter().all(|&track| candidate.is_audible(track));
        let master_muted = candidate.silenced(ChannelId::Master);
        let pulses = proposal.scope().request().pulses();
        let tempo = if a.clips().is_empty() {
            b.tempo()
        } else {
            a.tempo()
        };
        let at = |pulse| {
            tempo
                .time_at_pulse(pulse)
                .map_err(|_| Notice::from(m::INVALID_SCOPE))
        };
        let time = at(pulses.start)?..at(pulses.end)?;
        self.preview_generation += 1;
        let book = session.versions();
        let branch = book.active_branch();
        let working = ComparisonVersion::Working {
            origin: session.origin(),
            revision: session.revision(),
        };
        let preview = ComparisonVersion::Preview {
            request_id: proposal.scope().request().request_id(),
            revision: self.preview_generation,
        };
        let mut key = ComparisonCacheKey::new(
            book.project_id(),
            ComparisonSideKey::new(branch, working, &a),
            ComparisonSideKey::new(branch, preview, &b),
            MusicRange::new(time, Some(pulses)),
            affected,
            rate_hz,
            ComparisonMode::Context,
        );
        key.checked = checked_rows;
        self.preview = Some(Preview {
            song: b.clone(),
            audible,
            master_muted,
            tracks,
            notes,
        });
        let labels = [
            book.current().name().to_owned().into(),
            book.current().name().to_owned().into(),
        ];
        let projected = preview_rows
            .into_iter()
            .map(|row| (row.id().original_key(), row.change().clone()))
            .collect();
        Ok(ComparisonInput::new(key, [a, b], labels, self.rows.clone())
            .with_preview_rows(projected))
    }
}

impl FoilApp {
    pub(super) fn assistant_recording_busy(&self) -> bool {
        self.recording_busy() || self.recording_permission_pending() || self.recording_modal()
    }

    pub(super) fn install_assistant_comparison(&mut self, cx: &mut Context<Self>) {
        if self.assistant_recording_busy() {
            return;
        }
        let Some(review) = &mut self.assistant.review else {
            return;
        };
        if review.stale(self.session.revision()) {
            return;
        }
        let rate = self
            .audio
            .as_ref()
            .and_then(|audio| audio.engine.as_ref())
            .map_or(48_000, |audio| audio.audition_rate().rate_hz);
        match review.comparison(&self.session, rate) {
            Ok(input) => {
                self.set_music_comparison(input, cx);
                self.remeasure_proposal(cx);
            }
            Err(notice) => {
                review.preview = None;
                self.invalidate_music_comparison(cx);
                self.assistant.fail(notice, cx);
            }
        }
    }

    pub(super) fn check_assistant_group(
        &mut self,
        key: MusicChangeKey,
        checked: bool,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.assistant.busy() || self.assistant_recording_busy() {
            return;
        }
        let Some(review) = &mut self.assistant.review else {
            return;
        };
        if review.stale(self.session.revision()) {
            return;
        }
        let Some(group) = review.row_groups.get(&key).copied() else {
            return;
        };
        let changed = if checked {
            review.checked.insert(group)
        } else {
            review.checked.remove(&group)
        };
        if changed {
            self.assistant.notice = None;
            self.install_assistant_comparison(cx);
        }
    }

    pub(super) fn assistant_apply_blocked(&self) -> Option<Notice> {
        let review = self.assistant.review.as_ref()?;
        if !review.authorized(&self.assistant.service) {
            return Some(m::AUTH_CHANGED.into());
        }
        if self.assistant_recording_busy() {
            return Some(m::RECORDING.into());
        }
        if self.version_pending() || self.version_dialog_open() || self.replacing() {
            return Some(m::WAIT_DOCUMENT.into());
        }
        if review.stale(self.session.revision()) {
            return Some(m::STALE.into());
        }
        if review.checked.is_empty() {
            return Some(m::SELECT_CHANGE.into());
        }
        let Some(preview) = review
            .preview
            .as_ref()
            .filter(|_| self.assistant_owns_comparison())
        else {
            return Some(m::HEAR_B.into());
        };
        if preview.master_muted {
            return Some(m::MASTER_MUTED.into());
        }
        if !preview.audible
            || self
                .comparison_solo_track()
                .is_some_and(|solo| preview.tracks.iter().any(|&track| track != solo))
        {
            return Some(m::TARGET_EXCLUDED.into());
        }
        self.comparison_audition_issue()
            .or_else(|| (!self.comparison_heard_b()).then(|| m::HEAR_B.into()))
    }

    pub(super) fn apply_assistant_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.assistant.busy() {
            return;
        }
        if let Some(notice) = self.assistant_apply_blocked() {
            self.assistant.fail(notice, cx);
            return;
        }
        let Some(review) = &self.assistant.review else {
            return;
        };
        let proposal = review.proposal.clone();
        let checked = review.checked.clone();
        let approval = match proposal.approval(checked.clone(), review.route.author.clone()) {
            Ok(approval) => approval,
            Err(error) => {
                self.assistant.fail(proposal_error(error), cx);
                return;
            }
        };
        let revision = self.session.revision();
        self.execute(Command::Approve(approval), window, cx);
        if self.session.revision() == revision {
            if let Some(notice) = self.error.clone() {
                self.assistant.fail(notice, cx);
            }
            return;
        }
        let stamp = self.assistant.stamp(&self.session);
        let request_id = proposal.scope().request().request_id();
        // Coordinator attribution is independent of the installed/rebased UI
        // candidate; there may be an intervening successful read-only turn.
        if self.assistant.coordinator.state() == foil_ai::coordinator::State::Review
            && self
                .assistant
                .coordinator
                .review()
                .is_some_and(|state| state.scope().id() == request_id)
            && let Err(error) = self.assistant.coordinator.mark_applied(request_id, stamp)
        {
            self.assistant.notice = Some(m::error(error));
        }
        let Some(mut review) = self.assistant.review.take() else {
            return;
        };
        let outcome = proposal.remaining_after(&self.session, &checked);
        match outcome {
            Ok(remaining) => {
                review
                    .available
                    .retain(|group| !checked.contains(group) && !review.excluded.contains(group));
                review.excluded.clear();
                review.checked.clear();
                review.preview = None;
                review.revalidated_at = Some(self.session.revision());
                review.conflicts = remaining
                    .statuses()
                    .iter()
                    .filter(|(group, _)| review.available.contains(group))
                    .filter_map(|(&group, status)| {
                        clone_conflict(status).map(|status| (group, status))
                    })
                    .collect();
                if let Some(proposal) = remaining.into_proposal() {
                    review.revalidation_base = proposal.clone();
                    review.proposal = proposal;
                    review.remeasured = Remeasured::default();
                }
                if review.available.is_empty() {
                    self.assistant.notice =
                        Some(m::state(foil_ai::coordinator::State::Applied).into());
                    if self.assistant_owns_comparison() {
                        self.close_music_comparison(window, cx);
                    }
                } else {
                    review.rebuild_rows();
                    self.assistant.review = Some(review);
                    self.install_assistant_comparison(cx);
                }
            }
            Err(error) => self.assistant.fail(proposal_error(error), cx),
        }
        cx.notify();
    }

    pub(super) fn recompare_assistant(&mut self, cx: &mut Context<Self>) {
        if self.assistant.busy() || self.assistant_recording_busy() {
            return;
        }
        let Some(review) = &mut self.assistant.review else {
            return;
        };
        if review.conflict_current(self.session.revision()) {
            return;
        }
        let result = review.revalidation_base.revalidate_against(&self.session);
        match result {
            Ok(result) => {
                review.revalidated_at = Some(self.session.revision());
                review.conflicts = result
                    .statuses()
                    .iter()
                    .filter(|(group, _)| review.available.contains(group))
                    .filter_map(|(&group, status)| {
                        clone_conflict(status).map(|status| (group, status))
                    })
                    .collect();
                if let Some(proposal) = result.into_proposal() {
                    review.proposal = proposal;
                    review.remeasured = Remeasured::default();
                }
                review.preview = None;
                review.rebuild_rows();
                self.assistant.notice = None;
                self.install_assistant_comparison(cx);
            }
            Err(error) => self.assistant.fail(proposal_error(error), cx),
        }
        cx.notify();
    }

    pub(super) fn exclude_assistant_group(
        &mut self,
        group: GroupId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.assistant.busy() {
            return;
        }
        let Some(review) = &mut self.assistant.review else {
            return;
        };
        if !review.conflicts.contains_key(&group) {
            return;
        }
        review.excluded.insert(group);
        review.checked.remove(&group);
        if review.count() == 0 {
            self.discard_assistant_review(window, cx);
        } else {
            review.rebuild_rows();
            self.install_assistant_comparison(cx);
            cx.notify();
        }
    }

    pub(super) fn discard_assistant_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.assistant.stop();
        self.assistant.coordinator.discard();
        self.assistant.request = None;
        self.assistant.review = None;
        self.assistant.branch_name = false;
        if let Err(error) = self.session.revoke_approvals() {
            self.assistant.fail(proposal_error(error), cx);
        }
        if self.assistant_owns_comparison() {
            self.close_music_comparison(window, cx);
        }
        cx.notify();
    }

    pub(super) fn keep_assistant_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = self.assistant.review.as_ref() else {
            return;
        };
        if self.assistant.busy()
            || !review.authorized(&self.assistant.service)
            || review.checked.is_empty()
        {
            return;
        }
        let name = self.assistant.scope.branch.read(cx).value().to_string();
        let result = (|| {
            let approval = review
                .original
                .approval(review.checked.clone(), review.route.author.clone())
                .map_err(proposal_error)?;
            self.session
                .prepare_keep_proposal(name, review.checkpoint, &approval)
                .map_err(|error| match error {
                    ProposalBranchError::Edit(error) => proposal_error(error),
                    ProposalBranchError::Version(error) => {
                        crate::messages::history::version_error(error)
                    }
                })
        })();
        let transition = match result {
            Ok(transition) => transition,
            Err(notice) => {
                self.assistant.fail(notice, cx);
                return;
            }
        };
        let epoch = self.assistant.epoch;
        match self.publish_version_transition(
            transition,
            Some(Box::new(move |app, result, _, cx| {
                if app.assistant.epoch == epoch {
                    app.assistant.publishing = None;
                    app.assistant.notice = Some(match result {
                        Ok(()) => {
                            app.assistant.branch_name = false;
                            m::BRANCH_KEPT.into()
                        }
                        Err(notice) => notice,
                    });
                    cx.notify();
                }
            })),
            window,
            cx,
        ) {
            Ok(()) => {
                self.assistant.publishing = Some(Publishing::Branch);
                cx.notify();
            }
            Err(notice) => self.assistant.fail(notice, cx),
        }
    }
}

fn clone_conflict(status: &GroupStatus) -> Option<GroupStatus> {
    let GroupStatus::Conflict {
        current,
        proposed,
        reason,
    } = status
    else {
        return None;
    };
    Some(GroupStatus::Conflict {
        current: current.clone(),
        proposed: proposed.clone(),
        reason: reason.clone(),
    })
}
