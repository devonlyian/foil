use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Seek, Write},
    path::Component,
    sync::atomic::AtomicBool,
};

use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use uuid::{Variant, Version};

use super::automation::{
    AutomationPoint, Envelope, Interpolation, MAX_DEVICE_CURVES, PluginParameter,
};
use super::effects::BuiltInEffect;
use super::midi::{MidiCc, MidiNote, MidiTake, MidiTakeClip};
use super::print::{FirstPrint, FrozenSource};
use super::references::{MAX_REFERENCES, Reference, ReferenceId};
use super::routing::{AuKey, PluginKey, Vst3Class};
use super::timing::AudioAnchor;
use super::versions::{Counters, SongSnapshot, VersionBook};
use super::*;
use crate::time::SUPPORTED_SAMPLE_RATES_HZ;

pub const EXTENSION: &str = "foil";
pub const RECOVERY_EXTENSION: &str = "foil-recovery";
pub const MEDIA_DIR: &str = "media";
const FORMAT: &str = "foil-project";
const FORMAT_VERSION: u32 = 27;
const MAX_PROJECT_BYTES: u64 = 64 * 1024 * 1024;
const COPY_BUFFER_BYTES: usize = 1024 * 1024;
const RECORDINGS_DIR: &str = "recordings";
const RENDERS_DIR: &str = "renders";

mod fx;
pub mod live;
mod timing;
mod versions;
pub use fx::ChannelRef;
use fx::{EncodedState, FxWire};
use timing::{
    FileTimingEntry, LoadedMaps, MapEntry, PlacementEntry, SourceMaps, TempoModeEntry,
    TempoViewEntry, TimingEntry, initial_bpm,
};
use versions::{CapturedVersions, VersionWire};

/// A cheap in-memory capture, or a decoded project file awaiting media resolution.
#[derive(Debug, Clone)]
pub struct ProjectFile(ProjectContents, Option<PathBuf>);

#[derive(Debug, Clone)]
enum ProjectContents {
    Captured(SongSnapshot, Arc<CapturedVersions>),
    Wire(Box<ProjectWire>),
}

impl Serialize for ProjectFile {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.0 {
            ProjectContents::Wire(wire) => wire.serialize(serializer),
            ProjectContents::Captured(song, versions) => versions
                .encode(song)
                .map_err(serde::ser::Error::custom)?
                .serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for ProjectFile {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        ProjectWire::deserialize(deserializer).map(Self::wire)
    }
}

impl PartialEq for ProjectFile {
    fn eq(&self, other: &Self) -> bool {
        serde_json::to_vec(self)
            .ok()
            .zip(serde_json::to_vec(other).ok())
            .is_some_and(|(a, b)| a == b)
    }
}

impl ProjectFile {
    fn wire(wire: ProjectWire) -> Self {
        Self(ProjectContents::Wire(Box::new(wire)), None)
    }

    pub(super) fn capture(
        song: SongSnapshot,
        book: &VersionBook,
        tempo_view: Option<(u16, u16)>,
    ) -> Result<Self, StorageError> {
        let versions = CapturedVersions::new(book, &song, tempo_view);
        versions.validate_paths(&song)?;
        Ok(Self(
            ProjectContents::Captured(song, Arc::new(versions)),
            None,
        ))
    }

    fn into_wire(self) -> Result<ProjectWire, StorageError> {
        match self.0 {
            ProjectContents::Wire(wire) => Ok(*wire),
            ProjectContents::Captured(song, versions) => versions.encode(&song),
        }
    }

    fn into_publish_wire(self) -> Result<ProjectWire, StorageError> {
        // Captures come from already validated model edits. Wire input can come
        // from Deserialize as well as read_project, so validate its arrangements
        // before copying any media or staging a replacement.
        if matches!(self.0, ProjectContents::Wire(_)) {
            self.clone().open(self.1.as_deref(), |_| None)?;
        }
        self.into_wire()
    }

    /// Identifies the original project media directory when creating a Save As copy.
    pub fn with_media_home(mut self, project_dir: Option<&Path>) -> Self {
        self.1 = project_dir.map(Path::to_owned);
        self
    }

    /// Resolves every version's media and opens the document using the same order.
    pub fn open(
        self,
        project_dir: Option<&Path>,
        mut probe: impl FnMut(&Path) -> Option<SourceInfo>,
    ) -> Result<Session, StorageError> {
        let file = match self.0 {
            ProjectContents::Wire(_) => self,
            ProjectContents::Captured(..) => Self::wire(self.into_wire()?),
        };
        let mut probed = HashMap::new();
        let sources = file.resolve_media(project_dir, |path| {
            if let Some(source) = probed.get(path) {
                return Option::<SourceInfo>::clone(source);
            }
            let source = probe(path);
            probed.insert(path.to_owned(), source.clone());
            source
        });
        Session::from_project_file(file, project_dir, sources)
    }

    /// Active entries first, then historical media objects in ascending object-key order.
    pub fn resolve_media(
        &self,
        project_dir: Option<&Path>,
        mut probe: impl FnMut(&Path) -> Option<SourceInfo>,
    ) -> Vec<Option<SourceInfo>> {
        let captured;
        let wire = match &self.0 {
            ProjectContents::Wire(wire) => wire.as_ref(),
            ProjectContents::Captured(song, versions) => {
                // Only media keys are needed here. The capture already checked path encoding.
                captured = versions.media_layout(song);
                return captured
                    .0
                    .iter()
                    .chain(captured.1.values())
                    .map(|entry| entry.resolve_source(project_dir, &mut probe))
                    .collect();
            }
        };
        wire.media
            .iter()
            .chain(wire.versions.iter().flat_map(VersionWire::media_entries))
            .map(|entry| entry.resolve_source(project_dir, &mut probe))
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectWire {
    format: String,
    format_version: u32,
    saved_with: String,
    ticks_per_second: u64,
    tempo_bpm: u16,
    next_track_id: u64,
    next_clip_id: u64,
    next_media_id: u64,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    next_take_id: Option<u64>,
    media: Vec<MediaEntry>,
    tracks: Vec<TrackEntry>,
    master: MasterEntry,
    clips: Vec<ClipEntry>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    takes: Option<Vec<TakeEntry>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    next_event_id: Option<u64>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    midi_clips: Option<Vec<MidiClipEntry>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    midi_takes: Option<Vec<MidiTakeEntry>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    crossfades: Option<Vec<CrossfadeEntry>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    approvals: Option<Vec<super::proposal::ApprovalRecord>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    fx: Option<FxWire>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    references: Option<Vec<ReferenceEntry>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    versions: Option<VersionWire>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    timing: Option<TimingEntry>,
    /// A view setting of the project, not part of any song.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    tempo_view: Option<TempoViewEntry>,
    /// Maps that the audio timing of this song refers to.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    source_maps: Option<Vec<MapEntry>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    stretch_new_tracks: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReferenceEntry {
    relative_path: Option<String>,
    absolute_path: String,
    start_ticks: u64,
}

impl ReferenceEntry {
    fn capture(reference: &Reference) -> Result<Self, StorageError> {
        let path = reference.path();
        Ok(Self {
            relative_path: None,
            absolute_path: path
                .to_str()
                .ok_or_else(|| StorageError::PathEncoding(path.to_owned()))?
                .to_owned(),
            start_ticks: reference.start().ticks(),
        })
    }

    /// A missing file stays in the list, at the place it was last seen.
    fn open(self, id: u64, project_dir: Option<&Path>) -> Reference {
        let path = project_dir
            .zip(self.relative_path.as_deref())
            .and_then(|(dir, path)| resolve(dir, path))
            .filter(|path| path.is_file())
            .unwrap_or_else(|| PathBuf::from(self.absolute_path));
        Reference {
            id: ReferenceId(id),
            path: Arc::from(path),
            start: Time::from_ticks(self.start_ticks),
        }
    }
}

// Version-specific keys distinguish explicit null from absence.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    value: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(value).map(Some)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MediaEntry {
    id: u64,
    relative_path: Option<String>,
    absolute_path: String,
    // Keep the in-memory fingerprint for path rebases. It is not project data.
    #[serde(skip)]
    fingerprints: Vec<MediaSource>,
    byte_len: u64,
    sample_rate_hz: u32,
    channels: u16,
    frames: u64,
    sample_format: SampleFormatEntry,
    // Left out when false, so that the digests of older media stay valid.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    rendered: bool,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    file_timing: Option<FileTimingEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum SampleFormatEntry {
    PcmU8,
    PcmI16,
    PcmI24,
    PcmI32,
    Float32,
}

impl From<PcmFormat> for SampleFormatEntry {
    fn from(value: PcmFormat) -> Self {
        match value {
            PcmFormat::U8 => Self::PcmU8,
            PcmFormat::I16 => Self::PcmI16,
            PcmFormat::I24 => Self::PcmI24,
            PcmFormat::I32 => Self::PcmI32,
            PcmFormat::F32 => Self::Float32,
        }
    }
}

impl From<SampleFormatEntry> for PcmFormat {
    fn from(value: SampleFormatEntry) -> Self {
        match value {
            SampleFormatEntry::PcmU8 => Self::U8,
            SampleFormatEntry::PcmI16 => Self::I16,
            SampleFormatEntry::PcmI24 => Self::I24,
            SampleFormatEntry::PcmI32 => Self::I32,
            SampleFormatEntry::Float32 => Self::F32,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrackEntry {
    id: u64,
    name: String,
    gain_db: f32,
    pan: f32,
    muted: bool,
    solo: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    open_in_muted_group: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    solo_safe: bool,
    /// Kept for an audio track that plays overlaps or holds any, on or off.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    play_overlaps: Option<bool>,
    /// How the audio follows the song tempo. Left out when fixed.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    tempo_mode: Option<TempoModeEntry>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    instrument: Option<Option<InstrumentEntry>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    gain_automation: Option<EnvelopeEntry>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pan_automation: Option<EnvelopeEntry>,
    // Left out when empty, so that the digests of older tracks stay valid.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    device_automation: Vec<DeviceEnvelopeEntry>,
    /// The group the track plays into. Master is left out.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    output: Option<Uuid>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    frozen: Option<FrozenEntry>,
}

/// The original of a frozen track is a track of its own, after all others, with a neutral mix.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FrozenEntry {
    source: u64,
    clip: u64,
    media: u64,
    start_ticks: u64,
    end_ticks: u64,
    name: String,
}

impl FrozenEntry {
    fn capture(frozen: &FrozenSource) -> Self {
        let (ChannelId::Track(source), ClipId::Project(clip)) = (frozen.archive, frozen.print.clip)
        else {
            unreachable!("project track and clip IDs");
        };
        Self {
            source,
            clip,
            media: frozen.print.media.get(),
            start_ticks: frozen.print.time.start.ticks(),
            end_ticks: frozen.print.time.end.ticks(),
            name: frozen.print.name.as_ref().to_owned(),
        }
    }
}

/// The stored form of an output. Only a group is written, so older records stay unchanged.
fn stored_output(channel: &Channel) -> Option<Uuid> {
    match channel.output() {
        ChannelId::Group(id) => Some(id),
        _ => None,
    }
}

impl TrackEntry {
    fn has_au_instrument(&self) -> bool {
        matches!(&self.instrument, Some(Some(InstrumentEntry::AudioUnit(_))))
    }

    fn has_clap(&self) -> bool {
        matches!(&self.instrument, Some(Some(InstrumentEntry::Clap(_))))
    }

    fn has_vst3(&self) -> bool {
        matches!(&self.instrument, Some(Some(InstrumentEntry::Vst3(_))))
    }

    // An instrument is never built in, so only the curve shape that came with them can appear.
    fn has_built_in(&self) -> bool {
        self.device_automation.iter().any(|curve| curve.logarithmic)
    }

    /// Whether nothing but the content of the track was stored, as for the original of a frozen one.
    fn has_neutral_mix(&self) -> bool {
        self.gain_db == 0.
            && self.pan == 0.
            && !(self.muted || self.solo || self.open_in_muted_group || self.solo_safe)
            && !self.has_automation()
            && self.output.is_none()
            && self.frozen.is_none()
    }

    fn has_automation(&self) -> bool {
        self.gain_automation.is_some() || self.pan_automation.is_some()
    }

    fn has_plugin_automation(&self) -> bool {
        !self.device_automation.is_empty()
            || match &self.instrument {
                Some(Some(InstrumentEntry::AudioUnit(entry))) => !entry.own_values.is_empty(),
                Some(Some(InstrumentEntry::Clap(entry))) => !entry.own_values.is_empty(),
                Some(Some(InstrumentEntry::Vst3(entry))) => !entry.own_values.is_empty(),
                _ => false,
            }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvelopeEntry {
    enabled: bool,
    points: Vec<PointEntry>,
}

impl EnvelopeEntry {
    fn capture(envelope: &Envelope) -> Self {
        Self {
            enabled: envelope.enabled(),
            points: envelope
                .points()
                .iter()
                .map(|point| PointEntry {
                    pulse: point.pulse(),
                    value: point.value(),
                    interpolation: point.interpolation(),
                })
                .collect(),
        }
    }

    fn restore(
        self,
        param: Param,
        parameter: Option<Arc<PluginParameter>>,
        tempo: &TempoMap,
    ) -> Result<Envelope, StorageError> {
        let points = self
            .points
            .into_iter()
            .map(|point| AutomationPoint::new(point.pulse, point.value, point.interpolation))
            .collect();
        Envelope::from_points(param, parameter, self.enabled, points, tempo)
            .map_err(|_| StorageError::Invalid("invalid track automation"))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceEnvelopeEntry {
    device: Uuid,
    address: u64,
    name: String,
    unit: String,
    minimum: f64,
    maximum: f64,
    stepped: bool,
    // Left out when false, so that the digests of older tracks stay valid.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    logarithmic: bool,
    enabled: bool,
    points: Vec<PointEntry>,
}

impl DeviceEnvelopeEntry {
    fn capture(song: &SongSnapshot, channel: &Channel) -> Vec<Self> {
        channel
            .plugins()
            .flat_map(|device| {
                song.device_curves(device).map(move |(address, envelope)| {
                    let parameter = envelope.parameter().expect("plug-in curve description");
                    let EnvelopeEntry { enabled, points } = EnvelopeEntry::capture(envelope);
                    Self {
                        device,
                        address,
                        name: parameter.name().to_owned(),
                        unit: parameter.unit().to_owned(),
                        minimum: parameter.minimum(),
                        maximum: parameter.maximum(),
                        stepped: parameter.stepped(),
                        logarithmic: parameter.is_logarithmic(),
                        enabled,
                        points,
                    }
                })
            })
            .collect()
    }

    fn restore(
        self,
        track: ChannelId,
        channels: &[Channel],
        mix: &mut Mix,
        tempo: &TempoMap,
    ) -> Result<(), StorageError> {
        const INVALID: StorageError = StorageError::Invalid("invalid plug-in automation");
        let param = Param::Plugin {
            device: self.device,
            address: self.address,
        };
        if automation::automation_channel(channels, param) != Some(track) {
            return Err(INVALID);
        }
        let parameter = PluginParameter::new(
            self.name,
            self.unit,
            self.minimum..self.maximum,
            self.stepped,
        )
        .and_then(|parameter| {
            if self.logarithmic {
                parameter.logarithmic()
            } else {
                Ok(parameter)
            }
        })
        .map_err(|_| INVALID)?;
        // A built-in effect says what its parameters are, so a stored curve must match.
        if let Some(effect) = mix
            .units
            .get(&self.device)
            .and_then(|unit| unit.key().built_in())
        {
            let described = effect
                .parameter(self.address)
                .filter(|parameter| parameter.spec().automatable)
                .and_then(|parameter| parameter.description().ok());
            if described.as_ref() != Some(&parameter) {
                return Err(INVALID);
            }
        } else if mix.device_curves(self.device).count() >= MAX_DEVICE_CURVES {
            return Err(INVALID);
        }
        let envelope = EnvelopeEntry {
            enabled: self.enabled,
            points: self.points,
        }
        .restore(param, Some(Arc::new(parameter)), tempo)?;
        if mix.envelopes.insert(param, envelope).is_some() {
            return Err(INVALID);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PointEntry {
    pulse: u64,
    value: f32,
    interpolation: Interpolation,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
enum InstrumentEntry {
    #[serde(rename = "foil.piano")]
    Piano,
    #[serde(rename = "au")]
    AudioUnit(InstrumentUnitEntry),
    #[serde(rename = "clap")]
    Clap(ClapInstrumentEntry),
    #[serde(rename = "vst3")]
    Vst3(Vst3InstrumentEntry),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstrumentUnitEntry {
    id: Uuid,
    component_type: u32,
    subtype: u32,
    manufacturer: u32,
    name: String,
    version: u32,
    state_base64: EncodedState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    own_values: Vec<(u64, f64)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClapInstrumentEntry {
    id: Uuid,
    plugin: String,
    version: String,
    name: String,
    state_base64: EncodedState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    own_values: Vec<(u64, f64)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Vst3InstrumentEntry {
    id: Uuid,
    vst3_class: ClassText,
    version: String,
    name: String,
    state_base64: EncodedState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    own_values: Vec<(u64, f64)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ClassText(Vst3Class);

impl Serialize for ClassText {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ClassText {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Cow::<str>::deserialize(deserializer)?;
        text.parse()
            .map(Self)
            .map_err(|_| serde::de::Error::custom("invalid VST3 class"))
    }
}

impl InstrumentEntry {
    fn capture(song: &SongSnapshot, channel: &Channel) -> Option<Self> {
        let Some(device) = channel.instrument_device() else {
            return channel.is_instrument().then_some(Self::Piano);
        };
        let DeviceId::Plugin(id) = device else {
            unreachable!("project instrument device ID");
        };
        let unit = song
            .plugin_state(device)
            .expect("stored plug-in instrument");
        let name = unit.name().to_owned();
        let state_base64 = EncodedState::encode(unit.state());
        let own_values = unit.own().to_vec();
        Some(match unit.key() {
            PluginKey::AudioUnit { component, version } => Self::AudioUnit(InstrumentUnitEntry {
                id,
                component_type: component.component_type,
                subtype: component.subtype,
                manufacturer: component.manufacturer,
                name,
                version: *version,
                state_base64,
                own_values,
            }),
            PluginKey::Clap {
                id: plugin,
                version,
                ..
            } => Self::Clap(ClapInstrumentEntry {
                id,
                plugin: plugin.as_ref().to_owned(),
                version: version.as_ref().to_owned(),
                name,
                state_base64,
                own_values,
            }),
            PluginKey::Vst3 { class, version, .. } => Self::Vst3(Vst3InstrumentEntry {
                id,
                vst3_class: ClassText(*class),
                version: version.as_ref().to_owned(),
                name,
                state_base64,
                own_values,
            }),
            PluginKey::BuiltIn(_) => unreachable!("built-in effects are never instruments"),
        })
    }

    fn restore(self, mix: &mut Mix, ids: &mut HashSet<Uuid>) -> Result<Instrument, StorageError> {
        let (id, key, name, state, own, invalid) = match self {
            Self::Piano => return Ok(Instrument::BuiltIn(PIANO_NAME)),
            Self::AudioUnit(entry) => (
                entry.id,
                PluginKey::AudioUnit {
                    component: AuKey::new(entry.component_type, entry.subtype, entry.manufacturer),
                    version: entry.version,
                },
                entry.name,
                entry.state_base64,
                entry.own_values,
                "invalid Audio Unit instrument",
            ),
            Self::Clap(entry) => (
                entry.id,
                PluginKey::Clap {
                    id: entry.plugin.into(),
                    version: entry.version.into(),
                    instrument: true,
                },
                entry.name,
                entry.state_base64,
                entry.own_values,
                "invalid CLAP instrument",
            ),
            Self::Vst3(entry) => (
                entry.id,
                PluginKey::Vst3 {
                    class: entry.vst3_class.0,
                    version: entry.version.into(),
                    instrument: true,
                },
                entry.name,
                entry.state_base64,
                entry.own_values,
                "invalid VST3 instrument",
            ),
        };
        if !add_id(ids, id) {
            return Err(StorageError::Invalid(invalid));
        }
        let unit = PluginState::new(key, name, state.decode()?).with_own(own.into());
        unit.validate_instrument()
            .map_err(|_| StorageError::Invalid(invalid))?;
        let slot = Instrument::Plugin {
            id,
            name: unit.shared_name(),
        };
        mix.units.insert(id, unit);
        Ok(slot)
    }
}

fn add_id(ids: &mut HashSet<Uuid>, id: Uuid) -> bool {
    id != effects::MASTERING_LIMITER
        && id.get_version() == Some(Version::Random)
        && id.get_variant() == Variant::RFC4122
        && ids.insert(id)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MidiClipEntry {
    id: u64,
    track: u64,
    name: String,
    start_pulse: u64,
    length_pulses: u64,
    velocity_percent: u16,
    notes: Vec<MidiNote>,
    cc: Vec<MidiCc>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    muted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MidiTakeEntry {
    id: u64,
    track: u64,
    start_pulse: u64,
    length_pulses: u64,
    kind: TakeKindEntry,
    midi_clips: Vec<MidiClipEntry>,
}

impl MidiTakeEntry {
    fn has_muted_parts(&self) -> bool {
        self.midi_clips.iter().any(|clip| clip.muted)
    }

    fn from_take(take: &MidiTake) -> Self {
        let ChannelId::Track(track) = take.track() else {
            unreachable!("MIDI take instrument track");
        };
        let pulses = take.pulse_range();
        Self {
            id: take.id().get(),
            track,
            start_pulse: pulses.start,
            length_pulses: pulses.end - pulses.start,
            kind: take.kind().into(),
            midi_clips: take
                .clips()
                .iter()
                .map(|clip| {
                    let ClipId::Project(id) = clip.id() else {
                        unreachable!("MIDI take source clip ID");
                    };
                    let source = clip.pulse_range();
                    MidiClipEntry {
                        id,
                        track,
                        name: clip.name().to_owned(),
                        start_pulse: source.start - pulses.start,
                        length_pulses: source.end - source.start,
                        velocity_percent: clip.velocity_percent(),
                        notes: clip.phrase().notes().to_vec(),
                        cc: clip.phrase().cc().to_vec(),
                        muted: clip.muted(),
                    }
                })
                .collect(),
        }
    }

    fn into_take(
        self,
        tempo: &TempoMap,
        next_clip: u64,
        next_event: u64,
    ) -> Result<MidiTake, StorageError> {
        let invalid = StorageError::Invalid("invalid MIDI take bounds");
        midi::span(tempo, self.start_pulse, self.length_pulses).map_err(|_| invalid)?;
        let mut clips = Vec::with_capacity(self.midi_clips.len());
        // Source IDs can recur in the arrangement and in other lanes, but
        // each lane preserves the unambiguous IDs of its own source clips.
        let mut clip_ids = HashSet::new();
        let mut event_ids = HashSet::new();
        let mut previous_end = 0;
        for clip in self.midi_clips {
            if clip.track != self.track
                || clip.id >= next_clip
                || !clip_ids.insert(clip.id)
                || clip
                    .notes
                    .iter()
                    .map(|note| note.id)
                    .chain(clip.cc.iter().map(|point| point.id))
                    .any(|id| id.0 >= next_event || !event_ids.insert(id))
            {
                return Err(StorageError::Invalid(
                    "invalid MIDI take source ID or track",
                ));
            }
            if !Param::Velocity(ClipId::Project(clip.id)).accepts(f32::from(clip.velocity_percent))
            {
                return Err(StorageError::Invalid(
                    "MIDI take source velocity out of range",
                ));
            }
            let end = clip
                .start_pulse
                .checked_add(clip.length_pulses)
                .filter(|&end| end <= self.length_pulses && end > clip.start_pulse)
                .ok_or(StorageError::Invalid("invalid MIDI take source bounds"))?;
            if clip.start_pulse < previous_end {
                return Err(StorageError::Invalid(
                    "MIDI take source clips overlap or are out of order",
                ));
            }
            previous_end = end;
            let phrase = MidiPhrase::from_ordered(clip.notes, clip.cc, clip.length_pulses)
                .map_err(|_| StorageError::Invalid("invalid MIDI take events"))?;
            clips.push(MidiTakeClip {
                id: ClipId::Project(clip.id),
                name: Arc::from(clip.name),
                pulses: self.start_pulse + clip.start_pulse..self.start_pulse + end,
                velocity_percent: clip.velocity_percent,
                phrase: Arc::new(phrase),
                muted: clip.muted,
            });
        }
        if self.kind == TakeKindEntry::Recorded
            && clips
                .iter()
                .all(|clip| clip.phrase().notes().is_empty() && clip.phrase().cc().is_empty())
        {
            return Err(StorageError::Invalid("recorded MIDI take has no events"));
        }
        Ok(MidiTake {
            id: TakeId(self.id),
            track: ChannelId::Track(self.track),
            pulses: self.start_pulse..self.start_pulse + self.length_pulses,
            kind: self.kind.into(),
            clips,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MasterEntry {
    gain_db: f32,
    pan: f32,
    muted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClipEntry {
    id: u64,
    track: u64,
    media: u64,
    name: String,
    start_ticks: u64,
    end_ticks: u64,
    source_start_ticks: u64,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    placement: Option<PlacementEntry>,
    gain_db: f32,
    /// Which clip is in front where clips overlap. Zero is left out.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    layer: Option<u64>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    take_id: Option<Option<u64>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    fade_in_ticks: Option<u64>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    fade_out_ticks: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CrossfadeEntry {
    left: u64,
    right: u64,
    before_ticks: u64,
    after_ticks: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TakeEntry {
    id: u64,
    track: u64,
    media: u64,
    start_ticks: u64,
    end_ticks: u64,
    source_start_ticks: u64,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    placement: Option<PlacementEntry>,
    gain_db: f32,
    kind: TakeKindEntry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TakeKindEntry {
    Recorded,
    Original,
}

impl From<TakeKind> for TakeKindEntry {
    fn from(kind: TakeKind) -> Self {
        match kind {
            TakeKind::Recorded => Self::Recorded,
            TakeKind::Original => Self::Original,
        }
    }
}

impl From<TakeKindEntry> for TakeKind {
    fn from(kind: TakeKindEntry) -> Self {
        match kind {
            TakeKindEntry::Recorded => Self::Recorded,
            TakeKindEntry::Original => Self::Original,
        }
    }
}

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("This is not a Foil project file")]
    NotProject,
    #[error("This project needs a newer version of Foil (project format {0})")]
    NewerFormat(u32),
    #[error("The project file is damaged: {0}")]
    Invalid(&'static str),
    #[error("The project file is damaged: {0}")]
    Syntax(#[from] serde_json::Error),
    #[error("{} has a name that is not valid Unicode. Rename the file and import it again", .0.display())]
    PathEncoding(PathBuf),
    #[error("The demo cannot be saved")]
    Demo,
    #[error("“{0}” already exists and is not a Foil project folder")]
    Occupied(String),
    #[error("Collecting media was canceled")]
    Canceled,
    #[error("Use a recording-aware save to verify this project's audio takes")]
    RecordingsRequireVerification,
    #[error("Recording {} changed or does not match the project. Locate the original WAV and try again", .0.display())]
    RecordingChanged(PathBuf),
    #[error("A different file already exists at {}. Choose another project folder or rename the conflicting file", .0.display())]
    RecordingConflict(PathBuf),
    #[error("A different backup already exists at {}. Use Save As to keep both files.", .0.display())]
    UpgradeBackupConflict(PathBuf),
    #[error("The recovery was published, but the directory could not be synchronized: {0}")]
    RecoverySync(#[source] io::Error),
}

pub enum SaveTarget {
    Existing(PathBuf),
    New(PathBuf),
}

impl Session {
    pub fn to_project_file(&self) -> Result<ProjectFile, StorageError> {
        if self.is_demo() {
            return Err(StorageError::Demo);
        }
        Ok(
            ProjectFile::capture(self.song_snapshot(), &self.versions, self.tempo_view)?
                .with_media_home(self.media_home.as_deref()),
        )
    }

    pub fn from_project_file(
        file: ProjectFile,
        project_dir: Option<&Path>,
        mut sources: Vec<Option<SourceInfo>>,
    ) -> Result<Session, StorageError> {
        let mut file = file.into_wire()?;
        file.upgrade()?;
        let references = file.references.take().unwrap_or_default();
        if references.len() > MAX_REFERENCES
            || references
                .iter()
                .any(|entry| !is_absolute_somewhere(&entry.absolute_path))
        {
            return Err(StorageError::Invalid("invalid references"));
        }
        let versions = file.versions.take();
        let object_media = versions.as_ref().map_or(0, VersionWire::media_count);
        if sources.len() != file.media.len() + object_media {
            return Err(StorageError::Invalid("media list does not match"));
        }
        let object_sources = sources.split_off(file.media.len());
        let tempo_view = file.tempo_view.map(TempoViewEntry::open).transpose()?;
        let mut session = file.into_session(project_dir, sources)?;
        session.tempo_view = tempo_view;
        session.media_home = project_dir.map(Path::to_owned);
        if let Some(versions) = versions {
            versions.install(&mut session, project_dir, object_sources)?;
        }
        session.versions.references = (1..)
            .zip(references)
            .map(|(id, entry)| entry.open(id, project_dir))
            .collect();
        session.versions.next_reference = session.versions.references.len() as u64 + 1;
        Ok(session)
    }
}

impl SongSnapshot {
    fn wire(&self) -> Result<ProjectWire, StorageError> {
        // Media takes its map indices first, as `media_layout` relies on.
        let mut maps = SourceMaps::default();
        let media = self
            .media_in_use()
            .map(|media| MediaEntry::capture(media, &mut maps))
            .collect::<Result<_, _>>()?;
        if self.frozen().is_empty() {
            self.wire_with(media, maps, &BTreeMap::new())
        } else {
            self.with_archives().wire_with(media, maps, self.frozen())
        }
    }

    /// The same song with the original of every frozen track on a track of its own.
    fn with_archives(&self) -> Self {
        let mut session = self.open();
        Arc::make_mut(&mut session.mix).frozen.clear();
        for (&owner, frozen) in self.frozen() {
            let name = session.channel(owner).map(Channel::shared_name);
            let channel = Channel::plain(frozen.archive, name.unwrap_or_default());
            session.init_track_values(&channel);
            let end = session.source_count();
            Arc::make_mut(&mut session.channels).insert(end, channel);
            session.attach_content(frozen.archive, frozen.content.clone());
        }
        session.song_snapshot()
    }

    fn wire_with(
        &self,
        media: Vec<MediaEntry>,
        mut maps: SourceMaps,
        frozen: &BTreeMap<ChannelId, Arc<FrozenSource>>,
    ) -> Result<ProjectWire, StorageError> {
        let value = |param| self.value(param).expect("stored mixer parameter");
        let mut clips = Vec::new();
        let mut midi_clips = Vec::new();
        for clip in self.clips() {
            let (ClipId::Project(id), ChannelId::Track(track)) = (clip.id(), clip.channel()) else {
                unreachable!("project clip IDs");
            };
            match (clip.material(), &clip.span) {
                (
                    Material::Wav(media),
                    ClipSpan::Wav {
                        time,
                        placement,
                        fade_in_ticks,
                        fade_out_ticks,
                        layer,
                        ..
                    },
                ) => clips.push(ClipEntry {
                    id,
                    track,
                    media: media.get(),
                    name: clip.name().to_owned(),
                    start_ticks: time.start.ticks(),
                    end_ticks: time.end.ticks(),
                    source_start_ticks: placement.source().start.ticks(),
                    placement: PlacementEntry::capture(placement, time, &mut maps),
                    gain_db: value(clip.param()),
                    layer: (*layer != 0).then_some(*layer),
                    take_id: Some(clip.take_id().map(TakeId::get)),
                    fade_in_ticks: (*fade_in_ticks != 0).then_some(*fade_in_ticks),
                    fade_out_ticks: (*fade_out_ticks != 0).then_some(*fade_out_ticks),
                }),
                (
                    Material::Midi(phrase),
                    ClipSpan::Midi {
                        start_pulse,
                        length_pulses,
                        ..
                    },
                ) => {
                    midi_clips.push(MidiClipEntry {
                        id,
                        track,
                        name: clip.name().to_owned(),
                        start_pulse: *start_pulse,
                        length_pulses: *length_pulses,
                        velocity_percent: value(clip.param()) as u16,
                        notes: phrase.notes().to_vec(),
                        cc: phrase.cc().to_vec(),
                        muted: clip.muted,
                    });
                }
                _ => unreachable!("project clip material matches its span"),
            }
        }
        let overlapping = overlapping_tracks(&clips);
        let tracks = self
            .channels()
            .iter()
            .filter_map(|channel| {
                let ChannelId::Track(id) = channel.id() else {
                    return None;
                };
                let gain = Param::Gain(channel.id());
                let pan = Param::Pan(channel.id());
                Some(TrackEntry {
                    id,
                    name: channel.name().to_owned(),
                    gain_db: value(gain),
                    pan: value(pan),
                    muted: self.muted(channel.id()),
                    solo: self.solo(channel.id()),
                    open_in_muted_group: self.opened_by_hand(channel.id()),
                    solo_safe: self.solo_safe(channel.id()),
                    play_overlaps: (channel.play_overlaps() || overlapping.contains(&id))
                        .then(|| channel.play_overlaps()),
                    tempo_mode: (!channel.is_instrument())
                        .then(|| TempoModeEntry::capture(channel.tempo_mode()))
                        .flatten(),
                    instrument: Some(InstrumentEntry::capture(self, channel)),
                    gain_automation: self.envelope(gain).map(EnvelopeEntry::capture),
                    pan_automation: self.envelope(pan).map(EnvelopeEntry::capture),
                    device_automation: DeviceEnvelopeEntry::capture(self, channel),
                    output: stored_output(channel),
                    frozen: frozen
                        .get(&channel.id())
                        .map(|frozen| FrozenEntry::capture(frozen)),
                })
            })
            .collect();
        let takes = self
            .takes()
            .iter()
            .map(|take| {
                let ChannelId::Track(track) = take.track() else {
                    unreachable!("takes belong to audio tracks");
                };
                let time = take.time_range();
                TakeEntry {
                    id: take.id().get(),
                    track,
                    media: take.media().get(),
                    start_ticks: time.start.ticks(),
                    end_ticks: time.end.ticks(),
                    source_start_ticks: take.placement().source().start.ticks(),
                    placement: PlacementEntry::capture(take.placement(), &time, &mut maps),
                    gain_db: take.gain_db(),
                    kind: take.kind().into(),
                }
            })
            .collect();
        let counters = self.0.counters;
        Ok(ProjectWire {
            format: FORMAT.into(),
            format_version: FORMAT_VERSION,
            saved_with: env!("CARGO_PKG_VERSION").into(),
            ticks_per_second: TICKS_PER_SECOND,
            tempo_bpm: initial_bpm(self.tempo()),
            next_track_id: counters.next_track_id,
            next_clip_id: counters.next_clip_id,
            next_media_id: counters.next_media_id,
            next_take_id: Some(counters.next_take_id),
            media,
            tracks,
            master: MasterEntry {
                gain_db: value(Param::Gain(ChannelId::Master)),
                pan: value(Param::Pan(ChannelId::Master)),
                muted: self.muted(ChannelId::Master),
            },
            clips,
            takes: Some(takes),
            next_event_id: Some(counters.next_event_id),
            midi_clips: Some(midi_clips),
            midi_takes: Some(
                self.midi_takes()
                    .iter()
                    .map(MidiTakeEntry::from_take)
                    .collect(),
            ),
            crossfades: (!self.crossfades().is_empty()).then(|| {
                self.crossfades()
                    .iter()
                    .map(|fade| {
                        let (ClipId::Project(left), ClipId::Project(right)) =
                            (fade.left, fade.right)
                        else {
                            unreachable!("WAV clip IDs")
                        };
                        CrossfadeEntry {
                            left,
                            right,
                            before_ticks: fade.before_ticks,
                            after_ticks: fade.after_ticks,
                        }
                    })
                    .collect()
            }),
            approvals: (!self.approvals().is_empty()).then(|| {
                self.approvals()
                    .iter()
                    .map(|record| (**record).clone())
                    .collect()
            }),
            fx: FxWire::capture(self),
            references: None,
            versions: None,
            timing: TimingEntry::capture(self.tempo(), self.markers()),
            tempo_view: None,
            source_maps: maps.finish(),
            stretch_new_tracks: self.stretch_new_tracks().then_some(true),
        })
    }
}

impl ProjectWire {
    fn into_session(
        self,
        project_dir: Option<&Path>,
        sources: Vec<Option<SourceInfo>>,
    ) -> Result<Session, StorageError> {
        let mut file = self;
        let mut takes = file.takes.take().expect("upgraded take list");
        let next_take = file.next_take_id.expect("upgraded take counter");
        let next_event = file.next_event_id.expect("upgraded event counter");
        if file.ticks_per_second != TICKS_PER_SECOND {
            return Err(StorageError::Invalid("unsupported time base"));
        }
        if file.tempo_bpm == 0 {
            return Err(StorageError::Invalid("tempo must be positive"));
        }
        let frozen = file.take_frozen()?;
        if file.tracks.len() - frozen.len() > MAX_SOURCE_TRACKS {
            return Err(StorageError::Invalid("too many tracks"));
        }
        file.clips.sort_unstable_by_key(|clip| clip.id);
        takes.sort_unstable_by_key(|take| take.id);
        let tracks: HashMap<_, _> = file
            .tracks
            .iter()
            .map(|track| {
                (
                    track.id,
                    track.instrument.as_ref().is_some_and(Option::is_some),
                )
            })
            .collect();
        let is_audio_track = |id| tracks.get(&id) == Some(&false);
        let mut clip_ids: HashSet<_> = file.clips.iter().map(|clip| clip.id).collect();
        let media: HashMap<_, _> = file.media.iter().map(|entry| (entry.id, entry)).collect();
        if tracks.len() != file.tracks.len()
            || media.len() != file.media.len()
            || clip_ids.len() != file.clips.len()
            || takes.windows(2).any(|pair| pair[0].id == pair[1].id)
        {
            return Err(StorageError::Invalid("duplicate ID"));
        }
        if tracks.keys().any(|&id| id >= file.next_track_id)
            || file
                .clips
                .last()
                .is_some_and(|clip| clip.id >= file.next_clip_id)
            || media.keys().any(|&id| id >= file.next_media_id)
            || next_take == 0
            || next_event == 0
            || takes.first().is_some_and(|take| take.id == 0)
            || takes.last().is_some_and(|take| take.id >= next_take)
        {
            return Err(StorageError::Invalid("ID counter is behind an existing ID"));
        }
        if file.media.iter().any(|entry| {
            !SUPPORTED_SAMPLE_RATES_HZ.contains(&entry.sample_rate_hz)
                || !matches!(entry.channels, 1 | 2)
                || entry.frames == 0
                || entry.rendered && entry.sample_format != SampleFormatEntry::Float32
        }) {
            return Err(StorageError::Invalid("invalid media entry"));
        }
        file.validate_mix()?;
        if file
            .clips
            .iter()
            .any(|clip| !is_audio_track(clip.track) || !media.contains_key(&clip.media))
        {
            return Err(StorageError::Invalid(
                "clip refers to a missing track or media",
            ));
        }
        if file
            .clips
            .iter()
            .any(|clip| !clip.fits_source(media[&clip.media]))
        {
            return Err(StorageError::Invalid("clip exceeds its source"));
        }
        let mut recorded_media = HashSet::new();
        for take in &takes {
            let source = media
                .get(&take.media)
                .filter(|_| is_audio_track(take.track))
                .ok_or(StorageError::Invalid(
                    "take refers to a missing track or media",
                ))?;
            if take.kind == TakeKindEntry::Recorded {
                if source.sample_format != SampleFormatEntry::Float32 {
                    return Err(StorageError::Invalid("recorded take is not Float32"));
                }
                recorded_media.insert(take.media);
            }
            if !Param::ClipGain(ClipId::Project(0)).accepts(take.gain_db) {
                return Err(StorageError::Invalid("take gain out of range"));
            }
            if !fits_source(
                take.start_ticks,
                take.end_ticks,
                take.source_start_ticks,
                take.placement.as_ref(),
                source,
            ) {
                return Err(StorageError::Invalid("take exceeds its source"));
            }
        }
        for clip in &file.clips {
            if let Some(id) = clip.take_id.flatten() {
                let take = takes
                    .binary_search_by_key(&id, |take| take.id)
                    .ok()
                    .map(|ix| &takes[ix])
                    .ok_or(StorageError::Invalid("clip refers to a missing take"))?;
                // Both fit their source, checked above.
                let clip_end = PlacementEntry::source_end(
                    clip.placement.as_ref(),
                    clip.start_ticks,
                    clip.end_ticks,
                    clip.source_start_ticks,
                );
                let take_end = PlacementEntry::source_end(
                    take.placement.as_ref(),
                    take.start_ticks,
                    take.end_ticks,
                    take.source_start_ticks,
                );
                if clip.media != take.media
                    || clip.source_start_ticks < take.source_start_ticks
                    || clip_end > take_end
                {
                    return Err(StorageError::Invalid("clip does not fit its take"));
                }
            }
        }
        if file
            .tracks
            .iter()
            .any(|track| track.play_overlaps.is_some() && !is_audio_track(track.id))
        {
            return Err(StorageError::Invalid("invalid audio overlap setting"));
        }
        if file
            .tracks
            .iter()
            .any(|track| track.tempo_mode.is_some() && !is_audio_track(track.id))
        {
            return Err(StorageError::Invalid("invalid audio tempo mode"));
        }
        if file.clips.iter().any(|clip| clip.layer == Some(0)) {
            return Err(StorageError::Invalid("invalid clip layer"));
        }
        let overlapping = overlapping_tracks(&file.clips);
        if file
            .tracks
            .iter()
            .any(|track| track.play_overlaps.is_none() && overlapping.contains(&track.id))
        {
            return Err(StorageError::Invalid("clips overlap on a track"));
        }

        let (tempo, markers) = TimingEntry::open(file.timing.take(), file.tempo_bpm)?;
        let mut midi_takes = file.midi_takes.take().unwrap_or_default();
        midi_takes.sort_unstable_by_key(|take| take.id);
        if midi_takes.windows(2).any(|pair| pair[0].id == pair[1].id)
            || midi_takes.iter().any(|take| {
                take.id == 0
                    || take.id >= next_take
                    || takes.binary_search_by_key(&take.id, |take| take.id).is_ok()
                    || tracks.get(&take.track) != Some(&true)
            })
        {
            return Err(StorageError::Invalid("invalid MIDI take ID or track"));
        }
        let midi_clips = file.midi_clips.take().expect("upgraded MIDI clip list");
        let mut event_ids = HashSet::new();
        let mut midi_by_time = Vec::with_capacity(midi_clips.len());
        for clip in &midi_clips {
            if !clip_ids.insert(clip.id) {
                return Err(StorageError::Invalid("duplicate ID"));
            }
            if clip.id >= file.next_clip_id
                || clip
                    .notes
                    .iter()
                    .map(|note| note.id)
                    .chain(clip.cc.iter().map(|point| point.id))
                    .any(|id| id.0 >= next_event || !event_ids.insert(id))
            {
                return Err(StorageError::Invalid("invalid MIDI clip or event ID"));
            }
            if tracks.get(&clip.track) != Some(&true) {
                return Err(StorageError::Invalid(
                    "MIDI clip requires an instrument track",
                ));
            }
            let end = clip
                .start_pulse
                .checked_add(clip.length_pulses)
                .ok_or(StorageError::Invalid("invalid MIDI clip bounds"))?;
            midi_by_time.push((clip.track, clip.start_pulse, end));
        }
        midi_by_time.sort_unstable();
        if midi_by_time
            .windows(2)
            .any(|pair| pair[0].0 == pair[1].0 && pair[0].2 > pair[1].1)
        {
            return Err(StorageError::Invalid("clips overlap on a track"));
        }

        let mut session = Session::empty();
        session.tempo = tempo.clone();
        session.markers = markers;
        session.stretch_new_tracks = file.stretch_new_tracks.unwrap_or(false);
        session.next_channel = file.next_track_id;
        session.next_clip = file.next_clip_id;
        session.next_media = file.next_media_id;
        session.next_take = next_take;
        session.next_event = next_event;
        // Warps start at the cached positions, which is all that audio without stored timing
        // needs. `restore_audio_clocks` replaces them once the whole song is loaded.
        let mut timed = false;
        let mut maps = LoadedMaps::open(file.source_maps.take())?;
        let mut file_timings = HashMap::new();
        for entry in &file.media {
            if let Some(timing) = &entry.file_timing {
                let timing = timing.clone().open(&mut maps)?;
                entry.check_timing(&timing)?;
                file_timings.insert(entry.id, timing);
            }
        }
        let modes: HashMap<_, _> = file
            .tracks
            .iter()
            .map(|track| (track.id, track.tempo_mode.map(AudioTempo::from)))
            .collect();
        let mut place = |entry: Option<PlacementEntry>,
                         track: u64,
                         source: u64,
                         (start, end, source_start): (u64, u64, u64)| {
            let mode = modes[&track].unwrap_or_default();
            timed |= entry.is_some() || mode != AudioTempo::Fixed;
            let placement = PlacementEntry::open(entry, start, end, source_start, &mut maps)?;
            // Clocks of a take or a pasted passage describe the same file.
            let pinned = match placement.anchor() {
                AudioAnchor::Pinned { warp, .. } => warp.file(),
                _ => None,
            };
            for timing in placement.take_timing().into_iter().chain(pinned) {
                media[&source].check_timing(timing)?;
            }
            let cached = AudioPlacement::new(
                placement.source(),
                AudioAnchor::Time(Time::from_ticks(start)),
                None,
                1_000_000,
            );
            let warp = cached
                .and_then(|cached| AudioWarp::new(&cached, AudioTempo::Fixed, None, &tempo))
                .map_err(|_| StorageError::Invalid("invalid audio timing"))?;
            Ok::<_, StorageError>((placement, warp))
        };
        session.takes = Arc::new(
            takes
                .into_iter()
                .map(|take| {
                    let (placement, warp) = place(
                        take.placement,
                        take.track,
                        take.media,
                        (take.start_ticks, take.end_ticks, take.source_start_ticks),
                    )?;
                    Ok(Take {
                        id: TakeId(take.id),
                        track: ChannelId::Track(take.track),
                        media: MediaId(take.media),
                        time: Time::from_ticks(take.start_ticks)..Time::from_ticks(take.end_ticks),
                        placement,
                        warp,
                        gain_db: take.gain_db,
                        kind: take.kind.into(),
                    })
                })
                .collect::<Result<_, StorageError>>()?,
        );
        session.midi_takes = Arc::new(
            midi_takes
                .into_iter()
                .map(|take| take.into_take(&tempo, file.next_clip_id, next_event))
                .collect::<Result<_, _>>()?,
        );
        let channels = Arc::make_mut(&mut session.channels);
        channels.reserve(file.tracks.len());
        let mix = Arc::make_mut(&mut session.mix);
        let mut device_ids = HashSet::new();
        let mut device_curves = Vec::new();
        for (ix, track) in file.tracks.into_iter().enumerate() {
            let id = ChannelId::Track(track.id);
            let mut channel = Channel::plain(id, Arc::from(track.name));
            channel.play_overlaps = track.play_overlaps.unwrap_or(false);
            channel.tempo_mode = track.tempo_mode.map(AudioTempo::from).unwrap_or_default();
            if let Some(instrument) = track.instrument.flatten() {
                channel.instrument = Some(instrument.restore(mix, &mut device_ids)?);
            }
            channel.output = track.output.map_or(ChannelId::Master, ChannelId::Group);
            channels.insert(ix, channel);
            mix.restore_channel(id, track.gain_db, track.pan, track.muted);
            mix.restore_fader_curves(id, track.gain_automation, track.pan_automation, &tempo)?;
            device_curves.extend(track.device_automation.into_iter().map(|entry| (id, entry)));
            if track.solo {
                mix.solo.insert(id);
            }
            if track.open_in_muted_group {
                mix.open.insert(id);
            }
            mix.set_solo_safe(id, track.solo_safe);
        }
        mix.restore_channel(
            ChannelId::Master,
            file.master.gain_db,
            file.master.pan,
            file.master.muted,
        );
        if let Some(fx) = file.fx.take() {
            fx.restore(channels, mix, &mut device_ids, &tempo, &mut device_curves)?;
        }
        for (track, entry) in device_curves {
            entry.restore(track, channels, mix, &tempo)?;
        }
        if channels.iter().any(|channel| {
            channel.output.is_group() && !channels.iter().any(|group| group.id == channel.output)
        }) {
            return Err(StorageError::Invalid("invalid channel output"));
        }
        if super::routing::route_cycle(channels, &mix.units).is_some() {
            return Err(StorageError::Invalid("routing cycle"));
        }
        let clips = Arc::make_mut(&mut session.clips);
        clips.reserve(file.clips.len() + midi_clips.len());
        for clip in file.clips {
            let id = ClipId::Project(clip.id);
            let start = Time::from_ticks(clip.start_ticks);
            let end = Time::from_ticks(clip.end_ticks);
            let (placement, warp) = place(
                clip.placement,
                clip.track,
                clip.media,
                (clip.start_ticks, clip.end_ticks, clip.source_start_ticks),
            )?;
            clips.push(Arc::new(Clip {
                id,
                channel: ChannelId::Track(clip.track),
                name: Arc::from(clip.name),
                span: ClipSpan::Wav {
                    time: start..end,
                    placement,
                    warp,
                    rate_hz: media[&clip.media].sample_rate_hz,
                    take: clip.take_id.flatten().map(TakeId),
                    fade_in_ticks: clip.fade_in_ticks.unwrap_or(0),
                    fade_out_ticks: clip.fade_out_ticks.unwrap_or(0),
                    layer: clip.layer.unwrap_or(0),
                },
                material: Material::Wav(MediaId(clip.media)),
                volume: Vec::new(),
                muted: false,
            }));
            session.end_time = session.end_time.max(end);
            mix.values.insert(Param::ClipGain(id), clip.gain_db);
        }
        maps.finish()?;
        for clip in midi_clips {
            let span = midi::span(&tempo, clip.start_pulse, clip.length_pulses)
                .map_err(|_| StorageError::Invalid("invalid MIDI clip bounds"))?;
            let phrase = MidiPhrase::from_ordered(clip.notes, clip.cc, clip.length_pulses)
                .map_err(|_| StorageError::Invalid("invalid MIDI events"))?;
            let clip_id = ClipId::Project(clip.id);
            mix.values
                .insert(Param::Velocity(clip_id), f32::from(clip.velocity_percent));
            let clip = Clip {
                id: clip_id,
                channel: ChannelId::Track(clip.track),
                name: Arc::from(clip.name),
                span,
                material: Material::Midi(Arc::new(phrase)),
                volume: Vec::new(),
                muted: clip.muted,
            };
            session.end_time = session
                .end_time
                .max(clip.time_range().expect("MIDI span").end);
            clips.push(Arc::new(clip));
        }
        clips.sort_unstable_by_key(|clip| clip.id());
        let mut media: Vec<_> = file
            .media
            .into_iter()
            .zip(sources)
            .map(|(entry, source)| {
                let source = source.filter(|source| {
                    entry.matches_geometry(source)
                        && (!(entry.rendered || recorded_media.contains(&entry.id))
                            || source.format() == PcmFormat::F32)
                });
                let offline = source.is_none();
                let rendered = entry.rendered;
                let id = entry.id;
                MediaSource {
                    id: MediaId(id),
                    fingerprint: Arc::new(
                        source.unwrap_or_else(|| entry.offline_source(project_dir)),
                    ),
                    offline,
                    rendered,
                    file_timing: file_timings.remove(&id),
                }
            })
            .collect();
        media.sort_unstable_by_key(MediaSource::id);
        session.media = Arc::new(media);
        session.crossfades = file
            .crossfades
            .unwrap_or_default()
            .into_iter()
            .map(|fade| Crossfade {
                left: ClipId::Project(fade.left),
                right: ClipId::Project(fade.right),
                before_ticks: fade.before_ticks,
                after_ticks: fade.after_ticks,
            })
            .collect();
        if !session.valid_fades() {
            return Err(StorageError::Invalid(
                "invalid fades or crossfade boundaries",
            ));
        }
        let approvals = file.approvals.unwrap_or_default();
        super::proposal::validate_approval_records(&approvals, Counters::read(&session))?;
        session.approvals = Arc::new(approvals.into_iter().map(Arc::new).collect());
        // Originals play again after unfreezing, so each has to fit on its own. They are silent
        // until then and do not count toward the voices of the whole song.
        for (_, entry) in &frozen {
            let archive = ChannelId::Track(entry.source);
            let original = session.clips.iter().map(Arc::as_ref);
            session.check_voices(original.filter(|clip| clip.channel() == archive))?;
        }
        session.set_originals_aside(frozen)?;
        session.check_voices(session.clips.iter().map(Arc::as_ref))?;
        if timed {
            session.restore_audio_clocks()?;
        }
        session.saved = session.mix.clone();
        Ok(session)
    }

    /// Takes the links to the originals of frozen tracks out and checks what they link.
    fn take_frozen(&mut self) -> Result<Vec<(ChannelId, FrozenEntry)>, StorageError> {
        let links: Vec<_> = self
            .tracks
            .iter_mut()
            .filter_map(|track| Some((ChannelId::Track(track.id), track.frozen.take()?)))
            .collect();
        let mut archives = HashSet::new();
        let valid = links.iter().all(|(owner, entry)| {
            let archive = ChannelId::Track(entry.source);
            // The links are out, so a frozen archive shows as an owner.
            links.iter().all(|(owner, _)| *owner != archive)
                && *owner != archive
                && archives.insert(entry.source)
                && self
                    .tracks
                    .iter()
                    .any(|track| track.id == entry.source && track.has_neutral_mix())
        });
        if !valid || self.tracks.len() > 2 * MAX_SOURCE_TRACKS {
            return Err(INVALID_FROZEN);
        }
        Ok(links)
    }
}

const INVALID_FROZEN: StorageError = StorageError::Invalid("invalid frozen track");

impl Session {
    /// The stored song positions are a cache. Projects every warp from the timing, frozen and
    /// crossfaded audio included, and requires exactly those positions.
    fn restore_audio_clocks(&mut self) -> Result<(), StorageError> {
        const INVALID: StorageError = StorageError::Invalid("invalid audio timing");
        let cached = self.audio_times();
        self.reproject_audio().map_err(|_| INVALID)?;
        if self.audio_times() == cached {
            Ok(())
        } else {
            Err(INVALID)
        }
    }

    fn audio_times(&self) -> Vec<Range<Time>> {
        let frozen = self.mix.frozen.values().map(|frozen| &frozen.content);
        std::iter::once((&self.clips[..], &self.takes[..]))
            .chain(frozen.map(|content| (&content.clips[..], &content.takes[..])))
            .flat_map(|(clips, takes)| {
                clips
                    .iter()
                    .filter_map(|clip| clip.time_range())
                    .chain(takes.iter().map(Take::time_range))
            })
            .collect()
    }

    fn check_voices<'a>(&self, clips: impl Iterator<Item = &'a Clip>) -> Result<(), StorageError> {
        check_layers(&self.channels, clips, &self.crossfades)
            .map_err(|_| StorageError::Invalid("too many overlapping clips"))
    }

    /// The reverse of [`SongSnapshot::with_archives`].
    fn set_originals_aside(
        &mut self,
        frozen: Vec<(ChannelId, FrozenEntry)>,
    ) -> Result<(), StorageError> {
        if frozen.is_empty() {
            return Ok(());
        }
        for (owner, entry) in frozen {
            let archive = ChannelId::Track(entry.source);
            let routed = self
                .channel(archive)
                .is_none_or(|channel| !channel.sends.is_empty())
                || self
                    .mix
                    .units
                    .values()
                    .any(|unit| unit.sidechain() == Some(archive));
            let print = FirstPrint {
                clip: ClipId::Project(entry.clip),
                media: MediaId(entry.media),
                time: Time::from_ticks(entry.start_ticks)..Time::from_ticks(entry.end_ticks),
                name: Arc::from(entry.name),
            };
            let fits = entry
                .end_ticks
                .checked_sub(entry.start_ticks)
                .filter(|&ticks| ticks > 0)
                .zip(self.media(print.media).filter(|media| media.rendered))
                .is_some_and(|(ticks, media)| {
                    let length = media.fingerprint().duration();
                    length.is_ok_and(|length| ticks <= length.ticks())
                });
            if routed || !fits || entry.clip >= self.next_clip {
                return Err(INVALID_FROZEN);
            }
            let mut content = self.detach_content(archive);
            content.belong_to(owner);
            Arc::make_mut(&mut self.channels).retain(|channel| channel.id != archive);
            self.remove_track_values(archive);
            let frozen = Arc::new(FrozenSource {
                archive,
                print,
                content,
            });
            Arc::make_mut(&mut self.mix).frozen.insert(owner, frozen);
        }
        if self.frozen_fault().is_some() {
            return Err(INVALID_FROZEN);
        }
        self.end_time = self
            .clips
            .iter()
            .filter_map(|clip| clip.time_range())
            .map(|time| time.end)
            .max()
            .unwrap_or(Time::ZERO);
        Ok(())
    }
}

impl Mix {
    fn restore_channel(&mut self, id: ChannelId, gain_db: f32, pan: f32, muted: bool) {
        self.values.insert(Param::Gain(id), gain_db);
        self.values.insert(Param::Pan(id), pan);
        if muted {
            self.muted.insert(id);
        }
    }

    fn restore_fader_curves(
        &mut self,
        id: ChannelId,
        gain: Option<EnvelopeEntry>,
        pan: Option<EnvelopeEntry>,
        tempo: &TempoMap,
    ) -> Result<(), StorageError> {
        for (param, entry) in [(Param::Gain(id), gain), (Param::Pan(id), pan)] {
            if let Some(entry) = entry {
                self.envelopes
                    .insert(param, entry.restore(param, None, tempo)?);
            }
        }
        Ok(())
    }
}

impl ClipEntry {
    fn fits_source(&self, media: &MediaEntry) -> bool {
        fits_source(
            self.start_ticks,
            self.end_ticks,
            self.source_start_ticks,
            self.placement.as_ref(),
            media,
        )
    }
}

/// The tracks on which two WAV clips sound at the same time.
fn overlapping_tracks(clips: &[ClipEntry]) -> HashSet<u64> {
    let mut by_time: Vec<_> = clips
        .iter()
        .map(|clip| (clip.track, clip.start_ticks, clip.end_ticks))
        .collect();
    by_time.sort_unstable();
    // Sorted by start, any overlap on a track also shows between two neighbors.
    by_time
        .windows(2)
        .filter(|pair| pair[0].0 == pair[1].0 && pair[0].2 > pair[1].1)
        .map(|pair| pair[0].0)
        .collect()
}

fn fits_source(
    start_ticks: u64,
    end_ticks: u64,
    source_start_ticks: u64,
    placement: Option<&PlacementEntry>,
    media: &MediaEntry,
) -> bool {
    PlacementEntry::source_end(placement, start_ticks, end_ticks, source_start_ticks).is_some_and(
        |end| {
            Time::from_frames(media.frames, media.sample_rate_hz)
                .is_ok_and(|duration| end <= duration.ticks())
        },
    )
}

impl ProjectWire {
    fn ensure_versions(&mut self) {
        self.versions.get_or_insert_with(|| {
            VersionWire::initial(Counters {
                next_track_id: self.next_track_id,
                next_clip_id: self.next_clip_id,
                next_media_id: self.next_media_id,
                next_take_id: self.next_take_id.expect("upgraded take counter"),
                next_event_id: self.next_event_id.expect("upgraded event counter"),
            })
        });
    }

    fn recorded_media_ids(&self) -> impl Iterator<Item = u64> {
        self.takes
            .iter()
            .flatten()
            .filter(|take| take.kind == TakeKindEntry::Recorded)
            .map(|take| take.media)
    }

    fn upgrade(&mut self) -> Result<(), StorageError> {
        if self.format != FORMAT {
            return Err(StorageError::NotProject);
        }
        if self.format_version < 3
            && (self.versions.is_some()
                || self.approvals.is_some()
                || self.crossfades.is_some()
                || self
                    .clips
                    .iter()
                    .any(|clip| clip.fade_in_ticks.is_some() || clip.fade_out_ticks.is_some()))
        {
            return Err(StorageError::Invalid(
                "legacy project contains version, approval, or fade data",
            ));
        }
        if self.format_version < 4
            && (self.fx.is_some() || self.versions.as_ref().is_some_and(VersionWire::has_fx))
        {
            return Err(StorageError::Invalid("legacy project contains FX routing"));
        }
        if self.format_version < 5
            && (self.tracks.iter().any(TrackEntry::has_automation)
                || self
                    .versions
                    .as_ref()
                    .is_some_and(VersionWire::has_track_automation))
        {
            return Err(StorageError::Invalid(
                "legacy project contains track automation",
            ));
        }
        if self.format_version < 6
            && (self.tracks.iter().any(TrackEntry::has_au_instrument)
                || self
                    .versions
                    .as_ref()
                    .is_some_and(VersionWire::has_au_instruments))
        {
            return Err(StorageError::Invalid(
                "legacy project contains Audio Unit instruments",
            ));
        }
        if self.format_version < 7 && self.versions.as_ref().is_some_and(VersionWire::has_merges) {
            return Err(StorageError::Invalid(
                "legacy project contains branch merges",
            ));
        }
        if self.format_version < 8
            && (self.tracks.iter().any(TrackEntry::has_clap)
                || self.fx.as_ref().is_some_and(FxWire::has_clap)
                || self.versions.as_ref().is_some_and(VersionWire::has_clap))
        {
            return Err(StorageError::Invalid(
                "legacy project contains CLAP plug-ins",
            ));
        }
        if self.format_version < 9
            && (self.tracks.iter().any(TrackEntry::has_plugin_automation)
                || self.fx.as_ref().is_some_and(FxWire::has_own_values)
                || self
                    .versions
                    .as_ref()
                    .is_some_and(VersionWire::has_plugin_automation))
        {
            return Err(StorageError::Invalid(
                "legacy project contains plug-in automation",
            ));
        }
        if self.format_version < 10
            && (self.tracks.iter().any(TrackEntry::has_vst3)
                || self.fx.as_ref().is_some_and(FxWire::has_vst3)
                || self.versions.as_ref().is_some_and(VersionWire::has_vst3))
        {
            return Err(StorageError::Invalid(
                "legacy project contains VST3 plug-ins",
            ));
        }
        if self.format_version < 11
            && (self.tracks.iter().any(TrackEntry::has_built_in)
                || self.fx.as_ref().is_some_and(FxWire::has_built_in)
                || self
                    .versions
                    .as_ref()
                    .is_some_and(VersionWire::has_built_in))
        {
            return Err(StorageError::Invalid(
                "legacy project contains built-in effects",
            ));
        }
        if self.format_version < 12
            && (self.tracks.iter().any(|track| track.output.is_some())
                || self
                    .fx
                    .as_ref()
                    .is_some_and(FxWire::has_buses_or_sidechains)
                || self
                    .versions
                    .as_ref()
                    .is_some_and(VersionWire::has_buses_or_sidechains))
        {
            return Err(StorageError::Invalid(
                "legacy project contains groups or sidechains",
            ));
        }
        if self.format_version < 20
            && (self
                .approvals
                .iter()
                .flatten()
                .any(super::proposal::ApprovalRecord::has_mix)
                || self
                    .versions
                    .as_ref()
                    .is_some_and(VersionWire::has_mix_approvals))
        {
            return Err(StorageError::Invalid(
                "legacy project contains mix approvals",
            ));
        }
        if self.format_version < 21 && self.references.is_some() {
            return Err(StorageError::Invalid("legacy project contains references"));
        }
        if self.format_version < 22
            && (self.fx.as_ref().is_some_and(FxWire::has_mastering)
                || self
                    .versions
                    .as_ref()
                    .is_some_and(VersionWire::has_mastering))
        {
            return Err(StorageError::Invalid("legacy project contains mastering"));
        }
        if self.format_version < 23
            && (self.tracks.iter().any(|track| track.frozen.is_some())
                || self.media.iter().any(|media| media.rendered)
                || self
                    .versions
                    .as_ref()
                    .is_some_and(VersionWire::has_rendered_audio))
        {
            return Err(StorageError::Invalid(
                "legacy project contains rendered audio",
            ));
        }
        if self.format_version < 24
            && (self.midi_clips.iter().flatten().any(|clip| clip.muted)
                || (self.midi_takes.iter().flatten()).any(MidiTakeEntry::has_muted_parts)
                || (self.versions.as_ref()).is_some_and(VersionWire::has_muted_parts))
        {
            return Err(StorageError::Invalid(
                "legacy project contains muted MIDI clips",
            ));
        }
        if self.format_version < 25
            && (self.timing.is_some()
                || self.tempo_view.is_some()
                || self.versions.as_ref().is_some_and(VersionWire::has_timing))
        {
            return Err(StorageError::Invalid(
                "legacy project contains tempo map data",
            ));
        }
        if self.format_version < 26
            && (self
                .tracks
                .iter()
                .any(|track| track.play_overlaps.is_some())
                || self.clips.iter().any(|clip| clip.layer.is_some())
                || self.versions.as_ref().is_some_and(VersionWire::has_layers))
        {
            return Err(StorageError::Invalid(
                "legacy project contains overlapping audio",
            ));
        }
        if self.format_version < 27
            && (self.source_maps.is_some()
                || self.stretch_new_tracks.is_some()
                || self.tracks.iter().any(|track| track.tempo_mode.is_some())
                || self.media.iter().any(|media| media.file_timing.is_some())
                || self.clips.iter().any(|clip| clip.placement.is_some())
                || self
                    .takes
                    .iter()
                    .flatten()
                    .any(|take| take.placement.is_some())
                || self
                    .versions
                    .as_ref()
                    .is_some_and(VersionWire::has_audio_timing))
        {
            return Err(StorageError::Invalid(
                "legacy project contains audio timing",
            ));
        }
        if self.format_version == 1 {
            if self.takes.is_some()
                || self.next_take_id.is_some()
                || self.clips.iter().any(|clip| clip.take_id.is_some())
            {
                return Err(StorageError::Invalid("version 1 contains take data"));
            }
            self.format_version = 2;
            self.takes = Some(Vec::new());
            self.next_take_id = Some(1);
        }
        match self.format_version {
            2 => {
                if self.next_event_id.is_some()
                    || self.midi_clips.is_some()
                    || self.midi_takes.is_some()
                    || self.tracks.iter().any(|track| track.instrument.is_some())
                {
                    return Err(StorageError::Invalid("legacy project contains MIDI data"));
                }
                self.format_version = 3;
                self.next_event_id = Some(1);
                self.midi_clips = Some(Vec::new());
                for track in &mut self.tracks {
                    track.instrument = Some(None);
                }
            }
            3..=FORMAT_VERSION => {}
            version if version > FORMAT_VERSION => return Err(StorageError::NewerFormat(version)),
            _ => return Err(StorageError::Invalid("unsupported format version")),
        }
        if self.format_version < FORMAT_VERSION {
            self.format_version = FORMAT_VERSION;
        }
        if self.fx.as_ref().is_some_and(FxWire::is_empty) {
            self.fx = None;
        }
        if self.takes.is_none() || self.next_take_id.is_none() {
            return Err(StorageError::Invalid("missing take list or counter"));
        }
        if self.next_event_id.is_none()
            || self.midi_clips.is_none()
            || self.tracks.iter().any(|track| track.instrument.is_none())
        {
            return Err(StorageError::Invalid(
                "missing MIDI data or instrument field",
            ));
        }
        self.midi_takes.get_or_insert_with(Vec::new);
        for clip in &mut self.clips {
            clip.take_id.get_or_insert(None);
        }
        Ok(())
    }

    fn set_relative_paths(&mut self, project_dir: Option<&Path>) -> Result<(), StorageError> {
        for entry in &mut self.media {
            entry.set_relative(project_dir);
        }
        for entry in self.references.iter_mut().flatten() {
            entry.relative_path =
                project_dir.and_then(|dir| relative_to(dir, Path::new(&entry.absolute_path)));
        }
        if let Some(versions) = &mut self.versions {
            versions.set_relative_paths(project_dir)?;
        }
        Ok(())
    }

    fn validate_mix(&self) -> Result<(), StorageError> {
        let master = ChannelId::Master;
        if Param::Gain(master).accepts(self.master.gain_db)
            && Param::Pan(master).accepts(self.master.pan)
            && self.tracks.iter().all(|track| {
                let id = ChannelId::Track(track.id);
                Param::Gain(id).accepts(track.gain_db) && Param::Pan(id).accepts(track.pan)
            })
            && self
                .clips
                .iter()
                .all(|clip| Param::ClipGain(ClipId::Project(clip.id)).accepts(clip.gain_db))
            && self
                .midi_clips
                .iter()
                .flatten()
                .all(|clip| (1..=200).contains(&clip.velocity_percent))
            && self.fx.as_ref().is_none_or(FxWire::valid_values)
        {
            Ok(())
        } else {
            Err(StorageError::Invalid("mixer value out of range"))
        }
    }
}

impl MediaEntry {
    fn capture(media: &MediaSource, maps: &mut SourceMaps) -> Result<Self, StorageError> {
        let source = media.fingerprint();
        let path = source.path();
        Ok(Self {
            id: media.id().get(),
            relative_path: None,
            absolute_path: path
                .to_str()
                .ok_or_else(|| StorageError::PathEncoding(path.to_owned()))?
                .to_owned(),
            fingerprints: vec![media.clone()],
            byte_len: source.byte_len(),
            sample_rate_hz: source.rate_hz(),
            channels: source.channels(),
            frames: source.total_frames(),
            sample_format: source.format().into(),
            rendered: media.is_rendered(),
            file_timing: media
                .file_timing()
                .map(|timing| FileTimingEntry::capture(timing, maps)),
        })
    }

    fn set_relative(&mut self, project_dir: Option<&Path>) {
        self.relative_path =
            project_dir.and_then(|dir| relative_to(dir, Path::new(&self.absolute_path)));
    }

    fn resolve_source(
        &self,
        project_dir: Option<&Path>,
        probe: &mut impl FnMut(&Path) -> Option<SourceInfo>,
    ) -> Option<SourceInfo> {
        let (relative, absolute) = self.candidates(project_dir);
        relative
            .as_deref()
            .into_iter()
            .chain(absolute)
            .find_map(|path| probe(path).filter(|source| self.matches(source)))
    }

    fn publish_source(&self, home: Option<&Path>) -> Cow<'_, Path> {
        let (relative, absolute) = self.candidates(home);
        match relative.filter(|path| path.is_file()) {
            Some(path) => Cow::Owned(path),
            None => Cow::Borrowed(absolute.unwrap_or_else(|| Path::new(&self.absolute_path))),
        }
    }

    /// Every stored clock of this file, its own or a placement's, has to lie inside it.
    fn check_timing(&self, timing: &FileTiming) -> Result<(), StorageError> {
        Time::from_frames(self.frames, self.sample_rate_hz)
            .and_then(|duration| timing.validate_duration(duration))
            .map_err(|_| StorageError::Invalid("invalid audio timing"))
    }

    fn validate_relocation(&self, path: &Path, modified: SystemTime) -> Result<(), StorageError> {
        if self
            .fingerprints
            .iter()
            .any(|source| !source.is_offline() && source.fingerprint().modified() != modified)
        {
            return Err(StorageError::RecordingChanged(path.to_owned()));
        }
        Ok(())
    }

    fn matches(&self, source: &SourceInfo) -> bool {
        self.matches_geometry(source)
            && self.byte_len == source.byte_len()
            && self.sample_format == source.format().into()
    }

    fn candidates(&self, project_dir: Option<&Path>) -> (Option<PathBuf>, Option<&Path>) {
        let relative = project_dir
            .zip(self.relative_path.as_deref())
            .and_then(|(dir, path)| resolve(dir, path));
        let absolute = Path::new(&self.absolute_path);
        let absolute =
            (absolute.is_absolute() && relative.as_deref() != Some(absolute)).then_some(absolute);
        (relative, absolute)
    }

    fn matches_geometry(&self, source: &SourceInfo) -> bool {
        self.sample_rate_hz == source.rate_hz()
            && self.channels == source.channels()
            && self.frames == source.total_frames()
    }

    fn offline_source(self, project_dir: Option<&Path>) -> SourceInfo {
        let (relative, _) = self.candidates(project_dir);
        SourceInfo::new(
            relative.unwrap_or_else(|| PathBuf::from(self.absolute_path)),
            self.byte_len,
            SystemTime::UNIX_EPOCH,
            self.sample_rate_hz,
            self.channels,
            self.frames,
            self.sample_format.into(),
        )
    }
}

#[derive(Deserialize)]
struct Header {
    format: Option<String>,
    format_version: Option<u32>,
}

fn read_project_bytes(file: File) -> Result<Vec<u8>, StorageError> {
    let too_large = StorageError::Invalid("the file is too large");
    if file.metadata()?.len() > MAX_PROJECT_BYTES {
        return Err(too_large);
    }
    let mut bytes = Vec::new();
    file.take(MAX_PROJECT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PROJECT_BYTES {
        return Err(too_large);
    }
    Ok(bytes)
}

pub fn read_project(path: &Path) -> Result<ProjectFile, StorageError> {
    let bytes = read_project_bytes(File::open(path)?)?;
    let header: Header = serde_json::from_slice(&bytes)?;
    if header.format.as_deref() != Some(FORMAT) {
        return Err(StorageError::NotProject);
    }
    match header.format_version {
        Some(1..=FORMAT_VERSION) => {
            let mut project: ProjectWire = serde_json::from_slice(&bytes)?;
            project.upgrade()?;
            project.ensure_versions();
            if let Some(versions) = &project.versions {
                versions.validate()?;
            }
            Ok(ProjectFile::wire(project).with_media_home(path.parent()))
        }
        Some(version) if version > FORMAT_VERSION => Err(StorageError::NewerFormat(version)),
        _ => Err(StorageError::Invalid("unsupported format version")),
    }
}

pub fn save_project(file: ProjectFile, target: SaveTarget) -> Result<PathBuf, StorageError> {
    let file = file.into_publish_wire()?;
    if file.recorded_media_ids().next().is_some()
        || file.media.iter().any(|entry| entry.rendered)
        || file
            .versions
            .as_ref()
            .is_some_and(|versions| versions.has_recordings() || versions.has_rendered_audio())
    {
        return Err(StorageError::RecordingsRequireVerification);
    }
    let path = save_path(target)?;
    publish_project(file, &path)?;
    sync_directory(parent_dir(&path))?;
    Ok(path)
}

pub type MediaRelocation = (MediaId, SourceInfo, SourceInfo);
pub type SavedProject = (PathBuf, Vec<MediaRelocation>);

/// Verifies recorded and rendered media across the whole document and carries collected media into
/// Save As.
/// Each relocation identifies the exact old fingerprint, not only the media ID.
pub fn save_with_recordings(
    file: ProjectFile,
    target: SaveTarget,
    mut probe: impl FnMut(&Path) -> Result<SourceInfo, StorageError>,
) -> Result<SavedProject, StorageError> {
    let home = file
        .1
        .as_ref()
        .and_then(|path| fs::canonicalize(path).ok())
        .or_else(|| file.1.clone());
    let as_new = matches!(target, SaveTarget::New(_));
    let mut file = file.into_publish_wire()?;
    let ids: HashSet<_> = file.recorded_media_ids().collect();
    let recordings = file
        .media
        .iter()
        .filter(|entry| ids.contains(&entry.id))
        .chain(file.versions.iter().flat_map(VersionWire::recorded_media))
        .map(|entry| entry.publish_source(home.as_deref()).into_owned())
        .collect::<HashSet<_>>();
    let path = save_path(target)?;
    let dir = parent_dir(&path);
    let media_dir = dir.join(MEDIA_DIR);
    let mut copies = RecordingCopies::default();
    let mut relocated = Vec::new();
    let prepared = (|| {
        let mut verified = HashMap::<PathBuf, (SystemTime, SourceInfo)>::new();
        let mut seen = HashSet::new();
        let mut prepare_media = |entry: &mut MediaEntry| {
            let source = entry.publish_source(home.as_deref());
            let managed = if recordings.contains(source.as_ref()) {
                Some(CopyKind::Recorded)
            } else {
                entry.rendered.then_some(CopyKind::Rendered)
            };
            let collected = as_new
                && home
                    .as_ref()
                    .is_some_and(|home| is_collected(home, &source));
            if managed.is_none() && !collected {
                return Ok(());
            }
            let recorded_or_collected = |path: &Path| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("{}: source is missing", path.display()),
                )
            };
            let canonical = match source.canonicalize() {
                Ok(canonical) => canonical,
                Err(error) if managed.is_none() && error.kind() == io::ErrorKind::NotFound => {
                    return Ok(());
                }
                Err(error) => {
                    return Err(io::Error::new(
                        error.kind(),
                        format!("{}: {error}", source.display()),
                    )
                    .into());
                }
            };
            let (modified, after) = match verified.entry(canonical.clone()) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(slot) => {
                    let before = canonical.metadata()?;
                    if !before.is_file() {
                        return Err(recorded_or_collected(&canonical).into());
                    }
                    let modified = before.modified()?;
                    entry.validate_relocation(&canonical, modified)?;
                    let after = if canonical.starts_with(&media_dir) {
                        verified_media(entry, &canonical, &mut probe)?
                    } else {
                        {
                            let kind = managed.unwrap_or(CopyKind::Collected);
                            copies.copy(entry, &canonical, &media_dir, kind, &mut probe)?
                        }
                    };
                    slot.insert((modified, after))
                }
            };
            entry.validate_relocation(&canonical, *modified)?;
            if !entry.matches(after) {
                return Err(StorageError::RecordingChanged(canonical));
            }
            if after.path() != Path::new(&entry.absolute_path) {
                let id = MediaId(entry.id);
                if entry.fingerprints.is_empty() {
                    let before = SourceInfo::new(
                        PathBuf::from(&entry.absolute_path),
                        entry.byte_len,
                        *modified,
                        entry.sample_rate_hz,
                        entry.channels,
                        entry.frames,
                        entry.sample_format.into(),
                    );
                    if seen.insert((id, before.clone())) {
                        relocated.push((id, before, after.clone()));
                    }
                } else {
                    for media in &entry.fingerprints {
                        let before = media.fingerprint();
                        if seen.insert((id, before.clone())) {
                            relocated.push((id, before.clone(), after.clone()));
                        }
                    }
                }
                entry.absolute_path = after
                    .path()
                    .to_str()
                    .ok_or_else(|| StorageError::PathEncoding(after.path().to_owned()))?
                    .to_owned();
            }
            Ok(())
        };
        for entry in &mut file.media {
            prepare_media(entry)?;
        }
        if let Some(versions) = &mut file.versions {
            versions.apply_media(prepare_media)?;
        }
        if !copies.files.is_empty() {
            for folder in [RECORDINGS_DIR, RENDERS_DIR] {
                let folder = media_dir.join(folder);
                if folder.is_dir() {
                    sync_directory(&folder)?;
                }
            }
            sync_directory(&media_dir)?;
            sync_directory(dir)?;
        }
        publish_project(file, &path)
    })();
    if let Err(error) = prepared {
        return Err(copies.rollback(error));
    }

    // After the rename, a sync failure must not remove files the published project references.
    sync_directory(dir)?;
    Ok((path, relocated))
}

fn save_path(target: SaveTarget) -> Result<PathBuf, StorageError> {
    let path = match target {
        SaveTarget::New(chosen) => {
            let name = if chosen
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case(EXTENSION))
            {
                chosen.file_stem()
            } else {
                chosen.file_name()
            }
            .and_then(|name| name.to_str())
            .ok_or_else(|| StorageError::PathEncoding(chosen.clone()))?;
            let dir = chosen.with_file_name(name);
            let path = dir.join(format!("{name}.{EXTENSION}"));
            match fs::metadata(&dir) {
                Ok(metadata) => {
                    if !metadata.is_dir()
                        || (fs::read_dir(&dir)?.next().transpose()?.is_some() && !path.is_file())
                    {
                        return Err(StorageError::Occupied(name.to_owned()));
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            path
        }
        SaveTarget::Existing(path) => path,
    };
    let name = path
        .file_name()
        .ok_or_else(|| StorageError::PathEncoding(path.clone()))?;
    let dir = parent_dir(&path);
    fs::create_dir_all(dir)?;
    Ok(fs::canonicalize(dir)?.join(name))
}

fn publish_project(mut file: ProjectWire, path: &Path) -> Result<(), StorageError> {
    file.set_relative_paths(Some(parent_dir(path)))?;
    write_project(path, file)
}

// Link a fully written sibling without replacing an existing backup. A failed
// backup must prevent publishing the upgrade, not damage the old document.
fn preserve_legacy(path: &Path) -> Result<(), StorageError> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if file.metadata()?.len() > MAX_PROJECT_BYTES {
        return Err(StorageError::Invalid("the file is too large"));
    }
    let reader = BufReader::new((&mut file).take(MAX_PROJECT_BYTES + 1));
    let header = match serde_json::from_reader::<_, Header>(reader) {
        Ok(header) => header,
        Err(error) if error.is_io() => return Err(io::Error::other(error).into()),
        Err(_) => return Ok(()),
    };
    let Some(version) = header
        .format_version
        .filter(|_| header.format.as_deref() == Some(FORMAT))
    else {
        return Ok(());
    };
    match version {
        1..FORMAT_VERSION => {}
        newer if newer > FORMAT_VERSION => return Err(StorageError::NewerFormat(newer)),
        _ => return Ok(()),
    }
    file.rewind()?;
    let original = read_project_bytes(file)?;
    let mut backup = path.as_os_str().to_owned();
    backup.push(format!(".v{version}.bak"));
    let backup = PathBuf::from(backup);
    let (temp, mut output) = create_stage(&backup)?;
    let written = output.write_all(&original).and_then(|()| output.sync_all());
    drop(output);
    let linked = written
        .and_then(|()| fs::hard_link(&temp, &backup))
        .or_else(|error| {
            if error.kind() != io::ErrorKind::AlreadyExists {
                return Err(error);
            }
            same_backup(&backup, &original).map(|_| ())
        })
        .map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                StorageError::UpgradeBackupConflict(backup)
            } else {
                error.into()
            }
        });
    match linked {
        Ok(()) => fs::remove_file(&temp)?,
        Err(error) => return Err(cleanup_error(&temp, error)),
    }
    sync_directory(parent_dir(path))?;
    Ok(())
}

fn same_backup(path: &Path, original: &[u8]) -> io::Result<()> {
    let metadata = path.symlink_metadata()?;
    let conflict = || io::Error::from(io::ErrorKind::AlreadyExists);
    if !metadata.is_file() || metadata.len() != original.len() as u64 {
        return Err(conflict());
    }
    let mut file = File::open(path)?;
    let mut buffer = [0; 8192];
    for chunk in original.chunks(buffer.len()) {
        let target = &mut buffer[..chunk.len()];
        file.read_exact(target)?;
        if chunk != target {
            return Err(conflict());
        }
    }
    if file.read(&mut buffer[..1])? == 0 {
        Ok(())
    } else {
        Err(conflict())
    }
}

pub fn recovery_path(project_file: &Path) -> PathBuf {
    project_file.with_extension(RECOVERY_EXTENSION)
}

pub fn write_recovery(
    file: ProjectFile,
    path: &Path,
    project_dir: Option<&Path>,
) -> Result<(), StorageError> {
    let mut file = file.into_publish_wire()?;
    fs::create_dir_all(parent_dir(path))?;
    file.set_relative_paths(project_dir)?;
    write_project(path, file)?;
    sync_directory(parent_dir(path)).map_err(StorageError::RecoverySync)
}

pub fn remove_recovery(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(())
        }
        result => result,
    }
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn write_project(path: &Path, mut file: ProjectWire) -> Result<(), StorageError> {
    file.upgrade()?;
    file.ensure_versions();
    if let Some(versions) = &file.versions {
        versions.validate()?;
    }
    let (temp, stage) = create_stage(path)?;
    let written = project_bytes(&file, stage);
    written
        .and_then(|()| preserve_legacy(path))
        .and_then(|()| fs::rename(&temp, path).map_err(StorageError::from))
        .map_err(|error| cleanup_error(&temp, error))
}

fn project_bytes(file: &ProjectWire, stage: File) -> Result<(), StorageError> {
    let mut output = ProjectBytes {
        writer: BufWriter::new(stage),
        remaining: MAX_PROJECT_BYTES - 1,
        exceeded: false,
    };
    if let Err(error) = serde_json::to_writer_pretty(&mut output, file) {
        return Err(if output.exceeded {
            StorageError::Invalid("the file is too large")
        } else if error.is_io() {
            io::Error::other(error).into()
        } else {
            error.into()
        });
    }
    output.writer.write_all(b"\n")?;
    output.flush()?;
    output.writer.get_ref().sync_all()?;
    Ok(())
}

struct ProjectBytes {
    writer: BufWriter<File>,
    remaining: u64,
    exceeded: bool,
}

impl Write for ProjectBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            self.exceeded = true;
            return Err(io::Error::other("project size limit"));
        }
        let written = self.writer.write(bytes)?;
        self.remaining -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

fn create_stage(path: &Path) -> Result<(PathBuf, File), StorageError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .ok_or_else(|| StorageError::PathEncoding(path.to_owned()))?;
    let mut temp_name = OsString::from(".");
    temp_name.push(name);
    temp_name.push(format!(
        ".tmp-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let temp = path.with_file_name(temp_name);
    let file = File::create_new(&temp)?;
    Ok((temp, file))
}

fn sync_directory(_path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(_path)?.sync_all()?;
    Ok(())
}

fn cleanup_error(path: &Path, error: StorageError) -> StorageError {
    match remove_recovery(path) {
        Ok(()) => error,
        Err(cleanup) => removal_error(path, error, cleanup),
    }
}

fn removal_error(path: &Path, error: StorageError, cleanup: io::Error) -> StorageError {
    let kind = match &error {
        StorageError::Io(error) => error.kind(),
        _ => io::ErrorKind::Other,
    };
    io::Error::new(
        kind,
        format!("{error}; could not remove {}: {cleanup}", path.display()),
    )
    .into()
}

fn relative_to(base: &Path, target: &Path) -> Option<String> {
    if !base.is_absolute() || !target.is_absolute() {
        return None;
    }
    let (mut base, mut target) = (base.components().peekable(), target.components().peekable());
    if base.next() != target.next() {
        return None;
    }
    while base.peek().is_some() && base.peek() == target.peek() {
        base.next();
        target.next();
    }
    let mut relative = String::new();
    for piece in base.map(|_| Component::ParentDir).chain(target) {
        if !relative.is_empty() {
            relative.push('/');
        }
        relative.push_str(piece.as_os_str().to_str()?);
    }
    Some(relative)
}

/// Whether a path is absolute on some system. A project from another one keeps such paths, but
/// a relative path would name a file by the folder that Foil happens to run in.
fn is_absolute_somewhere(path: &str) -> bool {
    match path.as_bytes() {
        [b'/', ..] | [b'\\', b'\\', ..] => true,
        [drive, b':', b'\\' | b'/', ..] => drive.is_ascii_alphabetic(),
        _ => false,
    }
}

fn resolve(project_dir: &Path, relative: &str) -> Option<PathBuf> {
    let mut path = project_dir.to_owned();
    for piece in relative.split('/') {
        if piece.is_empty() || piece.contains(['\\', ':', '\0']) {
            return None;
        }
        if piece == ".." {
            if !path.pop() {
                return None;
            }
        } else {
            path.push(piece);
        }
    }
    Some(path)
}

pub fn is_collected(project_dir: &Path, media: &Path) -> bool {
    media.starts_with(project_dir.join(MEDIA_DIR))
}

/// Why a project keeps its own copy of a file, which decides the folder.
#[derive(Clone, Copy)]
enum CopyKind {
    Recorded,
    Rendered,
    Collected,
}

impl CopyKind {
    const fn folder(self) -> Option<&'static str> {
        match self {
            Self::Recorded => Some(RECORDINGS_DIR),
            Self::Rendered => Some(RENDERS_DIR),
            Self::Collected => None,
        }
    }
}

#[derive(Default)]
struct RecordingCopies {
    files: Vec<PathBuf>,
    directories: Vec<PathBuf>,
    buffer: Vec<u8>,
}

impl RecordingCopies {
    fn copy(
        &mut self,
        entry: &MediaEntry,
        source: &Path,
        media_dir: &Path,
        kind: CopyKind,
        probe: &mut impl FnMut(&Path) -> Result<SourceInfo, StorageError>,
    ) -> Result<SourceInfo, StorageError> {
        static NOT_CANCELED: AtomicBool = AtomicBool::new(false);

        let mut input = File::open(source)?;
        let before = input.metadata()?;
        let modified = before.modified()?;
        if !before.is_file() || before.len() != entry.byte_len {
            return Err(StorageError::RecordingChanged(source.to_owned()));
        }
        entry.validate_relocation(source, modified)?;
        let folder = kind.folder();
        let dir = folder.map_or_else(|| media_dir.to_owned(), |folder| media_dir.join(folder));
        if self.buffer.is_empty() {
            self.buffer.resize(COPY_BUFFER_BYTES, 0);
        }
        self.create_directory(media_dir)?;
        if folder.is_some() {
            self.create_directory(&dir)?;
        }
        let (stage, mut output) = create_stage(&dir.join("recording.wav"))?;
        let copied = hash_copy(&mut input, &mut output, &mut self.buffer, &NOT_CANCELED).and_then(
            |(len, digest)| {
                if len != before.len() {
                    return Err(StorageError::RecordingChanged(source.to_owned()));
                }
                output.sync_all()?;
                Ok(digest)
            },
        );
        drop(output);
        let result = copied.and_then(|digest| {
            let destination = dir.join(recording_name(digest));
            let reused = match fs::hard_link(&stage, &destination) {
                Ok(()) => {
                    self.files.push(destination.clone());
                    false
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => true,
                Err(_) => match File::create_new(&destination) {
                    Ok(mut output) => {
                        // Some filesystems do not support hard links.
                        self.files.push(destination.clone());
                        io::copy(&mut File::open(&stage)?, &mut output)?;
                        output.sync_all()?;
                        false
                    }
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => true,
                    Err(error) => return Err(error.into()),
                },
            };
            if reused
                && !hash_matches(
                    &destination,
                    before.len(),
                    digest,
                    &mut self.buffer,
                    &NOT_CANCELED,
                )?
            {
                return Err(StorageError::RecordingConflict(destination));
            }
            let verified = verified_media(entry, &destination, probe)?;
            for after in [input.metadata()?, source.metadata()?] {
                if after.len() != before.len() || after.modified()? != modified {
                    return Err(StorageError::RecordingChanged(source.to_owned()));
                }
            }
            Ok(verified)
        });
        match result {
            Ok(verified) => {
                fs::remove_file(&stage)?;
                Ok(verified)
            }
            Err(error) => Err(cleanup_error(&stage, error)),
        }
    }

    fn create_directory(&mut self, path: &Path) -> Result<(), StorageError> {
        match fs::create_dir(path) {
            Ok(()) => self.directories.push(path.to_owned()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if path.canonicalize()? != path || !path.is_dir() {
                    return Err(StorageError::RecordingConflict(path.to_owned()));
                }
            }
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    fn rollback(self, mut error: StorageError) -> StorageError {
        for path in self.files {
            error = cleanup_error(&path, error);
        }
        for path in self.directories.into_iter().rev() {
            match fs::remove_dir(&path) {
                Ok(()) => {}
                Err(cleanup)
                    if matches!(
                        cleanup.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                    ) => {}
                Err(cleanup) => error = removal_error(&path, error, cleanup),
            }
        }
        error
    }
}

fn digest_hex(digest: [u8; 32]) -> String {
    use std::fmt::Write as _;

    let mut hex = String::with_capacity(64);
    for byte in digest {
        write!(hex, "{byte:02x}").expect("writing to String");
    }
    hex
}

fn recording_name(digest: [u8; 32]) -> String {
    format!("{}.wav", digest_hex(digest))
}

fn verified_media(
    entry: &MediaEntry,
    path: &Path,
    probe: &mut impl FnMut(&Path) -> Result<SourceInfo, StorageError>,
) -> Result<SourceInfo, StorageError> {
    let verified = probe(path)?;
    if verified.path() != path || !entry.matches(&verified) {
        return Err(StorageError::RecordingChanged(path.to_owned()));
    }
    Ok(verified)
}

pub fn collect_media(
    source: &Path,
    media_dir: &Path,
    canceled: &AtomicBool,
) -> Result<PathBuf, StorageError> {
    fs::create_dir_all(media_dir)?;
    let mut input = File::open(source)?;
    let temp = media_dir.join(format!(".collect-{}.tmp", std::process::id()));
    let mut output = File::create_new(&temp)?;
    let mut buffer = vec![0; COPY_BUFFER_BYTES];
    let copied = hash_copy(&mut input, &mut output, &mut buffer, canceled).and_then(|result| {
        output.sync_all()?;
        Ok(result)
    });
    drop(output);
    let result = copied.and_then(|(length, digest)| {
        let stem = source
            .file_stem()
            .ok_or_else(|| StorageError::PathEncoding(source.to_owned()))?;
        let stem = collected_name_part(stem);
        let ext = source
            .extension()
            .map_or(Cow::Borrowed("wav"), collected_name_part);
        let prefix = u64::from_be_bytes(digest[..8].try_into().expect("eight hash bytes"));
        let hex = format!("{prefix:016x}");
        for suffix in [&hex[..8], hex.as_str()] {
            check_canceled(canceled)?;
            let destination = media_dir.join(format!("{stem}-{suffix}.{ext}"));
            match fs::symlink_metadata(&destination) {
                Ok(_) => {
                    if hash_matches(&destination, length, digest, &mut buffer, canceled)? {
                        check_canceled(canceled)?;
                        fs::remove_file(&temp)?;
                        return Ok(destination);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    fs::rename(&temp, &destination)?;
                    return Ok(destination);
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(StorageError::Invalid(
            "a different file already uses this media name",
        ))
    });
    result.map_err(|error| cleanup_error(&temp, error))
}

fn collected_name_part(part: &OsStr) -> Cow<'_, str> {
    let part = part.to_string_lossy();
    let reserved = ['/', '\\', ':', '\0'];
    if part.contains(reserved) {
        Cow::Owned(part.replace(reserved, "_"))
    } else {
        part
    }
}

fn check_canceled(canceled: &AtomicBool) -> Result<(), StorageError> {
    if canceled.load(Ordering::Relaxed) {
        Err(StorageError::Canceled)
    } else {
        Ok(())
    }
}

fn hash_matches(
    path: &Path,
    length: u64,
    digest: [u8; 32],
    buffer: &mut [u8],
    canceled: &AtomicBool,
) -> Result<bool, StorageError> {
    let before = path.symlink_metadata()?;
    if !before.is_file() || before.len() != length {
        return Ok(false);
    }
    let mut input = File::open(path)?;
    let actual = hash_copy(&mut input, &mut io::sink(), buffer, canceled)?;
    let after = path.symlink_metadata()?;
    Ok(actual == (length, digest)
        && after.is_file()
        && after.len() == length
        && after.modified()? == before.modified()?)
}

fn hash_copy(
    input: &mut File,
    output: &mut impl Write,
    buffer: &mut [u8],
    canceled: &AtomicBool,
) -> Result<(u64, [u8; 32]), StorageError> {
    let mut hash = Sha256::new();
    let mut len = 0;
    loop {
        check_canceled(canceled)?;
        let count = input.read(buffer)?;
        if count == 0 {
            return Ok((len, hash.finalize().into()));
        }
        let chunk = &buffer[..count];
        output.write_all(chunk)?;
        hash.update(chunk);
        len += count as u64;
    }
}

#[cfg(test)]
mod tests;
