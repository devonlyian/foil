//! Host-authorized proposals for MIDI or the mix. The model supplies only the operations, never a scope or approval.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    midi::{EventId, MidiChange, MidiDelta, MidiNote, MidiOp},
    versions::{
        BranchId, CheckpointId, Counters, SongSnapshot, VersionError, VersionReason,
        VersionTransition,
    },
    *,
};
use crate::review::music::{
    self, ChannelProperty, ClipProperty, MusicChange, MusicChangeKey, MusicValue,
};

mod follow_up;
mod mix;
mod record;
mod validate;

pub use follow_up::EditProposalFollowUp;
pub use mix::{EqBandEdit, MixEdit, MixOp};
pub(super) use record::validate_approval_records;
pub use record::{ApprovalAuthor, ApprovalRecord, ApprovedChange, ApprovedValue, LevelControl};
use validate::{Delta, Draft, overlaps};

#[derive(Debug, Clone)]
pub struct RequestScope {
    request_id: Uuid,
    document_id: Uuid,
    origin: u64,
    branch: BranchId,
    revision: u64,
    window_generation: u64,
    permission_generation: u64,
    cursor: Time,
    tempo: TempoMap,
    pulses: Range<u64>,
    tracks: BTreeSet<ChannelId>,
    clips: BTreeSet<ClipId>,
    notes: BTreeSet<EventId>,
}

impl RequestScope {
    pub fn new(session: &Session, request_id: Uuid, cursor: Time, pulses: Range<u64>) -> Self {
        Self {
            request_id,
            document_id: session.versions.project_id(),
            origin: session.origin,
            branch: session.versions.active_branch(),
            revision: session.revision,
            window_generation: 0,
            permission_generation: session.proposal_permission_generation,
            cursor,
            tempo: session.tempo.clone(),
            pulses,
            tracks: BTreeSet::new(),
            clips: BTreeSet::new(),
            notes: BTreeSet::new(),
        }
    }

    pub fn with_window_generation(mut self, generation: u64) -> Self {
        self.window_generation = generation;
        self
    }

    pub fn with_selection(
        mut self,
        tracks: impl IntoIterator<Item = ChannelId>,
        clips: impl IntoIterator<Item = ClipId>,
        notes: impl IntoIterator<Item = EventId>,
    ) -> Self {
        self.tracks = tracks.into_iter().collect();
        self.clips = clips.into_iter().collect();
        self.notes = notes.into_iter().collect();
        self
    }

    pub const fn request_id(&self) -> Uuid {
        self.request_id
    }
    pub const fn document_id(&self) -> Uuid {
        self.document_id
    }
    pub const fn origin(&self) -> u64 {
        self.origin
    }
    pub const fn branch(&self) -> BranchId {
        self.branch
    }
    pub const fn revision(&self) -> u64 {
        self.revision
    }
    pub const fn window_generation(&self) -> u64 {
        self.window_generation
    }
    pub const fn permission_generation(&self) -> u64 {
        self.permission_generation
    }
    pub const fn cursor(&self) -> Time {
        self.cursor
    }
    pub const fn tempo(&self) -> &TempoMap {
        &self.tempo
    }
    pub fn pulses(&self) -> Range<u64> {
        self.pulses.clone()
    }
    pub fn tracks(&self) -> &BTreeSet<ChannelId> {
        &self.tracks
    }
    pub fn clips(&self) -> &BTreeSet<ClipId> {
        &self.clips
    }
    pub fn notes(&self) -> &BTreeSet<EventId> {
        &self.notes
    }

    fn same_document(&self, session: &Session) -> bool {
        self.document_id == session.versions.project_id()
            && self.origin == session.origin
            && self.branch == session.versions.active_branch()
    }

    fn require_current(&self, session: &Session) -> Result<(), EditError> {
        if !self.same_document(session)
            || self.revision != session.revision
            || self.tempo != session.tempo
        {
            return Err(EditError::StaleProposal);
        }
        if self.permission_generation != session.proposal_permission_generation {
            return Err(EditError::ProposalPermission);
        }
        if self.request_id.is_nil()
            || self.pulses.is_empty()
            || self.tempo.time_at_pulse(self.pulses.end).is_err()
        {
            return Err(EditError::ProposalBounds);
        }
        if session.is_demo() {
            return Err(EditError::Unavailable);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProposalOperation {
    CreateInstrument,
    AddClip,
    EditEvents,
    /// Gain and pan.
    SetLevel,
    EditEqualizer,
}

#[derive(Debug, Clone)]
pub struct EditScope {
    request: RequestScope,
    allowed: BTreeSet<ProposalOperation>,
    locked_tracks: BTreeSet<ChannelId>,
    locked_clips: BTreeSet<ClipId>,
    locked_events: BTreeSet<EventId>,
    empty_tempo_bpm: Option<u16>,
    provisional_clips: BTreeSet<ClipId>,
}

impl EditScope {
    /// An empty allowed set is read-only, regardless of the model's response.
    pub fn new(
        request: RequestScope,
        allowed: impl IntoIterator<Item = ProposalOperation>,
    ) -> Self {
        Self {
            request,
            allowed: allowed.into_iter().collect(),
            locked_tracks: BTreeSet::new(),
            locked_clips: BTreeSet::new(),
            locked_events: BTreeSet::new(),
            empty_tempo_bpm: None,
            provisional_clips: BTreeSet::new(),
        }
    }

    pub fn with_locks(
        mut self,
        tracks: impl IntoIterator<Item = ChannelId>,
        clips: impl IntoIterator<Item = ClipId>,
        events: impl IntoIterator<Item = EventId>,
    ) -> Self {
        self.locked_tracks.extend(tracks);
        self.locked_clips.extend(clips);
        self.locked_events.extend(events);
        self
    }

    /// Allows only this host-confirmed tempo, atomically with a new instrument in an empty song.
    pub const fn with_empty_tempo(mut self, bpm: u16) -> Self {
        self.empty_tempo_bpm = Some(bpm);
        self
    }

    pub const fn request(&self) -> &RequestScope {
        &self.request
    }
    pub fn allowed(&self) -> &BTreeSet<ProposalOperation> {
        &self.allowed
    }
    pub fn locked_tracks(&self) -> &BTreeSet<ChannelId> {
        &self.locked_tracks
    }
    pub fn locked_clips(&self) -> &BTreeSet<ClipId> {
        &self.locked_clips
    }
    pub fn locked_events(&self) -> &BTreeSet<EventId> {
        &self.locked_events
    }

    /// Created clips that a follow-up may edit in the isolated B, not in the working song.
    pub fn provisional_clips(&self) -> &BTreeSet<ClipId> {
        &self.provisional_clips
    }

    fn contains(&self, range: &Range<u64>) -> bool {
        range.start < range.end
            && self.request.pulses.start <= range.start
            && range.end <= self.request.pulses.end
    }
}

/// Returns every note at the latest onset across the selected clips in the requested interval.
/// Each result includes its clip, ID, original value, and absolute onset for the lock summary.
pub fn last_onset_notes(
    session: &Session,
    clips: &BTreeSet<ClipId>,
    pulses: Range<u64>,
) -> Vec<(ClipId, MidiNote, u64)> {
    let mut latest = Vec::new();
    for clip in session
        .clips()
        .iter()
        .filter(|clip| clips.contains(&clip.id()))
    {
        let (Some(range), Material::Midi(phrase)) = (clip.pulse_range(), clip.material()) else {
            continue;
        };
        let end = phrase
            .notes()
            .partition_point(|note| range.start + note.start_pulse < pulses.end);
        for &note in phrase.notes()[..end].iter().rev() {
            let pulse = range.start + note.start_pulse;
            if pulse < pulses.start || latest.first().is_some_and(|(_, _, latest)| pulse < *latest)
            {
                break;
            }
            if latest.first().is_some_and(|(_, _, latest)| pulse > *latest) {
                latest.clear();
            }
            latest.push((clip.id(), note, pulse));
        }
    }
    latest.sort_unstable_by_key(|(_, note, _)| note.id);
    latest
}

/// Request-local identity. A group is the smallest selectable edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GroupId(u32);

impl GroupId {
    pub const fn get(self) -> u32 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProposalRowId {
    group: GroupId,
    original_key: MusicChangeKey,
}

impl ProposalRowId {
    pub const fn group(self) -> GroupId {
        self.group
    }
    pub const fn original_key(self) -> MusicChangeKey {
        self.original_key
    }
}

#[derive(Debug, Clone)]
pub struct ProposalRow {
    id: ProposalRowId,
    change: MusicChange,
}

impl ProposalRow {
    pub const fn id(&self) -> ProposalRowId {
        self.id
    }
    pub const fn change(&self) -> &MusicChange {
        &self.change
    }
}

#[derive(Debug, Clone)]
pub struct ProposalGroup {
    id: GroupId,
    draft: Draft,
    rows: Arc<[ProposalRow]>,
    edits: Arc<[MixEdit]>,
}

impl ProposalGroup {
    pub const fn id(&self) -> GroupId {
        self.id
    }
    pub fn rows(&self) -> &[ProposalRow] {
        &self.rows
    }

    /// The values that this group changes in the mix. Empty for MIDI.
    pub fn edits(&self) -> &[MixEdit] {
        &self.edits
    }
}

/// A frozen request input the background verifier can use after the user edits the working copy.
#[derive(Debug, Clone)]
pub struct EditProposalBase {
    scope: EditScope,
    song: SongSnapshot,
}

impl EditProposalBase {
    pub const fn scope(&self) -> &EditScope {
        &self.scope
    }
    pub const fn song(&self) -> &SongSnapshot {
        &self.song
    }

    pub fn matches_checkpoint(&self, checkpoint: &versions::Checkpoint) -> bool {
        matches_checkpoint(&self.song, &self.scope, checkpoint)
    }

    /// A tool may shift selected notes, never supply replacement events or widen an empty selection.
    pub fn propose_transpose(&self, shifts: &[(EventId, i16)]) -> Result<EditProposal, EditError> {
        validate::permission(&self.scope, ProposalOperation::EditEvents)?;
        let request = &self.scope.request;
        if request.tracks.len() != 1
            || request.clips.len() != 1
            || !(1..=256).contains(&request.notes.len())
            || !(1..=256).contains(&shifts.len())
        {
            return Err(EditError::ProposalPermission);
        }
        let id = *request.clips.first().ok_or(EditError::ProposalPermission)?;
        let session = self.song.open();
        let clip = session.clip(id).ok_or(EditError::InvalidMidi)?;
        if !request.tracks.contains(&clip.channel())
            || !session
                .channel(clip.channel())
                .is_some_and(Channel::is_instrument)
        {
            return Err(EditError::ProposalPermission);
        }
        let (Some(range), Material::Midi(phrase)) = (clip.pulse_range(), clip.material()) else {
            return Err(EditError::InvalidMidi);
        };
        let mut selected = BTreeMap::new();
        for note in phrase
            .notes()
            .iter()
            .filter(|note| request.notes.contains(&note.id))
        {
            let start = range
                .start
                .checked_add(note.start_pulse)
                .ok_or(EditError::ProposalBounds)?;
            let end = start
                .checked_add(note.duration_pulses)
                .ok_or(EditError::ProposalBounds)?;
            if end > range.end || !self.scope.contains(&(start..end)) {
                return Err(EditError::ProposalBounds);
            }
            selected.insert(note.id, note);
        }
        if selected.len() != request.notes.len() {
            return Err(EditError::InvalidMidi);
        }
        let mut changes = Vec::with_capacity(shifts.len());
        for &(event, delta) in shifts {
            let note = selected
                .remove(&event)
                .ok_or(EditError::ProposalPermission)?;
            if !matches!(delta, -127..=-1 | 1..=127) {
                return Err(EditError::ProposalBounds);
            }
            let pitch = i16::from(note.pitch) + delta;
            if !(0..=127).contains(&pitch) {
                return Err(EditError::ProposalBounds);
            }
            changes.push(MidiChange::UpdateNote(
                event,
                midi::NoteInput::new(
                    note.channel,
                    pitch as u8,
                    note.start_pulse,
                    note.duration_pulses,
                    note.velocity,
                ),
            ));
        }
        self.propose_midi(vec![MidiOp::Patch { clip: id, changes }])
    }

    pub fn propose_midi(&self, operations: Vec<MidiOp>) -> Result<EditProposal, EditError> {
        let session = self.song.open();
        let drafts = validate::group(&session, &self.scope, operations)?;
        prepare_proposal(&session, &self.scope, drafts)
    }

    pub fn propose_mix(&self, operations: Vec<MixOp>) -> Result<EditProposal, EditError> {
        let session = self.song.open();
        let drafts = mix::group(&session, &self.scope, operations)?;
        prepare_proposal(&session, &self.scope, drafts)
    }
}

#[derive(Debug, Clone)]
pub struct EditProposal(Arc<Proposal>);

#[derive(Debug)]
struct Proposal {
    id: Uuid,
    scope: EditScope,
    base: SongSnapshot,
    groups: Vec<ProposalGroup>,
}

#[derive(Debug)]
pub enum GroupStatus {
    Safe,
    Conflict {
        current: Vec<MusicChange>,
        proposed: Arc<[ProposalRow]>,
        reason: Option<EditError>,
    },
}

#[derive(Debug)]
pub struct Revalidation {
    statuses: BTreeMap<GroupId, GroupStatus>,
    proposal: Option<EditProposal>,
}

impl Revalidation {
    pub const fn statuses(&self) -> &BTreeMap<GroupId, GroupStatus> {
        &self.statuses
    }
    pub fn into_proposal(self) -> Option<EditProposal> {
        self.proposal
    }
    pub const fn proposal(&self) -> Option<&EditProposal> {
        self.proposal.as_ref()
    }
}

#[derive(Debug, Clone)]
pub struct Approval {
    proposal: EditProposal,
    checked: BTreeSet<GroupId>,
    author: ApprovalAuthor,
}

impl Approval {
    pub fn proposal_id(&self) -> Uuid {
        self.proposal.id()
    }
    pub fn base_revision(&self) -> u64 {
        self.proposal.scope().request.revision
    }
    pub fn permission_generation(&self) -> u64 {
        self.proposal.scope().request.permission_generation
    }
    pub fn checked(&self) -> &BTreeSet<GroupId> {
        &self.checked
    }
}

#[derive(Debug)]
pub struct ApprovedDelta {
    delta: Delta,
    record: Arc<ApprovalRecord>,
}

impl ApprovedDelta {
    /// `None` if the approval is about the mix.
    pub const fn midi(&self) -> Option<&MidiDelta> {
        match &self.delta {
            Delta::Midi(delta) => Some(delta),
            Delta::Mix(_) => None,
        }
    }
    /// The edits of the mix, in the order they were made. Empty for MIDI.
    pub fn edits(&self) -> &[Edit] {
        match &self.delta {
            Delta::Midi(_) => &[],
            Delta::Mix(edits) => edits,
        }
    }
    pub fn record(&self) -> &ApprovalRecord {
        &self.record
    }
}

#[derive(Debug, Error)]
pub enum ProposalBranchError {
    #[error(transparent)]
    Edit(#[from] EditError),
    #[error(transparent)]
    Version(#[from] VersionError),
}

impl EditProposal {
    pub fn id(&self) -> Uuid {
        self.0.id
    }
    pub fn scope(&self) -> &EditScope {
        &self.0.scope
    }
    pub fn base(&self) -> &SongSnapshot {
        &self.0.base
    }
    pub fn groups(&self) -> &[ProposalGroup] {
        &self.0.groups
    }

    /// Whether this changes the mix rather than MIDI. It is never both.
    pub fn is_mix(&self) -> bool {
        self.groups().iter().any(|group| group.draft.is_mix())
    }

    /// The channels that have to be heard for `changes` to be judged by ear. A change of a group
    /// or of Master also affects what plays into it, but that may well be muted.
    pub fn targets<'a>(
        &self,
        changes: impl IntoIterator<Item = &'a MusicChange>,
    ) -> BTreeSet<ChannelId> {
        let mix = self.is_mix();
        let mut targets = BTreeSet::new();
        for change in changes {
            match change.key() {
                MusicChangeKey::Tempo
                | MusicChangeKey::Meter
                | MusicChangeKey::Markers
                | MusicChangeKey::StretchNewTracks => {}
                MusicChangeKey::Channel(id, _) if mix => {
                    targets.insert(id);
                }
                _ => targets.extend(change.affected_tracks()),
            }
        }
        targets
    }

    pub fn matches_checkpoint(&self, checkpoint: &versions::Checkpoint) -> bool {
        matches_checkpoint(self.base(), self.scope(), checkpoint)
    }

    /// Rebuilds B from the frozen base, never from the live working copy.
    pub fn candidate_with(&self, checked: &BTreeSet<GroupId>) -> Result<Session, EditError> {
        let selected = self.selected(checked)?;
        let mut candidate = self.base().open();
        if !selected.is_empty() {
            let built = validate::build(&candidate, self.scope(), &selected)?;
            candidate.write_proposed(&built.delta, true);
        }
        Ok(candidate)
    }

    /// Returns a checked B and its rows with their stable request-local IDs. The rows' domain
    /// keys refer to B's actual provisional objects, including when an earlier group is unchecked.
    pub fn preview_with(
        &self,
        checked: &BTreeSet<GroupId>,
    ) -> Result<(Session, Vec<ProposalRow>), EditError> {
        let selected = self.selected(checked)?;
        let mut candidate = self.base().open();
        if selected.is_empty() {
            return Ok((candidate, Vec::new()));
        }
        let built = validate::build(&candidate, self.scope(), &selected)?;
        candidate.write_proposed(&built.delta, true);
        let rows = refresh_rows(
            self.base(),
            &candidate,
            &built,
            self.groups()
                .iter()
                .filter(|group| checked.contains(&group.id)),
        )?;
        Ok((candidate, rows))
    }

    /// Call only for the explicit human approval action after the exact checked B has played.
    pub fn approval(
        &self,
        checked: BTreeSet<GroupId>,
        author: ApprovalAuthor,
    ) -> Result<Approval, EditError> {
        if self.selected(&checked)?.is_empty() {
            return Err(EditError::Unavailable);
        }
        author.validate()?;
        Ok(Approval {
            proposal: self.clone(),
            checked,
            author,
        })
    }

    pub fn revalidate_against(&self, current: &Session) -> Result<Revalidation, EditError> {
        self.revalidate(current, self.base(), &BTreeSet::new())
    }

    /// Removes the applied groups and rebases the rest while retaining their original row IDs.
    /// The host should clear its checks and require a fresh audition of any remaining selection.
    pub fn remaining_after(
        &self,
        current: &Session,
        checked: &BTreeSet<GroupId>,
    ) -> Result<Revalidation, EditError> {
        if !current.approvals.iter().any(|record| {
            record.proposal_id() == self.id()
                && record.base_revision() == self.scope().request().revision()
                && record.groups().iter().eq(checked)
        }) {
            return Err(EditError::StaleProposal);
        }
        // Compare against exactly what the approved selection should have written, not the
        // original A. Independent groups at the same onset need not conflict with our own edit.
        let expected = self.candidate_with(checked)?.song_snapshot();
        self.revalidate(current, &expected, checked)
    }

    fn revalidate(
        &self,
        current: &Session,
        expected: &SongSnapshot,
        applied: &BTreeSet<GroupId>,
    ) -> Result<Revalidation, EditError> {
        let mut scope = self.0.scope.clone();
        if !scope.request.same_document(current) {
            return Err(EditError::StaleProposal);
        }
        if scope.request.permission_generation != current.proposal_permission_generation {
            return Err(EditError::ProposalPermission);
        }
        let base = current.song_snapshot();
        let changes = music::compare(expected, &base);
        let mut statuses = BTreeMap::new();
        let mut groups = Vec::new();
        for group in self
            .groups()
            .iter()
            .filter(|group| !applied.contains(&group.id))
        {
            let conflicts: Vec<_> = changes
                .iter()
                .filter(|change| group.conflicts(self.scope(), change))
                .cloned()
                .collect();
            if conflicts.is_empty() {
                statuses.insert(group.id, GroupStatus::Safe);
                groups.push(group.clone());
            } else {
                statuses.insert(
                    group.id,
                    GroupStatus::Conflict {
                        current: conflicts,
                        proposed: group.rows.clone(),
                        reason: None,
                    },
                );
            }
        }
        scope.request.revision = current.revision;
        scope.request.tempo = current.tempo.clone();
        if !groups.is_empty() {
            let build = |groups: &[ProposalGroup]| {
                validate::build(
                    current,
                    &scope,
                    &groups.iter().map(|g| (g.id, &g.draft)).collect::<Vec<_>>(),
                )
            };
            let mut combined = build(&groups);
            if combined.is_err() {
                // Keep unrelated groups reviewable if a specific group no longer validates.
                let count = groups.len();
                groups.retain(|group| {
                    match validate::build(current, &scope, &[(group.id, &group.draft)]) {
                        Ok(_) => true,
                        Err(reason) => {
                            statuses.insert(
                                group.id,
                                GroupStatus::Conflict {
                                    current: Vec::new(),
                                    proposed: group.rows.clone(),
                                    reason: Some(reason),
                                },
                            );
                            false
                        }
                    }
                });
                if groups.len() != count && !groups.is_empty() {
                    combined = build(&groups);
                }
            }
            if !groups.is_empty() {
                let refreshed = combined.and_then(|built| {
                    let mut candidate = base.open();
                    candidate.write_proposed(&built.delta, true);
                    let rows = refresh_rows(&base, &candidate, &built, &groups)?;
                    Ok((candidate, rows))
                });
                match refreshed {
                    Ok((candidate, rows)) => {
                        let mut by_group = BTreeMap::<_, Vec<_>>::new();
                        for row in rows {
                            by_group.entry(row.id.group).or_default().push(row);
                        }
                        for group in &mut groups {
                            group.rows = by_group
                                .remove(&group.id)
                                .expect("existing group has rows")
                                .into();
                            group.edits = mix::edits(&base, &candidate, &group.draft);
                        }
                    }
                    Err(reason) => {
                        for group in groups.drain(..) {
                            statuses.insert(
                                group.id,
                                GroupStatus::Conflict {
                                    current: Vec::new(),
                                    proposed: group.rows,
                                    reason: Some(reason.clone()),
                                },
                            );
                        }
                    }
                }
            }
        }
        let proposal = (!groups.is_empty()).then(|| {
            Self(Arc::new(Proposal {
                id: self.id(),
                scope,
                base,
                groups,
            }))
        });
        Ok(Revalidation { statuses, proposal })
    }

    fn selected(&self, checked: &BTreeSet<GroupId>) -> Result<Vec<(GroupId, &Draft)>, EditError> {
        let selected: Vec<_> = self
            .groups()
            .iter()
            .filter(|group| checked.contains(&group.id))
            .map(|g| (g.id, &g.draft))
            .collect();
        if selected.len() != checked.len() {
            return Err(EditError::StaleProposal);
        }
        Ok(selected)
    }
}

impl ProposalGroup {
    fn conflicts(&self, scope: &EditScope, change: &MusicChange) -> bool {
        if let Some(conflict) = self.draft.mix_conflict(change.key()) {
            return conflict;
        }
        let sides = change.before().into_iter().chain(change.after());
        let track_related = self
            .rows
            .iter()
            .flat_map(|row| row.change.affected_tracks())
            .any(|track| change.affected_tracks().any(|other| track == other));
        let events = |key| match key {
            MusicChangeKey::Note(id, _) | MusicChangeKey::Cc(id, _) => Some(id),
            _ => None,
        };
        let clip = |value: &MusicValue| match value {
            MusicValue::Note { clip, .. } | MusicValue::Cc { clip, .. } => Some(*clip),
            _ => None,
        };
        match change.key() {
            // The request's bars and seconds were read from both; markers sound nothing.
            MusicChangeKey::Tempo | MusicChangeKey::Meter => true,
            MusicChangeKey::Markers | MusicChangeKey::StretchNewTracks => false,
            MusicChangeKey::FileTiming(_) => track_related,
            MusicChangeKey::Channel(ChannelId::Master, _) => true,
            MusicChangeKey::Channel(_, ChannelProperty::Solo) => {
                track_related || matches!(self.draft, Draft::Instrument { .. })
            }
            MusicChangeKey::Channel(_, ChannelProperty::Name | ChannelProperty::Order) => false,
            MusicChangeKey::Channel(track, _) => {
                track_related && !matches!(self.draft, Draft::Instrument { .. })
                    || scope.locked_tracks.contains(&track)
            }
            MusicChangeKey::Clip(id, property) => {
                if matches!(property, ClipProperty::Name) {
                    return false;
                }
                self.draft.patch_clip() == Some(id)
                    || scope.locked_clips.contains(&id)
                    || (track_related
                        && matches!(self.draft, Draft::Clip { .. })
                        && sides
                            .filter_map(|side| side.range.as_ref()?.pulses.as_ref())
                            .any(|range| {
                                self.draft
                                    .clip_range()
                                    .is_some_and(|new| overlaps(&new, range))
                            }))
            }
            key @ (MusicChangeKey::Note(..) | MusicChangeKey::Cc(..)) => {
                if matches!(self.draft, Draft::Instrument { .. }) {
                    return false;
                }
                let id = events(key).expect("event key");
                let same_event = self.draft.touches(id);
                let locked = scope.locked_events.contains(&id);
                same_event
                    || locked
                    || sides
                        .filter(|side| clip(&side.value) == self.draft.patch_clip())
                        .filter_map(|side| side.range.as_ref()?.pulses.as_ref())
                        .any(|range| {
                            self.rows
                                .iter()
                                .flat_map(|row| {
                                    row.change.before().into_iter().chain(row.change.after())
                                })
                                .filter_map(|side| side.range.as_ref()?.pulses.as_ref())
                                .any(|target| overlaps(range, target))
                        })
            }
            _ => false,
        }
    }
}

impl Session {
    pub fn approvals(&self) -> &[Arc<ApprovalRecord>] {
        &self.approvals
    }

    /// Invalidates outstanding review/apply tokens when the host revokes permissions or discards a request.
    pub fn revoke_approvals(&mut self) -> Result<(), EditError> {
        self.proposal_permission_generation = self
            .proposal_permission_generation
            .checked_add(1)
            .ok_or(EditError::Exhausted)?;
        Ok(())
    }

    pub fn freeze_proposal_base(&self, scope: &EditScope) -> Result<EditProposalBase, EditError> {
        scope.request.require_current(self)?;
        if !scope.provisional_clips.is_empty() {
            return Err(EditError::ProposalPermission);
        }
        Ok(EditProposalBase {
            scope: scope.clone(),
            song: self.song_snapshot(),
        })
    }

    pub fn propose_midi(
        &self,
        scope: &EditScope,
        edit: MidiEdit,
    ) -> Result<EditProposal, EditError> {
        scope.request.require_current(self)?;
        if !scope.provisional_clips.is_empty() {
            return Err(EditError::ProposalPermission);
        }
        let drafts = validate::group(self, scope, edit.into_proposal_operations(self)?)?;
        prepare_proposal(self, scope, drafts)
    }

    /// Session-bound variant for preparing an audition once the host has checked the live revision.
    pub fn candidate_with(
        &self,
        proposal: &EditProposal,
        checked: &BTreeSet<GroupId>,
    ) -> Result<Session, EditError> {
        self.require_proposal_base(proposal)?;
        proposal.candidate_with(checked)
    }

    pub(super) fn prepare_approved(&self, approval: &Approval) -> Result<ApprovedDelta, EditError> {
        self.require_proposal_base(&approval.proposal)?;
        if self.approvals.iter().any(|record| {
            record.proposal_id() == approval.proposal_id()
                && record
                    .groups()
                    .iter()
                    .any(|group| approval.checked.contains(group))
        }) {
            return Err(EditError::StaleProposal);
        }
        self.prepare_approved_on_base(approval)
    }

    fn require_proposal_base(&self, proposal: &EditProposal) -> Result<(), EditError> {
        proposal.scope().request.require_current(self)?;
        if proposal.base().0.counters != Counters::read(self) {
            return Err(EditError::StaleProposal);
        }
        Ok(())
    }

    fn prepare_approved_on_base(&self, approval: &Approval) -> Result<ApprovedDelta, EditError> {
        let proposal = &approval.proposal;
        let selected = proposal.selected(&approval.checked)?;
        let built = validate::build(self, proposal.scope(), &selected)?;
        let base = self.song_snapshot();
        let mut candidate = base.open();
        candidate.write_proposed(&built.delta, true);
        let changes = music::compare(&base, &candidate.song_snapshot());
        if changes.is_empty() {
            return Err(EditError::Unavailable);
        }
        if proposal
            .targets(&changes)
            .into_iter()
            .any(|channel| !candidate.is_audible(channel))
        {
            return Err(EditError::ProposalPermission);
        }
        let record = if proposal.is_mix() {
            let edits = selected
                .iter()
                .flat_map(|(_, draft)| mix::edits(&base, &candidate, draft).to_vec())
                .collect::<Vec<_>>();
            ApprovalRecord::for_mix(approval, &edits)?
        } else {
            ApprovalRecord::new(approval, &changes)?
        };
        Ok(ApprovedDelta {
            delta: built.delta,
            record: Arc::new(record),
        })
    }

    fn write_proposed(&mut self, delta: &Delta, forward: bool) {
        match delta {
            Delta::Midi(delta) => self.write_midi(delta, forward),
            Delta::Mix(edits) if forward => edits.iter().for_each(|edit| self.write(edit, true)),
            Delta::Mix(edits) => edits.iter().rev().for_each(|edit| self.write(edit, false)),
        }
    }

    pub(super) fn write_approved(&mut self, delta: &ApprovedDelta, forward: bool) {
        self.write_proposed(&delta.delta, forward);
        let approvals = Arc::make_mut(&mut self.approvals);
        if forward {
            approvals.push(delta.record.clone());
        } else {
            approvals.pop();
        }
    }

    /// Prepares, but does not switch to, a branch keeping the approved subset on its original base.
    /// The caller must publish the transition through the same durable path as other version edits.
    pub fn prepare_keep_proposal(
        &self,
        name: String,
        checkpoint: CheckpointId,
        approval: &Approval,
    ) -> Result<VersionTransition, ProposalBranchError> {
        let proposal = &approval.proposal;
        let scope = proposal.scope().request();
        if scope.document_id != self.versions.project_id() {
            return Err(EditError::StaleProposal.into());
        }
        if scope.permission_generation != self.proposal_permission_generation {
            return Err(EditError::ProposalPermission.into());
        }
        let base = self
            .versions
            .checkpoint(checkpoint)
            .ok_or(VersionError::MissingCheckpoint)?;
        if !proposal.matches_checkpoint(base) {
            return Err(EditError::StaleProposal.into());
        }
        let mut candidate = base.song().open();
        // Replaying inputs allocates only new objects above the document-wide high-water.
        self.versions
            .high_water
            .max(Counters::read(self))
            .max(Counters::read(&candidate))
            .install(&mut candidate);
        let delta = candidate.prepare_approved_on_base(approval)?;
        let edit = Edit::Approved(Arc::new(delta));
        candidate.write(&edit, true);
        candidate.history.push(edit);
        Ok(self.prepare_branch_from_proposal(name, checkpoint, candidate)?)
    }
}

fn matches_checkpoint(
    base: &SongSnapshot,
    scope: &EditScope,
    checkpoint: &versions::Checkpoint,
) -> bool {
    checkpoint.branch() == scope.request.branch
        && checkpoint.reason() == VersionReason::BeforeAgent
        && (Arc::ptr_eq(&base.0, &checkpoint.song().0) || base.matches(&checkpoint.song().open()))
}

fn refresh_rows<'a>(
    base: &SongSnapshot,
    candidate: &Session,
    built: &validate::Built,
    groups: impl IntoIterator<Item = &'a ProposalGroup>,
) -> Result<Vec<ProposalRow>, EditError> {
    let mut old_rows: BTreeMap<_, _> = groups
        .into_iter()
        .map(|group| (group.id, group.rows.iter()))
        .collect();
    let rows = music::compare(base, &candidate.song_snapshot())
        .into_iter()
        .map(|change| {
            let group = built.group_for(&change).ok_or(EditError::ProposalBounds)?;
            let id = old_rows
                .get_mut(&group)
                .and_then(Iterator::next)
                .ok_or(EditError::StaleProposal)?
                .id;
            Ok(ProposalRow { id, change })
        })
        .collect::<Result<Vec<_>, EditError>>()?;
    if old_rows.values_mut().any(|rows| rows.next().is_some()) {
        return Err(EditError::StaleProposal);
    }
    Ok(rows)
}

fn prepare_proposal(
    session: &Session,
    scope: &EditScope,
    drafts: Vec<Draft>,
) -> Result<EditProposal, EditError> {
    let selected: Vec<_> = drafts
        .iter()
        .zip(1..)
        .map(|(draft, ix)| (GroupId(ix), draft))
        .collect();
    let built = validate::build(session, scope, &selected)?;
    let base = session.song_snapshot();
    let mut candidate = base.open();
    candidate.write_proposed(&built.delta, true);
    let mut rows = BTreeMap::<GroupId, Vec<_>>::new();
    for change in music::compare(&base, &candidate.song_snapshot()) {
        let group = built.group_for(&change).ok_or(EditError::ProposalBounds)?;
        rows.entry(group).or_default().push(ProposalRow {
            id: ProposalRowId {
                group,
                original_key: change.key(),
            },
            change,
        });
    }
    let groups: Vec<_> = drafts
        .into_iter()
        .zip(1..)
        .filter_map(|(draft, ix)| {
            let id = GroupId(ix);
            let rows = rows.remove(&id)?.into();
            Some(ProposalGroup {
                id,
                edits: mix::edits(&base, &candidate, &draft),
                draft,
                rows,
            })
        })
        .collect();
    if groups.is_empty() {
        return Err(EditError::Unavailable);
    }
    Ok(EditProposal(Arc::new(Proposal {
        id: Uuid::new_v4(),
        scope: scope.clone(),
        base,
        groups,
    })))
}

#[cfg(test)]
mod tests;
