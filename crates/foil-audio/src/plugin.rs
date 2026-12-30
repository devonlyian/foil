//! Isolated stereo plug-in hosting. Every operation, including `Drop`, can block and belongs on
//! a control or chain worker, never on the audio callback. No plug-in code runs in the parent.

use std::{collections::HashSet, ops::Range, slice, sync::Arc};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use foil_project::session::routing::{AuKey, ParameterValues, PluginKey, PluginState};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;

mod clap;
#[cfg(any(target_os = "macos", windows))]
mod host;
mod library;
mod loopback;
mod process;
mod protocol;
mod stream;
mod vst3;

pub use clap::run_clap_host;
pub use library::{
    BundleProblem, Catalogue, PluginKind, ScanMode, catalogue, configure_cache, supported,
};
use library::{FileFormat, FileUnit};
#[cfg(feature = "test-support")]
pub use library::{scan_count_for_test, set_test_search_paths};
#[cfg(feature = "test-support")]
pub use process::set_test_host_executable;
pub use process::{Cancellation, run_host};
use process::{Connection, EditorConnection, HostKind};
pub(crate) use protocol::MAX_PARAMETER_EVENTS;
pub use vst3::run_vst3_host;

const NO_HOST: Error = Error::Invalid("A built-in effect has no plug-in host.");
const MAX_CONTROL_BYTES: usize = 64 * 1024 * 1024;
const MAX_STATE_BYTES: usize = MAX_CONTROL_BYTES / 4 * 3 - 1024;
const MAX_PRESET_STATE_BYTES: usize = 32 * 1024 * 1024;
const MAX_FRAMES: u32 = 65_536;
const EXACT_FRAME_LIMIT: u64 = 1 << 53;

#[derive(Clone, Copy, Serialize, Deserialize)]
struct ComponentDescription {
    component_type: u32,
    subtype: u32,
    manufacturer: u32,
}

impl From<AuKey> for ComponentDescription {
    fn from(key: AuKey) -> Self {
        Self {
            component_type: key.component_type,
            subtype: key.subtype,
            manufacturer: key.manufacturer,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginInfo {
    pub key: PluginKey,
    pub name: String,
    pub maker: String,
    /// Registration metadata; only `probe` confirms the actual bus formats at a given rate.
    pub stereo: bool,
}

#[derive(Deserialize)]
struct ComponentWire {
    description: ComponentDescription,
    name: String,
    manufacturer_name: String,
    version: u32,
    stereo: bool,
}

impl From<ComponentWire> for PluginInfo {
    fn from(wire: ComponentWire) -> Self {
        let ComponentDescription {
            component_type,
            subtype,
            manufacturer,
        } = wire.description;
        Self {
            key: PluginKey::AudioUnit {
                component: AuKey::new(component_type, subtype, manufacturer),
                version: wire.version,
            },
            name: wire.name,
            maker: wire.manufacturer_name,
            stereo: wire.stereo,
        }
    }
}

#[derive(Clone, Debug)]
pub struct UnitSpec {
    key: PluginKey,
    state: Arc<[u8]>,
    own: ParameterValues,
    driven: Arc<[u64]>,
    sidechain: bool,
}

impl UnitSpec {
    pub fn new(key: PluginKey, state: Arc<[u8]>) -> Self {
        Self {
            key,
            state,
            own: Arc::default(),
            driven: Arc::default(),
            sidechain: false,
        }
    }

    /// Lets the unit hear a sidechain. Only the first unit of a chain can.
    pub fn keyed(self) -> Self {
        Self {
            sidechain: true,
            ..self
        }
    }

    /// Lets blocks move these parameters. See [`ChainWorker::drive`].
    pub fn driven(self, driven: Arc<[u64]>) -> Self {
        Self { driven, ..self }
    }

    pub(crate) fn driven_addresses(&self) -> Arc<[u64]> {
        Arc::clone(&self.driven)
    }

    fn wire(&self, cancel: Option<&Cancellation>) -> Result<UnitWire, Error> {
        let settings = SettingsWire {
            state: encode_state(&self.state)?,
            own: self.own.to_vec(),
        };
        let driven = self.driven.to_vec();
        let sidechain = self.sidechain;
        Ok(match &self.key {
            PluginKey::BuiltIn(_) => return Err(NO_HOST),
            PluginKey::AudioUnit { component, version } => UnitWire::AudioUnit {
                description: (*component).into(),
                version: *version,
                settings,
                driven,
                sidechain,
            },
            PluginKey::Clap { id, instrument, .. } => UnitWire::File(FileUnit::find(
                FileFormat::Clap,
                id.as_ref().into(),
                *instrument,
                sidechain,
                settings,
                driven,
                cancel,
            )?),
            PluginKey::Vst3 {
                class, instrument, ..
            } => UnitWire::File(FileUnit::find(
                FileFormat::Vst3,
                class.to_string(),
                *instrument,
                sidechain,
                settings,
                driven,
                cancel,
            )?),
        })
    }
}

impl From<&PluginState> for UnitSpec {
    fn from(unit: &PluginState) -> Self {
        Self {
            own: Arc::clone(unit.own()),
            sidechain: unit.sidechain().is_some(),
            ..Self::new(unit.key().clone(), Arc::clone(unit.state()))
        }
    }
}

/// Saved settings in Base64, and the values to set after restoring them.
#[derive(Serialize, Deserialize)]
struct SettingsWire {
    state: String,
    own: Vec<(u64, f64)>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum UnitWire {
    AudioUnit {
        description: ComponentDescription,
        version: u32,
        #[serde(flatten)]
        settings: SettingsWire,
        driven: Vec<u64>,
        sidechain: bool,
    },
    File(FileUnit),
}

fn encode_state(bytes: &[u8]) -> Result<String, Error> {
    if bytes.len() > MAX_STATE_BYTES {
        return Err(Error::Invalid("Plug-in document state is too large"));
    }
    Ok(STANDARD.encode(bytes))
}

fn decode_state(bytes: &str) -> Result<Arc<[u8]>, Error> {
    if bytes.len() > MAX_STATE_BYTES.div_ceil(3) * 4 {
        return Err(Error::Protocol("oversized document state"));
    }
    STANDARD
        .decode(bytes)
        .ok()
        .filter(|state| state.len() <= MAX_STATE_BYTES)
        .map(Arc::from)
        .ok_or(Error::Protocol("invalid document state"))
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct ChainConfig {
    rate_hz: u32,
    max_frames: u32,
    offline: bool,
}

impl ChainConfig {
    pub const fn new(rate_hz: u32, max_frames: u32, offline: bool) -> Self {
        Self {
            rate_hz,
            max_frames,
            offline,
        }
    }

    fn validate(self) -> Result<(), Error> {
        if self.rate_hz == 0 || !(1..=MAX_FRAMES).contains(&self.max_frames) {
            return Err(Error::Invalid("invalid plug-in rate or render block size"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UnitInfo {
    pub latency_seconds: f64,
    pub tail_seconds: f64,
    /// The installed version of a CLAP plug-in, which may differ from the saved one.
    #[serde(default)]
    pub version: Option<String>,
    /// Parameters the chain was prepared to move that the plug-in does not have or not let move.
    #[serde(default)]
    pub missing: Vec<u64>,
    /// Whether the plug-in has an input that a sidechain can feed.
    #[serde(default)]
    pub sidechain: bool,
}

impl UnitInfo {
    fn validate(&self) -> Result<(), Error> {
        if [self.latency_seconds, self.tail_seconds]
            .into_iter()
            .any(|seconds| !seconds.is_finite() || seconds < 0.)
        {
            return Err(Error::Protocol("invalid latency or tail time"));
        }
        Ok(())
    }
}

/// A three-byte MIDI 1.0 event at a sample offset within one instrument block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct InstrumentEvent {
    pub offset: u32,
    pub message: crate::MidiMessage,
}

impl InstrumentEvent {
    pub fn new(offset: u32, message: crate::MidiMessage) -> Self {
        Self { offset, message }
    }
}

/// A parameter value in the plug-in's own unit, at a sample offset within the next block.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct ParameterEvent {
    pub unit: usize,
    pub offset: u32,
    pub address: u64,
    pub value: f64,
}

impl ParameterEvent {
    pub const fn new(unit: usize, offset: u32, address: u64, value: f64) -> Self {
        Self {
            unit,
            offset,
            address,
            value,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[non_exhaustive]
pub struct FactoryPreset {
    pub number: i64,
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ParameterInfo {
    pub address: u64,
    pub name: String,
    /// Where the plug-in files the parameter, from the outside in. Empty at the top.
    pub group: String,
    pub unit: String,
    pub unit_id: u32,
    pub minimum: f64,
    pub maximum: f64,
    pub step: Option<f64>,
    pub writable: bool,
    /// Whether it may change inside an audio block.
    pub automatable: bool,
    pub value: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct StateEvent {
    pub unit: usize,
    pub state: Arc<[u8]>,
    /// What the driven parameters are without the values from the blocks.
    pub own: ParameterValues,
    pub timing: UnitInfo,
}

#[derive(Deserialize)]
struct StateEventWire {
    unit: usize,
    #[serde(flatten)]
    settings: SettingsWire,
    timing: UnitInfo,
}

/// Musical context at the first frame of the next PCM block, read from the song's tempo map. It holds
/// until the next one, so set it again wherever tempo, meter, or transport changes; otherwise the
/// host advances the position from the anchor frame at `tempo_bpm`.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Transport {
    /// The PCM block frame the other positions describe.
    pub anchor_frame: u64,
    /// The song position at the anchor, in samples.
    pub timeline_frame: u64,
    pub tempo_bpm: f64,
    /// The song position at the anchor, in quarter notes.
    pub beat: f64,
    /// Where the anchor's bar began, in quarter notes.
    pub bar_start_beat: f64,
    /// The anchor's bar, counted from zero.
    pub bar_number: u64,
    /// Samples from the anchor to the first whole quarter note at or after it.
    pub next_beat_frames: u32,
    pub numerator: u32,
    pub denominator: u32,
    pub moving: bool,
    pub recording: bool,
    /// The loop in quarter notes.
    pub cycle: Option<(f64, f64)>,
    /// The same loop in song samples.
    pub cycle_frames: Option<(u64, u64)>,
    pub changed: bool,
}

/// Where a block starts in the song.
#[cfg(any(target_os = "macos", windows))]
#[derive(Clone, Copy, Debug)]
struct Position {
    frame: u64,
    beat: f64,
    bar_start_beat: f64,
    bar_number: u64,
}

impl Transport {
    /// Whether every host can be told this context.
    fn is_valid(&self) -> bool {
        self.anchor_frame <= EXACT_FRAME_LIMIT
            && self.timeline_frame <= EXACT_FRAME_LIMIT
            && self.bar_number <= EXACT_FRAME_LIMIT
            && self.tempo_bpm.is_finite()
            && self.tempo_bpm > 0.
            && self.beat.is_finite()
            && self.bar_start_beat.is_finite()
            && self.numerator > 0
            && self.denominator.is_power_of_two()
            && self.cycle.is_some() == self.cycle_frames.is_some()
            && self
                .cycle
                .is_none_or(|(start, end)| start.is_finite() && end.is_finite() && start < end)
            && self
                .cycle_frames
                .is_none_or(|(start, end)| start < end && end <= EXACT_FRAME_LIMIT)
    }

    #[cfg(any(target_os = "macos", windows))]
    fn position(&self, block: Block, rate_hz: f64) -> Option<Position> {
        let frames_per_beat = rate_hz * 60. / self.tempo_bpm;
        let moved = if self.moving {
            block.first_frame.saturating_sub(self.anchor_frame)
        } else {
            0
        };
        let beat = self.beat + moved as f64 / frames_per_beat;
        if !beat.is_finite() || !frames_per_beat.is_finite() || frames_per_beat <= 0. {
            return None;
        }
        let bar_beats = f64::from(self.numerator) * 4. / f64::from(self.denominator);
        let bars = ((beat - self.bar_start_beat) / bar_beats).floor();
        Some(Position {
            frame: self.timeline_frame.saturating_add(moved),
            beat,
            bar_start_beat: self.bar_start_beat + bars * bar_beats,
            bar_number: self.bar_number.saturating_add(bars as u64),
        })
    }
}

/// What the Audio Unit host's musical context and transport blocks report.
#[cfg(all(feature = "test-support", target_os = "macos"))]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AudioUnitPosition {
    pub tempo_bpm: f64,
    pub numerator: f64,
    pub denominator: i64,
    pub beat: f64,
    pub next_beat_frames: i64,
    pub bar_start_beat: f64,
    pub sample_position: f64,
    pub cycle_start_beat: f64,
    pub cycle_end_beat: f64,
}

/// Sends `transport` over the Audio Unit wire and asks the native host's blocks about the block
/// that starts at `first_frame`.
#[cfg(all(feature = "test-support", target_os = "macos"))]
pub fn audio_unit_position(
    transport: Transport,
    rate_hz: f64,
    first_frame: u64,
) -> Option<AudioUnitPosition> {
    let json = serde_json::to_vec(&transport).ok()?;
    process::probe_transport(&json, rate_hz, first_frame)
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Audio Units are unavailable on this platform")]
    Unavailable,
    #[error("Plug-in not installed: {0}")]
    Missing(String),
    #[error("Plug-in version mismatch: {0}")]
    VersionMismatch(String),
    #[error("Plug-in is awaiting authorization: {0}")]
    AwaitingAuthorization(String),
    #[error("Plug-in host did not respond within 10 seconds")]
    Timeout,
    #[error("Plug-in host crashed: {0}")]
    Crash(String),
    #[error("Plug-in host cancelled")]
    Cancelled,
    #[error("Plug-in host disconnected: {0}")]
    Disconnected(String),
    #[error("Plug-in host I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("Invalid plug-in host protocol: {0}")]
    Protocol(&'static str),
    #[error("{0}")]
    Invalid(&'static str),
    #[error("Plug-in failed: {detail}")]
    Unit { unit: Option<usize>, detail: String },
}

impl Error {
    /// A host numbers its own units from zero; `first` is the first one's place in the chain.
    fn in_chain(self, first: usize) -> Self {
        match self {
            Self::Unit {
                unit: Some(unit),
                detail,
            } => Self::Unit {
                unit: Some(first + unit),
                detail,
            },
            other => other,
        }
    }
}

pub fn enumerate() -> Result<Vec<PluginInfo>, Error> {
    enumerate_inner("enumerate", None)
}

pub fn enumerate_cancellable(cancel: &Cancellation) -> Result<Vec<PluginInfo>, Error> {
    enumerate_inner("enumerate", Some(cancel))
}

pub fn enumerate_instruments_cancellable(cancel: &Cancellation) -> Result<Vec<PluginInfo>, Error> {
    enumerate_inner("enumerate_instruments", Some(cancel))
}

fn enumerate_inner(
    op: &'static str,
    cancel: Option<&Cancellation>,
) -> Result<Vec<PluginInfo>, Error> {
    let mut connection = Connection::spawn(HostKind::AudioUnit, 0, cancel, false, false)?;
    let components: Vec<ComponentWire> = connection.request(op, ())?;
    connection.close()?;
    Ok(components.into_iter().map(PluginInfo::from).collect())
}

pub fn probe(unit: &UnitSpec, config: ChainConfig) -> Result<UnitInfo, Error> {
    probe_inner(unit, config, None)
}

pub fn probe_cancellable(
    unit: &UnitSpec,
    config: ChainConfig,
    cancel: &Cancellation,
) -> Result<UnitInfo, Error> {
    probe_inner(unit, config, Some(cancel))
}

#[derive(Serialize)]
struct Preparation {
    config: ChainConfig,
    units: Vec<UnitWire>,
}

fn validate_units(units: &[UnitSpec]) -> Result<bool, Error> {
    let mut instrument = false;
    for (index, unit) in units.iter().enumerate() {
        if !unit.key.is_valid() {
            return Err(Error::Unit {
                unit: Some(index),
                detail: "Invalid plug-in description, version, or state".into(),
            });
        }
        instrument |= unit.key.is_instrument();
    }
    if instrument && units.len() != 1 {
        return Err(Error::Invalid(
            "A plug-in instrument must be prepared on its own",
        ));
    }
    if units.iter().skip(1).any(|unit| unit.sidechain) {
        return Err(Error::Invalid(
            "Only the first plug-in of a chain can take a sidechain.",
        ));
    }
    if instrument && units.iter().any(|unit| unit.sidechain) {
        return Err(Error::Invalid(
            "A plug-in instrument cannot take a sidechain.",
        ));
    }
    Ok(instrument)
}

fn require_sidechain(spec: &UnitSpec, info: &UnitInfo) -> Result<(), Error> {
    if spec.sidechain && !info.sidechain {
        return Err(Error::Invalid("This plug-in has no sidechain input."));
    }
    Ok(())
}

fn probe_inner(
    unit: &UnitSpec,
    config: ChainConfig,
    cancel: Option<&Cancellation>,
) -> Result<UnitInfo, Error> {
    config.validate()?;
    let instrument = validate_units(slice::from_ref(unit))?;
    let preparation = Preparation {
        config,
        units: vec![unit.wire(cancel)?],
    };
    let host = HostKind::of(&unit.key).ok_or(NO_HOST)?;
    let mut connection = Connection::spawn(host, 0, cancel, instrument, false)?;
    let info: UnitInfo = connection.request("probe", preparation)?;
    info.validate()?;
    connection.close()?;
    require_sidechain(unit, &info)?;
    Ok(info)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Block {
    generation: u64,
    sequence: u64,
    first_frame: u64,
    frames: u32,
}

enum WorkerMode {
    Effects,
    Instrument,
    InstrumentRendering,
    InstrumentPresets,
}

/// Neighbouring units of one format, which share a host process.
struct Segment {
    connection: Connection,
    units: Range<usize>,
}

pub struct ChainWorker {
    mode: WorkerMode,
    segments: Vec<Segment>,
    /// The signal between two segments. Empty when one process renders the whole chain.
    between: Vec<f32>,
    editor: Option<ChainEditor>,
    units: Vec<UnitInfo>,
    parameters: Vec<ParameterEvent>,
    max_frames: u32,
    generation: Option<u64>,
    sequence: Option<u64>,
}

impl ChainWorker {
    pub fn prepare(units: &[UnitSpec], config: ChainConfig) -> Result<Self, Error> {
        Self::prepare_inner(units, config, None)
    }

    pub fn prepare_cancellable(
        units: &[UnitSpec],
        config: ChainConfig,
        cancel: &Cancellation,
    ) -> Result<Self, Error> {
        Self::prepare_inner(units, config, Some(cancel))
    }

    fn prepare_inner(
        units: &[UnitSpec],
        config: ChainConfig,
        cancel: Option<&Cancellation>,
    ) -> Result<Self, Error> {
        config.validate()?;
        let instrument = validate_units(units)?;
        let mut segments = Vec::new();
        let mut editors = Vec::new();
        let mut infos = Vec::with_capacity(units.len());
        for group in units.chunk_by(|a, b| HostKind::of(&a.key) == HostKind::of(&b.key)) {
            let range = infos.len()..infos.len() + group.len();
            let preparation = Preparation {
                config,
                units: group
                    .iter()
                    .map(|unit| unit.wire(cancel))
                    .collect::<Result<_, _>>()?,
            };
            let host = HostKind::of(&group[0].key).ok_or(NO_HOST)?;
            let keyed = group[0].sidechain;
            let mut connection =
                Connection::spawn(host, config.max_frames, cancel, instrument, keyed)?;
            let prepared: Vec<UnitInfo> = connection
                .request("prepare", preparation)
                .map_err(|error| error.in_chain(range.start))?;
            if prepared.len() != group.len() {
                return Err(Error::Protocol("unit count changed during preparation"));
            }
            for info in &prepared {
                info.validate()?;
            }
            require_sidechain(&group[0], &prepared[0])?;
            infos.extend(prepared);
            editors.push(EditorSegment {
                connection: connection
                    .take_editor()
                    .ok_or(Error::Protocol("missing editor socket"))?,
                units: range.clone(),
            });
            segments.push(Segment {
                connection,
                units: range,
            });
        }
        let between = if segments.len() > 1 {
            vec![0.; config.max_frames as usize * 2]
        } else {
            Vec::new()
        };
        Ok(Self {
            mode: if instrument {
                WorkerMode::Instrument
            } else {
                WorkerMode::Effects
            },
            segments,
            between,
            editor: Some(ChainEditor { segments: editors }),
            units: infos,
            parameters: Vec::new(),
            max_frames: config.max_frames,
            generation: None,
            sequence: None,
        })
    }

    /// Whether the first unit hears a sidechain.
    pub(crate) fn keyed(&self) -> bool {
        self.segments
            .first()
            .is_some_and(|segment| segment.connection.is_keyed())
    }

    pub fn units(&self) -> &[UnitInfo] {
        &self.units
    }

    /// Sets the values that change inside the next block, in time order. A value reaches only
    /// parameters that [`Self::drive`] or the preparation named.
    pub fn schedule(&mut self, events: impl IntoIterator<Item = ParameterEvent>) {
        self.parameters.clear();
        self.parameters.extend(events);
    }

    /// Takes the scheduled values, unless they do not fit `block`.
    fn take_parameters(&mut self, block: Block) -> Result<Vec<ParameterEvent>, Error> {
        let mut events = std::mem::take(&mut self.parameters);
        let mut previous = 0;
        let valid = events.iter().all(|event| {
            let ordered = previous <= event.offset && event.offset < block.frames;
            previous = event.offset;
            ordered && event.unit < self.units.len() && event.value.is_finite()
        });
        let counts = |unit| events.iter().filter(|event| event.unit == unit).count();
        if valid
            && (events.len() <= MAX_PARAMETER_EVENTS
                || (0..self.units.len()).all(|unit| counts(unit) <= MAX_PARAMETER_EVENTS))
        {
            return Ok(events);
        }
        events.clear();
        self.parameters = events;
        Err(Error::Invalid("invalid plug-in parameter values"))
    }

    pub fn process(
        &mut self,
        generation: u64,
        sequence: u64,
        first_frame: u64,
        input: &[f32],
        side: Option<&[f32]>,
        output: &mut [f32],
    ) -> Result<(), Error> {
        if !matches!(self.mode, WorkerMode::Effects) {
            return Err(Error::Invalid("PCM input requires a plug-in effect chain"));
        }
        let block = self.block(generation, sequence, first_frame, output.len())?;
        if input.len() != output.len() || input.iter().any(|sample| !sample.is_finite()) {
            return Err(Error::Invalid("invalid interleaved stereo plug-in block"));
        }
        if side.is_some_and(|side| {
            side.len() != input.len() || side.iter().any(|sample| !sample.is_finite())
        }) {
            return Err(Error::Invalid("invalid plug-in sidechain block"));
        }
        let mut parameters = self.take_parameters(block)?;
        self.generation = Some(generation);
        self.sequence = Some(sequence);
        for (index, segment) in self.segments.iter_mut().enumerate() {
            let input = if index == 0 {
                input
            } else {
                let between = &mut self.between[..output.len()];
                between.copy_from_slice(output);
                between
            };
            // A keyed unit is the first of the chain.
            let side = side.filter(|_| index == 0);
            segment
                .connection
                .parameters(block, segment.units.clone(), &parameters)
                .and_then(|()| segment.connection.pcm(block, input, side, output))
                .map_err(|error| error.in_chain(segment.units.start))?;
        }
        parameters.clear();
        self.parameters = parameters;
        Ok(())
    }

    /// Render an instrument block, including tails when `events` is empty.
    pub fn process_instrument(
        &mut self,
        generation: u64,
        sequence: u64,
        first_frame: u64,
        events: &[InstrumentEvent],
        output: &mut [f32],
    ) -> Result<(), Error> {
        if !matches!(
            self.mode,
            WorkerMode::Instrument | WorkerMode::InstrumentRendering
        ) {
            return Err(Error::Invalid(
                "MIDI input requires a renderable plug-in instrument",
            ));
        }
        let block = self.block(generation, sequence, first_frame, output.len())?;
        protocol::validate_midi(block, events)?;
        let mut parameters = self.take_parameters(block)?;
        // `validate_units` allows an instrument only on its own.
        let connection = &mut self.segments[0].connection;
        let result = connection
            .parameters(block, 0..1, &parameters)
            .and_then(|()| connection.midi(block, events, output));
        parameters.clear();
        self.parameters = parameters;
        self.mode = WorkerMode::InstrumentRendering;
        self.generation = Some(generation);
        self.sequence = Some(sequence);
        result
    }

    fn block(
        &self,
        generation: u64,
        sequence: u64,
        first_frame: u64,
        samples: usize,
    ) -> Result<Block, Error> {
        if samples == 0 || !samples.is_multiple_of(2) || samples / 2 > self.max_frames as usize {
            return Err(Error::Invalid("invalid interleaved stereo plug-in block"));
        }
        let frames = (samples / 2) as u32;
        if first_frame > EXACT_FRAME_LIMIT - u64::from(frames)
            || self.generation.is_some_and(|current| current != generation)
            || self.sequence.is_some_and(|previous| sequence <= previous)
        {
            return Err(Error::Invalid(
                "invalid plug-in block position or generation",
            ));
        }
        Ok(Block {
            generation,
            sequence,
            first_frame,
            frames,
        })
    }

    pub fn reset(&mut self, generation: u64) -> Result<(), Error> {
        for segment in &mut self.segments {
            segment
                .connection
                .request::<(), _>("reset", json!({ "generation": generation }))
                .map_err(|error| error.in_chain(segment.units.start))?;
        }
        self.generation = Some(generation);
        self.sequence = None;
        Ok(())
    }

    pub fn set_transport(&mut self, transport: Option<Transport>) -> Result<(), Error> {
        if transport.is_some_and(|context| !context.is_valid()) {
            return Err(Error::Invalid("invalid plug-in musical context"));
        }
        for segment in &mut self.segments {
            segment
                .connection
                .request::<(), _>("transport", transport)
                .map_err(|error| error.in_chain(segment.units.start))?;
        }
        Ok(())
    }

    pub(crate) fn adopt(&mut self, lifetime: &Cancellation) -> Result<(), Error> {
        let editor = self
            .editor
            .as_ref()
            .ok_or(Error::Protocol("missing editor socket"))?;
        for (segment, editor) in self.segments.iter_mut().zip(&editor.segments) {
            segment.connection.adopt(&editor.connection, lifetime)?;
        }
        Ok(())
    }

    pub(crate) fn take_editor(&mut self) -> Option<ChainEditor> {
        self.editor.take()
    }

    fn editor(&mut self) -> Result<&mut ChainEditor, Error> {
        self.editor
            .as_mut()
            .ok_or(Error::Protocol("editor is owned by a separate worker"))
    }

    pub fn parameters(&mut self, unit: usize) -> Result<Vec<ParameterInfo>, Error> {
        self.editor()?.parameters(unit)
    }

    /// Set a writable parameter in its reported unit and return the value read back from it.
    pub fn set_parameter(&mut self, unit: usize, address: u64, value: f64) -> Result<f64, Error> {
        if !value.is_finite() {
            return Err(Error::Invalid("Plug-in parameter must be finite"));
        }
        self.editor()?.request(unit, |unit| {
            (
                "parameter",
                json!({ "unit": unit, "address": address, "value": value }),
            )
        })
    }

    /// Chooses which parameters of a unit the blocks move, and returns those it cannot move. A
    /// parameter keeps its own value aside while it is driven and takes it back afterwards.
    pub fn drive(&mut self, unit: usize, addresses: &[u64]) -> Result<Vec<u64>, Error> {
        self.editor()?.drive(unit, addresses)
    }

    /// List factory presets on a temporary instrument worker that has not rendered.
    /// This worker cannot be used for rendering after requesting presets.
    pub fn factory_presets(&mut self) -> Result<Vec<FactoryPreset>, Error> {
        self.preset_editor()?.factory_presets()
    }

    /// Apply a factory preset on a temporary instrument worker and capture its document state.
    /// Restore the returned bytes in a separate worker to render the preset.
    pub fn select_factory_preset(&mut self, number: i64) -> Result<Arc<[u8]>, Error> {
        if number < 0 {
            return Err(Error::Invalid(
                "Plug-in factory preset number must be nonnegative",
            ));
        }
        self.preset_editor()?.select_factory_preset(number)
    }

    fn preset_editor(&mut self) -> Result<&mut ChainEditor, Error> {
        if !matches!(
            self.mode,
            WorkerMode::Instrument | WorkerMode::InstrumentPresets
        ) || self.editor.is_none()
        {
            return Err(Error::Invalid(
                "Factory presets require a plug-in instrument that has not rendered",
            ));
        }
        self.mode = WorkerMode::InstrumentPresets;
        self.editor()
    }

    pub fn state(&mut self, unit: usize) -> Result<Arc<[u8]>, Error> {
        let state: String = self
            .editor()?
            .request(unit, |unit| ("state", json!({ "unit": unit })))?;
        decode_state(&state)
    }

    pub fn set_state(&mut self, unit: usize, state: &[u8]) -> Result<UnitInfo, Error> {
        let info = self.editor()?.set_state(unit, state, &[])?;
        *self
            .units
            .get_mut(unit)
            .ok_or(Error::Protocol("unknown unit"))? = info.clone();
        Ok(info)
    }

    /// Request an editor window; poll `editor_is_open` for completion.
    pub fn open_editor(&mut self, unit: usize) -> Result<(), Error> {
        self.editor()?.open_editor(unit)
    }

    pub fn editor_is_open(&mut self, unit: usize) -> Result<bool, Error> {
        Ok(self.editor()?.panel(unit)? == EditorPanel::Open)
    }

    pub fn close_editor(&mut self, unit: usize) -> Result<(), Error> {
        self.editor()?.close_editor(unit)
    }

    /// Finish pending gestures before saving, changing revisions, exporting, or closing the host.
    /// Consume the resulting edits with `next_state_event` before continuing the operation.
    pub fn flush_editor_state(&mut self) -> Result<(), Error> {
        self.editor()?.flush()
    }

    pub fn next_state_event(&mut self) -> Result<Option<StateEvent>, Error> {
        let event = self.editor()?.next_state_event()?;
        if let Some(event) = &event {
            *self
                .units
                .get_mut(event.unit)
                .ok_or(Error::Protocol("unknown unit in editor event"))? = event.timing.clone();
        }
        Ok(event)
    }

    /// Close the plug-in windows and reap the host. If an editor has unapplied edits, drain them
    /// with `next_state_event` before retrying; the connection remains available on that error.
    pub fn close(&mut self) -> Result<(), Error> {
        if let Some(editor) = &mut self.editor {
            editor.request_all(|| ("editor", json!({ "action": "finish" })))?;
        }
        let mut result = Ok(());
        for segment in &mut self.segments {
            result = result.and(segment.connection.close());
        }
        result
    }

    #[cfg(feature = "test-support")]
    pub fn kill_host_for_test(&mut self) -> Result<(), Error> {
        self.segments
            .iter_mut()
            .try_for_each(|segment| segment.connection.kill_for_test())
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EditorPanel {
    Pending,
    Open,
    Closed,
}

struct EditorSegment {
    connection: EditorConnection,
    units: Range<usize>,
}

pub(crate) struct ChainEditor {
    segments: Vec<EditorSegment>,
}

impl ChainEditor {
    /// Sends `message` to the host of `unit`, which it gives that host's own number.
    fn request<T: DeserializeOwned, P: Serialize>(
        &mut self,
        unit: usize,
        message: impl FnOnce(usize) -> (&'static str, P),
    ) -> Result<T, Error> {
        let segment = self
            .segments
            .iter_mut()
            .find(|segment| segment.units.contains(&unit))
            .ok_or(Error::Invalid("unknown unit"))?;
        let (op, args) = message(unit - segment.units.start);
        segment
            .connection
            .request(op, args)
            .map_err(|error| error.in_chain(segment.units.start))
    }

    /// Reaches every host even if one fails, then reports the first failure.
    fn request_all<P: Serialize>(
        &mut self,
        message: impl Fn() -> (&'static str, P),
    ) -> Result<(), Error> {
        let mut result = Ok(());
        for segment in &mut self.segments {
            let (op, args) = message();
            result = result.and(
                segment
                    .connection
                    .request(op, args)
                    .map_err(|error| error.in_chain(segment.units.start)),
            );
        }
        result
    }

    fn factory_presets(&mut self) -> Result<Vec<FactoryPreset>, Error> {
        let presets: Vec<FactoryPreset> =
            self.request(0, |unit| ("factory_presets", json!({ "unit": unit })))?;
        let mut numbers = HashSet::with_capacity(presets.len());
        if presets
            .iter()
            .any(|preset| preset.number < 0 || !numbers.insert(preset.number))
        {
            return Err(Error::Protocol("invalid plug-in factory preset number"));
        }
        Ok(presets)
    }

    fn select_factory_preset(&mut self, number: i64) -> Result<Arc<[u8]>, Error> {
        let state: String = self.request(0, |unit| {
            (
                "select_factory_preset",
                json!({ "unit": unit, "number": number }),
            )
        })?;
        if state.len() > MAX_PRESET_STATE_BYTES.div_ceil(3) * 4 {
            return Err(Error::Protocol("oversized plug-in factory preset state"));
        }
        let state = decode_state(&state)?;
        if state.is_empty() || state.len() > MAX_PRESET_STATE_BYTES {
            return Err(Error::Protocol("invalid plug-in factory preset state"));
        }
        Ok(state)
    }

    pub(crate) fn parameters(&mut self, unit: usize) -> Result<Vec<ParameterInfo>, Error> {
        self.request(unit, |unit| ("parameter", json!({ "unit": unit })))
    }

    pub(crate) fn drive(&mut self, unit: usize, addresses: &[u64]) -> Result<Vec<u64>, Error> {
        self.request(unit, |unit| {
            (
                "automation",
                json!({ "unit": unit, "addresses": addresses }),
            )
        })
    }

    pub(crate) fn set_state(
        &mut self,
        unit: usize,
        state: &[u8],
        own: &[(u64, f64)],
    ) -> Result<UnitInfo, Error> {
        let state = encode_state(state)?;
        let info: UnitInfo = self.request(unit, |unit| {
            ("state", json!({ "unit": unit, "state": state, "own": own }))
        })?;
        info.validate()?;
        Ok(info)
    }

    pub(crate) fn open_editor(&mut self, unit: usize) -> Result<(), Error> {
        self.panel_request(unit, "open")
    }

    pub(crate) fn panel(&mut self, unit: usize) -> Result<EditorPanel, Error> {
        self.panel_request(unit, "status")
    }

    pub(crate) fn close_editor(&mut self, unit: usize) -> Result<(), Error> {
        self.panel_request(unit, "close")
    }

    pub(crate) fn flush(&mut self) -> Result<(), Error> {
        self.request_all(|| ("editor", json!({ "action": "flush" })))
    }

    fn panel_request<T: DeserializeOwned>(
        &mut self,
        unit: usize,
        action: &'static str,
    ) -> Result<T, Error> {
        self.request(unit, |unit| {
            ("editor", json!({ "unit": unit, "action": action }))
        })
    }

    pub(crate) fn next_state_event(&mut self) -> Result<Option<StateEvent>, Error> {
        for segment in &mut self.segments {
            let event: Option<StateEventWire> = segment
                .connection
                .request("editor", json!({ "action": "next" }))
                .map_err(|error| error.in_chain(segment.units.start))?;
            if let Some(event) = event {
                event.timing.validate()?;
                if event.unit >= segment.units.len() {
                    return Err(Error::Protocol("unknown unit in editor event"));
                }
                return Ok(Some(StateEvent {
                    unit: segment.units.start + event.unit,
                    state: decode_state(&event.settings.state)?,
                    own: event.settings.own.into(),
                    timing: event.timing,
                }));
            }
        }
        Ok(None)
    }
}

#[test]
fn built_ins_are_supported_without_probing_a_host() {
    for effect in foil_project::session::effects::BuiltInEffect::ALL {
        let unit = UnitSpec::from(&effect.unit());
        assert!(supported(&unit.key));
        assert!(matches!(
            probe(&unit, ChainConfig::new(48_000, 256, false)),
            Err(Error::Invalid("A built-in effect has no plug-in host."))
        ));
    }
}
