//! Disk-streamed stereo playback, mixing, offline WAV export and analysis, and output device control.

mod analysis;
mod audition;
#[cfg(feature = "test-support")]
mod callback_allocator;
mod device;
mod engine;
mod export;
mod instrument;
pub mod live;
mod mastering;
mod midi;
mod monitor;
mod piano;
pub mod plugin;
mod preview;
mod print;
mod project;
mod range_render;
pub mod recording;
mod reference;
mod render;
mod routing;
mod streaming;
mod tempo;

use std::{error::Error, ops::Range, sync::Arc};

use foil_project::{session::automation::Envelope, time::TempoMap};

pub use cpal::DeviceId;

pub use analysis::{AnalysisError, AnalysisJob, AnalysisReport, AnalysisRun, ChannelAnalysis};
pub use audition::{
    AuditionCache, AuditionError, AuditionJob, AuditionPair, AuditionRate, AuditionReport,
    AuditionSide, AuditionState, AuditionStatus,
};
pub use mastering::{MasteringJob, MasteringMatch};

#[cfg(feature = "test-support")]
pub use callback_allocator::CallbackAllocator;
pub use device::{
    BufferChoice, BufferSupport, DeviceCatalog, DeviceConfig, DeviceRecord, OutputChoice,
    OutputConfig, OutputSelectionError, SampleFormat, default_output, resolve_output,
};
#[cfg(any(test, feature = "test-support"))]
pub use engine::ManualOutput;
pub use engine::{AudioEngine, EngineStatus, MonitoringMode, PlaybackState};
pub use export::{
    EXPORT_RATES_HZ, ExportDepth, ExportError, ExportJob, ExportJournal, ExportRange, ExportRun,
    ExportSettings, ExportSummary, LeftoverExport, MAX_STEMS,
};
pub use midi::{MidiInputRoute, MidiInputSource, MidiMessage, MidiPort};
pub use monitor::EffectMonitor;
pub use preview::{PreviewPhase, PreviewStatus};
pub use print::{PrintError, PrintJob, PrintedFiles};
pub use project::{pcm_format, probe_wav, probe_wav_timing};
pub use recording::{
    FrameSchedule, InputAccess, InputAccessError, InputChoice, InputConfig, InputMeter, InputRoute,
    InputSelectionError, InputSetup, RecordSchedule, RecordingDestination, RecordingEnd,
    RecordingId, RecordingPhase, RecordingPlan, RecordingResult, RecordingStatus, TrackInput,
    request_input_access, resolve_input,
};
pub use reference::{ReferenceAudio, ReferenceAudioError};
pub use render::{MeterBallistics, MeterFrame, MeterReading, MeterSide, peak_db};
pub use routing::{
    ChainStatus, EffectFailureKind, EffectSlotState, EffectSlotStatus, HostTurnaround,
    ParameterList, PluginEditorState,
};
pub use tempo::{TempoError, TempoJob, TempoOperation};

pub use foil_dsp::beats::BeatEstimate;
pub use foil_project::time::TICKS_PER_SECOND;
pub const MAX_TRACKS: usize = foil_project::session::MAX_SOURCE_TRACKS;
pub const MAX_BUSES: usize =
    foil_project::session::routing::MAX_GROUPS + foil_project::session::routing::MAX_FX_RETURNS;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StructureKey {
    pub origin: u64,
    pub structure_revision: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct MediaKey {
    pub id: u64,
    pub fingerprint: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SourceChannels {
    Mono,
    Stereo,
}

/// A clip's range is absolute and half-open.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ClipPlan {
    pub id: u64,
    pub range_ticks: Range<u64>,
    /// Overlapping WAV clips of one track play by `(layer, range start, id)`, the greatest on top.
    pub layer: u64,
    pub source: ClipSource,
    pub fades: FadePlan,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct FadePlan {
    pub in_ticks: u64,
    pub out_ticks: u64,
    /// The incoming clip's ID, then the parts of the outgoing crossfade before and after the end
    /// of this clip.
    pub crossfade: Option<(u64, [u64; 2])>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ClipSource {
    Wav {
        media: MediaKey,
        channels: SourceChannels,
        source_start_ticks: u64,
        source_duration_ticks: u64,
        /// The source is derived PCM placed on the song timeline, not a file.
        virtual_pcm: bool,
    },
    Midi(Arc<piano::MidiScore>),
}

const INVALID_SOURCE_RANGE: &str = "A WAV clip exceeds its source range.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TrackKind {
    Audio,
    Instrument,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TrackPlan {
    pub id: u64,
    pub kind: TrackKind,
    /// Every overlapping WAV clip sounds; otherwise only the top one does.
    pub play_overlaps: bool,
    /// Sorted by start time; only WAV clips may overlap. Order determines dense clip slots.
    pub clips: Vec<ClipPlan>,
}

impl TrackPlan {
    fn same_layout(old: &[Self], new: &[Self]) -> bool {
        let identity = |track: &Self| (track.id, track.kind);
        old.iter().map(identity).eq(new.iter().map(identity))
    }

    fn preserves_audio_slots(old: &[Self], new: &[Self]) -> bool {
        old.iter()
            .enumerate()
            .filter(|(_, track)| track.kind == TrackKind::Audio)
            .all(|(slot, old)| {
                new.get(slot)
                    .is_some_and(|new| new.kind == old.kind && new.id == old.id)
            })
    }
}

/// Immutable arrangement input. Track and clip IDs label status; neither is an array index.
#[derive(Clone, Debug)]
pub(crate) struct ProjectPlan {
    pub structure: StructureKey,
    pub tracks: Vec<TrackPlan>,
    pub mix: MixState,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TrackMix {
    pub gain_db: f32,
    pub pan_percent: f32,
    pub audible: bool,
    /// Whether it plays into its output. Its sends do not depend on this.
    pub direct: bool,
}

impl Default for TrackMix {
    fn default() -> Self {
        Self {
            gain_db: 0.0,
            pan_percent: 0.0,
            audible: true,
            direct: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct MasterMix {
    pub gain_db: f32,
    pub balance_percent: f32,
    pub mute: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TrackAutomation {
    pub gain: Option<Envelope>,
    pub pan: Option<Envelope>,
}

impl TrackAutomation {
    fn is_active(&self) -> bool {
        self.gain.is_some() || self.pan.is_some()
    }
}

/// Mix for exactly one structure. Use plan track order and flattened (track, clip) order.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct MixState {
    pub structure: StructureKey,
    pub tracks: Vec<TrackMix>,
    /// Empty when no track reads automation; otherwise indexed by track slot.
    pub automation: Vec<TrackAutomation>,
    /// Empty when no group reads automation; otherwise indexed by bus slot.
    pub bus_automation: Vec<TrackAutomation>,
    pub clip_gains_db: Vec<f32>,
    pub master: MasterMix,
    pub tempo: Option<TempoMap>,
    pub routing: routing::RoutingPlan,
}

impl MixState {
    fn automation_reads(&self, slot: MixSlot) -> bool {
        let entry = match slot {
            MixSlot::TrackGain(i) | MixSlot::TrackPan(i) => self.automation.get(i),
            MixSlot::BusGain(i) | MixSlot::BusPan(i) => self.bus_automation.get(i),
            _ => None,
        };
        entry.is_some_and(|entry| match slot {
            MixSlot::TrackGain(_) | MixSlot::BusGain(_) => entry.gain.is_some(),
            _ => entry.pan.is_some(),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MixSlot {
    TrackGain(usize),
    TrackPan(usize),
    ClipGain(usize),
    SendLevel(usize),
    SendPan(usize),
    BusGain(usize),
    BusPan(usize),
    MasterGain,
    MasterBalance,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LoopRange {
    pub range_ticks: Range<u64>,
    pub minimum_ticks: u64,
}

pub type SourceError = Box<dyn Error + Send + Sync>;

/// Implementations should report the source name/path in errors. Called only by the disk worker.
/// `validate` checks the original fingerprint even on converted cache hits; `open` must also
/// check that the actual opened file matches it, so a path replacement cannot race validation.
pub trait SourceOpener: Send + Sync + 'static {
    fn validate(&self, media: MediaKey) -> Result<(), SourceError>;
    fn open(&self, media: MediaKey, output_hz: u32) -> Result<Box<dyn SourceReader>, SourceError>;
}

pub trait SourceReader: Send {
    /// Output-rate coordinates relative to the original source. Mono is duplicated to both sides.
    /// A short read is valid only at the original's EOF. Corrupt/truncated inputs must error.
    fn read_at(
        &mut self,
        first_output_frame: u64,
        out: &mut [[f32; 2]],
    ) -> Result<usize, SourceError>;

    /// `read_at` that gives up, returning `None`, once `cancelled` holds. Readers
    /// that compute their samples check it between units of work. `None` is not a
    /// failure, and the contents of `out` are then unspecified.
    fn read_cancellable(
        &mut self,
        first_output_frame: u64,
        out: &mut [[f32; 2]],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<usize>, SourceError> {
        if cancelled() {
            return Ok(None);
        }
        self.read_at(first_output_frame, out).map(Some)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("{0}")]
    Plan(&'static str),
    #[error("{0}")]
    Effects(String),
    #[error(transparent)]
    Time(#[from] foil_project::time::TimeError),
    #[error("{count} source tracks are required; Foil supports up to {MAX_TRACKS}")]
    TrackLimit { count: usize },
    #[error("Add a clip to play the project.")]
    Empty,
    #[error("Turn off input monitoring before changing audio track slots.")]
    ArrangementMonitoring,
    #[error("Output is muted. Resume output, then press Play.")]
    PanicLatched,
    #[error(transparent)]
    Output(#[from] OutputSelectionError),
    #[error(transparent)]
    Input(#[from] InputSelectionError),
    #[error("{0}")]
    InputStream(String),
    #[error("Stop recording first.")]
    RecordingBusy,
    #[error("Finish applying the previous recording before starting another.")]
    RecordingResultPending,
    #[error(transparent)]
    RecordingStorage(#[from] recording::RecordingStorageError),
    #[error("Could not snapshot the project before recording: {0}")]
    RecordingSnapshot(foil_project::session::storage::StorageError),
    #[error("Could not start the audio thread: {0}")]
    Thread(#[from] std::io::Error),
    #[error("{0} audio thread stopped unexpectedly")]
    ThreadFailed(&'static str),
}

fn signed_frame_at(ticks: i128, rate_hz: u32) -> i128 {
    (ticks * i128::from(rate_hz) + i128::from(TICKS_PER_SECOND / 2))
        .div_euclid(i128::from(TICKS_PER_SECOND))
}

fn frame_at(ticks: u64, rate_hz: u32) -> u64 {
    signed_frame_at(i128::from(ticks), rate_hz).min(i128::from(u64::MAX)) as u64
}

fn ticks_at(frame: u64, rate_hz: u32) -> u64 {
    let ticks = (u128::from(frame) * u128::from(TICKS_PER_SECOND) + u128::from(rate_hz / 2))
        / u128::from(rate_hz);
    ticks.min(u128::from(u64::MAX)) as u64
}
