//! The Assistant's JSON protocol. Parsing checks the whole batch without executing tools.
//! The project must still resolve IDs and validate scope, permissions and musical edits.

use std::{collections::HashSet, fmt, marker::PhantomData, ops::Range};

use schemars::{JsonSchema, generate::SchemaSettings};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{self, DeserializeOwned, MapAccess, SeqAccess, Visitor, value::MapAccessDeserializer},
};
use serde_json::{Value, json};

use crate::provider::ProviderId;

pub const MAX_CALLS: usize = 1024;
pub const MAX_CHANGED_EVENTS: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    Ask,
    Review,
    Plan,
    Agent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolClass {
    Read,
    Write,
}

impl PermissionMode {
    pub const fn allows(self, class: ToolClass) -> bool {
        matches!(class, ToolClass::Read) || matches!(self, Self::Agent)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReplyKind {
    Answer,
    Clarify,
    Plan,
    Read,
    Proposal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolName {
    SessionSummary,
    ReadMidi,
    MeasureRange,
    CreateInstrumentClip,
    AddMidiClip,
    EditMidi,
}

impl ToolName {
    pub const fn class(self) -> ToolClass {
        match self {
            Self::SessionSummary | Self::ReadMidi | Self::MeasureRange => ToolClass::Read,
            Self::CreateInstrumentClip | Self::AddMidiClip | Self::EditMidi => ToolClass::Write,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WireReply {
    kind: ReplyKind,
    text: String,
    #[serde(deserialize_with = "object_list")]
    calls: Vec<WireCall>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WireCall {
    name: ToolName,
    arguments_json: String,
}

/// Schema for the adapter's output-schema field, not a native tool registration.
/// Strict OpenAI/Codex, routers, Anthropic and Ollama share a small inline subset.
/// Gemini also supports `maxItems`. All providers are checked again by `parse_reply`.
pub fn reply_schema(provider: ProviderId) -> Value {
    let mut schema = SchemaSettings::draft07()
        .with(|settings| {
            settings.meta_schema = None;
            settings.inline_subschemas = true;
        })
        .into_generator()
        .into_root_schema_for::<WireReply>()
        .to_value();
    if let Some(root) = schema.as_object_mut() {
        root.remove("title");
    }
    if provider == ProviderId::Gemini {
        schema["properties"]["calls"]["maxItems"] = json!(MAX_CALLS);
    }
    schema
}

/// A song-local track, clip or event ID. Its wire form is an unsigned decimal string.
#[derive(Debug, Clone, Copy, PartialOrd, Ord, PartialEq, Eq, Hash)]
pub struct ToolId(pub u64);

impl Serialize for ToolId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ToolId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Decimal;

        impl Visitor<'_> for Decimal {
            type Value = ToolId;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an unsigned decimal ID string")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<ToolId, E> {
                if !value.is_empty()
                    && value.bytes().all(|b| b.is_ascii_digit())
                    && let Ok(id) = value.parse()
                {
                    return Ok(ToolId(id));
                }
                Err(E::custom("invalid decimal ID string"))
            }
        }

        deserializer.deserialize_str(Decimal)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolReply {
    pub kind: ReplyKind,
    pub text: String,
    pub calls: Vec<ToolCall>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCall {
    SessionSummary,
    ReadMidi(ReadMidi),
    MeasureRange(MeasureRange),
    CreateInstrumentClip(CreateInstrumentClip),
    AddMidiClip(AddMidiClip),
    EditMidi(EditMidi),
}

impl ToolCall {
    pub const fn name(&self) -> ToolName {
        match self {
            Self::SessionSummary => ToolName::SessionSummary,
            Self::ReadMidi(_) => ToolName::ReadMidi,
            Self::MeasureRange(_) => ToolName::MeasureRange,
            Self::CreateInstrumentClip(_) => ToolName::CreateInstrumentClip,
            Self::AddMidiClip(_) => ToolName::AddMidiClip,
            Self::EditMidi(_) => ToolName::EditMidi,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionSummary {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadMidi {
    pub clip_id: ToolId,
    pub start_pulse: u64,
    pub end_pulse: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeasureRange {
    pub start_pulse: u64,
    pub end_pulse: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateInstrumentClip {
    pub start_pulse: u64,
    pub length_pulses: u64,
    #[serde(deserialize_with = "object_list")]
    pub notes: Vec<Note>,
    #[serde(deserialize_with = "object_list")]
    pub cc: Vec<Cc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddMidiClip {
    pub track_id: ToolId,
    pub start_pulse: u64,
    pub length_pulses: u64,
    #[serde(deserialize_with = "object_list")]
    pub notes: Vec<Note>,
    #[serde(deserialize_with = "object_list")]
    pub cc: Vec<Cc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditMidi {
    pub clip_id: ToolId,
    #[serde(deserialize_with = "object_list")]
    pub insert_notes: Vec<Note>,
    #[serde(deserialize_with = "object_list")]
    pub insert_cc: Vec<Cc>,
    #[serde(deserialize_with = "object_list")]
    pub update_notes: Vec<NoteUpdate>,
    #[serde(deserialize_with = "object_list")]
    pub update_cc: Vec<CcUpdate>,
    pub delete_ids: Vec<ToolId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Note {
    pub channel: u8,
    pub pitch: u8,
    pub start_pulse: u64,
    pub duration_pulses: u64,
    pub velocity: u8,
}

impl Note {
    fn end_pulse(self) -> Result<u64, ToolError> {
        if self.channel > 15 || self.pitch > 127 || !(1..=127).contains(&self.velocity) {
            return Err(ToolError::InvalidEvent);
        }
        end_pulse(self.start_pulse, self.duration_pulses)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cc {
    pub channel: u8,
    pub controller: u8,
    pub pulse: u64,
    pub value: u8,
}

impl Cc {
    fn target(self) -> Result<(u8, u8, u64), ToolError> {
        if self.channel > 15 || self.controller > 127 || self.value > 127 {
            return Err(ToolError::InvalidEvent);
        }
        Ok((self.channel, self.controller, self.pulse))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteUpdate {
    pub id: ToolId,
    pub channel: u8,
    pub pitch: u8,
    pub start_pulse: u64,
    pub duration_pulses: u64,
    pub velocity: u8,
}

impl NoteUpdate {
    pub const fn note(self) -> Note {
        Note {
            channel: self.channel,
            pitch: self.pitch,
            start_pulse: self.start_pulse,
            duration_pulses: self.duration_pulses,
            velocity: self.velocity,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CcUpdate {
    pub id: ToolId,
    pub channel: u8,
    pub controller: u8,
    pub pulse: u64,
    pub value: u8,
}

impl CcUpdate {
    pub const fn cc(self) -> Cc {
        Cc {
            channel: self.channel,
            controller: self.controller,
            pulse: self.pulse,
            value: self.value,
        }
    }
}

/// Diagnostics deliberately omit raw model text and tool arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ToolError {
    #[error("invalid assistant reply or unrecognized tool")]
    InvalidEnvelope,
    #[error("invalid arguments for {0:?}")]
    InvalidArguments(ToolName),
    #[error("assistant reply kind does not match its calls")]
    InconsistentKind,
    #[error("this permission mode does not allow {0:?}")]
    PermissionDenied(ToolName),
    #[error("too many tool calls")]
    TooManyCalls,
    #[error("too many changed MIDI events")]
    TooManyChangedEvents,
    #[error("duplicate tool target")]
    DuplicateTarget,
    #[error("invalid pulse range or event duration")]
    InvalidRange,
    #[error("invalid MIDI event value or ID")]
    InvalidEvent,
}

/// Parse and validate both JSON layers before returning any calls. The `text` field
/// is for display only, even when it contains what looks like JSON or code.
pub fn parse_reply(text: &str, mode: PermissionMode) -> Result<ToolReply, ToolError> {
    let wire: WireReply = parse_object(text).map_err(|_| ToolError::InvalidEnvelope)?;
    if wire.calls.len() > MAX_CALLS {
        return Err(ToolError::TooManyCalls);
    }
    let class = match wire.kind {
        ReplyKind::Answer | ReplyKind::Clarify | ReplyKind::Plan => None,
        ReplyKind::Read => Some(ToolClass::Read),
        ReplyKind::Proposal => Some(ToolClass::Write),
    };
    if wire.calls.is_empty() != class.is_none()
        || wire
            .calls
            .iter()
            .any(|call| Some(call.name.class()) != class)
    {
        return Err(ToolError::InconsistentKind);
    }

    let mut checks = BatchChecks::default();
    let mut calls = Vec::with_capacity(wire.calls.len());
    for call in wire.calls {
        if !mode.allows(call.name.class()) {
            return Err(ToolError::PermissionDenied(call.name));
        }
        let parsed = match call.name {
            ToolName::SessionSummary => {
                call.arguments::<SessionSummary>()?;
                ToolCall::SessionSummary
            }
            ToolName::ReadMidi => ToolCall::ReadMidi(call.arguments()?),
            ToolName::MeasureRange => ToolCall::MeasureRange(call.arguments()?),
            ToolName::CreateInstrumentClip => ToolCall::CreateInstrumentClip(call.arguments()?),
            ToolName::AddMidiClip => ToolCall::AddMidiClip(call.arguments()?),
            ToolName::EditMidi => ToolCall::EditMidi(call.arguments()?),
        };
        checks.check(&parsed)?;
        calls.push(parsed);
    }
    checks.finish()?;
    Ok(ToolReply {
        kind: wire.kind,
        text: wire.text,
        calls,
    })
}

impl WireCall {
    fn arguments<T: DeserializeOwned>(&self) -> Result<T, ToolError> {
        parse_object(&self.arguments_json).map_err(|_| ToolError::InvalidArguments(self.name))
    }
}

fn parse_object<T: DeserializeOwned>(input: &str) -> serde_json::Result<T> {
    serde_json::from_str::<Object<T>>(input).map(|object| object.0)
}

// Derived Serde structs also accept positional arrays. Force maps at every
// object boundary without a Value intermediary, which would hide duplicate keys.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OnlyMap<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for OnlyMap<T> {
            type Value = Object<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        deserializer.deserialize_map(OnlyMap(PhantomData))
    }
}

fn object_list<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Vec<T>, D::Error> {
    struct List<T>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for List<T> {
        type Value = Vec<T>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an array of JSON objects")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<Vec<T>, A::Error> {
            let mut items = Vec::new();
            while let Some(Object(item)) = sequence.next_element()? {
                items.push(item);
            }
            Ok(items)
        }
    }

    deserializer.deserialize_seq(List(PhantomData))
}

#[derive(Default)]
struct BatchChecks {
    summary: bool,
    reads: HashSet<(ToolId, u64, u64)>,
    measurements: HashSet<(u64, u64)>,
    create: bool,
    additions: Vec<(ToolId, u64, u64)>,
    edited_clips: HashSet<ToolId>,
    edited_events: HashSet<ToolId>,
    changed_events: usize,
}

impl BatchChecks {
    fn check(&mut self, call: &ToolCall) -> Result<(), ToolError> {
        match call {
            ToolCall::SessionSummary => unique(!std::mem::replace(&mut self.summary, true)),
            ToolCall::ReadMidi(args) => {
                check_range(args.start_pulse, args.end_pulse)?;
                unique(
                    self.reads
                        .insert((args.clip_id, args.start_pulse, args.end_pulse)),
                )
            }
            ToolCall::MeasureRange(args) => {
                check_range(args.start_pulse, args.end_pulse)?;
                unique(self.measurements.insert((args.start_pulse, args.end_pulse)))
            }
            ToolCall::CreateInstrumentClip(args) => {
                unique(!std::mem::replace(&mut self.create, true))?;
                self.check_clip(args.start_pulse, args.length_pulses, &args.notes, &args.cc)?;
                Ok(())
            }
            ToolCall::AddMidiClip(args) => {
                let end =
                    self.check_clip(args.start_pulse, args.length_pulses, &args.notes, &args.cc)?;
                self.additions.push((args.track_id, args.start_pulse, end));
                Ok(())
            }
            ToolCall::EditMidi(args) => self.check_patch(args),
        }
    }

    fn check_clip(
        &mut self,
        start: u64,
        length: u64,
        notes: &[Note],
        cc: &[Cc],
    ) -> Result<u64, ToolError> {
        self.count([notes.len(), cc.len()])?;
        let end = end_pulse(start, length)?;
        let range = start..end;
        for note in notes {
            if note.start_pulse < start || note.end_pulse()? > end {
                return Err(ToolError::InvalidRange);
            }
        }
        let mut points = HashSet::new();
        for point in cc {
            if !range.contains(&point.pulse) {
                return Err(ToolError::InvalidRange);
            }
            unique(points.insert(point.target()?))?;
        }
        Ok(end)
    }

    fn check_patch(&mut self, args: &EditMidi) -> Result<(), ToolError> {
        self.count([
            args.insert_notes.len(),
            args.insert_cc.len(),
            args.update_notes.len(),
            args.update_cc.len(),
            args.delete_ids.len(),
        ])?;
        unique(self.edited_clips.insert(args.clip_id))?;
        for id in args
            .update_notes
            .iter()
            .map(|note| note.id)
            .chain(args.update_cc.iter().map(|cc| cc.id))
            .chain(args.delete_ids.iter().copied())
        {
            if id.0 == 0 {
                return Err(ToolError::InvalidEvent);
            }
            unique(self.edited_events.insert(id))?;
        }
        for note in args
            .insert_notes
            .iter()
            .copied()
            .chain(args.update_notes.iter().map(|update| update.note()))
        {
            note.end_pulse()?;
        }
        let mut points = HashSet::new();
        for point in args
            .insert_cc
            .iter()
            .copied()
            .chain(args.update_cc.iter().map(|update| update.cc()))
        {
            unique(points.insert(point.target()?))?;
        }
        Ok(())
    }

    fn count(&mut self, counts: impl IntoIterator<Item = usize>) -> Result<(), ToolError> {
        for count in counts {
            if count > MAX_CHANGED_EVENTS - self.changed_events {
                return Err(ToolError::TooManyChangedEvents);
            }
            self.changed_events += count;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(), ToolError> {
        self.additions.sort_unstable();
        for [(track, _, end), (next_track, next_start, _)] in self.additions.array_windows() {
            unique(track != next_track || end <= next_start)?;
        }
        Ok(())
    }
}

fn unique(is_new: bool) -> Result<(), ToolError> {
    if is_new {
        Ok(())
    } else {
        Err(ToolError::DuplicateTarget)
    }
}

fn check_range(start: u64, end: u64) -> Result<Range<u64>, ToolError> {
    if start < end {
        Ok(start..end)
    } else {
        Err(ToolError::InvalidRange)
    }
}

fn end_pulse(start: u64, duration: u64) -> Result<u64, ToolError> {
    start
        .checked_add(duration)
        .filter(|end| *end > start)
        .ok_or(ToolError::InvalidRange)
}

/// Host-produced data from one validated call. Use `ToolId` for IDs in the payload.
#[derive(Debug, Serialize)]
pub struct VerifiedToolResult<T> {
    /// Zero-based index of the originating call in the reply.
    pub call_index: usize,
    pub name: ToolName,
    pub result: T,
}

/// Serialize only verified host data, never echo unchecked arguments or provider text.
pub fn serialize_tool_results<T: Serialize>(
    results: &[VerifiedToolResult<T>],
) -> serde_json::Result<String> {
    #[derive(Serialize)]
    struct Results<'a, T> {
        tool_results: &'a [VerifiedToolResult<T>],
    }
    serde_json::to_string(&Results {
        tool_results: results,
    })
}

/// Append to the request's instructions along with the selected mode and scope.
pub const TOOL_CATALOG: &str = r#"
Return exactly one JSON object with kind, text, and calls. Text is displayed, never executed.
For answer, clarify, or plan use calls: []. For read use one or more read calls only;
for proposal use one or more write calls only. Only Agent may propose writes. A proposal
is not applied without user approval. Other modes may read, never write.
Each call has name and arguments_json: the latter is a string containing a JSON object.
For example: {"kind":"read","text":"","calls":[{"name":"session_summary","arguments_json":"{}"}]}
All argument and event fields shown are required; use [] for unused lists. Do not add fields.
Do not repeat a target. Use at most 1024 calls and 4096 changed events total (including deletes).

Read tools (only the approved scope):
- session_summary {} — selection, tempo, and meter. Start here and read only what's needed.
- read_midi {"clip_id":"4","start_pulse":0,"end_pulse":3840} — events in the allowed part of a clip.
- measure_range {"start_pulse":0,"end_pulse":3840} — host-local analysis of a range.

Write tools:
- create_instrument_clip {"start_pulse":0,"length_pulses":3840,"notes":[],"cc":[]} —
  a new Foil Piano track and clip, together. At most one new instrument per reply.
- add_midi_clip {"track_id":"3","start_pulse":3840,"length_pulses":3840,"notes":[],"cc":[]} —
  place a clip in an empty range of the approved instrument track.
- edit_midi {"clip_id":"4","insert_notes":[],"insert_cc":[],"update_notes":[],"update_cc":[],"delete_ids":["28"]} —
  use one patch per clip; update or delete each existing event ID at most once.

Pulses are integers measured from the start of the song (960 per quarter note, 3840 per 4/4 bar).
Ends are exclusive. Lengths/durations are positive; notes must end at or before the clip end.
CC pulses must be strictly before the clip end. Track, clip and event IDs are unsigned decimal
strings copied from host data, never JSON numbers. The host assigns IDs to new objects.
Note insertion: {"channel":0,"pitch":60,"start_pulse":960,"duration_pulses":480,"velocity":96}
Note update: {"id":"27","channel":0,"pitch":60,"start_pulse":960,"duration_pulses":480,"velocity":72}
CC insertion: {"channel":0,"controller":64,"pulse":960,"value":127}
CC update: {"id":"29","channel":0,"controller":64,"pulse":960,"value":0}
Channels are 0–15. Pitch, controller, and CC value are 0–127; note velocity is 1–127.
Supply all new values for an update. A CC point is unique per clip, channel, controller and pulse.
"#;

#[cfg(test)]
mod tests;
