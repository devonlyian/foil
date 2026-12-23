//! Isolated stereo plug-in hosting. Every operation, including `Drop`, can block and belongs on
//! a control or chain worker, never on the audio callback. No plug-in code runs in the parent.

use std::{collections::HashSet, slice, sync::Arc};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use foil_project::session::routing::{AuKey, PluginKey};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[cfg(target_os = "macos")]
#[path = "plugin/process.rs"]
mod platform;
#[cfg(not(target_os = "macos"))]
#[path = "plugin/unsupported.rs"]
mod platform;

#[cfg(feature = "test-support")]
pub use platform::set_test_host_executable;
pub use platform::{Cancellation, run_host};
use platform::{Connection, EditorConnection};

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
}

impl UnitSpec {
    pub fn new(key: PluginKey, state: Arc<[u8]>) -> Self {
        Self { key, state }
    }

    fn wire(&self) -> Result<UnitWire, Error> {
        let PluginKey::AudioUnit { component, version } = &self.key else {
            return Err(Error::Unavailable);
        };
        Ok(UnitWire {
            description: (*component).into(),
            version: *version,
            state: encode_state(&self.state)?,
        })
    }
}

#[derive(Serialize)]
struct UnitWire {
    description: ComponentDescription,
    version: u32,
    state: String,
}

fn encode_state(bytes: &[u8]) -> Result<String, Error> {
    if bytes.len() > MAX_STATE_BYTES {
        return Err(Error::Invalid("Audio Unit document state is too large"));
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

#[derive(Clone, Copy, Debug, Serialize)]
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
            return Err(Error::Invalid(
                "invalid Audio Unit rate or render block size",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct UnitInfo {
    pub latency_seconds: f64,
    pub tail_seconds: f64,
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

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[non_exhaustive]
pub struct FactoryPreset {
    pub number: i64,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ParameterInfo {
    pub address: u64,
    pub name: String,
    pub unit: String,
    pub unit_id: u32,
    pub minimum: f32,
    pub maximum: f32,
    pub step: Option<f32>,
    pub writable: bool,
    pub value: Option<f32>,
}

#[derive(Clone, Debug)]
pub struct StateEvent {
    pub unit: usize,
    pub state: Arc<[u8]>,
    pub timing: UnitInfo,
}

#[derive(Deserialize)]
struct StateEventWire {
    unit: usize,
    state: String,
    timing: UnitInfo,
}

/// Musical context at the first frame of the next PCM block. Set it again when tempo, meter, or
/// transport changes; otherwise the host advances the beat position from the anchor frame.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Transport {
    pub anchor_frame: u64,
    pub tempo_bpm: f64,
    pub beat: f64,
    pub bar_start_beat: f64,
    pub numerator: u32,
    pub denominator: u32,
    pub moving: bool,
    pub recording: bool,
    pub cycle: Option<(f64, f64)>,
    pub changed: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Audio Units are unavailable on this platform")]
    Unavailable,
    #[error("Audio Unit not installed: {0}")]
    Missing(String),
    #[error("Audio Unit version mismatch: {0}")]
    VersionMismatch(String),
    #[error("Audio Unit is awaiting authorization: {0}")]
    AwaitingAuthorization(String),
    #[error("Audio Unit host did not respond within 10 seconds")]
    Timeout,
    #[error("Audio Unit host crashed: {0}")]
    Crash(String),
    #[error("Audio Unit host cancelled")]
    Cancelled,
    #[error("Audio Unit host disconnected: {0}")]
    Disconnected(String),
    #[error("Audio Unit host I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("Invalid Audio Unit host protocol: {0}")]
    Protocol(&'static str),
    #[error("{0}")]
    Invalid(&'static str),
    #[error("Audio Unit failed: {detail}")]
    Unit { unit: Option<usize>, detail: String },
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
    let mut connection = Connection::spawn(0, cancel, false)?;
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
                detail: "Invalid Audio Unit description, version, or state".into(),
            });
        }
        instrument |= unit.key.is_instrument();
    }
    if instrument && units.len() != 1 {
        return Err(Error::Invalid(
            "An Audio Unit instrument must be prepared on its own",
        ));
    }
    Ok(instrument)
}

fn probe_inner(
    unit: &UnitSpec,
    config: ChainConfig,
    cancel: Option<&Cancellation>,
) -> Result<UnitInfo, Error> {
    config.validate()?;
    let instrument = validate_units(slice::from_ref(unit))?;
    let mut connection = Connection::spawn(0, cancel, instrument)?;
    let info: UnitInfo = connection.request(
        "probe",
        Preparation {
            config,
            units: vec![unit.wire()?],
        },
    )?;
    info.validate()?;
    connection.close()?;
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

pub struct ChainWorker {
    mode: WorkerMode,
    connection: Connection,
    editor: Option<ChainEditor>,
    units: Vec<UnitInfo>,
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
        let mut connection = Connection::spawn(config.max_frames, cancel, instrument)?;
        let infos: Vec<UnitInfo> = connection.request(
            "prepare",
            Preparation {
                config,
                units: units.iter().map(UnitSpec::wire).collect::<Result<_, _>>()?,
            },
        )?;
        if infos.len() != units.len() {
            return Err(Error::Protocol("unit count changed during preparation"));
        }
        for info in &infos {
            info.validate()?;
        }
        let editor = connection
            .take_editor()
            .ok_or(Error::Protocol("missing editor socket"))?;
        Ok(Self {
            mode: if instrument {
                WorkerMode::Instrument
            } else {
                WorkerMode::Effects
            },
            connection,
            editor: Some(ChainEditor { connection: editor }),
            units: infos,
            max_frames: config.max_frames,
            generation: None,
            sequence: None,
        })
    }

    pub fn units(&self) -> &[UnitInfo] {
        &self.units
    }

    pub fn process(
        &mut self,
        generation: u64,
        sequence: u64,
        first_frame: u64,
        input: &[f32],
        output: &mut [f32],
    ) -> Result<(), Error> {
        if !matches!(self.mode, WorkerMode::Effects) {
            return Err(Error::Invalid(
                "PCM input requires an Audio Unit effect chain",
            ));
        }
        let block = self.block(generation, sequence, first_frame, output.len())?;
        if input.len() != output.len() || input.iter().any(|sample| !sample.is_finite()) {
            return Err(Error::Invalid(
                "invalid interleaved stereo Audio Unit block",
            ));
        }
        self.generation = Some(generation);
        self.sequence = Some(sequence);
        self.connection.pcm(block, input, output)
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
                "MIDI input requires a renderable Audio Unit instrument",
            ));
        }
        let block = self.block(generation, sequence, first_frame, output.len())?;
        let result = self.connection.midi(block, events, output);
        // Only local event validation returns Invalid; the host has not seen that block.
        if !matches!(result, Err(Error::Invalid(_))) {
            self.mode = WorkerMode::InstrumentRendering;
            self.generation = Some(generation);
            self.sequence = Some(sequence);
        }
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
            return Err(Error::Invalid(
                "invalid interleaved stereo Audio Unit block",
            ));
        }
        let frames = (samples / 2) as u32;
        if first_frame > EXACT_FRAME_LIMIT - u64::from(frames)
            || self.generation.is_some_and(|current| current != generation)
            || self.sequence.is_some_and(|previous| sequence <= previous)
        {
            return Err(Error::Invalid(
                "invalid Audio Unit block position or generation",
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
        self.connection
            .request::<(), _>("reset", json!({ "generation": generation }))?;
        self.generation = Some(generation);
        self.sequence = None;
        Ok(())
    }

    pub fn set_transport(&mut self, transport: Option<Transport>) -> Result<(), Error> {
        if transport.is_some_and(|context| {
            context.anchor_frame > EXACT_FRAME_LIMIT
                || !context.tempo_bpm.is_finite()
                || context.tempo_bpm <= 0.
                || !context.beat.is_finite()
                || !context.bar_start_beat.is_finite()
                || context.numerator == 0
                || !context.denominator.is_power_of_two()
                || context.cycle.is_some_and(|(start, end)| {
                    !start.is_finite() || !end.is_finite() || end <= start
                })
        }) {
            return Err(Error::Invalid("invalid Audio Unit musical context"));
        }
        self.connection.request("transport", transport)
    }

    pub(crate) fn adopt(&mut self, lifetime: &Cancellation) -> Result<(), Error> {
        let editor = self
            .editor
            .as_ref()
            .ok_or(Error::Protocol("missing editor socket"))?;
        self.connection.adopt(&editor.connection, lifetime)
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
        self.editor()?
            .connection
            .request("parameter", json!({ "unit": unit }))
    }

    /// Set a writable parameter in its reported unit and return the value read back from the AU.
    pub fn set_parameter(&mut self, unit: usize, address: u64, value: f32) -> Result<f32, Error> {
        if !value.is_finite() {
            return Err(Error::Invalid("Audio Unit parameter must be finite"));
        }
        self.editor()?.connection.request(
            "parameter",
            json!({ "unit": unit, "address": address, "value": value }),
        )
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
                "Audio Unit factory preset number must be nonnegative",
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
                "Factory presets require an Audio Unit instrument that has not rendered",
            ));
        }
        self.mode = WorkerMode::InstrumentPresets;
        self.editor()
    }

    pub fn state(&mut self, unit: usize) -> Result<Arc<[u8]>, Error> {
        let state: String = self
            .editor()?
            .connection
            .request("state", json!({ "unit": unit }))?;
        decode_state(&state)
    }

    pub fn set_state(&mut self, unit: usize, state: &[u8]) -> Result<UnitInfo, Error> {
        let info = self.editor()?.set_state(unit, state)?;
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
            editor
                .connection
                .request::<(), _>("editor", json!({"action": "finish"}))?;
        }
        self.connection.close()
    }

    #[cfg(all(target_os = "macos", feature = "test-support"))]
    pub fn kill_host_for_test(&mut self) -> Result<(), Error> {
        self.connection.kill_for_test()
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EditorPanel {
    Pending,
    Open,
    Closed,
}

pub(crate) struct ChainEditor {
    connection: EditorConnection,
}

impl ChainEditor {
    fn factory_presets(&mut self) -> Result<Vec<FactoryPreset>, Error> {
        let presets: Vec<FactoryPreset> = self
            .connection
            .request("factory_presets", json!({ "unit": 0 }))?;
        let mut numbers = HashSet::with_capacity(presets.len());
        if presets
            .iter()
            .any(|preset| preset.number < 0 || !numbers.insert(preset.number))
        {
            return Err(Error::Protocol("invalid Audio Unit factory preset number"));
        }
        Ok(presets)
    }

    fn select_factory_preset(&mut self, number: i64) -> Result<Arc<[u8]>, Error> {
        let state: String = self.connection.request(
            "select_factory_preset",
            json!({ "unit": 0, "number": number }),
        )?;
        if state.len() > MAX_PRESET_STATE_BYTES.div_ceil(3) * 4 {
            return Err(Error::Protocol("oversized Audio Unit factory preset state"));
        }
        let state = decode_state(&state)?;
        if state.is_empty() || state.len() > MAX_PRESET_STATE_BYTES {
            return Err(Error::Protocol("invalid Audio Unit factory preset state"));
        }
        Ok(state)
    }

    pub(crate) fn set_state(&mut self, unit: usize, state: &[u8]) -> Result<UnitInfo, Error> {
        let info: UnitInfo = self.connection.request(
            "state",
            json!({ "unit": unit, "state": encode_state(state)? }),
        )?;
        info.validate()?;
        Ok(info)
    }

    pub(crate) fn open_editor(&mut self, unit: usize) -> Result<(), Error> {
        self.connection
            .request("editor", json!({ "unit": unit, "action": "open" }))
    }

    pub(crate) fn panel(&mut self, unit: usize) -> Result<EditorPanel, Error> {
        self.connection
            .request("editor", json!({ "unit": unit, "action": "status" }))
    }

    pub(crate) fn close_editor(&mut self, unit: usize) -> Result<(), Error> {
        self.connection
            .request("editor", json!({ "unit": unit, "action": "close" }))
    }

    pub(crate) fn flush(&mut self) -> Result<(), Error> {
        self.connection
            .request("editor", json!({ "action": "flush" }))
    }

    pub(crate) fn next_state_event(&mut self) -> Result<Option<StateEvent>, Error> {
        let event: Option<StateEventWire> = self
            .connection
            .request("editor", json!({ "action": "next" }))?;
        event
            .map(|event| {
                event.timing.validate()?;
                Ok(StateEvent {
                    unit: event.unit,
                    state: decode_state(&event.state)?,
                    timing: event.timing,
                })
            })
            .transpose()
    }
}
