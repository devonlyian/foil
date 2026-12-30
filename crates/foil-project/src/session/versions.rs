use std::{collections::HashSet, time::UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    media::MediaChanges,
    references::{Reference, ReferenceError},
    storage::ProjectFile,
    *,
};

mod merge;
mod passage;
mod restore;

pub use merge::{MergeChoice, MergeConflict, MergePlan, MergeRequest};
pub use passage::{LeftOutCurve, Passage, PassageError, PassagePlacement};
pub use restore::{ChangeSelection, RestoreIssue, RestoreReason, RestoreSource};

pub(super) const MAIN_BRANCH: &str = "main";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BranchId(pub(super) u64);

impl BranchId {
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CheckpointId(pub(super) u64);

impl CheckpointId {
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionReason {
    Manual,
    BranchBase,
    BeforeSwitch,
    BeforeRestore,
    BeforeAgent,
    BeforeMerge,
    /// The other branch as it was merged.
    MergeSource,
    Merge,
}

impl VersionReason {
    pub(super) const fn is_safety(self) -> bool {
        matches!(
            self,
            Self::BeforeSwitch | Self::BeforeRestore | Self::BeforeAgent | Self::BeforeMerge
        )
    }

    pub(super) const fn moves_head(self) -> bool {
        matches!(self, Self::Manual | Self::Merge)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionFrom {
    Working,
    Checkpoint(CheckpointId),
}

#[derive(Debug, Clone)]
pub enum VersionOp {
    Checkpoint {
        label: String,
        reason: VersionReason,
    },
    CreateBranch {
        name: String,
        from: VersionFrom,
        switch: bool,
    },
    Switch(BranchId),
    Restore(CheckpointId),
    /// Restores only the selected differences, as one edit.
    RestoreChanges(ChangeSelection),
    /// Replaces bars on chosen tracks with bars from another version, as one edit.
    BringPassage(Passage),
    /// Combines another branch with the working copy, as one edit.
    Merge(Box<MergePlan>),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum VersionError {
    #[error("Choose a name without control characters")]
    InvalidName,
    #[error("A branch with that name already exists")]
    DuplicateBranch,
    #[error("The selected branch no longer exists")]
    MissingBranch,
    #[error("The selected checkpoint no longer exists")]
    MissingCheckpoint,
    #[error("The project changed. Prepare the version operation again")]
    Stale,
    #[error("The demo has no project versions")]
    Demo,
    #[error("The project has exhausted its version identifiers")]
    Exhausted,
    #[error("The selected changes depend on or conflict with changes that are not selected")]
    Blocked(Vec<RestoreIssue>),
    #[error("Choose a version for every conflict")]
    Unresolved(usize),
    #[error(transparent)]
    Passage(#[from] PassageError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Counters {
    pub(super) next_track_id: u64,
    pub(super) next_clip_id: u64,
    pub(super) next_media_id: u64,
    pub(super) next_take_id: u64,
    pub(super) next_event_id: u64,
}

impl Counters {
    pub(super) fn read(session: &Session) -> Self {
        Self {
            next_track_id: session.next_channel,
            next_clip_id: session.next_clip,
            next_media_id: session.next_media,
            next_take_id: session.next_take,
            next_event_id: session.next_event,
        }
    }

    pub(super) fn max(self, other: Self) -> Self {
        Self {
            next_track_id: self.next_track_id.max(other.next_track_id),
            next_clip_id: self.next_clip_id.max(other.next_clip_id),
            next_media_id: self.next_media_id.max(other.next_media_id),
            next_take_id: self.next_take_id.max(other.next_take_id),
            next_event_id: self.next_event_id.max(other.next_event_id),
        }
    }

    pub(super) fn install(self, session: &mut Session) {
        session.next_channel = self.next_track_id;
        session.next_clip = self.next_clip_id;
        session.next_media = self.next_media_id;
        session.next_take = self.next_take_id;
        session.next_event = self.next_event_id;
    }
}

#[derive(Debug, Clone)]
pub(super) struct Song {
    pub(super) tempo: TempoMap,
    pub(super) markers: timing::MarkerTrack,
    pub(super) stretch_new_tracks: bool,
    pub(super) end_time: Time,
    pub(super) counters: Counters,
    pub(super) channels: Arc<Vec<Channel>>,
    pub(super) clips: Arc<Vec<Arc<Clip>>>,
    pub(super) media: Arc<Vec<MediaSource>>,
    pub(super) takes: Arc<Vec<Take>>,
    pub(super) midi_takes: Arc<Vec<midi::MidiTake>>,
    pub(super) crossfades: Arc<[Crossfade]>,
    pub(super) approvals: Arc<Vec<Arc<proposal::ApprovalRecord>>>,
    pub(super) merged: Arc<[CheckpointId]>,
    pub(super) mix: Arc<Mix>,
    saved: Arc<Mix>,
}

/// An immutable arrangement and mix, independent of document history and devices.
#[derive(Debug, Clone)]
pub struct SongSnapshot(pub(super) Arc<Song>);

impl SongSnapshot {
    /// Opens this music in an isolated session with a fresh edit origin.
    pub fn open(&self) -> Session {
        let mut session = Session::empty();
        session.install_song(self);
        session
    }

    pub fn tempo(&self) -> &TempoMap {
        &self.0.tempo
    }
    pub fn stretch_new_tracks(&self) -> bool {
        self.0.stretch_new_tracks
    }
    pub fn markers(&self) -> &timing::MarkerTrack {
        &self.0.markers
    }
    pub fn end_time(&self) -> Time {
        self.0.end_time
    }
    pub fn channels(&self) -> &[Channel] {
        &self.0.channels
    }
    /// The mastering stage, once it has been turned on for the first time.
    pub fn mastering(&self) -> Option<&Channel> {
        self.0.mix.mastering.as_ref().map(|stage| &stage.channel)
    }
    pub fn mastering_on(&self) -> bool {
        self.0.mix.mastering.as_ref().is_some_and(|stage| stage.on)
    }
    pub fn clips(&self) -> &[Arc<Clip>] {
        &self.0.clips
    }
    pub fn media_sources(&self) -> &[MediaSource] {
        &self.0.media
    }
    pub(super) fn media_in_use(&self) -> impl Iterator<Item = &MediaSource> {
        Session::referenced(
            &self.0.clips,
            &self.0.media,
            self.0
                .takes
                .iter()
                .map(Take::media)
                .chain(self.0.mix.frozen_media()),
        )
    }
    pub fn takes(&self) -> &[Take] {
        &self.0.takes
    }
    pub fn midi_takes(&self) -> &[midi::MidiTake] {
        &self.0.midi_takes
    }
    pub fn crossfades(&self) -> &[Crossfade] {
        &self.0.crossfades
    }
    pub fn approvals(&self) -> &[Arc<proposal::ApprovalRecord>] {
        &self.0.approvals
    }
    pub fn envelope(&self, param: Param) -> Option<&automation::Envelope> {
        self.0.mix.envelopes.get(&param)
    }
    /// The curves that move one plug-in's parameters, in address order.
    pub fn device_curves(
        &self,
        device: Uuid,
    ) -> impl Iterator<Item = (u64, &automation::Envelope)> {
        self.0.mix.device_curves(device)
    }
    pub fn automation_channel(&self, param: Param) -> Option<ChannelId> {
        automation::automation_channel(&self.0.channels, param)
    }
    pub fn value(&self, param: Param) -> Option<f32> {
        self.0.mix.values.get(&param).copied()
    }
    pub fn muted(&self, channel: ChannelId) -> bool {
        self.0.mix.muted.contains(&channel)
    }
    pub(crate) fn opened_by_hand(&self, channel: ChannelId) -> bool {
        self.0.mix.open.contains(&channel)
    }
    pub(crate) fn solo_safe(&self, channel: ChannelId) -> bool {
        self.0.mix.solo_safe(channel)
    }
    pub fn solo(&self, channel: ChannelId) -> bool {
        self.0.mix.solo.contains(&channel)
    }
    pub fn bypassed(&self, channel: ChannelId, device: DeviceId) -> bool {
        self.0.mix.bypassed.contains(&(channel, device))
    }
    pub fn plugin_state(&self, device: DeviceId) -> Option<&PluginState> {
        self.0.mix.plugin_state(device)
    }
    pub fn device_name(&self, device: DeviceId) -> Option<&str> {
        self.0.mix.device_name(device)
    }
    pub fn send_mode(&self, source: ChannelId, target: ChannelId) -> Option<SendMode> {
        self.0.mix.send_mode(source, target)
    }

    pub(super) fn matches(&self, session: &Session) -> bool {
        fn same<T: PartialEq + ?Sized>(before: &Arc<T>, after: &Arc<T>) -> bool {
            Arc::ptr_eq(before, after) || before == after
        }
        self.0.tempo == session.tempo
            && self.0.markers == session.markers
            && self.0.stretch_new_tracks == session.stretch_new_tracks
            && same(&self.0.channels, &session.channels)
            && same(&self.0.mix, &session.mix)
            && same(&self.0.crossfades, &session.crossfades)
            && same(&self.0.approvals, &session.approvals)
            && same(&self.0.merged, &session.merged)
            && same(&self.0.takes, &session.takes)
            && same(&self.0.midi_takes, &session.midi_takes)
            && (Arc::ptr_eq(&self.0.clips, &session.clips)
                || (self.0.clips.len() == session.clips.len()
                    && self
                        .0
                        .clips
                        .iter()
                        .zip(session.clips.iter())
                        .all(|(a, b)| same(a, b))))
            && (Arc::ptr_eq(&self.0.media, &session.media)
                || session.media_in_use().eq(self.media_in_use()))
    }

    fn write_media(&mut self, changes: &MediaChanges, forward: bool) -> bool {
        if !changes.applies_to(&self.0.media, forward) {
            return false;
        }
        changes.write(
            Arc::make_mut(&mut Arc::make_mut(&mut self.0).media).as_mut_slice(),
            forward,
        );
        true
    }

    pub(super) fn rebase(&mut self, changes: &RecordingRebases<'_>) -> bool {
        if !refers_to([self], changes) {
            return false;
        }
        for source in Arc::make_mut(&mut Arc::make_mut(&mut self.0).media) {
            changes.apply(source);
        }
        true
    }
}

/// Whether any of the songs uses a file that moved.
pub(super) fn refers_to<const N: usize>(
    songs: [&SongSnapshot; N],
    changes: &RecordingRebases<'_>,
) -> bool {
    songs
        .iter()
        .flat_map(|song| song.0.media.iter())
        .any(|source| changes.replacement(source).is_some())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreScope {
    Song,
    /// The number of selected differences.
    Changes(usize),
    Passage,
    Merge,
}

#[derive(Debug, Clone)]
pub struct RestoreDelta {
    source: RestoreSource,
    scope: RestoreScope,
    before: SongSnapshot,
    after: SongSnapshot,
}

impl RestoreDelta {
    pub const fn source(&self) -> RestoreSource {
        self.source
    }
    pub const fn scope(&self) -> RestoreScope {
        self.scope
    }
    pub fn tempo(&self) -> (&TempoMap, &TempoMap) {
        (self.before.tempo(), self.after.tempo())
    }

    pub(super) fn song(&self, forward: bool) -> &SongSnapshot {
        if forward { &self.after } else { &self.before }
    }

    pub(crate) fn rebase_recordings(delta: &mut Arc<Self>, changes: &RecordingRebases<'_>) {
        if refers_to([&delta.before, &delta.after], changes) {
            let delta = Arc::make_mut(delta);
            delta.before.rebase(changes);
            delta.after.rebase(changes);
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Working {
    pub(super) song: SongSnapshot,
    pub(super) history: History,
}

#[derive(Debug, Clone)]
pub struct Branch {
    pub(super) id: BranchId,
    pub(super) name: Arc<str>,
    pub(super) base: Option<CheckpointId>,
    pub(super) head: Option<CheckpointId>,
    pub(super) working: Option<Working>,
}

impl Branch {
    pub const fn id(&self) -> BranchId {
        self.id
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub const fn base(&self) -> Option<CheckpointId> {
        self.base
    }
    pub const fn head(&self) -> Option<CheckpointId> {
        self.head
    }
    pub fn working(&self) -> Option<&SongSnapshot> {
        self.working.as_ref().map(|working| &working.song)
    }
}

#[derive(Debug, Clone)]
pub struct Checkpoint {
    pub(super) id: CheckpointId,
    pub(super) branch: BranchId,
    pub(super) parent: Option<CheckpointId>,
    pub(super) song: SongSnapshot,
    pub(super) label: Arc<str>,
    pub(super) reason: VersionReason,
    pub(super) author: Arc<str>,
    pub(super) created_at_ms: u64,
    pub(super) request_id: Option<Uuid>,
}

impl Checkpoint {
    pub const fn id(&self) -> CheckpointId {
        self.id
    }
    pub const fn branch(&self) -> BranchId {
        self.branch
    }
    pub const fn parent(&self) -> Option<CheckpointId> {
        self.parent
    }
    pub fn song(&self) -> &SongSnapshot {
        &self.song
    }
    pub fn label(&self) -> &str {
        &self.label
    }
    pub const fn reason(&self) -> VersionReason {
        self.reason
    }
    pub fn author(&self) -> &str {
        &self.author
    }
    pub const fn created_at_ms(&self) -> u64 {
        self.created_at_ms
    }
    pub const fn request_id(&self) -> Option<Uuid> {
        self.request_id
    }
}

/// Tracks checkpoint lineage, inactive working copies, and each branch's Undo cursor.
#[derive(Debug, Clone)]
pub struct VersionBook {
    pub(super) project_id: Uuid,
    pub(super) active: BranchId,
    pub(super) next_branch: u64,
    pub(super) next_checkpoint: u64,
    pub(super) high_water: Counters,
    pub(super) branches: Vec<Branch>,
    pub(super) checkpoints: Vec<Checkpoint>,
    pub(super) references: Vec<Reference>,
    pub(super) next_reference: u64,
    instance: u64,
    generation: u64,
    explicit_generation: u64,
    saved_generation: Option<u64>,
    saved_next_checkpoint: u64,
}

impl VersionBook {
    pub(super) fn new(instance: u64) -> Self {
        Self {
            project_id: Uuid::new_v4(),
            active: BranchId(1),
            next_branch: 2,
            next_checkpoint: 1,
            high_water: Counters {
                next_track_id: 0,
                next_clip_id: 0,
                next_media_id: 0,
                next_take_id: 1,
                next_event_id: 1,
            },
            branches: vec![Branch {
                id: BranchId(1),
                name: Arc::from(MAIN_BRANCH),
                base: None,
                head: None,
                working: None,
            }],
            checkpoints: Vec::new(),
            references: Vec::new(),
            next_reference: 1,
            instance,
            generation: 0,
            explicit_generation: 0,
            saved_generation: Some(0),
            saved_next_checkpoint: 1,
        }
    }

    pub(super) fn mark_loaded(&mut self) {
        self.saved_next_checkpoint = self.next_checkpoint;
    }

    /// Records a change to the document outside its music.
    pub(super) fn touch(&mut self) -> Result<(), ReferenceError> {
        let next = |generation: u64| generation.checked_add(1).ok_or(ReferenceError::Exhausted);
        let (generation, explicit) = (next(self.generation)?, next(self.explicit_generation)?);
        self.generation = generation;
        self.explicit_generation = explicit;
        Ok(())
    }

    pub const fn active_branch(&self) -> BranchId {
        self.active
    }
    pub const fn project_id(&self) -> Uuid {
        self.project_id
    }
    pub const fn generation(&self) -> u64 {
        self.generation
    }
    pub fn branches(&self) -> std::slice::Iter<'_, Branch> {
        self.branches.iter()
    }
    pub fn checkpoints(&self) -> std::slice::Iter<'_, Checkpoint> {
        self.checkpoints.iter()
    }
    pub fn checkpoint_at(&self, index: usize) -> Option<&Checkpoint> {
        self.checkpoints.get(index)
    }
    pub fn branch(&self, id: BranchId) -> Option<&Branch> {
        self.branch_index(id).map(|ix| &self.branches[ix])
    }
    fn branch_index(&self, id: BranchId) -> Option<usize> {
        self.branches.binary_search_by_key(&id, Branch::id).ok()
    }
    pub fn checkpoint(&self, id: CheckpointId) -> Option<&Checkpoint> {
        self.checkpoints
            .binary_search_by_key(&id, Checkpoint::id)
            .ok()
            .map(|ix| &self.checkpoints[ix])
    }
    fn song(&self, source: RestoreSource) -> Result<&SongSnapshot, VersionError> {
        match source {
            RestoreSource::Checkpoint(id) => self
                .checkpoint(id)
                .map(Checkpoint::song)
                .ok_or(VersionError::MissingCheckpoint),
            RestoreSource::Branch(id) => self
                .branch(id)
                .and_then(Branch::working)
                .ok_or(VersionError::MissingBranch),
        }
    }
    /// Checkpoints of other branches that this checkpoint added to its parent.
    pub fn merge_parents(&self, id: CheckpointId) -> Vec<CheckpointId> {
        let Some(checkpoint) = self.checkpoint(id) else {
            return Vec::new();
        };
        let known = checkpoint
            .parent
            .and_then(|parent| self.checkpoint(parent))
            .map_or(&[][..], |parent| &parent.song.0.merged);
        let merged = checkpoint.song.0.merged.iter();
        merged.copied().filter(|id| !known.contains(id)).collect()
    }
    fn newest_checkpoint(&self, branch: BranchId) -> Option<&Checkpoint> {
        self.checkpoints
            .iter()
            .rev()
            .find(|checkpoint| checkpoint.branch == branch)
    }
    pub fn current(&self) -> &Branch {
        self.branch(self.active).expect("the active branch exists")
    }
    pub(super) fn is_dirty(&self) -> bool {
        self.saved_generation != Some(self.explicit_generation)
            || self
                .branches()
                .filter_map(|branch| branch.working.as_ref())
                .any(|working| !working.history.is_saved())
    }

    fn add_checkpoint(
        &mut self,
        branch: BranchId,
        label: Arc<str>,
        reason: VersionReason,
        song: SongSnapshot,
    ) -> Result<CheckpointId, VersionError> {
        let id = CheckpointId(self.next_checkpoint);
        self.next_checkpoint = self
            .next_checkpoint
            .checked_add(1)
            .ok_or(VersionError::Exhausted)?;
        let ix = self
            .branch_index(branch)
            .ok_or(VersionError::MissingBranch)?;
        self.checkpoints.push(Checkpoint {
            id,
            branch,
            parent: self.branches[ix].head,
            song,
            label,
            reason,
            author: Arc::from("Local"),
            created_at_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_millis() as u64),
            request_id: None,
        });
        // A fork may need to point at an uncommitted working copy without moving the source branch's head.
        if reason.moves_head() {
            self.branches[ix].head = Some(id);
        }
        Ok(id)
    }

    fn add_safety(
        &mut self,
        session: &Session,
        reason: VersionReason,
        song: &SongSnapshot,
    ) -> Result<(), VersionError> {
        if !self.checkpoints.iter().rev().any(|checkpoint| {
            checkpoint.branch == self.active
                && checkpoint.reason == reason
                && checkpoint.parent == self.current().head
                && checkpoint.song.matches(session)
        }) {
            let label = match reason {
                VersionReason::BeforeSwitch => "Before switch",
                VersionReason::BeforeRestore => "Before restore",
                VersionReason::BeforeAgent => "Before agent",
                VersionReason::BeforeMerge => "Before merge",
                _ => unreachable!("safety checkpoint reason"),
            };
            self.add_checkpoint(self.active, Arc::from(label), reason, song.clone())?;
        }
        Ok(())
    }

    pub(super) fn rebase_recordings(&mut self, changes: &RecordingRebases<'_>) {
        self.rebase_snapshots(changes);
        for working in self
            .branches
            .iter_mut()
            .filter_map(|branch| branch.working.as_mut())
        {
            working.history.rebase_recordings(changes);
        }
        self.generation += 1;
    }

    fn rebase_snapshots(&mut self, changes: &RecordingRebases<'_>) -> bool {
        let mut changed = false;
        for working in self
            .branches
            .iter_mut()
            .filter_map(|branch| branch.working.as_mut())
        {
            changed |= working.song.rebase(changes);
        }
        for checkpoint in &mut self.checkpoints {
            changed |= checkpoint.song.rebase(changes);
        }
        changed
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct VersionMediaDelta {
    branches: Vec<(BranchId, MediaChanges)>,
    checkpoints: Vec<(CheckpointId, MediaChanges)>,
}

impl VersionMediaDelta {
    pub(super) fn count(&self) -> usize {
        self.branches
            .iter()
            .map(|(_, delta)| delta.0.len())
            .chain(self.checkpoints.iter().map(|(_, delta)| delta.0.len()))
            .sum()
    }

    pub(super) fn references(&self, changes: &RecordingRebases<'_>) -> bool {
        self.branches
            .iter()
            .any(|(_, delta)| delta.references(changes))
            || self
                .checkpoints
                .iter()
                .any(|(_, delta)| delta.references(changes))
    }

    pub(super) fn rebase_recordings(&mut self, changes: &RecordingRebases<'_>) {
        for delta in self
            .branches
            .iter_mut()
            .map(|(_, delta)| delta)
            .chain(self.checkpoints.iter_mut().map(|(_, delta)| delta))
        {
            delta.rebase_recordings(changes);
        }
    }
}

impl VersionBook {
    pub(super) fn prepare_collection(
        &self,
        relocations: &RecordingRebases<'_>,
    ) -> Result<VersionMediaDelta, EditError> {
        let mut delta = VersionMediaDelta::default();
        for branch in self.branches() {
            if let Some(song) = branch.working() {
                let media = MediaChanges::prepare(song.media_sources(), relocations)?;
                if !media.0.is_empty() {
                    delta.branches.push((branch.id, media));
                }
            }
        }
        for checkpoint in self.checkpoints() {
            let media = MediaChanges::prepare(checkpoint.song.media_sources(), relocations)?;
            if !media.0.is_empty() {
                delta.checkpoints.push((checkpoint.id, media));
            }
        }
        Ok(delta)
    }

    pub(super) fn write_collection(&mut self, delta: &VersionMediaDelta, forward: bool) {
        let mut changed = false;
        for (id, media) in &delta.branches {
            if let Some(ix) = self.branch_index(*id)
                && let Some(working) = &mut self.branches[ix].working
            {
                changed |= working.song.write_media(media, forward);
            }
        }
        for (id, media) in &delta.checkpoints {
            if let Ok(ix) = self.checkpoints.binary_search_by_key(id, Checkpoint::id) {
                changed |= self.checkpoints[ix].song.write_media(media, forward);
            }
        }
        if changed {
            self.generation += 1;
        }
    }
}

#[derive(Debug)]
enum TransitionKind {
    Book,
    Switch(Working),
    Restore(Arc<RestoreDelta>),
}

/// A candidate with no effect on the source session until committed.
#[derive(Debug)]
pub struct VersionTransition {
    origin: u64,
    tempo_view: Option<(u16, u16)>,
    revision: u64,
    generation: u64,
    proposal_permission_generation: Option<u64>,
    book: VersionBook,
    song: SongSnapshot,
    kind: TransitionKind,
}

impl VersionTransition {
    pub const fn is_current(&self, session: &Session) -> bool {
        self.origin == session.origin
            && self.revision == session.revision
            && self.generation == session.versions.generation
            && match self.proposal_permission_generation {
                Some(generation) => generation == session.proposal_permission_generation,
                None => true,
            }
    }
    pub const fn active_branch(&self) -> BranchId {
        self.book.active
    }
    pub const fn project_id(&self) -> Uuid {
        self.book.project_id
    }
    pub const fn changes_song(&self) -> bool {
        !matches!(self.kind, TransitionKind::Book)
    }
    /// The song this transition would leave in the working copy.
    pub const fn song(&self) -> &SongSnapshot {
        &self.song
    }
    pub const fn has_changes(&self) -> bool {
        self.book.generation != self.generation
    }
    pub fn project_file(&self) -> Result<ProjectFile, storage::StorageError> {
        ProjectFile::capture(self.song.clone(), &self.book, self.tempo_view)
    }
}

pub(super) fn valid_name(value: &str) -> bool {
    !value.is_empty() && value == value.trim() && !value.chars().any(char::is_control)
}

fn name(value: &str) -> Result<Arc<str>, VersionError> {
    let trimmed = value.trim();
    if !valid_name(trimmed) {
        return Err(VersionError::InvalidName);
    }
    Ok(Arc::from(trimmed))
}

impl Session {
    pub const fn versions(&self) -> &VersionBook {
        &self.versions
    }

    pub fn song_snapshot(&self) -> SongSnapshot {
        SongSnapshot(Arc::new(Song {
            tempo: self.tempo.clone(),
            markers: self.markers.clone(),
            stretch_new_tracks: self.stretch_new_tracks,
            end_time: self.end_time,
            counters: Counters::read(self),
            channels: self.channels.clone(),
            clips: self.clips.clone(),
            // In-memory Undo may restore material deleted before a branch switch.
            media: self.media.clone(),
            takes: self.takes.clone(),
            midi_takes: self.midi_takes.clone(),
            crossfades: Arc::clone(&self.crossfades),
            approvals: self.approvals.clone(),
            merged: Arc::clone(&self.merged),
            mix: self.mix.clone(),
            saved: self.saved.clone(),
        }))
    }

    pub(super) fn install_song(&mut self, snapshot: &SongSnapshot) {
        let song = &snapshot.0;
        self.tempo = song.tempo.clone();
        self.markers.clone_from(&song.markers);
        self.stretch_new_tracks = song.stretch_new_tracks;
        self.end_time = song.end_time;
        self.channels.clone_from(&song.channels);
        self.clips.clone_from(&song.clips);
        self.media.clone_from(&song.media);
        self.takes.clone_from(&song.takes);
        self.midi_takes.clone_from(&song.midi_takes);
        self.crossfades = Arc::clone(&song.crossfades);
        self.approvals.clone_from(&song.approvals);
        self.merged = Arc::clone(&song.merged);
        self.mix.clone_from(&song.mix);
        self.saved.clone_from(&song.saved);
        self.versions.high_water = self
            .versions
            .high_water
            .max(Counters::read(self))
            .max(song.counters);
        self.versions.high_water.install(self);
    }

    pub fn changed_since_checkpoint(&self) -> bool {
        self.versions
            .current()
            .head()
            .and_then(|id| self.versions.checkpoint(id))
            .map_or_else(
                || self.history.head() != 0 || self.channels.len() > 1,
                |checkpoint| !checkpoint.song.matches(self),
            )
    }

    pub fn checkpoint_is_saved(&self, id: CheckpointId) -> bool {
        id.0 < self.versions.saved_next_checkpoint && self.versions.checkpoint(id).is_some()
    }

    pub fn save_point(&self) -> SavePoint {
        let book = &self.versions;
        SavePoint {
            instance: book.instance,
            generation: book.explicit_generation,
            next_checkpoint: book.next_checkpoint,
            serials: book
                .branches()
                .map(|branch| {
                    let history = branch
                        .working
                        .as_ref()
                        .map_or(&self.history, |working| &working.history);
                    (branch.id, history.head())
                })
                .collect(),
        }
    }

    pub fn mark_saved(&mut self, point: SavePoint) {
        let book = &mut self.versions;
        if point.instance != book.instance {
            return;
        }
        book.saved_generation = Some(point.generation);
        book.saved_next_checkpoint = point.next_checkpoint;
        for (id, serial) in point.serials {
            if let Some(ix) = book.branch_index(id) {
                let history = book.branches[ix]
                    .working
                    .as_mut()
                    .map_or(&mut self.history, |working| &mut working.history);
                history.set_saved(Some(serial));
            }
        }
    }

    pub fn mark_unsaved(&mut self) {
        self.versions.saved_generation = None;
        self.versions.saved_next_checkpoint = 1;
        self.history.set_saved(None);
        for working in self
            .versions
            .branches
            .iter_mut()
            .filter_map(|branch| branch.working.as_mut())
        {
            working.history.set_saved(None);
        }
    }

    /// Active and historical references, deduplicated by ID and fingerprint rather than ID alone.
    pub fn version_media(&self) -> impl Iterator<Item = &MediaSource> {
        let mut seen = HashSet::new();
        self.media_in_use()
            .chain(
                self.versions
                    .branches()
                    .filter_map(Branch::working)
                    .chain(self.versions.checkpoints().map(Checkpoint::song))
                    .flat_map(SongSnapshot::media_in_use),
            )
            .filter(move |source| seen.insert((source.id(), source.fingerprint())))
    }

    pub fn prepare_version(&self, op: VersionOp) -> Result<VersionTransition, VersionError> {
        if self.is_demo() {
            return Err(VersionError::Demo);
        }
        let mut book = self.versions.clone();
        let before = self.song_snapshot();
        book.high_water = book.high_water.max(before.0.counters);
        let mut song = before.clone();
        let mut kind = TransitionKind::Book;
        let mut explicit = false;
        let mut switch_to = None;
        let mut restore = None;
        match op {
            VersionOp::Checkpoint { label, reason } => {
                let label = name(&label)?;
                if !reason.is_safety()
                    || !book.checkpoints.iter().rev().any(|checkpoint| {
                        checkpoint.branch == book.active
                            && checkpoint.reason == reason
                            && checkpoint.parent == book.current().head
                            && checkpoint.song.matches(self)
                    })
                {
                    book.add_checkpoint(book.active, label, reason, before.clone())?;
                    explicit = !reason.is_safety();
                }
            }
            VersionOp::CreateBranch {
                name: branch_name,
                from,
                switch,
            } => {
                let branch_name = name(&branch_name)?;
                if book.branches().any(|branch| branch.name == branch_name) {
                    return Err(VersionError::DuplicateBranch);
                }
                let base = match from {
                    VersionFrom::Working => {
                        let matching = book
                            .current()
                            .head
                            .and_then(|id| book.checkpoint(id))
                            .filter(|checkpoint| checkpoint.song.matches(self))
                            .or_else(|| {
                                book.checkpoints.iter().rev().find(|checkpoint| {
                                    checkpoint.branch == book.active
                                        && matches!(
                                            checkpoint.reason,
                                            VersionReason::Manual | VersionReason::BranchBase
                                        )
                                        && checkpoint.song.matches(self)
                                })
                            })
                            .map(Checkpoint::id);
                        match matching {
                            Some(id) => id,
                            None => book.add_checkpoint(
                                book.active,
                                Arc::from("Branch base"),
                                VersionReason::BranchBase,
                                before.clone(),
                            )?,
                        }
                    }
                    VersionFrom::Checkpoint(id) => id,
                };
                let base_song = book
                    .checkpoint(base)
                    .ok_or(VersionError::MissingCheckpoint)?
                    .song
                    .clone();
                let id = BranchId(book.next_branch);
                book.next_branch = book
                    .next_branch
                    .checked_add(1)
                    .ok_or(VersionError::Exhausted)?;
                book.branches.push(Branch {
                    id,
                    name: branch_name,
                    base: Some(base),
                    head: Some(base),
                    working: Some(Working {
                        song: base_song,
                        history: History::default(),
                    }),
                });
                explicit = true;
                switch_to = switch.then_some(id);
            }
            VersionOp::Switch(id) if id != book.active => switch_to = Some(id),
            VersionOp::Switch(_) => {}
            VersionOp::Restore(id) => {
                let source = RestoreSource::Checkpoint(id);
                restore = Some((book.song(source)?.clone(), source, RestoreScope::Song));
            }
            VersionOp::RestoreChanges(selection) => {
                if (selection.origin, selection.revision) != (self.origin, self.revision) {
                    return Err(VersionError::Stale);
                }
                let source = book.song(selection.source)?;
                restore = Some((
                    restore::merge(source, &before, &selection.changes)?,
                    selection.source,
                    RestoreScope::Changes(selection.changes.len()),
                ));
            }
            VersionOp::BringPassage(passage) => {
                if (passage.origin, passage.revision) != (self.origin, self.revision) {
                    return Err(VersionError::Stale);
                }
                let source = book.song(passage.source)?;
                restore = Some((
                    passage.bring(source, &before)?,
                    passage.source,
                    RestoreScope::Passage,
                ));
            }
            VersionOp::Merge(plan) => {
                if !plan.is_current(self) {
                    return Err(VersionError::Stale);
                }
                match plan.unresolved() {
                    0 => {}
                    count => return Err(VersionError::Unresolved(count)),
                }
                if !plan.is_empty() {
                    song = plan.record(self, &before, &mut book)?;
                    explicit = true;
                    kind = TransitionKind::Restore(Arc::new(RestoreDelta {
                        source: RestoreSource::Branch(plan.branch()),
                        scope: RestoreScope::Merge,
                        before: before.clone(),
                        after: song.clone(),
                    }));
                }
            }
        }
        if let Some((after, source, scope)) = restore
            && !after.matches(self)
        {
            song = after.clone();
            book.add_safety(self, VersionReason::BeforeRestore, &before)?;
            kind = TransitionKind::Restore(Arc::new(RestoreDelta {
                source,
                scope,
                before: before.clone(),
                after,
            }));
        }
        if let Some(id) = switch_to {
            let incoming = book.branch_index(id).ok_or(VersionError::MissingBranch)?;
            book.add_safety(self, VersionReason::BeforeSwitch, &before)?;
            let outgoing = book
                .branch_index(book.active)
                .expect("the active branch exists");
            book.branches[outgoing].working = Some(Working {
                song: before,
                history: self.history.clone(),
            });
            let working = book.branches[incoming]
                .working
                .take()
                .expect("inactive branch has a working copy");
            song = working.song.clone();
            kind = TransitionKind::Switch(working);
            book.active = id;
            explicit = true;
        }
        if explicit
            || book.next_checkpoint != self.versions.next_checkpoint
            || !matches!(kind, TransitionKind::Book)
        {
            book.generation = book
                .generation
                .checked_add(1)
                .ok_or(VersionError::Exhausted)?;
        }
        if explicit {
            book.explicit_generation = book
                .explicit_generation
                .checked_add(1)
                .ok_or(VersionError::Exhausted)?;
        }
        if matches!(kind, TransitionKind::Restore(_)) && self.revision == u64::MAX {
            return Err(VersionError::Exhausted);
        }
        Ok(VersionTransition {
            origin: self.origin,
            tempo_view: self.tempo_view,
            revision: self.revision,
            generation: self.versions.generation,
            proposal_permission_generation: None,
            book,
            song,
            kind,
        })
    }

    pub(super) fn prepare_branch_from_proposal(
        &self,
        name: String,
        base: CheckpointId,
        candidate: Session,
    ) -> Result<VersionTransition, VersionError> {
        let mut transition = self.prepare_version(VersionOp::CreateBranch {
            name,
            from: VersionFrom::Checkpoint(base),
            switch: false,
        })?;
        let song = candidate.song_snapshot();
        transition.book.high_water = transition.book.high_water.max(song.0.counters);
        transition
            .book
            .branches
            .last_mut()
            .expect("created branch")
            .working = Some(Working {
            song,
            history: candidate.history,
        });
        transition.proposal_permission_generation = Some(self.proposal_permission_generation);
        Ok(transition)
    }

    pub fn commit_version(&mut self, transition: VersionTransition) -> Result<(), VersionError> {
        if !transition.is_current(self) {
            return Err(VersionError::Stale);
        }
        let mut book = transition.book;
        book.saved_generation = self.versions.saved_generation;
        book.saved_next_checkpoint = self.versions.saved_next_checkpoint;
        // A save may have completed since prepare without changing the music.
        for branch in &mut book.branches {
            if let Some(working) = &mut branch.working {
                let saved = if branch.id == self.versions.active {
                    self.history.saved_serial()
                } else if let Some(previous) = self
                    .versions
                    .branch(branch.id)
                    .and_then(|branch| branch.working.as_ref())
                {
                    previous.history.saved_serial()
                } else {
                    continue;
                };
                working.history.set_saved(saved);
            }
        }
        if let TransitionKind::Switch(mut working) = transition.kind {
            if let Some(previous) = self
                .versions
                .branch(book.active)
                .and_then(|branch| branch.working.as_ref())
            {
                working.history.set_saved(previous.history.saved_serial());
            }
            self.versions = book;
            self.install_song(&working.song);
            self.history = working.history;
            self.origin = Self::next_origin();
            self.revision = 0;
            self.structure_revision += 1;
        } else {
            book.high_water.install(self);
            self.versions = book;
            if let TransitionKind::Restore(delta) = transition.kind {
                let edit = Edit::Restore(delta);
                self.write(&edit, true);
                self.history.push(edit);
                self.revision += 1;
            }
        }
        Ok(())
    }
}

impl<'a> RecordingRebases<'a> {
    pub(super) fn new(changes: &'a [(MediaId, SourceInfo, SourceInfo)]) -> Self {
        let mut grouped = HashMap::<_, HashMap<_, _>>::new();
        for (id, before, after) in changes.iter().filter(|(_, before, after)| before != after) {
            grouped
                .entry(*id)
                .or_default()
                .insert(before, Arc::new(after.clone()));
        }
        Self(grouped)
    }
}

#[cfg(test)]
mod tests;
