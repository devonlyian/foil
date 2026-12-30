use super::{
    effects::eq::{self, EqBand, EqShape, band_parameter},
    midi::MidiCc,
    storage::{ChannelRef, StorageError},
    *,
};
use crate::review::music::ChangeSide;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalAuthor {
    author: String,
    provider: String,
    model: String,
}

impl ApprovalAuthor {
    pub fn new(
        author: impl Into<String>,
        provider: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            author: author.into(),
            provider: provider.into(),
            model: model.into(),
        }
    }

    pub fn author(&self) -> &str {
        &self.author
    }
    pub fn provider(&self) -> &str {
        &self.provider
    }
    pub fn model(&self) -> &str {
        &self.model
    }

    pub(super) fn validate(&self) -> Result<(), EditError> {
        if [&self.author, &self.provider, &self.model]
            .into_iter()
            .all(|value| value.len() <= 512 && versions::valid_name(value))
        {
            Ok(())
        } else {
            Err(EditError::Invalid)
        }
    }
}

/// Only network-free attribution, target identities, and the approved musical values are persisted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRecord {
    proposal_id: Uuid,
    request_id: Uuid,
    base_revision: u64,
    attribution: ApprovalAuthor,
    groups: Vec<GroupId>,
    changes: Vec<ApprovedChange>,
}

impl ApprovalRecord {
    pub(super) fn new(approval: &Approval, rows: &[MusicChange]) -> Result<Self, EditError> {
        // A single event may have multiple property rows. Its approved full before/after is stored once.
        let mut changes = Vec::new();
        let mut seen = BTreeSet::new();
        for row in rows {
            let before = row
                .before()
                .map(|side| ApprovedValue::from_side(row.key(), side))
                .transpose()?;
            let after = row
                .after()
                .map(|side| ApprovedValue::from_side(row.key(), side))
                .transpose()?;
            let target = after
                .as_ref()
                .or(before.as_ref())
                .ok_or(EditError::Invalid)?
                .target();
            if seen.insert(target) {
                changes.push(ApprovedChange { before, after });
            }
        }
        Ok(Self::with_changes(approval, changes))
    }

    /// Comparison rows only say that an EQ changed, so the mix is recorded from its own values.
    pub(super) fn for_mix(approval: &Approval, edits: &[MixEdit]) -> Result<Self, EditError> {
        let changes = edits
            .iter()
            .map(ApprovedChange::of_mix)
            .collect::<Result<_, _>>()?;
        Ok(Self::with_changes(approval, changes))
    }

    fn with_changes(approval: &Approval, changes: Vec<ApprovedChange>) -> Self {
        Self {
            proposal_id: approval.proposal_id(),
            request_id: approval.proposal.scope().request.request_id,
            base_revision: approval.base_revision(),
            attribution: approval.author.clone(),
            groups: approval.checked().iter().copied().collect(),
            changes,
        }
    }

    pub(in crate::session) fn has_mix(&self) -> bool {
        self.changes
            .iter()
            .flat_map(|change| change.before.iter().chain(&change.after))
            .any(|value| {
                matches!(
                    value,
                    ApprovedValue::Level { .. } | ApprovedValue::EqBand { .. }
                )
            })
    }

    pub const fn proposal_id(&self) -> Uuid {
        self.proposal_id
    }
    pub const fn request_id(&self) -> Uuid {
        self.request_id
    }
    pub const fn base_revision(&self) -> u64 {
        self.base_revision
    }
    pub const fn attribution(&self) -> &ApprovalAuthor {
        &self.attribution
    }
    pub fn groups(&self) -> &[GroupId] {
        &self.groups
    }
    pub fn changes(&self) -> &[ApprovedChange] {
        &self.changes
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovedChange {
    before: Option<ApprovedValue>,
    after: Option<ApprovedValue>,
}

impl ApprovedChange {
    fn of_mix(edit: &MixEdit) -> Result<Self, EditError> {
        let (before, after) = match *edit {
            MixEdit::Level {
                param,
                before,
                after,
            } => {
                let (channel, control) = match param {
                    Param::Gain(channel) => (channel, LevelControl::Gain),
                    Param::Pan(channel) => (channel, LevelControl::Pan),
                    _ => return Err(EditError::Invalid),
                };
                let level = |value| ApprovedValue::Level {
                    channel: ChannelRef::new(channel),
                    control,
                    value,
                };
                (Some(level(before)), level(after))
            }
            MixEdit::EqBand {
                channel,
                device,
                band,
                before,
                after,
            } => {
                let place = u8::try_from(band).map_err(|_| EditError::Invalid)?;
                let band = |values: EqBand| ApprovedValue::EqBand {
                    channel: ChannelRef::new(channel),
                    device,
                    band: place,
                    shape: values.shape,
                    frequency_hz: values.frequency_hz,
                    gain_db: values.gain_db,
                    q: values.q,
                };
                (before.map(band), band(after))
            }
        };
        Ok(Self {
            before,
            after: Some(after),
        })
    }

    pub const fn before(&self) -> Option<&ApprovedValue> {
        self.before.as_ref()
    }
    pub const fn after(&self) -> Option<&ApprovedValue> {
        self.after.as_ref()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LevelControl {
    Gain,
    Pan,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ApprovedValue {
    Tempo {
        bpm: u16,
    },
    Track {
        id: u64,
        name: String,
    },
    Clip {
        id: u64,
        track: u64,
        name: String,
        pulses: Range<u64>,
    },
    Note {
        track: u64,
        clip: u64,
        note: MidiNote,
        pulses: Range<u64>,
    },
    Cc {
        track: u64,
        clip: u64,
        point: MidiCc,
        pulses: Range<u64>,
    },
    Level {
        channel: ChannelRef,
        control: LevelControl,
        value: f32,
    },
    EqBand {
        channel: ChannelRef,
        device: Uuid,
        /// Counted from 0.
        band: u8,
        shape: EqShape,
        frequency_hz: f32,
        gain_db: f32,
        q: f32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Target {
    Tempo,
    Track(u64),
    Clip(u64),
    Event(EventId),
    Level(ChannelRef, LevelControl),
    EqBand(Uuid, u8),
}

impl ApprovedValue {
    fn from_side(key: MusicChangeKey, side: &ChangeSide) -> Result<Self, EditError> {
        let pulses = || {
            side.range
                .as_ref()
                .and_then(|range| range.pulses.clone())
                .ok_or(EditError::Invalid)
        };
        let track = || match side.track {
            Some(ChannelId::Track(track)) => Ok(track),
            _ => Err(EditError::Invalid),
        };
        match &side.value {
            // Only the whole-number tempo of an empty song can be approved, never a map.
            MusicValue::Tempo(points) => match points.as_ref() {
                [point] if point.rate().bpm().fract() == 0. => Ok(Self::Tempo {
                    bpm: point.rate().bpm() as u16,
                }),
                _ => Err(EditError::Invalid),
            },
            MusicValue::Channel { name, .. } => Ok(Self::Track {
                id: track()?,
                name: name.to_string(),
            }),
            MusicValue::Clip { name, .. } => match key {
                MusicChangeKey::Clip(ClipId::Project(id), ClipProperty::Presence) => {
                    Ok(Self::Clip {
                        id,
                        track: track()?,
                        name: name.to_string(),
                        pulses: pulses()?,
                    })
                }
                _ => Err(EditError::Invalid),
            },
            MusicValue::Note {
                clip: ClipId::Project(clip),
                note,
            } => Ok(Self::Note {
                track: track()?,
                clip: *clip,
                note: *note,
                pulses: pulses()?,
            }),
            MusicValue::Cc {
                clip: ClipId::Project(clip),
                point,
            } => Ok(Self::Cc {
                track: track()?,
                clip: *clip,
                point: *point,
                pulses: pulses()?,
            }),
            _ => Err(EditError::Invalid),
        }
    }

    fn target(&self) -> Target {
        match self {
            Self::Tempo { .. } => Target::Tempo,
            Self::Track { id, .. } => Target::Track(*id),
            Self::Clip { id, .. } => Target::Clip(*id),
            Self::Note { note, .. } => Target::Event(note.id),
            Self::Cc { point, .. } => Target::Event(point.id),
            Self::Level {
                channel, control, ..
            } => Target::Level(*channel, *control),
            Self::EqBand { device, band, .. } => Target::EqBand(*device, *band),
        }
    }

    fn valid(&self, counters: Counters) -> bool {
        let track_id = |id| id < counters.next_track_id;
        let clip_id = |id| id < counters.next_clip_id;
        let event_id = |id: EventId| id.0 > 0 && id.0 < counters.next_event_id;
        let channel_id = |channel: &ChannelRef| match channel {
            ChannelRef::Track(id) => track_id(*id),
            ChannelRef::Fx(id) | ChannelRef::Group(id) => !id.is_nil(),
            ChannelRef::Master => true,
            ChannelRef::Mastering => false,
        };
        match self {
            Self::Tempo { bpm } => *bpm != 0,
            Self::Track { id, .. } => track_id(*id),
            Self::Clip {
                id, track, pulses, ..
            } => clip_id(*id) && track_id(*track) && !pulses.is_empty(),
            Self::Note {
                track,
                clip,
                note,
                pulses,
            } => {
                track_id(*track)
                    && clip_id(*clip)
                    && event_id(note.id)
                    && note.channel <= 15
                    && note.pitch <= 127
                    && (1..=127).contains(&note.velocity)
                    && note.duration_pulses > 0
                    && pulses.end.checked_sub(pulses.start) == Some(note.duration_pulses)
                    && note.start_pulse <= pulses.start
            }
            Self::Cc {
                track,
                clip,
                point,
                pulses,
            } => {
                track_id(*track)
                    && clip_id(*clip)
                    && event_id(point.id)
                    && point.channel <= 15
                    && point.controller <= 127
                    && point.value <= 127
                    && !pulses.is_empty()
                    && point.pulse <= pulses.start
            }
            Self::Level {
                channel,
                control,
                value,
            } => {
                let param = match control {
                    LevelControl::Gain => Param::Gain(channel.id()),
                    LevelControl::Pan => Param::Pan(channel.id()),
                };
                channel_id(channel) && param.accepts(*value)
            }
            Self::EqBand {
                channel,
                device,
                band,
                shape: _,
                frequency_hz,
                gain_db,
                q,
            } => {
                let accepts = |item, value| {
                    band_parameter(usize::from(*band), item)
                        .is_some_and(|parameter| parameter.accepts(value))
                };
                channel_id(channel)
                    && !device.is_nil()
                    && accepts(eq::FREQUENCY, *frequency_hz)
                    && accepts(eq::GAIN, *gain_db)
                    && accepts(eq::Q, *q)
            }
        }
    }
}

pub(in crate::session) fn validate_approval_records(
    records: &[ApprovalRecord],
    counters: Counters,
) -> Result<(), StorageError> {
    let mut approved = BTreeMap::new();
    for record in records {
        if record.proposal_id.is_nil()
            || record.request_id.is_nil()
            || record.attribution.validate().is_err()
            || record.groups.is_empty()
            || !record.groups.is_sorted_by(|a, b| a < b)
            || record.groups[0].0 == 0
            || record.changes.is_empty()
        {
            return Err(StorageError::Invalid("invalid approval record"));
        }
        let (request, groups) = approved
            .entry(record.proposal_id)
            .or_insert_with(|| (record.request_id, BTreeSet::new()));
        if *request != record.request_id || record.groups.iter().any(|&group| !groups.insert(group))
        {
            return Err(StorageError::Invalid("duplicate approval group"));
        }
        let mut seen = BTreeSet::new();
        for change in &record.changes {
            let before = change.before.as_ref();
            let after = change.after.as_ref();
            let sides = before.into_iter().chain(after);
            let target = before.or(after).map(ApprovedValue::target);
            if before == after
                || !target.is_some_and(|target| seen.insert(target))
                || !sides
                    .clone()
                    .all(|side| side.valid(counters) && Some(side.target()) == target)
                || matches!(
                    (before, after),
                    (
                        Some(ApprovedValue::Note { .. }),
                        Some(ApprovedValue::Cc { .. })
                    ) | (
                        Some(ApprovedValue::Cc { .. }),
                        Some(ApprovedValue::Note { .. })
                    )
                )
            {
                return Err(StorageError::Invalid("invalid approval changes"));
            }
        }
    }
    Ok(())
}
