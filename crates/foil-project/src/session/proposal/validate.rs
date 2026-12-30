use super::{
    midi::{CcInput, MidiCc, MidiClipInput, MidiPhrase, NoteInput},
    *,
};

const MAX_EVENTS: usize = 4096;
pub(super) const MAX_OPERATIONS: usize = 1024;
type Lane = (u8, u8);
type Lanes = BTreeMap<Lane, BTreeMap<u64, u8>>;

#[derive(Debug, Clone)]
pub(super) enum Draft {
    Instrument {
        name: Arc<str>,
        clip: MidiClipInput,
        bpm: Option<u16>,
    },
    Clip {
        track: ChannelId,
        clip: MidiClipInput,
    },
    Patch {
        clip: ClipId,
        changes: Vec<MidiChange>,
    },
    /// The value as it is stored.
    Level { param: Param, value: f32 },
    Equalizer {
        channel: ChannelId,
        device: Uuid,
        /// Whether the proposal adds the device.
        inserted: bool,
        /// Each with its place, counted from 0, and its values as they are stored.
        bands: Vec<(usize, mix::EqBandEdit)>,
    },
}

impl Draft {
    pub(super) const fn patch_clip(&self) -> Option<ClipId> {
        if let Self::Patch { clip, .. } = self {
            Some(*clip)
        } else {
            None
        }
    }

    pub(super) fn clip_range(&self) -> Option<Range<u64>> {
        match self {
            Self::Instrument { clip, .. } | Self::Clip { clip, .. } => {
                Some(clip.start_pulse..clip.start_pulse + clip.length_pulses)
            }
            Self::Patch { .. } | Self::Level { .. } | Self::Equalizer { .. } => None,
        }
    }

    pub(super) fn touches(&self, id: EventId) -> bool {
        matches!(self, Self::Patch { changes, .. } if changes.iter().copied().any(|change| target(change) == Some(id)))
    }
}

pub(super) fn overlaps(a: &Range<u64>, b: &Range<u64>) -> bool {
    a.start < b.end && b.start < a.end
}

fn target(change: MidiChange) -> Option<EventId> {
    match change {
        MidiChange::UpdateNote(id, _) | MidiChange::UpdateCc(id, _) | MidiChange::Delete(id) => {
            Some(id)
        }
        MidiChange::InsertNote(_) | MidiChange::InsertCc(_) => None,
    }
}

pub(super) fn permission(scope: &EditScope, op: ProposalOperation) -> Result<(), EditError> {
    if scope.allowed.contains(&op) {
        Ok(())
    } else {
        Err(EditError::ProposalPermission)
    }
}

fn clip_input(scope: &EditScope, clip: &MidiClipInput) -> Result<(), EditError> {
    let end = clip
        .start_pulse
        .checked_add(clip.length_pulses)
        .ok_or(EditError::ProposalBounds)?;
    if !scope.contains(&(clip.start_pulse..end)) {
        return Err(EditError::ProposalBounds);
    }
    Ok(())
}

fn instrument(
    session: &Session,
    scope: &EditScope,
    clip: &MidiClipInput,
    bpm: Option<u16>,
) -> Result<(), EditError> {
    permission(scope, ProposalOperation::CreateInstrument)?;
    // A single number must not replace tempo changes or a fractional tempo.
    if bpm.is_some()
        && (bpm != scope.empty_tempo_bpm
            || !session.tempo().is_constant()
            || session.tempo().initial_rate().bpm().fract() != 0.
            || !session.clips().is_empty()
            || !session.takes().is_empty()
            || !session.midi_takes().is_empty())
    {
        return Err(EditError::ProposalPermission);
    }
    clip_input(scope, clip)
}

fn add_clip(
    session: &Session,
    scope: &EditScope,
    track: ChannelId,
    clip: &MidiClipInput,
) -> Result<(), EditError> {
    permission(scope, ProposalOperation::AddClip)?;
    if scope.locked_tracks.contains(&track) {
        return Err(EditError::ProposalLocked);
    }
    if !scope.request.tracks.contains(&track)
        || !scope.request.notes.is_empty()
        || !session.channel(track).is_some_and(Channel::is_instrument)
    {
        return Err(EditError::ProposalPermission);
    }
    clip_input(scope, clip)
}

struct Patch<'a> {
    scope: &'a EditScope,
    clip_id: ClipId,
    range: Range<u64>,
    phrase: &'a MidiPhrase,
    notes: BTreeMap<EventId, &'a MidiNote>,
    cc: BTreeMap<EventId, &'a MidiCc>,
}

impl<'a> Patch<'a> {
    fn new(session: &'a Session, scope: &'a EditScope, id: ClipId) -> Result<Self, EditError> {
        let provisional = scope.provisional_clips.contains(&id);
        if !provisional {
            permission(scope, ProposalOperation::EditEvents)?;
        }
        let clip = session.clip(id).ok_or(EditError::InvalidMidi)?;
        let (Some(range), Material::Midi(phrase)) = (clip.pulse_range(), clip.material()) else {
            return Err(EditError::InvalidMidi);
        };
        let track = clip.channel();
        if scope.locked_tracks.contains(&track) || scope.locked_clips.contains(&id) {
            return Err(EditError::ProposalLocked);
        }
        let explicit_clip = scope.request.clips.contains(&id);
        if !provisional
            && ((!scope.request.clips.is_empty() && !explicit_clip)
                || (!explicit_clip && !scope.request.tracks.contains(&track)))
        {
            return Err(EditError::ProposalPermission);
        }
        Ok(Self {
            scope,
            clip_id: id,
            range,
            phrase,
            notes: phrase.notes().iter().map(|n| (n.id, n)).collect(),
            cc: phrase.cc().iter().map(|p| (p.id, p)).collect(),
        })
    }

    fn note_range(&self, start: u64, length: u64) -> Result<Range<u64>, EditError> {
        let start = self
            .range
            .start
            .checked_add(start)
            .ok_or(EditError::ProposalBounds)?;
        let end = start.checked_add(length).ok_or(EditError::ProposalBounds)?;
        if end > self.range.end || !self.scope.contains(&(start..end)) {
            return Err(EditError::ProposalBounds);
        }
        Ok(start..end)
    }

    fn cc_bounds(&self, pulse: u64) -> Result<(), EditError> {
        let pulse = self
            .range
            .start
            .checked_add(pulse)
            .ok_or(EditError::ProposalBounds)?;
        if pulse >= self.range.end || !self.scope.request.pulses.contains(&pulse) {
            return Err(EditError::ProposalBounds);
        }
        Ok(())
    }

    fn new_note(&self, input: NoteInput) -> Result<(), EditError> {
        self.note_range(input.start_pulse, input.duration_pulses)?;
        // Recreating a protected note under a fresh ID cannot evade its lock.
        if self
            .scope
            .locked_events
            .iter()
            .filter_map(|id| self.notes.get(id))
            .any(|note| {
                (note.channel, note.pitch, note.start_pulse)
                    == (input.channel, input.pitch, input.start_pulse)
            })
        {
            return Err(EditError::ProposalLocked);
        }
        Ok(())
    }

    fn checked(&self, change: MidiChange) -> Result<[Option<(Lane, u64)>; 2], EditError> {
        let id = target(change);
        if id.is_some_and(|id| self.scope.locked_events.contains(&id)) {
            return Err(EditError::ProposalLocked);
        }
        let selected = &self.scope.request.notes;
        if !self.scope.provisional_clips.contains(&self.clip_id)
            && !selected.is_empty()
            && !id.is_some_and(|id| selected.contains(&id) && self.notes.contains_key(&id))
        {
            return Err(EditError::ProposalPermission);
        }
        let mut cc_slots = [None, None];
        if let Some(id) = id {
            if let Some(note) = self.notes.get(&id) {
                self.note_range(note.start_pulse, note.duration_pulses)?;
            } else if let Some(point) = self.cc.get(&id) {
                self.cc_bounds(point.pulse)?;
                cc_slots[0] = Some(((point.channel, point.controller), point.pulse));
            } else {
                return Err(EditError::InvalidMidi);
            }
        }
        match change {
            MidiChange::InsertNote(note) | MidiChange::UpdateNote(_, note) => {
                self.new_note(note)?
            }
            MidiChange::InsertCc(point) | MidiChange::UpdateCc(_, point) => {
                self.cc_bounds(point.pulse)?;
                cc_slots[1] = Some(((point.channel, point.controller), point.pulse));
            }
            MidiChange::Delete(_) => {}
        }
        Ok(cc_slots)
    }
}

/// Canonicalize patches first: the lower-level editor's duplicate check then covers
/// the entire batch, not just the operations contained in one tool call.
pub(super) fn group(
    session: &Session,
    scope: &EditScope,
    ops: Vec<MidiOp>,
) -> Result<Vec<Draft>, EditError> {
    if ops.len() > MAX_OPERATIONS {
        return Err(EditError::InvalidMidi);
    }
    let mut drafts = Vec::new();
    let mut patches = BTreeMap::<ClipId, Vec<MidiChange>>::new();
    let mut tempo = None;
    let mut count = 0;
    for (ix, op) in ops.into_iter().enumerate() {
        match op {
            MidiOp::SetTempo(bpm) if ix == 0 => tempo = Some(bpm),
            MidiOp::AddTrack { name, mut clips } if clips.len() == 1 => {
                let clip = clips.pop().expect("one proposed instrument clip");
                count += clip.notes.len() + clip.cc.len();
                let bpm = tempo.take();
                instrument(session, scope, &clip, bpm)?;
                drafts.push(Draft::Instrument { name, clip, bpm });
            }
            MidiOp::AddClip { track, clip } => {
                count += clip.notes.len() + clip.cc.len();
                add_clip(session, scope, track, &clip)?;
                drafts.push(Draft::Clip { track, clip });
            }
            MidiOp::Patch { clip, changes } => {
                if !scope.provisional_clips.contains(&clip) {
                    permission(scope, ProposalOperation::EditEvents)?;
                }
                count += changes.len();
                patches.entry(clip).or_default().extend(changes);
            }
            _ => return Err(EditError::ProposalPermission),
        }
        if count > MAX_EVENTS {
            return Err(EditError::InvalidMidi);
        }
    }
    if tempo.is_some() {
        return Err(EditError::ProposalPermission);
    }
    for (clip, changes) in patches {
        let patch = Patch::new(session, scope, clip)?;
        let old_lanes = lanes(patch.phrase);
        let mut windows = Vec::new();
        let mut ids = BTreeSet::new();
        for (ix, &change) in changes.iter().enumerate() {
            if target(change).is_some_and(|id| !ids.insert(id)) {
                return Err(EditError::InvalidMidi);
            }
            for (lane, start) in patch.checked(change)?.into_iter().flatten() {
                let end = old_lanes
                    .get(&lane)
                    .and_then(|points| {
                        points
                            .range((std::ops::Bound::Excluded(start), std::ops::Bound::Unbounded))
                            .next()
                    })
                    .map_or(patch.range.end - patch.range.start, |(&end, _)| end);
                windows.push((lane, start, end, ix));
            }
        }
        // Union overlapping state windows, including all lanes linked by a moved point.
        // Touching windows are independent unless the later point is also being edited.
        windows.sort_unstable();
        let mut root: Vec<_> = (0..changes.len()).collect();
        let mut interval: Option<(Lane, u64, usize)> = None;
        for (lane, start, end, ix) in windows {
            if let Some((active, right, other)) = interval
                && lane == active
                && start <= right
            {
                let a = find(&mut root, ix);
                let b = find(&mut root, other);
                root[a.max(b)] = a.min(b);
                interval = Some((lane, right.max(end), ix));
            } else {
                interval = Some((lane, end, ix));
            }
        }
        let mut grouped = BTreeMap::<usize, Vec<MidiChange>>::new();
        for (ix, change) in changes.into_iter().enumerate() {
            grouped.entry(find(&mut root, ix)).or_default().push(change);
        }
        drafts.extend(
            grouped
                .into_values()
                .map(|changes| Draft::Patch { clip, changes }),
        );
    }
    Ok(drafts)
}

fn find(root: &mut [usize], mut ix: usize) -> usize {
    while root[ix] != ix {
        root[ix] = root[root[ix]];
        ix = root[ix];
    }
    ix
}

/// What the chosen groups write. A proposal is never both.
#[derive(Debug)]
pub(super) enum Delta {
    Midi(Box<MidiDelta>),
    /// In the order they were made. Undoing them takes the reverse order.
    Mix(Arc<[Edit]>),
}

pub(super) struct Built {
    pub(super) delta: Delta,
    pub(super) owners: Owners,
}

#[derive(Default)]
pub(super) struct Owners {
    tempo: Option<GroupId>,
    tracks: BTreeMap<ChannelId, GroupId>,
    clips: BTreeMap<ClipId, GroupId>,
    events: BTreeMap<EventId, GroupId>,
    pub(super) levels: BTreeMap<Param, GroupId>,
    pub(super) equalizers: BTreeMap<ChannelId, GroupId>,
}

impl Built {
    pub(super) fn group_for(&self, change: &MusicChange) -> Option<GroupId> {
        match change.key() {
            MusicChangeKey::Tempo => self.owners.tempo,
            MusicChangeKey::Channel(_, ChannelProperty::Value(param)) => {
                self.owners.levels.get(&param).copied()
            }
            MusicChangeKey::Channel(
                id,
                ChannelProperty::Inserts | ChannelProperty::InsertState(_),
            ) => self.owners.equalizers.get(&id).copied(),
            MusicChangeKey::Channel(id, _) => self.owners.tracks.get(&id).copied(),
            MusicChangeKey::Clip(id, _) => self.owners.clips.get(&id).copied(),
            MusicChangeKey::Note(id, _) | MusicChangeKey::Cc(id, _) => {
                self.owners.events.get(&id).copied()
            }
            _ => None,
        }
    }
}

type TaggedPatches = BTreeMap<ClipId, Vec<(GroupId, MidiChange)>>;

pub(super) fn build(
    session: &Session,
    scope: &EditScope,
    groups: &[(GroupId, &Draft)],
) -> Result<Built, EditError> {
    if groups.first().is_some_and(|(_, draft)| draft.is_mix()) {
        return mix::build(session, scope, groups);
    }
    let mut owners = Owners::default();
    let mut patches = TaggedPatches::new();
    let mut operations = Vec::new();
    let mut next_track = session.next_channel;
    let mut next_clip = session.next_clip;
    let mut next_event = session.next_event;
    use super::super::import::next_id;
    for &(group, draft) in groups {
        let clip = match draft {
            Draft::Instrument { name, clip, bpm } => {
                instrument(session, scope, clip, *bpm)?;
                if let Some(bpm) = bpm {
                    if owners.tempo.replace(group).is_some() {
                        return Err(EditError::InvalidMidi);
                    }
                    operations.insert(0, MidiOp::SetTempo(*bpm));
                }
                owners
                    .tracks
                    .insert(ChannelId::Track(next_id(&mut next_track)?), group);
                operations.push(MidiOp::AddTrack {
                    name: name.clone(),
                    clips: vec![clip.clone()],
                });
                clip
            }
            Draft::Clip { track, clip } => {
                add_clip(session, scope, *track, clip)?;
                operations.push(MidiOp::AddClip {
                    track: *track,
                    clip: clip.clone(),
                });
                clip
            }
            Draft::Patch { clip, changes } => {
                patches
                    .entry(*clip)
                    .or_default()
                    .extend(changes.iter().map(|&change| (group, change)));
                continue;
            }
            Draft::Level { .. } | Draft::Equalizer { .. } => return Err(EditError::Invalid),
        };
        owners
            .clips
            .insert(ClipId::Project(next_id(&mut next_clip)?), group);
        for _ in 0..clip.notes.len() + clip.cc.len() {
            owners
                .events
                .insert(EventId(next_id(&mut next_event)?), group);
        }
    }
    let mut affected = BTreeMap::new();
    for (clip, changes) in patches {
        let patch = Patch::new(session, scope, clip)?;
        let mut edited_lanes = BTreeMap::new();
        let mut batch = Vec::with_capacity(changes.len());
        for (group, change) in changes {
            for (lane, pulse) in patch.checked(change)?.into_iter().flatten() {
                let (prior, owner) = edited_lanes.entry(lane).or_insert((pulse, group));
                if pulse >= *prior {
                    (*prior, *owner) = (pulse, group);
                }
            }
            let id = if let Some(id) = target(change) {
                id
            } else {
                EventId(next_id(&mut next_event)?)
            };
            if owners.events.insert(id, group).is_some() {
                return Err(EditError::InvalidMidi);
            }
            batch.push(change);
        }
        affected.insert(clip, (patch, edited_lanes));
        operations.push(MidiOp::Patch {
            clip,
            changes: batch,
        });
    }
    let mut edit = MidiEdit::new(session, operations);
    let mut delta = session.preview_midi(&edit)?;
    let first_restore = edit.operations.len();
    for after in delta.after() {
        let Some((patch, edited)) = affected.get(&after.id()) else {
            continue;
        };
        let Material::Midi(phrase) = after.material() else {
            return Err(EditError::ProposalBounds);
        };
        let repairs = repair(patch, phrase, edited)?;
        if repairs.is_empty() {
            continue;
        }
        let pulse = scope.request.pulses.end - patch.range.start;
        let mut changes = Vec::with_capacity(repairs.len());
        for (lane, value) in repairs {
            owners
                .events
                .insert(EventId(next_id(&mut next_event)?), edited[&lane].1);
            changes.push(MidiChange::InsertCc(CcInput::new(
                lane.0, lane.1, pulse, value,
            )));
        }
        // Appended host operations only insert at the boundary; dialogue inputs can't name them.
        edit.operations.push(MidiOp::Patch {
            clip: after.id(),
            changes,
        });
    }
    if edit.operations.len() != first_restore {
        delta = session.preview_midi(&edit)?;
    }
    for after in delta.after() {
        if let Some((patch, edited)) = affected.get(&after.id()) {
            let Material::Midi(phrase) = after.material() else {
                return Err(EditError::ProposalBounds);
            };
            verify_effects(patch, phrase, edited)?;
        } else if !owners.clips.contains_key(&after.id())
            || !scope.contains(&after.pulse_range().ok_or(EditError::ProposalBounds)?)
        {
            return Err(EditError::ProposalBounds);
        }
    }
    if delta
        .before()
        .iter()
        .any(|clip| !affected.contains_key(&clip.id()))
        || delta
            .channels()
            .iter()
            .any(|channel| !owners.tracks.contains_key(&channel.id()))
    {
        return Err(EditError::ProposalBounds);
    }
    Ok(Built {
        delta: Delta::Midi(Box::new(delta)),
        owners,
    })
}

fn lanes(phrase: &MidiPhrase) -> Lanes {
    let mut lanes = Lanes::new();
    for point in phrase.cc() {
        lanes
            .entry((point.channel, point.controller))
            .or_default()
            .insert(point.pulse, point.value);
    }
    lanes
}

fn default_cc(controller: u8) -> Option<u8> {
    match controller {
        7 | 11 => Some(127),
        64 => Some(0),
        _ => None,
    }
}

fn state(points: Option<&BTreeMap<u64, u8>>, controller: u8, pulse: u64) -> Option<u8> {
    points
        .and_then(|points| points.range(..=pulse).next_back())
        .map(|(_, &value)| value)
        .or_else(|| default_cc(controller))
}

fn trigger(controller: u8) -> bool {
    matches!(controller, 120 | 123)
}

fn repair(
    patch: &Patch<'_>,
    after: &MidiPhrase,
    edited: &BTreeMap<Lane, (u64, GroupId)>,
) -> Result<Vec<(Lane, u8)>, EditError> {
    if edited.is_empty() || patch.range.end <= patch.scope.request.pulses.end {
        return Ok(Vec::new());
    }
    let boundary = patch.scope.request.pulses.end - patch.range.start;
    let before = lanes(patch.phrase);
    let after = lanes(after);
    let mut repairs = Vec::new();
    for &(channel, controller) in edited.keys() {
        if trigger(controller) {
            continue;
        }
        let lane = (channel, controller);
        let a = state(before.get(&lane), controller, boundary);
        let b = state(after.get(&lane), controller, boundary);
        if a != b {
            repairs.push((lane, a.ok_or(EditError::ProposalBounds)?));
        }
    }
    Ok(repairs)
}

fn held_until(note: &MidiNote, pedal: Option<&BTreeMap<u64, u8>>, clip_end: u64) -> u64 {
    let off = note.start_pulse + note.duration_pulses;
    let Some(pedal) = pedal else {
        return off;
    };
    // Playback handles key-up before controls at the same pulse.
    if !pedal
        .range(..off)
        .next_back()
        .is_some_and(|(_, value)| *value >= 64)
    {
        return off;
    }
    pedal
        .range(off..)
        .find(|(_, value)| **value < 64)
        .map_or(clip_end, |(&pulse, _)| pulse)
}

fn verify_effects(
    patch: &Patch<'_>,
    after: &MidiPhrase,
    edited: &BTreeMap<Lane, (u64, GroupId)>,
) -> Result<(), EditError> {
    let old = lanes(patch.phrase);
    let new = lanes(after);
    let clip_end = patch.range.end - patch.range.start;
    let boundary = patch
        .scope
        .request
        .pulses
        .end
        .saturating_sub(patch.range.start)
        .min(clip_end);
    let start = patch
        .scope
        .request
        .pulses
        .start
        .saturating_sub(patch.range.start);
    for &(channel, controller) in edited.keys() {
        let lane = (channel, controller);
        let a = old.get(&lane);
        let b = new.get(&lane);
        if a == b {
            continue;
        }
        if trigger(controller) {
            // These are actions, not assignable state. Restoring a CC value cannot undo them.
            if !patch.scope.contains(&patch.range) {
                return Err(EditError::ProposalBounds);
            }
            if patch
                .scope
                .locked_events
                .iter()
                .filter_map(|id| patch.notes.get(id))
                .any(|note| note.channel == channel)
            {
                return Err(EditError::ProposalLocked);
            }
        } else if boundary < clip_end
            && state(a, controller, boundary) != state(b, controller, boundary)
        {
            return Err(EditError::ProposalBounds);
        }
        if matches!(controller, 7 | 11) {
            let points: BTreeSet<_> = a
                .into_iter()
                .chain(b)
                .flat_map(BTreeMap::keys)
                .copied()
                .chain([clip_end])
                .collect();
            let mut pulses = points.into_iter().peekable();
            while let Some(pulse) = pulses.next() {
                if state(a, controller, pulse) == state(b, controller, pulse) {
                    continue;
                }
                let end = *pulses.peek().unwrap_or(&clip_end);
                if patch
                    .scope
                    .locked_events
                    .iter()
                    .filter_map(|id| patch.notes.get(id))
                    .any(|note| {
                        note.channel == channel
                            && overlaps(
                                &(pulse..end),
                                &(note.start_pulse
                                    ..held_until(note, old.get(&(channel, 64)), clip_end)),
                            )
                    })
                {
                    return Err(EditError::ProposalLocked);
                }
            }
        }
    }
    let after_notes: BTreeMap<_, _> = after.notes().iter().map(|note| (note.id, note)).collect();
    for &id in patch.notes.keys().chain(
        after_notes
            .keys()
            .filter(|id| !patch.notes.contains_key(id)),
    ) {
        let a = patch.notes.get(&id).copied();
        let b = after_notes.get(&id).copied();
        let release = |note: &MidiNote, lanes: &Lanes| {
            held_until(note, lanes.get(&(note.channel, 64)), clip_end)
        };
        let old_release = a.map(|note| release(note, &old));
        let new_release = b.map(|note| release(note, &new));
        if a == b && old_release == new_release {
            continue;
        }
        if patch.scope.locked_events.contains(&id) {
            return Err(EditError::ProposalLocked);
        }
        if old_release
            .into_iter()
            .chain(new_release)
            .any(|release| release > boundary)
            || a.into_iter().chain(b).any(|note| note.start_pulse < start)
        {
            return Err(EditError::ProposalBounds);
        }
    }
    Ok(())
}
