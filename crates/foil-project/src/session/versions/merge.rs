//! Combines another branch's working copy with this one.
//!
//! Both are compared with what they last had in common. A difference that only one side made
//! is settled; one that both made, or that cannot stand next to the other side, is a conflict.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::*;
use crate::{
    review::music::{
        self, CcProperty, ChangeSide, ChannelProperty, ClipProperty, MusicChange,
        MusicChangeKey as Key, MusicChangeKind, MusicValue, NoteProperty, TakeProperty,
    },
    session::{
        editing::{ClipEdit, Operation, Selection},
        import::Names,
        print, routing,
    },
};

/// The newest checkpoint of each branch that a version includes. It implies all earlier ones.
type Past = BTreeMap<BranchId, CheckpointId>;

fn include(past: &mut Past, branch: BranchId, id: CheckpointId) {
    past.entry(branch)
        .and_modify(|newest| *newest = id.max(*newest))
        .or_insert(id);
}

impl VersionBook {
    fn past(&self, mut queue: Vec<CheckpointId>) -> Past {
        let mut past = Past::new();
        let mut visited = HashSet::new();
        while let Some(id) = queue.pop() {
            let Some(checkpoint) = self.checkpoint(id).filter(|_| visited.insert(id)) else {
                continue;
            };
            include(&mut past, checkpoint.branch, id);
            queue.extend(self.branch(checkpoint.branch).and_then(Branch::base));
            queue.extend_from_slice(&checkpoint.song.0.merged);
        }
        past
    }

    fn working_past(&self, branch: &Branch, song: &SongSnapshot) -> Past {
        let queue = branch.base.iter().chain(song.0.merged.iter()).copied();
        let mut past = self.past(queue.collect());
        // The working copy may have undone a merge that its newest checkpoint records,
        // so only the position on the branch counts here.
        if let Some(newest) = self.newest_checkpoint(branch.id) {
            include(&mut past, branch.id, newest.id);
        }
        past
    }

    /// Usually one song. Branches that merged each other through a third can have several.
    fn common_ancestors(&self, sides: [(&Branch, &SongSnapshot); 2]) -> Vec<SongSnapshot> {
        let [theirs, ours] = sides.map(|(branch, song)| self.working_past(branch, song));
        let shared: Vec<_> = theirs
            .iter()
            .filter_map(|(branch, &id)| Some((*branch, id.min(*ours.get(branch)?))))
            .collect();
        shared
            .iter()
            .filter(|&&(branch, id)| {
                !shared
                    .iter()
                    .filter(|&&(_, other)| other != id)
                    .any(|&(_, other)| self.past(vec![other]).get(&branch) >= Some(&id))
            })
            .filter_map(|&(_, id)| Some(self.checkpoint(id)?.song.clone()))
            .collect()
    }
}

/// Two working copies and their common ancestors, ready to compare on another thread.
#[derive(Debug, Clone)]
pub struct MergeRequest {
    origin: u64,
    revision: u64,
    generation: u64,
    branch: BranchId,
    name: Arc<str>,
    ancestors: Vec<SongSnapshot>,
    songs: [SongSnapshot; 2],
}

impl Session {
    /// Starts a merge of an inactive branch into the working copy.
    pub fn merge_request(&self, branch: BranchId) -> Result<MergeRequest, VersionError> {
        if self.is_demo() {
            return Err(VersionError::Demo);
        }
        let book = &self.versions;
        let other = book.branch(branch).ok_or(VersionError::MissingBranch)?;
        let theirs = other.working().ok_or(VersionError::MissingBranch)?.clone();
        let ours = self.song_snapshot();
        Ok(MergeRequest {
            origin: self.origin,
            revision: self.revision,
            generation: book.generation,
            branch,
            name: Arc::clone(&other.name),
            ancestors: book.common_ancestors([(other, &theirs), (book.current(), &ours)]),
            songs: [theirs, ours],
        })
    }
}

impl MergeRequest {
    pub fn plan(self) -> Result<MergePlan, VersionError> {
        let changed = self.songs.each_ref().map(|song| {
            let mut changed = HashSet::new();
            for ancestor in &self.ancestors {
                for row in music::compare(ancestor, song) {
                    touch(&row, &mut changed);
                }
            }
            changed
        });
        let rows = music::compare(&self.songs[0], &self.songs[1]);
        let mut plan = MergePlan {
            origin: self.origin,
            revision: self.revision,
            generation: self.generation,
            branch: self.branch,
            name: self.name,
            units: units(&self.songs, &rows, &changed),
            rows: rows.iter().map(MusicChange::key).collect(),
            song: self.songs[1].clone(),
            songs: self.songs,
        };
        plan.settle()?;
        Ok(plan)
    }
}

/// One comparison can name an insert chain by its order and another by its devices.
fn facet(key: Key) -> Key {
    match key {
        Key::Channel(id, ChannelProperty::InsertOrder(_)) => {
            Key::Channel(id, ChannelProperty::Inserts)
        }
        key => key,
    }
}

/// Records that something about a device changed. [`facet`] never yields this key, for an insert
/// or for an instrument, which leaves it free.
const fn device_mark(channel: ChannelId, device: DeviceId) -> Key {
    Key::Channel(channel, ChannelProperty::InsertOrder(device))
}

/// Adds the changed property and every object it belongs to, so that editing something
/// one side removed counts as a change to its presence.
fn touch(row: &MusicChange, changed: &mut HashSet<Key>) {
    let key = row.key();
    changed.insert(facet(key));
    match key {
        Key::Channel(id, property) => {
            changed.insert(Key::Channel(id, ChannelProperty::Presence));
            let device = match property {
                ChannelProperty::InsertBypass(device)
                | ChannelProperty::InsertState(device)
                | ChannelProperty::Sidechain(device) => Some(device),
                ChannelProperty::Automation(Param::Plugin { device, .. }) => {
                    Some(DeviceId::Plugin(device))
                }
                _ => None,
            };
            if let Some(device) = device {
                changed.insert(device_mark(id, device));
            }
        }
        Key::Clip(id, _) => {
            changed.insert(Key::Clip(id, ClipProperty::Presence));
        }
        Key::Take(id, _) => {
            changed.insert(Key::Take(id, TakeProperty::Presence));
        }
        Key::Note(id, _) => {
            changed.insert(Key::Note(id, NoteProperty::Presence));
        }
        Key::Cc(id, _) => {
            changed.insert(Key::Cc(id, CcProperty::Presence));
        }
        Key::Tempo | Key::Meter | Key::Markers | Key::StretchNewTracks | Key::FileTiming(_) => {
            return;
        }
        Key::Crossfade(..) => {}
    }
    for side in sides(row) {
        if let Some(track) = side.track {
            changed.insert(Key::Channel(track, ChannelProperty::Presence));
        }
        if let Some(clip) = event_clip(side) {
            changed.insert(Key::Clip(clip, ClipProperty::Presence));
        }
    }
}

fn sides(row: &MusicChange) -> impl Iterator<Item = &ChangeSide> {
    row.before().into_iter().chain(row.after())
}

const fn event_clip(side: &ChangeSide) -> Option<ClipId> {
    match side.value {
        MusicValue::Note { clip, .. } | MusicValue::Cc { clip, .. } => Some(clip),
        _ => None,
    }
}

/// The clips that one side of a row describes.
fn side_clips(key: Key, side: Option<&ChangeSide>) -> impl Iterator<Item = ClipId> {
    let clips = side.map_or([None; 2], |side| match key {
        Key::Clip(id, _) => [Some(id), None],
        Key::Crossfade(left, right) => [Some(left), Some(right)],
        _ => [event_clip(side), None],
    });
    clips.into_iter().flatten()
}

struct Groups(Vec<usize>);

impl Groups {
    fn new(count: usize) -> Self {
        Self((0..count).collect())
    }

    /// The first member of the group.
    fn first(&mut self, mut ix: usize) -> usize {
        while self.0[ix] != ix {
            self.0[ix] = self.0[self.0[ix]];
            ix = self.0[ix];
        }
        ix
    }

    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.first(a), self.first(b));
        self.0[a.max(b)] = a.min(b);
    }
}

/// Splits the differences into the smallest parts that can be decided separately.
fn units(
    songs: &[SongSnapshot; 2],
    rows: &[MusicChange],
    changed: &[HashSet<Key>; 2],
) -> Vec<MergeConflict> {
    use ChannelProperty as C;

    let at: HashMap<_, _> = (0..).zip(rows).map(|(ix, row)| (row.key(), ix)).collect();
    let mut groups = Groups::new(rows.len());
    let mut chains = HashMap::new();
    let mut order = None;
    for (ix, row) in rows.iter().enumerate() {
        let mut join = |key| {
            if let Some(&other) = at.get(&key) {
                groups.join(ix, other);
            }
        };
        let presence = |id| Key::Clip(id, ClipProperty::Presence);
        match row.key() {
            Key::Note(_, NoteProperty::Presence) | Key::Cc(_, CcProperty::Presence) => {
                sides(row)
                    .filter_map(event_clip)
                    .map(presence)
                    .for_each(join);
            }
            Key::Clip(_, ClipProperty::Presence) | Key::Take(_, TakeProperty::Presence) => {
                sides(row)
                    .filter_map(|side| Some(Key::Channel(side.track?, C::Presence)))
                    .for_each(join);
            }
            Key::Crossfade(left, right) => [left, right].map(presence).into_iter().for_each(join),
            Key::Clip(id, ClipProperty::Position) => {
                [ClipProperty::Source, ClipProperty::Placement]
                    .map(|property| Key::Clip(id, property))
                    .into_iter()
                    .for_each(join);
            }
            Key::Take(id, TakeProperty::Position) => {
                [TakeProperty::Source, TakeProperty::Placement]
                    .map(|property| Key::Take(id, property))
                    .into_iter()
                    .for_each(join);
            }
            Key::Channel(id, C::Inserts | C::InsertOrder(_)) => {
                groups.join(ix, *chains.entry(id).or_insert(ix));
            }
            // A curve on a device that only one version has comes or goes with it.
            Key::Channel(id, C::Automation(Param::Plugin { device, .. })) => {
                let device = DeviceId::Plugin(device);
                if one_sided_inserts(songs, id).contains(&device) {
                    groups.join(ix, *chains.entry(id).or_insert(ix));
                } else if one_sided_instruments(songs, id).contains(&device) {
                    join(Key::Channel(id, C::Instrument));
                }
            }
            Key::Channel(
                id,
                C::SendMode(target) | C::Value(Param::Send(_, target) | Param::SendPan(_, target)),
            ) => {
                join(Key::Channel(target, C::Presence));
                let mode = Key::Channel(id, C::SendMode(target));
                if at
                    .get(&mode)
                    .is_some_and(|&ix| rows[ix].kind() != MusicChangeKind::Changed)
                {
                    join(mode);
                }
            }
            Key::Channel(_, C::Order) => groups.join(ix, *order.get_or_insert(ix)),
            _ => {}
        }
    }

    let sides_of = songs.each_ref().map(|song| &*song.0);
    let keys = at.keys().copied().collect();
    let mut refrozen = HashMap::new();
    for id in restore::refrozen(sides_of) {
        let content = restore::content_rows(sides_of, id, &keys);
        if let Some((first, rest)) = content.split_first() {
            for key in rest {
                groups.join(at[first], at[key]);
            }
            refrozen.insert(at[first], id);
        }
    }
    // Two originals under one ID cannot stand next to each other.
    let refrozen: HashMap<_, _> = refrozen
        .into_iter()
        .map(|(ix, id)| (groups.first(ix), RestoreReason::Frozen(id)))
        .collect();

    let mut units = Vec::<(MergeConflict, [bool; 2])>::new();
    let mut places = HashMap::new();
    for (ix, row) in rows.iter().enumerate() {
        let key = row.key();
        let place = *places.entry(groups.first(ix)).or_insert_with(|| {
            units.push((MergeConflict::new(), [false; 2]));
            units.len() - 1
        });
        let (unit, sides) = &mut units[place];
        unit.rows.push(key);
        unit.both_blocked = refrozen.get(&groups.first(ix)).copied();
        let changed = changed.each_ref().map(|changed| {
            let marked = |id, devices: Vec<DeviceId>| {
                devices
                    .into_iter()
                    .any(|device| changed.contains(&device_mark(id, device)))
            };
            changed.contains(&facet(key))
                || match key {
                    Key::Channel(id, C::Inserts | C::InsertOrder(_)) => {
                        marked(id, one_sided_inserts(songs, id))
                    }
                    Key::Channel(id, C::Instrument) => marked(id, one_sided_instruments(songs, id)),
                    _ => false,
                }
        });
        for (side, changed) in sides.iter_mut().zip(changed) {
            *side |= changed;
        }
        if changed[0] {
            unit.copies.extend(side_clips(key, row.before()));
        }
        unit.has_current_clip |= side_clips(key, row.after()).next().is_some();
    }
    units
        .into_iter()
        .map(|(unit, sides)| MergeConflict {
            kind: match sides {
                [true, false] => Kind::Incoming,
                [false, true] => Kind::Current,
                // A difference without a record is not ours to decide.
                _ => Kind::Conflict,
            },
            ..unit
        })
        .collect()
}

fn find_channel(song: &SongSnapshot, id: ChannelId) -> Option<&Channel> {
    song.channels()
        .iter()
        .chain(song.mastering())
        .find(|channel| channel.id == id)
}

fn one_sided_inserts(songs: &[SongSnapshot; 2], id: ChannelId) -> Vec<DeviceId> {
    let [a, b] = songs
        .each_ref()
        .map(|song| find_channel(song, id).map_or(&[][..], Channel::inserts));
    restore::one_sided(a, b).collect()
}

fn one_sided_instruments(songs: &[SongSnapshot; 2], id: ChannelId) -> Vec<DeviceId> {
    let [a, b] = songs
        .each_ref()
        .map(|song| find_channel(song, id).and_then(Channel::instrument_device));
    restore::one_sided(a.as_slice(), b.as_slice()).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeChoice {
    /// Leave the working copy as it is.
    Current,
    /// Take what the other branch has.
    Incoming,
    /// Leave the working copy as it is and add the other branch's clips on new tracks.
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Incoming,
    Current,
    Conflict,
}

/// Differences that have to be decided together.
#[derive(Debug, Clone)]
pub struct MergeConflict {
    kind: Kind,
    rows: Vec<Key>,
    choice: Option<MergeChoice>,
    reason: Option<RestoreReason>,
    incoming_blocked: Option<RestoreReason>,
    both_blocked: Option<RestoreReason>,
    /// Clips that the other branch changed, as they are there.
    copies: BTreeSet<ClipId>,
    has_current_clip: bool,
}

impl MergeConflict {
    const fn new() -> Self {
        Self {
            kind: Kind::Conflict,
            rows: Vec::new(),
            choice: None,
            reason: None,
            incoming_blocked: None,
            both_blocked: None,
            copies: BTreeSet::new(),
            has_current_clip: false,
        }
    }

    /// The rows of the comparison between the other branch and the working copy.
    pub fn rows(&self) -> &[Key] {
        &self.rows
    }
    pub const fn choice(&self) -> Option<MergeChoice> {
        self.choice
    }
    /// Why both versions cannot stand together, if they did not change the same thing.
    pub const fn reason(&self) -> Option<RestoreReason> {
        self.reason
    }
    pub const fn incoming_blocked(&self) -> Option<RestoreReason> {
        self.incoming_blocked
    }
    /// Whether both versions have clips that could play next to each other.
    pub fn is_separable(&self) -> bool {
        self.has_current_clip && !self.copies.is_empty()
    }
    pub const fn both_blocked(&self) -> Option<RestoreReason> {
        self.both_blocked
    }

    /// Joining conflicts can make other choices possible, but never two originals of one track.
    fn keep_block(&mut self, blocked: Option<RestoreReason>) {
        if let Some(RestoreReason::Frozen(_)) = blocked {
            self.both_blocked = blocked;
        }
    }

    fn accepts(&self, choice: MergeChoice) -> bool {
        match choice {
            MergeChoice::Current => true,
            MergeChoice::Incoming => self.incoming_blocked.is_none(),
            MergeChoice::Both => self.is_separable() && self.both_blocked.is_none(),
        }
    }

    fn takes_incoming(&self) -> bool {
        self.kind == Kind::Incoming || self.choice == Some(MergeChoice::Incoming)
    }
}

/// The result of merging a branch, checked against one revision of the working copy.
#[derive(Debug, Clone)]
pub struct MergePlan {
    origin: u64,
    revision: u64,
    generation: u64,
    branch: BranchId,
    name: Arc<str>,
    songs: [SongSnapshot; 2],
    rows: Vec<Key>,
    units: Vec<MergeConflict>,
    // Always checked by `restore::merge_rows` and the clip editor, or the unchanged working copy.
    song: SongSnapshot,
}

impl MergePlan {
    pub const fn branch(&self) -> BranchId {
        self.branch
    }

    /// The other branch and the working copy.
    pub const fn songs(&self) -> &[SongSnapshot; 2] {
        &self.songs
    }

    /// The music as decided so far. Open conflicts keep the working copy.
    pub const fn song(&self) -> &SongSnapshot {
        &self.song
    }

    fn rows(&self, include: impl Fn(&MergeConflict) -> bool) -> BTreeSet<Key> {
        let units = self.units.iter().filter(|unit| include(unit));
        units.flat_map(|unit| &unit.rows).copied().collect()
    }

    /// Rows that only the other branch changed.
    pub fn incoming(&self) -> BTreeSet<Key> {
        self.rows(|unit| unit.kind == Kind::Incoming)
    }

    /// Rows whose value in the result comes from the other branch.
    pub fn taken(&self) -> BTreeSet<Key> {
        self.rows(MergeConflict::takes_incoming)
    }

    /// Conflicts by the number that [`Self::choose`] expects. Choosing can renumber them.
    pub fn conflicts(&self) -> impl Iterator<Item = (usize, &MergeConflict)> {
        self.units
            .iter()
            .enumerate()
            .filter(|(_, unit)| unit.kind == Kind::Conflict)
    }

    pub fn conflict(&self, number: usize) -> Option<&MergeConflict> {
        self.units
            .get(number)
            .filter(|unit| unit.kind == Kind::Conflict)
    }

    pub fn unresolved(&self) -> usize {
        self.conflicts()
            .filter(|(_, conflict)| conflict.choice.is_none())
            .count()
    }

    /// Whether the working copy already has everything the other branch changed.
    pub fn is_empty(&self) -> bool {
        self.units.iter().all(|unit| unit.kind == Kind::Current)
    }

    pub fn choose(&mut self, conflict: usize, choice: MergeChoice) -> Result<(), VersionError> {
        let unit = self
            .units
            .get_mut(conflict)
            .filter(|unit| unit.kind == Kind::Conflict)
            .ok_or(VersionError::Stale)?;
        if !unit.accepts(choice) {
            return Err(VersionError::Unresolved(1));
        }
        unit.choice = Some(choice);
        self.settle()
    }

    /// Repeats the choices of an earlier plan for conflicts that still cover the same rows.
    pub fn adopt(&mut self, earlier: &Self) -> Result<(), VersionError> {
        let choices: HashMap<BTreeSet<_>, _> = earlier
            .conflicts()
            .filter_map(|(_, unit)| Some((unit.rows.iter().copied().collect(), unit.choice?)))
            .collect();
        if choices.is_empty() {
            return Ok(());
        }
        for unit in &mut self.units {
            if unit.kind == Kind::Conflict
                && let Some(&choice) = choices.get(&unit.rows.iter().copied().collect())
                && unit.accepts(choice)
            {
                unit.choice = Some(choice);
            }
        }
        self.settle()
    }

    /// Computes the result, turning whatever cannot stand together into conflicts.
    ///
    /// Every repetition leaves fewer units, fewer automatic ones or fewer available choices,
    /// and the unchanged working copy is always valid.
    fn settle(&mut self) -> Result<(), VersionError> {
        let changed = self.rows.iter().copied().collect();
        loop {
            let picked = self.taken();
            let [theirs, ours] = &self.songs;
            let merged = if picked.is_empty() {
                Ok(ours.clone())
            } else {
                restore::merge_rows(theirs, ours, &changed, &picked)
            };
            match merged {
                Ok(song) => match self.with_copies(song) {
                    Ok(song) => {
                        self.song = song;
                        return Ok(());
                    }
                    Err((track, reason)) => self.refuse_copies(track, reason),
                },
                Err(VersionError::Blocked(issues)) => self.dispute(&issues, &picked),
                Err(error) => return Err(error),
            }
        }
    }

    fn copies(&self) -> impl Iterator<Item = &Arc<Clip>> {
        let units = self.units.iter();
        let ids: BTreeSet<_> = units
            .filter(|unit| unit.choice == Some(MergeChoice::Both))
            .flat_map(|unit| &unit.copies)
            .copied()
            .collect();
        let clips = self.songs[0].clips().iter();
        clips.filter(move |clip| ids.contains(&clip.id))
    }

    /// Adds the other branch's clips where both versions stay. They go to a new track of their
    /// own, so that neither version hides the other. An error names the track it is about.
    fn with_copies(&self, song: SongSnapshot) -> Result<SongSnapshot, (ChannelId, RestoreReason)> {
        let mut tracks = BTreeMap::<_, Vec<_>>::new();
        for clip in self.copies() {
            tracks.entry(clip.channel).or_default().push(clip);
        }
        if tracks.is_empty() {
            return Ok(song);
        }
        let source = self.songs[0].open();
        let mut draft = song.open();
        let mut names = Names::new(draft.channels.iter().map(Channel::shared_name));
        for channel in self.songs[0].channels() {
            let Some(clips) = tracks.get(&channel.id) else {
                continue;
            };
            let name = names.reserve(format!("{} ({})", channel.name, self.name).into());
            let track = copy_track(&source, &mut draft, channel, name).map_err(|error| {
                let reason = match error {
                    EditError::RoutingCycle => RestoreReason::RoutingCycle,
                    _ => RestoreReason::TrackLimit,
                };
                (channel.id, reason)
            })?;
            copy_clips(&source, &mut draft, clips, track).map_err(|error| {
                let reason = match error {
                    EditError::TooManyLayers(_) => RestoreReason::TooManyLayers(channel.id),
                    _ => RestoreReason::TimeRange,
                };
                (channel.id, reason)
            })?;
        }
        Ok(draft.song_snapshot())
    }

    fn refuse_copies(&mut self, track: ChannelId, reason: RestoreReason) {
        let clips = self.copies().filter(|clip| clip.channel == track);
        let clips: BTreeSet<_> = clips.map(|clip| clip.id).collect();
        for unit in &mut self.units {
            if unit.choice == Some(MergeChoice::Both) && !unit.copies.is_disjoint(&clips) {
                unit.both_blocked = Some(reason);
                unit.choice = None;
            }
        }
    }

    fn dispute(&mut self, issues: &[RestoreIssue], picked: &BTreeSet<Key>) {
        let owners: HashMap<_, _> = (0..)
            .zip(&self.units)
            .flat_map(|(ix, unit)| unit.rows.iter().map(move |&row| (row, ix)))
            .collect();
        let disputes: Vec<(RestoreReason, BTreeSet<usize>)> = issues
            .iter()
            .map(|issue| {
                // Without a picked row to blame, any of them could be the cause.
                let fallback = issue.selected.is_empty().then_some(picked);
                let rows = issue.selected.iter().chain(&issue.changes);
                let units = rows.chain(fallback.into_iter().flatten());
                (issue.reason, units.map(|row| owners[row]).collect())
            })
            .collect();

        let mut groups = Groups::new(self.units.len());
        let mut reasons = vec![None; self.units.len()];
        for (reason, units) in &disputes {
            let Some(&first) = units.first() else {
                continue;
            };
            if units.len() > 1 || self.units[first].kind == Kind::Incoming {
                for &ix in units {
                    groups.join(first, ix);
                    reasons[ix].get_or_insert(*reason);
                }
            }
        }
        if reasons.iter().all(Option::is_none) {
            for (reason, units) in disputes {
                for ix in units {
                    let unit = &mut self.units[ix];
                    unit.incoming_blocked = Some(reason);
                    unit.choice = None;
                }
            }
            return;
        }

        let mut joined = Vec::<MergeConflict>::new();
        let mut places = HashMap::<usize, usize>::new();
        for (ix, unit) in std::mem::take(&mut self.units).into_iter().enumerate() {
            let first = groups.first(ix);
            if let Some(&place) = places.get(&first) {
                let whole = &mut joined[place];
                whole.rows.extend(unit.rows);
                whole.copies.extend(unit.copies);
                whole.has_current_clip |= unit.has_current_clip;
                whole.keep_block(unit.both_blocked);
                continue;
            }
            places.insert(first, joined.len());
            joined.push(match reasons[first] {
                Some(reason) => {
                    let mut whole = MergeConflict {
                        rows: unit.rows,
                        reason: Some(reason),
                        copies: unit.copies,
                        has_current_clip: unit.has_current_clip,
                        ..MergeConflict::new()
                    };
                    whole.keep_block(unit.both_blocked);
                    whole
                }
                None => unit,
            });
        }
        let order: HashMap<_, usize> = self.rows.iter().zip(0..).collect();
        for unit in joined.iter_mut().filter(|unit| unit.reason.is_some()) {
            unit.rows.sort_unstable_by_key(|row| order[row]);
        }
        self.units = joined;
    }

    pub(super) fn is_current(&self, session: &Session) -> bool {
        (self.origin, self.revision, self.generation)
            == (
                session.origin,
                session.revision,
                session.versions.generation,
            )
    }

    /// Adds the checkpoints of this merge to `book` and returns the song it leaves behind.
    pub(super) fn record(
        &self,
        session: &Session,
        before: &SongSnapshot,
        book: &mut VersionBook,
    ) -> Result<SongSnapshot, VersionError> {
        let [theirs, _] = &self.songs;
        let other = book
            .branch(self.branch)
            .ok_or(VersionError::MissingBranch)?;
        let source = book
            .newest_checkpoint(self.branch)
            .or_else(|| book.checkpoint(other.base?))
            .filter(|checkpoint| checkpoint.song.matches(&theirs.open()))
            .map(Checkpoint::id);
        let source = match source {
            Some(id) => id,
            None => book.add_checkpoint(
                self.branch,
                format!("Merged into {}", book.current().name).into(),
                VersionReason::MergeSource,
                theirs.clone(),
            )?,
        };

        let mut past = Past::new();
        for &id in self.song.0.merged.iter().chain([&source]) {
            if let Some(checkpoint) = book.checkpoint(id) {
                include(&mut past, checkpoint.branch, id);
            }
        }
        let merged: BTreeSet<_> = past.into_values().collect();
        let song = SongSnapshot(Arc::new(Song {
            merged: merged.into_iter().collect(),
            ..Song::clone(&self.song.0)
        }));
        book.high_water = book.high_water.max(song.0.counters);
        book.add_safety(session, VersionReason::BeforeMerge, before)?;
        book.add_checkpoint(
            book.active,
            Arc::clone(&self.name),
            VersionReason::Merge,
            song.clone(),
        )?;
        Ok(song)
    }
}

/// Adds a track that sounds like `old`, next to it if it is still there. Solo stays behind,
/// because it would silence the rest of the song.
fn copy_track(
    source: &Session,
    draft: &mut Session,
    old: &Channel,
    name: Arc<str>,
) -> Result<ChannelId, EditError> {
    let mut channel = draft.prepare_audio_track()?;
    let id = channel.id;
    draft.init_track_values(&channel);
    let from = &source.mix;
    let mix = Arc::make_mut(&mut draft.mix);
    let mut copy_unit = |device| {
        let DeviceId::Plugin(unit) = device else {
            return device;
        };
        let new = routing::next_id(&draft.channels, mix);
        if let Some(state) = from.units.get(&unit) {
            mix.units.insert(new, state.clone());
        }
        for (address, envelope) in from.device_curves(unit) {
            let param = Param::Plugin {
                device: new,
                address,
            };
            mix.envelopes.insert(param, envelope.clone());
        }
        let new = DeviceId::Plugin(new);
        if from.bypassed.contains(&(old.id, device)) {
            mix.bypassed.insert((id, new));
        }
        new
    };
    channel.name = name;
    channel.play_overlaps = old.play_overlaps;
    channel.tempo_mode = old.tempo_mode;
    channel.inserts = old.inserts.iter().copied().map(&mut copy_unit).collect();
    channel.instrument = old.instrument.clone().map(|instrument| match instrument {
        Instrument::Plugin { id, name } => match copy_unit(DeviceId::Plugin(id)) {
            DeviceId::Plugin(id) => Instrument::Plugin { id, name },
            _ => unreachable!("an Audio Unit stays one"),
        },
        built_in => built_in,
    });
    let kept: BTreeSet<_> = draft.channels.iter().map(Channel::id).collect();
    // The copy plays into the group the original did, if this song has it.
    print::copy_mix(from, old, mix, &mut channel, |id| kept.contains(&id));
    let at = draft
        .channels
        .iter()
        .position(|channel| channel.id == old.id)
        .map_or(draft.source_count(), |ix| ix + 1);
    Arc::make_mut(&mut draft.channels).insert(at, channel);
    // The copy feeds its group and is fed by its sidechains, which this song may join up.
    let (channels, units) = draft.mix.routes(&draft.channels);
    if routing::route_cycle(&channels, &units).is_some() {
        return Err(EditError::RoutingCycle);
    }
    Ok(id)
}

/// Notes keep their beats and audio its time, as everywhere when the tempos differ.
fn copy_clips(
    source: &Session,
    draft: &mut Session,
    clips: &[&Arc<Clip>],
    track: ChannelId,
) -> Result<(), EditError> {
    let start = |clip: &Clip| clip.time_range().map(|time| time.start);
    let first = clips.iter().min_by_key(|clip| start(clip));
    let first = first.ok_or(EditError::EmptySelection)?;
    let at = match first.pulse_range() {
        Some(pulses) => draft.tempo.time_at_pulse(pulses.start).ok(),
        None => start(first),
    };
    let ids = clips.iter().map(|clip| clip.id).collect();
    let mut content = source.copy_clips(&Selection::Clips(ids))?;
    passage::bring_recordings(source, draft, &mut content);
    content.adopt(draft);
    let paste = Operation::Paste {
        content: Arc::new(content),
        at: at.ok_or(EditError::ClipBounds)?,
        track,
    };
    draft.execute(Command::EditClips(ClipEdit::new(draft, paste)))
}

#[cfg(test)]
mod tests;
