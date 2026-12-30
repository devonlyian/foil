use serde::{Deserialize, Serialize};

use super::{
    import::{Names, next_id},
    *,
};
use crate::time::{TempoPoint, TempoRate};

mod record;
pub mod smf;

pub use record::{MidiRecordMode, MidiRecordedPass, MidiTake, MidiTakeClip};

pub const PIANO_ID: &str = "foil.piano";
pub const PIANO_NAME: &str = "Foil Piano";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EventId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct MidiNote {
    pub id: EventId,
    pub channel: u8,
    pub pitch: u8,
    pub start_pulse: u64,
    pub duration_pulses: u64,
    pub velocity: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct MidiCc {
    pub id: EventId,
    pub channel: u8,
    pub controller: u8,
    pub pulse: u64,
    pub value: u8,
}

/// A note without an ID. Only the project can assign an ID to an insertion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct NoteInput {
    pub channel: u8,
    pub pitch: u8,
    pub start_pulse: u64,
    pub duration_pulses: u64,
    pub velocity: u8,
}

impl NoteInput {
    pub const fn new(
        channel: u8,
        pitch: u8,
        start_pulse: u64,
        duration_pulses: u64,
        velocity: u8,
    ) -> Self {
        Self {
            channel,
            pitch,
            start_pulse,
            duration_pulses,
            velocity,
        }
    }

    fn with_id(self, id: EventId) -> MidiNote {
        MidiNote {
            id,
            channel: self.channel,
            pitch: self.pitch,
            start_pulse: self.start_pulse,
            duration_pulses: self.duration_pulses,
            velocity: self.velocity,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct CcInput {
    pub channel: u8,
    pub controller: u8,
    pub pulse: u64,
    pub value: u8,
}

impl CcInput {
    pub const fn new(channel: u8, controller: u8, pulse: u64, value: u8) -> Self {
        Self {
            channel,
            controller,
            pulse,
            value,
        }
    }

    fn with_id(self, id: EventId) -> MidiCc {
        MidiCc {
            id,
            channel: self.channel,
            controller: self.controller,
            pulse: self.pulse,
            value: self.value,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidiPhrase {
    notes: Vec<MidiNote>,
    cc: Vec<MidiCc>,
}

impl MidiPhrase {
    pub fn notes(&self) -> &[MidiNote] {
        &self.notes
    }

    pub fn cc(&self) -> &[MidiCc] {
        &self.cc
    }

    pub(super) fn from_ordered(
        notes: Vec<MidiNote>,
        cc: Vec<MidiCc>,
        length: u64,
    ) -> Result<Self, EditError> {
        if !notes.is_sorted_by_key(|note| (note.start_pulse, note.id))
            || !cc.is_sorted_by_key(|point| (point.pulse, point.id))
        {
            return Err(EditError::InvalidMidi);
        }
        let mut ids = std::collections::HashSet::with_capacity(notes.len() + cc.len());
        for note in &notes {
            if note.channel > 15
                || note.pitch > 127
                || !(1..=127).contains(&note.velocity)
                || note.duration_pulses == 0
                || note
                    .start_pulse
                    .checked_add(note.duration_pulses)
                    .is_none_or(|end| end > length)
                || note.id.0 == 0
                || !ids.insert(note.id)
            {
                return Err(EditError::InvalidMidi);
            }
        }
        // The CCs are sorted by pulse, so only check controllers at the current pulse.
        let mut pulse = None;
        let mut controllers = [0u128; 16];
        for point in &cc {
            if point.channel > 15
                || point.controller > 127
                || point.value > 127
                || point.pulse >= length
                || point.id.0 == 0
                || !ids.insert(point.id)
            {
                return Err(EditError::InvalidMidi);
            }
            if pulse != Some(point.pulse) {
                controllers.fill(0);
                pulse = Some(point.pulse);
            }
            let seen = &mut controllers[usize::from(point.channel)];
            let mask = 1u128 << point.controller;
            if *seen & mask != 0 {
                return Err(EditError::InvalidMidi);
            }
            *seen |= mask;
        }
        Ok(Self { notes, cc })
    }

    fn new(mut notes: Vec<MidiNote>, mut cc: Vec<MidiCc>, length: u64) -> Result<Self, EditError> {
        notes.sort_unstable_by_key(|note| (note.start_pulse, note.id));
        cc.sort_unstable_by_key(|point| (point.pulse, point.id));
        Self::from_ordered(notes, cc, length)
    }

    fn patch(
        &self,
        changes: &[MidiChange],
        length: u64,
        next_event: &mut u64,
    ) -> Result<Self, EditError> {
        let mut notes: BTreeMap<_, _> = self.notes.iter().map(|note| (note.id, *note)).collect();
        let mut cc: BTreeMap<_, _> = self.cc.iter().map(|point| (point.id, *point)).collect();
        let mut touched = BTreeSet::new();
        for &change in changes {
            match change {
                MidiChange::InsertNote(note) => {
                    let id = EventId(next_id(next_event)?);
                    notes.insert(id, note.with_id(id));
                    touched.insert(id);
                }
                MidiChange::InsertCc(point) => {
                    let id = EventId(next_id(next_event)?);
                    cc.insert(id, point.with_id(id));
                    touched.insert(id);
                }
                MidiChange::UpdateNote(id, note) if touched.insert(id) => {
                    *notes.get_mut(&id).ok_or(EditError::InvalidMidi)? = note.with_id(id)
                }
                MidiChange::UpdateCc(id, point) if touched.insert(id) => {
                    *cc.get_mut(&id).ok_or(EditError::InvalidMidi)? = point.with_id(id)
                }
                MidiChange::Delete(id)
                    if touched.insert(id)
                        && (notes.remove(&id).is_some() || cc.remove(&id).is_some()) => {}
                _ => return Err(EditError::InvalidMidi),
            }
        }
        Self::new(
            notes.into_values().collect(),
            cc.into_values().collect(),
            length,
        )
    }

    /// Extract an interval of the original phrase, leaving any extension empty of events.
    pub(super) fn slice(
        &self,
        source: Range<i128>,
        original_length: u64,
        keep_ids: bool,
        next_event: &mut u64,
    ) -> Result<Self, EditError> {
        let length = u64::try_from(source.end - source.start).map_err(|_| EditError::ClipBounds)?;
        let left = source.start.max(0);
        let right = source.end.min(i128::from(original_length));
        let mut notes = Vec::new();
        let mut cc = Vec::new();
        if left < right {
            let relative = |pulse| (pulse - source.start) as u64;
            for note in &self.notes[..self
                .notes
                .partition_point(|note| i128::from(note.start_pulse) < right)]
            {
                let start = i128::from(note.start_pulse).max(left);
                let end = i128::from(note.start_pulse + note.duration_pulses).min(right);
                if start < end {
                    notes.push(MidiNote {
                        id: if keep_ids {
                            note.id
                        } else {
                            EventId(next_id(next_event)?)
                        },
                        start_pulse: relative(start),
                        duration_pulses: (end - start) as u64,
                        ..*note
                    });
                }
            }
            let start = self
                .cc
                .partition_point(|point| i128::from(point.pulse) < left);
            let end = self
                .cc
                .partition_point(|point| i128::from(point.pulse) < right);
            let mut state = BTreeMap::new();
            for point in &self.cc[..start] {
                state.insert((point.channel, point.controller), *point);
            }
            for point in &self.cc[start..end] {
                if i128::from(point.pulse) == left {
                    state.remove(&(point.channel, point.controller));
                }
                cc.push(MidiCc {
                    id: if keep_ids {
                        point.id
                    } else {
                        EventId(next_id(next_event)?)
                    },
                    pulse: relative(i128::from(point.pulse)),
                    ..*point
                });
            }
            for point in state.into_values() {
                cc.push(MidiCc {
                    id: EventId(next_id(next_event)?),
                    pulse: relative(left),
                    ..point
                });
            }
        }
        Self::new(notes, cc, length)
    }
}

/// Applies a clip's velocity percentage to an original velocity.
pub fn effective_velocity(velocity: u8, percent: u16) -> u8 {
    ((u32::from(velocity) * u32::from(percent) + 50) / 100).clamp(1, 127) as u8
}

#[derive(Debug, Clone)]
pub struct MidiClipInput {
    pub(super) name: Arc<str>,
    pub(super) start_pulse: u64,
    pub(super) length_pulses: u64,
    pub(super) notes: Vec<NoteInput>,
    pub(super) cc: Vec<CcInput>,
}

impl MidiClipInput {
    pub fn new(
        name: impl Into<Arc<str>>,
        start_pulse: u64,
        length_pulses: u64,
        notes: Vec<NoteInput>,
        cc: Vec<CcInput>,
    ) -> Self {
        Self {
            name: name.into(),
            start_pulse,
            length_pulses,
            notes,
            cc,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum MidiChange {
    InsertNote(NoteInput),
    InsertCc(CcInput),
    UpdateNote(EventId, NoteInput),
    UpdateCc(EventId, CcInput),
    Delete(EventId),
}

#[derive(Debug, Clone)]
pub enum MidiOp {
    SetTempo(u16),
    AddTrack {
        name: Arc<str>,
        clips: Vec<MidiClipInput>,
    },
    AddClip {
        track: ChannelId,
        clip: MidiClipInput,
    },
    Patch {
        clip: ClipId,
        changes: Vec<MidiChange>,
    },
    Record {
        track: ChannelId,
        pass: MidiRecordedPass,
        mode: MidiRecordMode,
    },
    UseTake {
        take: TakeId,
        pulses: Range<u64>,
    },
}

#[derive(Debug, Clone)]
pub struct MidiEdit {
    origin: u64,
    revision: u64,
    pub(super) operations: Vec<MidiOp>,
    instrument: Option<PluginState>,
}

impl MidiEdit {
    pub(super) fn into_proposal_operations(
        self,
        session: &Session,
    ) -> Result<Vec<MidiOp>, EditError> {
        if self.instrument.is_some() {
            return Err(EditError::Unavailable);
        }
        if (self.origin, self.revision) != (session.origin, session.revision) {
            return Err(EditError::StaleMidiEdit);
        }
        Ok(self.operations)
    }

    pub(super) fn is_record_pass(&self) -> bool {
        matches!(self.operations.as_slice(), [MidiOp::Record { .. }])
    }

    pub fn new(session: &Session, operations: Vec<MidiOp>) -> Self {
        Self {
            origin: session.origin(),
            revision: session.revision(),
            operations,
            instrument: None,
        }
    }

    pub fn new_plugin_track(session: &Session, unit: PluginState, clip: MidiClipInput) -> Self {
        let mut edit = Self::new(
            session,
            vec![MidiOp::AddTrack {
                name: unit.shared_name(),
                clips: vec![clip],
            }],
        );
        edit.instrument = Some(unit);
        edit
    }
}

#[derive(Debug)]
pub struct MidiDelta {
    channels: Vec<Channel>,
    instrument: Option<(Uuid, PluginState)>,
    before: Vec<Arc<Clip>>,
    after: Vec<Arc<Clip>>,
    velocity: BTreeMap<ClipId, (u16, u16)>,
    takes: Vec<MidiTake>,
    recording_track: Option<ChannelId>,
    before_tempo: TempoMap,
    after_tempo: TempoMap,
    before_end: Time,
    after_end: Time,
    next_clip: u64,
    next_event: u64,
}

impl MidiDelta {
    fn new(session: &Session) -> Self {
        Self {
            channels: Vec::new(),
            instrument: None,
            before: Vec::new(),
            after: Vec::new(),
            velocity: BTreeMap::new(),
            takes: Vec::new(),
            recording_track: None,
            before_tempo: session.tempo.clone(),
            after_tempo: session.tempo.clone(),
            before_end: session.end_time,
            after_end: session.end_time,
            next_clip: session.next_clip,
            next_event: session.next_event,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.channels.is_empty()
            && self.before.is_empty()
            && self.after.is_empty()
            && self.takes.is_empty()
            && self.before_tempo == self.after_tempo
    }

    pub fn channels(&self) -> &[Channel] {
        &self.channels
    }

    pub fn before(&self) -> &[Arc<Clip>] {
        &self.before
    }

    pub fn after(&self) -> &[Arc<Clip>] {
        &self.after
    }

    pub const fn recording_track(&self) -> Option<ChannelId> {
        self.recording_track
    }

    pub const fn tempo(&self) -> (&TempoMap, &TempoMap) {
        (&self.before_tempo, &self.after_tempo)
    }
}

pub(super) fn span(
    tempo: &TempoMap,
    start_pulse: u64,
    length_pulses: u64,
) -> Result<ClipSpan, EditError> {
    let end = start_pulse
        .checked_add(length_pulses)
        .filter(|&end| end > start_pulse)
        .ok_or(EditError::ClipBounds)?;
    let time_at = |pulse| {
        tempo
            .time_at_pulse(pulse)
            .map_err(|_| EditError::ClipBounds)
    };
    let time = time_at(start_pulse)?..time_at(end)?;
    if time.is_empty() {
        return Err(EditError::ClipBounds);
    }
    Ok(ClipSpan::Midi {
        start_pulse,
        length_pulses,
        time,
    })
}

fn replace_phrase(clip: &Clip, span: ClipSpan, phrase: Arc<MidiPhrase>) -> Arc<Clip> {
    Arc::new(Clip {
        id: clip.id,
        channel: clip.channel,
        name: clip.shared_name(),
        span,
        material: Material::Midi(phrase),
        volume: Vec::new(),
        muted: clip.muted,
    })
}

struct Preparation<'a> {
    session: &'a Session,
    delta: MidiDelta,
    changed: BTreeMap<ClipId, Arc<Clip>>,
    removed: BTreeSet<ClipId>,
    next_take: u64,
    occupied: BTreeMap<ChannelId, BTreeMap<u64, u64>>,
}

impl Preparation<'_> {
    fn add_clip(&mut self, track: ChannelId, input: &MidiClipInput) -> Result<(), EditError> {
        let length = input.length_pulses;
        let start = input.start_pulse;
        let span = span(&self.delta.after_tempo, start, length)?;
        let end = start + length;
        if !self.occupied.contains_key(&track) {
            let intervals = self
                .track_clips(track)
                .map(|clip| {
                    let range = clip.pulse_range().expect("instrument clip");
                    (range.start, range.end)
                })
                .collect();
            self.occupied.insert(track, intervals);
        }
        let occupied = self.occupied.get_mut(&track).expect("clip intervals");
        if occupied
            .range(..end)
            .next_back()
            .is_some_and(|(_, &right)| right > start)
        {
            return Err(EditError::MidiOverlap);
        }
        let mut allocate = || next_id(&mut self.delta.next_event).map(EventId);
        let notes = input
            .notes
            .iter()
            .map(|note| Ok(note.with_id(allocate()?)))
            .collect::<Result<_, EditError>>()?;
        let cc = input
            .cc
            .iter()
            .map(|point| Ok(point.with_id(allocate()?)))
            .collect::<Result<_, EditError>>()?;
        let phrase = MidiPhrase::new(notes, cc, length)?;
        let id = ClipId::Project(next_id(&mut self.delta.next_clip)?);
        occupied.insert(start, end);
        let clip = Arc::new(Clip {
            id,
            channel: track,
            name: Arc::clone(&input.name),
            span,
            material: Material::Midi(Arc::new(phrase)),
            volume: Vec::new(),
            muted: false,
        });
        self.delta.after_end = self
            .delta
            .after_end
            .max(clip.time_range().expect("MIDI span").end);
        self.changed.insert(id, clip);
        Ok(())
    }

    fn patch(&mut self, id: ClipId, changes: &[MidiChange]) -> Result<(), EditError> {
        // Only existing IDs are addressable by a client; IDs allocated in this batch are private.
        let original = self.session.clip(id).ok_or(EditError::InvalidMidi)?;
        let clip = self
            .changed
            .get(&id)
            .or_else(|| (!self.removed.contains(&id)).then_some(original))
            .ok_or(EditError::InvalidMidi)?;
        let Material::Midi(phrase) = clip.material() else {
            return Err(EditError::InvalidMidi);
        };
        if changes.is_empty() {
            return Ok(());
        }
        let range = clip.pulse_range().expect("MIDI span");
        let next = phrase.patch(changes, range.end - range.start, &mut self.delta.next_event)?;
        if &next != phrase.as_ref() {
            self.changed
                .insert(id, replace_phrase(clip, clip.span.clone(), Arc::new(next)));
        }
        Ok(())
    }

    fn track_clips(&self, track: ChannelId) -> impl Iterator<Item = &Arc<Clip>> {
        self.session
            .clips
            .iter()
            .filter(|clip| !self.removed.contains(&clip.id) && !self.changed.contains_key(&clip.id))
            .chain(self.changed.values())
            .filter(move |clip| clip.channel == track)
    }

    fn finish(mut self) -> MidiDelta {
        for (id, clip) in self.changed {
            if let Some(before) = self.session.clip(id) {
                if before.span_and_phrase_eq(&clip) && !self.delta.velocity.contains_key(&id) {
                    self.removed.remove(&id);
                    continue;
                }
                self.removed.insert(id);
            }
            self.delta.after.push(clip);
        }
        self.delta.before.extend(
            self.removed
                .iter()
                .filter_map(|&id| self.session.clip(id).cloned()),
        );
        if !self.removed.is_empty() {
            self.delta.after_end = self
                .session
                .clips
                .iter()
                .filter(|clip| !self.removed.contains(&clip.id))
                .chain(&self.delta.after)
                .filter_map(|clip| clip.time_range())
                .map(|time| time.end)
                .max()
                .unwrap_or(Time::ZERO);
        } else {
            self.delta.after_end = self
                .delta
                .after
                .iter()
                .filter_map(|clip| clip.time_range())
                .fold(self.delta.after_end, |end, time| end.max(time.end));
        }
        self.delta
    }
}

impl Clip {
    fn span_and_phrase_eq(&self, other: &Self) -> bool {
        matches!(
            (self.material(), other.material()),
            (Material::Midi(a), Material::Midi(b)) if a == b
        ) && self.pulse_range() == other.pulse_range()
    }
}

/// `map` with an integer tempo in place of its first value. Later points and meters stay.
pub(super) fn initial_tempo(map: &TempoMap, bpm: u16) -> Result<TempoMap, EditError> {
    let rate = TempoRate::from_bpm(f64::from(bpm)).map_err(|_| EditError::InvalidMidi)?;
    let mut points = map.points().to_vec();
    points[0] = TempoPoint::new(0, rate, points[0].transition());
    TempoMap::new(points, map.meters().to_vec()).map_err(|_| EditError::InvalidMidi)
}

/// Whether everything that no clip or take places, on and off the timeline, fits `tempo`.
fn check_map(session: &Session, tempo: &TempoMap) -> Result<(), EditError> {
    for envelope in session.mix.envelopes.values() {
        if let Some(last) = envelope.points().last() {
            tempo
                .time_at_pulse(last.pulse())
                .map_err(|_| EditError::InvalidMidi)?;
        }
    }
    session.mix.check_frozen_tempo(tempo)
}

/// The notes and controllers of a MIDI clip.
pub(super) fn event_ids(clip: &Clip) -> impl Iterator<Item = EventId> + '_ {
    let phrase = match &clip.material {
        Material::Midi(phrase) => Some(phrase),
        _ => None,
    };
    phrase.into_iter().flat_map(|phrase| {
        let notes = phrase.notes().iter().map(|note| note.id);
        notes.chain(phrase.cc().iter().map(|point| point.id))
    })
}

impl Session {
    pub fn preview_midi(&self, edit: &MidiEdit) -> Result<MidiDelta, EditError> {
        self.prepare_midi(edit, self.next_clip, self.next_take)
    }

    pub(super) fn prepare_midi(
        &self,
        edit: &MidiEdit,
        next_clip: u64,
        next_take: u64,
    ) -> Result<MidiDelta, EditError> {
        if self.is_demo() {
            return Err(EditError::Unavailable);
        }
        if (edit.origin, edit.revision) != (self.origin, self.revision) {
            return Err(EditError::StaleMidiEdit);
        }
        if let Some(unit) = &edit.instrument {
            if !matches!(edit.operations.as_slice(), [MidiOp::AddTrack { .. }]) {
                return Err(EditError::InvalidMidi);
            }
            unit.validate_instrument()?;
        }
        let mut prepared = Preparation {
            session: self,
            delta: MidiDelta {
                next_clip,
                ..MidiDelta::new(self)
            },
            changed: BTreeMap::new(),
            removed: BTreeSet::new(),
            next_take,
            occupied: BTreeMap::new(),
        };
        let mut names = None;
        let mut next_channel = self.next_channel;
        for (ix, op) in edit.operations.iter().enumerate() {
            match op {
                MidiOp::SetTempo(bpm) if ix == 0 && self.has_empty_timing() => {
                    let tempo = initial_tempo(&self.tempo, *bpm)?;
                    check_map(self, &tempo)?;
                    prepared.delta.after_tempo = tempo;
                }
                MidiOp::SetTempo(_) => return Err(EditError::InvalidMidi),
                MidiOp::AddTrack { name, clips } => {
                    self.check_track_limit(prepared.delta.channels.len() + 1)?;
                    let names = names.get_or_insert_with(|| {
                        Names::new(self.channels.iter().map(Channel::shared_name))
                    });
                    let track = ChannelId::Track(next_id(&mut next_channel)?);
                    let mut channel = Channel::plain(track, names.reserve(Arc::clone(name)));
                    channel.instrument = Some(if let Some(unit) = &edit.instrument {
                        let id = routing::next_id(&self.channels, &self.mix);
                        prepared.delta.instrument = Some((id, unit.clone()));
                        Instrument::Plugin {
                            id,
                            name: unit.shared_name(),
                        }
                    } else {
                        Instrument::BuiltIn(PIANO_NAME)
                    });
                    prepared.delta.channels.push(channel);
                    for clip in clips {
                        prepared.add_clip(track, clip)?;
                    }
                }
                MidiOp::AddClip { track, .. } | MidiOp::Record { track, .. }
                    if self.is_frozen(*track) =>
                {
                    return Err(EditError::FrozenTrack(*track));
                }
                MidiOp::AddClip { track, clip } => {
                    if !self.channel(*track).is_some_and(Channel::is_instrument) {
                        return Err(EditError::InvalidMidi);
                    }
                    prepared.add_clip(*track, clip)?;
                }
                MidiOp::Patch { clip, changes } => prepared.patch(*clip, changes)?,
                MidiOp::Record { track, pass, mode } => prepared.record(*track, pass, *mode)?,
                MidiOp::UseTake { take, pulses } => prepared.use_take(*take, pulses.clone())?,
            }
        }
        Ok(prepared.finish())
    }

    pub(super) fn prepare_tempo(&self, map: &TempoMap) -> Result<MidiDelta, EditError> {
        if self.is_demo() {
            return Err(EditError::Unavailable);
        }
        let mut delta = MidiDelta::new(self);
        check_map(self, map)?;
        delta.after_tempo = map.clone();
        if delta.before_tempo != delta.after_tempo {
            for take in self.midi_takes.iter() {
                let range = take.pulse_range();
                span(&delta.after_tempo, range.start, range.end - range.start)?;
            }
            delta.after_end = Time::ZERO;
            for clip in self.clips.iter() {
                let end = if let Some(pulses) = clip.pulse_range() {
                    let after = span(&delta.after_tempo, pulses.start, pulses.end - pulses.start)?;
                    let ClipSpan::Midi { time, .. } = &after else {
                        unreachable!("MIDI span")
                    };
                    let end = time.end;
                    if clip.time_range().as_ref() != Some(time) {
                        let Material::Midi(phrase) = clip.material() else {
                            unreachable!("MIDI material")
                        };
                        delta.before.push(Arc::clone(clip));
                        delta
                            .after
                            .push(replace_phrase(clip, after, Arc::clone(phrase)));
                    }
                    end
                } else {
                    clip.time_range().expect("WAV span").end
                };
                delta.after_end = delta.after_end.max(end);
            }
        }
        Ok(delta)
    }

    pub(super) fn write_midi(&mut self, delta: &MidiDelta, forward: bool) {
        let (remove, insert, tempo, end) = if forward {
            (
                &delta.before,
                &delta.after,
                &delta.after_tempo,
                delta.after_end,
            )
        } else {
            (
                &delta.after,
                &delta.before,
                &delta.before_tempo,
                delta.before_end,
            )
        };
        if forward {
            for channel in &delta.channels {
                self.init_track_values(channel);
            }
            if !delta.channels.is_empty() {
                let ix = self.source_count();
                Arc::make_mut(&mut self.channels).splice(ix..ix, delta.channels.iter().cloned());
                if let Some((id, unit)) = &delta.instrument {
                    Arc::make_mut(&mut self.mix).units.insert(*id, unit.clone());
                }
            }
            self.next_clip = self.next_clip.max(delta.next_clip);
            self.next_event = self.next_event.max(delta.next_event);
            if let Some(take) = delta.takes.last() {
                self.next_take = self.next_take.max(take.id().get() + 1);
            }
            if !delta.takes.is_empty() {
                Arc::make_mut(&mut self.midi_takes).extend(delta.takes.iter().cloned());
            }
        } else {
            if !delta.takes.is_empty() {
                let takes = Arc::make_mut(&mut self.midi_takes);
                takes.truncate(takes.len() - delta.takes.len());
            }
            if !delta.channels.is_empty() {
                let end = self.source_count();
                Arc::make_mut(&mut self.channels).drain(end - delta.channels.len()..end);
                if let Some((id, _)) = &delta.instrument {
                    Arc::make_mut(&mut self.mix).units.remove(id);
                }
            }
            for channel in &delta.channels {
                self.remove_track_values(channel.id);
            }
        }
        if !remove
            .iter()
            .map(|clip| clip.id)
            .eq(insert.iter().map(|clip| clip.id))
        {
            let mut removed = remove.iter().peekable();
            let mut inserted = insert.iter().peekable();
            let values = &mut Arc::make_mut(&mut self.mix).values;
            Arc::make_mut(&mut self.clips).retain(|clip| {
                while inserted.next_if(|other| other.id < clip.id).is_some() {}
                let replacing = inserted.next_if(|other| other.id == clip.id).is_some();
                if removed.next_if(|other| other.id == clip.id).is_some() && !replacing {
                    values.remove(&clip.param());
                    false
                } else {
                    true
                }
            });
        }
        for clip in insert {
            let percent = delta
                .velocity
                .get(&clip.id)
                .map(|&(before, after)| f32::from(if forward { after } else { before }));
            match self.clips.binary_search_by_key(&clip.id, |old| old.id) {
                Ok(ix) => {
                    Arc::make_mut(&mut self.clips)[ix] = Arc::clone(clip);
                    if let Some(percent) = percent {
                        Arc::make_mut(&mut self.mix)
                            .values
                            .insert(clip.param(), percent);
                    }
                }
                Err(ix) => {
                    Arc::make_mut(&mut self.clips).insert(ix, Arc::clone(clip));
                    Arc::make_mut(&mut self.mix)
                        .values
                        .insert(clip.param(), percent.unwrap_or(100.));
                }
            }
        }
        if self.tempo != *tempo {
            self.tempo = tempo.clone();
            if !self.mix.frozen.is_empty() {
                Arc::make_mut(&mut self.mix)
                    .retime_frozen(tempo)
                    .expect("a tempo that was checked for frozen tracks");
            }
        }
        self.end_time = end;
    }
}

#[cfg(test)]
mod tests;
