use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering::*},
        mpsc::{self, Receiver},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use foil_project::{
    session::{ChannelId, DeviceId, Param, Session, SourceInfo, effects::EffectParameter},
    time::{TempoMap, Time},
};
use rtrb::{Consumer, RingBuffer};

use crate::{
    AudioError, AuditionStatus, ClipPlan, ClipSource, DeviceCatalog, EffectMonitor, InputConfig,
    LoopRange, MAX_TRACKS, MediaKey, MeterFrame, MixSlot, MixState, OutputChoice, OutputConfig,
    ProjectPlan, SourceOpener, StructureKey, TrackPlan, default_output,
    device::{self, DeviceStream, Heartbeat},
    frame_at,
    live::LiveStatus,
    midi::{
        MIDI_QUEUE_CAPACITY, MidiControl, MidiInputRoute, MidiInputSource, MidiMessage, MidiPacket,
        MidiPort, MidiRenderer, enqueue_keyboard,
    },
    preview::{PreviewDisk, PreviewPhase, PreviewRequest, PreviewSource, PreviewStatus},
    project::{self, SessionMix},
    recording::{
        Capture, InputChoice, InputMeter, InputSetup, RecordingId, RecordingPlan, RecordingResult,
        RecordingRun, RecordingStatus, StopCause,
    },
    render::{
        Coefficients, EffectGraphs, Gate, RenderLayout, RenderRecording, RenderSetup, Renderer,
        RoutedMix, Signals,
    },
    resolve_output,
    routing::{
        ChainStatus, CurveTable, EditorAction, EditorControl, EditorTag, EffectFailureKind,
        EffectSlotState, EffectSlotStatus, Fault as FxFault, Insert, ParameterList,
        PluginEditorState, Processing, RoutingPlan, Send as SendRoute, answer,
    },
    streaming::{DiskPipe, DiskPump, Prepared, ReadEnd, ReadRequest, is_prereading, pipes},
    ticks_at,
};

#[cfg(any(test, feature = "test-support"))]
#[path = "manual.rs"]
mod manual;
#[cfg(any(test, feature = "test-support"))]
pub use manual::ManualOutput;

#[path = "engine/audition.rs"]
mod audition;
use audition::AuditionRequest;

#[path = "engine/record.rs"]
mod record;
use record::{InFlight, InputConnection, RecordingRequest};

#[path = "engine/performance.rs"]
mod performance;
pub(crate) use performance::LiveSink;
pub use performance::{LiveCommand, LiveHandle};
use performance::{LiveControl, LivePort};

const CONTROL_INTERVAL: Duration = Duration::from_millis(2);
const METER_CAPACITY: usize = 8;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PlaybackState {
    #[default]
    Stopped,
    Opening,
    Buffering,
    Playing,
    Ended,
    Fault,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EngineStatus {
    pub state: PlaybackState,
    pub epoch: u64,
    pub panic_latched: bool,
    pub audition: Option<AuditionStatus>,
    pub preview: Option<PreviewStatus>,
    /// Invalidates pending file actions even when no preview stream is open.
    pub preview_generation: u64,
    pub structure: Option<StructureKey>,
    pub track_ids: Arc<[u64]>,
    pub bus_ids: Arc<[foil_project::session::ChannelId]>,
    pub effects: Arc<[ChainStatus]>,
    pub effect_slots: Arc<[EffectSlotStatus]>,
    pub plugin_editor_sequence: u64,
    pub effects_latency_frames: u64,
    pub effects_error: Option<Arc<str>>,
    pub monitoring_mode: MonitoringMode,
    pub processing_block_frames: Option<u32>,
    pub low_latency_instruments: bool,
    pub hardware_monitoring_unavailable: Option<Arc<str>>,
    pub position_ticks: u64,
    pub position_frames: Option<u64>,
    pub catalog: Arc<DeviceCatalog>,
    pub input_catalog: Arc<DeviceCatalog>,
    pub selected_input: Option<InputChoice>,
    pub actual_input: Option<InputConfig>,
    pub input_meters: Arc<[InputMeter]>,
    pub monitoring: bool,
    pub monitor_dropped_frames: u64,
    pub monitor_underruns: u64,
    pub recording_losses: u64,
    pub output_timing_estimated: bool,
    pub recording: RecordingStatus,
    pub observed_input_block_frames: Option<u32>,
    pub input_latency: Option<Duration>,
    pub input_timing_estimated: bool,
    pub input_xruns: u64,
    /// Advances on each reported input fault, including repeated failures with the same message.
    pub input_error_serial: u64,
    pub input_last_error: Option<Arc<str>>,
    pub midi_ports: Arc<[MidiPort]>,
    pub midi_input: Option<MidiInputRoute>,
    pub midi_dropped_events: u64,
    pub midi_overflow: bool,
    pub midi_timing_estimated: bool,
    pub midi_last_error: Option<Arc<str>>,
    pub selected: Option<OutputChoice>,
    pub actual: Option<OutputConfig>,
    pub estimated_block_frames: Option<u32>,
    pub observed_block_frames: Option<u32>,
    pub estimated_latency: Option<Duration>,
    pub xruns: u64,
    pub dropouts: u64,
    pub non_finite_samples: u64,
    pub realtime_denied: bool,
    /// Fresh sample peaks and clip events since the previous poll. A clip event can
    /// arrive without levels, and no frame does not imply disconnection.
    pub meters: Option<MeterFrame>,
    pub last_error: Option<Arc<str>>,
    /// Set while Live owns the output.
    pub live: Option<LiveStatus>,
}

impl EngineStatus {
    /// Last consumed output position, or the requested cursor before any frames are rendered.
    pub const fn position(&self) -> Time {
        Time::from_ticks(self.position_ticks)
    }
}

/// The parts of the Live state that are shown as soon as they change.
fn live_notice(status: &EngineStatus) -> Option<impl PartialEq + '_> {
    status.live.as_ref().map(|live| {
        (
            (live.song, live.generation, live.state),
            (live.talk, live.talk_held, live.mic_on, live.vocal_failed),
            (&live.error, &live.input_error, &live.backing_error),
        )
    })
}

fn state_for_gate(gate: Gate, panic: bool, consumed: bool) -> PlaybackState {
    if panic {
        return PlaybackState::Stopped;
    }
    match gate {
        Gate::Stopped => PlaybackState::Stopped,
        Gate::Waiting | Gate::Starved => PlaybackState::Buffering,
        Gate::Running if consumed => PlaybackState::Playing,
        Gate::Running => PlaybackState::Buffering,
        Gate::Ended => PlaybackState::Ended,
        Gate::Fault => PlaybackState::Fault,
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MonitoringMode {
    #[default]
    Standard,
    NativeDirect,
    HardwareDirect,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct MonitoringSettings {
    mode: MonitoringMode,
    process_frames: Option<u32>,
    instruments: bool,
}

impl MonitoringSettings {
    fn effective(self, device_frames: u32) -> MonitoringMode {
        if self.mode == MonitoringMode::NativeDirect && self.block(device_frames) > device_frames {
            MonitoringMode::NativeDirect
        } else {
            MonitoringMode::Standard
        }
    }

    fn block(self, device_frames: u32) -> u32 {
        self.process_frames
            .filter(|&frames| Self::valid_block(device_frames, frames))
            .unwrap_or_else(|| {
                if device_frames <= 2048 {
                    device_frames * 2
                } else {
                    device_frames.min(4096)
                }
            })
    }

    fn valid_block(device_frames: u32, frames: u32) -> bool {
        frames <= 4096
            && device_frames != 0
            && frames.is_multiple_of(device_frames)
            && matches!(frames / device_frames, 1 | 2 | 4 | 8)
    }
}

fn device_block(status: &EngineStatus) -> Option<u32> {
    status
        .observed_block_frames
        .or(status.estimated_block_frames)
        .or_else(|| match status.selected.as_ref()?.buffer {
            crate::BufferChoice::Default => None,
            crate::BufferChoice::Fixed(frames) => Some(frames),
        })
}

#[derive(Default)]
struct FxTelemetry {
    latency: u64,
    chains: Vec<Arc<FxFault>>,
    exclusions: Vec<ChainStatus>,
    error: Option<Arc<str>>,
}

enum InstallMode {
    Stop,
    Edit(Option<LoopRange>),
    Arrangement(Option<LoopRange>),
    RetryEffects,
}

#[derive(Default)]
struct EditorRequests {
    pending: std::collections::VecDeque<EditorAction>,
    serial: u64,
    flush: Option<(u64, Vec<Arc<EditorControl>>)>,
    error: Option<(u64, Arc<str>)>,
}

struct Arrangement {
    opener: Arc<dyn SourceOpener>,
    structure: StructureKey,
    tracks: Vec<TrackPlan>,
    track_ids: Arc<[u64]>,
    media: Arc<HashSet<MediaKey>>,
    end_ticks: u64,
    controls: Arc<Coefficients>,
    routing: Mutex<RoutingPlan>,
    curves: Arc<CurveTable>,
    /// Shared with the plan of a clip edit, which may arrive while the plug-ins still load.
    fx: Arc<Mutex<FxTelemetry>>,
    editor: Arc<Mutex<EditorRequests>>,
    prepared: Mutex<Option<Arc<Prepared>>>,
}

impl Arrangement {
    fn prepare_fx(
        &self,
        rate_hz: u32,
        device_frames: u32,
        settings: MonitoringSettings,
        manual: bool,
        cancel: &crate::plugin::Cancellation,
    ) -> Result<EffectGraphs, String> {
        let quantum = settings.block(device_frames);
        let routing = self
            .routing
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let result = (|| {
            let playback = RoutedMix::prepare(
                &routing,
                &self.curves,
                Processing::live(rate_hz, quantum, manual),
                cancel,
            )?;
            let native_monitor = settings.effective(device_frames) == MonitoringMode::NativeDirect;
            let (native, exclusions) = if native_monitor {
                let (plan, exclusions) =
                    routing.native(rate_hz, device_frames, settings.instruments, cancel)?;
                (
                    RoutedMix::prepare(
                        &plan,
                        &self.curves,
                        Processing::live(rate_hz, device_frames, manual).direct(),
                        cancel,
                    )?,
                    exclusions,
                )
            } else {
                (None, Vec::new())
            };
            Ok::<_, String>((
                EffectGraphs::new(playback, native, native_monitor, settings.instruments)?,
                exclusions,
            ))
        })();
        let mut telemetry = self.fx.lock().unwrap_or_else(|error| error.into_inner());
        if cancel.cancelled() {
            return Err(crate::plugin::Error::Cancelled.to_string());
        }
        match result {
            Ok((graphs, exclusions)) => {
                *telemetry = FxTelemetry {
                    latency: graphs.latency(),
                    exclusions,
                    ..FxTelemetry::default()
                };
                telemetry.chains.extend(graphs.faults());
                Ok(graphs)
            }
            Err(error) => {
                telemetry.error = Some(error.as_str().into());
                Err(error)
            }
        }
    }

    fn effects_empty(&self) -> bool {
        self.routing
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty()
    }

    /// Whether loading ended without a graph. A plug-in that fails alone does not count.
    fn effects_failed(&self) -> bool {
        self.fx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .error
            .is_some()
    }

    fn editors(&self) -> Vec<Arc<EditorControl>> {
        self.fx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .chains
            .iter()
            .filter(|fault| fault.primary)
            .filter_map(|fault| fault.editor.clone())
            .collect()
    }

    fn sync_mirrors(&self, previous: &RoutingPlan, next: &RoutingPlan) -> Result<(), AudioError> {
        let telemetry = self.fx.lock().unwrap_or_else(|error| error.into_inner());
        for (a, b) in changed_states(previous, next) {
            for fault in telemetry.chains.iter().filter(|fault| !fault.primary) {
                let Some(mirror) = fault
                    .editor
                    .as_ref()
                    .filter(|editor| editor.contains(a.device))
                else {
                    continue;
                };
                if let Err(reason) = mirror.submit(EditorAction::Restore(a.device, b.unit.clone()))
                {
                    if !fault.is_instrument_mirror() {
                        return Err(AudioError::Plan(reason));
                    }
                    fault.fail(EffectFailureKind::Render, reason.into());
                }
            }
        }
        Ok(())
    }

    fn latency(&self) -> u64 {
        self.fx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .latency
    }

    fn prepare(&self, rate_hz: u32, wanted: impl Fn() -> bool) -> Option<Arc<Prepared>> {
        if let Some(plan) = self
            .prepared
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .as_ref()
            .filter(|plan| plan.rate_hz == rate_hz)
            .cloned()
        {
            return Some(plan);
        }
        let plan = Arc::new(Prepared::prepare(
            &self.tracks,
            rate_hz,
            self.controls.for_rate(rate_hz),
            wanted,
        )?);
        *self.prepared.lock().unwrap_or_else(|err| err.into_inner()) = Some(Arc::clone(&plan));
        Some(plan)
    }
}

/// The devices whose settings differ, in two plans with the same devices.
fn changed_states<'a>(
    previous: &'a RoutingPlan,
    next: &'a RoutingPlan,
) -> impl Iterator<Item = (&'a Insert, &'a Insert)> {
    previous.devices().zip(next.devices()).filter(|(a, b)| {
        a.unit.key().built_in().is_none()
            && (a.unit.state(), a.unit.own()) != (b.unit.state(), b.unit.own())
    })
}

/// Sends a built-in effect its settings in `routing`, with `overrides` in place of them.
fn publish_effect(
    controls: &Coefficients,
    routing: &RoutingPlan,
    slot: usize,
    overrides: &[(EffectParameter, f32)],
) {
    let Some(insert) = routing.built_ins().nth(slot) else {
        return;
    };
    let mut values: Vec<_> = insert
        .unit
        .own()
        .iter()
        .map(|&(address, value)| (address, value as f32))
        .collect();
    for &(parameter, value) in overrides {
        values[parameter.index()].1 = value;
    }
    controls.publish_effect(slot, &values);
}

/// Gives the loaded plug-ins the settings in `next` that they do not have yet. Returns whether
/// all of them can still take some.
fn restore_states(
    editors: &[Arc<EditorControl>],
    previous: &RoutingPlan,
    next: &RoutingPlan,
) -> bool {
    changed_states(previous, next).all(|(_, insert)| {
        editors
            .iter()
            .find(|editor| editor.contains(insert.device))
            .is_some_and(|editor| {
                editor.already_applied(insert.device, &insert.unit)
                    || editor.restore(insert.device, insert.unit.clone()).is_ok()
            })
    })
}

#[derive(Clone, Default)]
struct Request {
    epoch: u64,
    playing: bool,
    anchor: Anchor,
    plan: Option<Arc<Arrangement>>,
    loop_range: Option<LoopRange>,
    output: Option<Arc<OutputChoice>>,
    output_generation: u64,
    audition: Option<Arc<AuditionRequest>>,
    preview: Option<PreviewRequest>,
    refresh: u64,
    input_refresh: u64,
    input_generation: u64,
    input: Option<Arc<InputSetup>>,
    midi_input: Option<Arc<MidiInputRoute>>,
    midi_serial: u64,
    midi_refresh: u64,
    recording: Option<Arc<RecordingRequest>>,
    monitoring: MonitoringSettings,
    // This plan can replace the clip layout in a compatible stream, even if a
    // later transport request reaches the control thread before the edit does.
    clip_edit: bool,
    reuse_layout_change: bool,
    seamless: bool,
    edit_fault: Option<Arc<str>>,
    /// Live owns the output; the arrangement request above waits, stopped.
    live: Option<Arc<LivePort>>,
}

impl Request {
    fn effective_midi(&self) -> Option<&MidiInputRoute> {
        self.recording
            .as_ref()
            .and_then(|rec| rec.run.midi_route())
            .or(self.midi_input.as_deref())
    }

    fn reuses_structure(&self, old: StructureKey, ids: &[u64]) -> bool {
        self.plan.as_ref().is_some_and(|plan| {
            plan.structure == old
                || plan.structure.origin == old.origin
                    && (self.reuse_layout_change
                        || self.clip_edit && plan.track_ids.as_ref() == ids)
        })
    }
}

#[derive(Clone, Copy, Default)]
struct Anchor {
    ticks: u64,
    // A callback already committing a block when the gate closes can finish publishing it.
    consumed: Option<(u64, u64)>,
}

impl Anchor {
    fn at(ticks: u64) -> Self {
        Self {
            ticks,
            consumed: None,
        }
    }

    fn is_committing(self, signals: &Signals) -> bool {
        self.consumed
            .is_some_and(|(epoch, _)| signals.committing_epoch.load(SeqCst) == epoch)
    }

    fn resolve(self, signals: &Signals) -> u64 {
        self.consumed
            .and_then(|(epoch, limit)| {
                signals
                    .position(epoch)
                    .map(|(frame, hz)| ticks_at(frame, hz).min(limit))
            })
            .unwrap_or(self.ticks)
    }

    fn at_end(self, signals: &Signals, end_ticks: u64) -> bool {
        if let Some((epoch, limit)) = self.consumed
            && let Some((frame, hz)) = signals.position(epoch)
        {
            return limit >= end_ticks && frame >= frame_at(end_ticks, hz);
        }
        self.ticks >= end_ticks
    }

    fn clamp(mut self, end_ticks: u64) -> Self {
        self.ticks = self.ticks.min(end_ticks);
        if let Some((_, limit)) = &mut self.consumed {
            *limit = (*limit).min(end_ticks);
        }
        self
    }
}

struct Client {
    signals: Arc<Signals>,
    latest: Arc<Mutex<EngineStatus>>,
    request: Request,
    mix: MixState,
    live: Option<(MixSlot, f32)>,
    /// The built-in effect that plays settings the project does not have yet.
    effect_preview: Option<usize>,
    /// Kept by device so every new set of controls gets the same taps back.
    monitors: HashMap<DeviceId, Arc<EffectMonitor>>,
    /// Kept by channel for the same reason as `monitors`.
    channel_monitors: HashMap<ChannelId, Arc<EffectMonitor>>,
    layout_generation: u64,
}

impl Client {
    fn new() -> Self {
        Self {
            signals: Arc::new(Signals::default()),
            latest: Arc::default(),
            request: Request::default(),
            mix: MixState::default(),
            live: None,
            effect_preview: None,
            monitors: HashMap::new(),
            channel_monitors: HashMap::new(),
            layout_generation: 0,
        }
    }

    fn cancel_preview(&mut self) {
        self.signals.preview.advance();
        self.request.preview = None;
    }

    fn note_preview(&self) -> Option<&PreviewRequest> {
        self.request
            .preview
            .as_ref()
            .filter(|request| matches!(request.source, PreviewSource::Note { .. }))
    }

    fn position(&self) -> u64 {
        if self.request.audition.is_some() {
            return self.request.anchor.resolve(&self.signals);
        }
        if self.request.recording.is_none()
            && self.signals.state() == (self.request.epoch, Gate::Ended)
        {
            return self.end_ticks();
        }
        self.signals.position(self.request.epoch).map_or_else(
            || self.request.anchor.resolve(&self.signals),
            |(frame, hz)| ticks_at(frame, hz),
        )
    }

    fn close_at_position(&self) -> Anchor {
        self.close_for_change().0
    }

    fn close_for_change(&self) -> (Anchor, Gate) {
        let (epoch, gate) = self.signals.close();
        if self.request.audition.is_some() {
            return (self.request.anchor, gate);
        }
        let anchor = if gate == Gate::Ended && self.request.recording.is_none() {
            // EOF is a rounded output frame. Keep the exact project time across
            // subsequent Stop, loop, structure, and output changes.
            Anchor::at(self.end_ticks())
        } else {
            // Read the claim first: if the writer already released it, the
            // position seqlock below sees the completed publication.
            let committing = epoch != 0 && self.signals.committing_epoch.load(SeqCst) == epoch;
            let position = self.signals.position(epoch);
            if committing || position.is_some() {
                Anchor {
                    ticks: position.map_or_else(
                        || self.request.anchor.resolve(&self.signals),
                        |(frame, hz)| ticks_at(frame, hz),
                    ),
                    consumed: Some((epoch, u64::MAX)),
                }
            } else {
                // An edit or loop change may already be waiting on an older
                // epoch's last block. Keep that claim and any earlier clamp.
                self.request.anchor
            }
        };
        (anchor, gate)
    }

    fn change(&mut self, anchor: Anchor, playing: bool) {
        self.signals.arrangement.store(0, Release);
        self.request.seamless = false;
        self.request.epoch += 1;
        self.request.anchor = anchor;
        self.request.playing = playing && !self.signals.panic.load(Acquire);
        self.request.edit_fault = None;
        let audition = self.request.audition.is_some();
        let held = self.signals.panic.load(Acquire);
        self.signals
            .audition_epoch
            .store(if audition { self.request.epoch } else { 0 }, Release);
        self.signals.request(
            self.request.epoch,
            if self.request.playing || audition && !held {
                Gate::Waiting
            } else {
                Gate::Stopped
            },
        );
    }

    fn end_ticks(&self) -> u64 {
        self.request.plan.as_ref().map_or(0, |plan| plan.end_ticks)
    }

    fn is_playing(&self) -> bool {
        self.request.playing
            && is_prereading(self.signals.state().1)
            && !self.signals.panic.load(Acquire)
    }

    fn set_plan(
        &mut self,
        plan: ProjectPlan,
        opener: Arc<dyn SourceOpener>,
        mode: InstallMode,
    ) -> Result<(), AudioError> {
        let retimed = self.mix.tempo != plan.mix.tempo;
        // A new map needs new clocks, scores and graphs, which a clip edit would keep.
        let mode = match mode {
            InstallMode::Edit(range) if retimed => InstallMode::Arrangement(range),
            mode => mode,
        };
        let same_fx = self.mix.routing.same_graph(&plan.mix.routing);
        let clip_edit = matches!(mode, InstallMode::Edit(_));
        let retry_effects = matches!(mode, InstallMode::RetryEffects);
        let arrangement_edit = matches!(
            mode,
            InstallMode::Arrangement(_) | InstallMode::RetryEffects
        );
        let old = self.request.plan.as_ref();
        if arrangement_edit && !old.is_some_and(|old| old.structure.origin == plan.structure.origin)
        {
            return Err(AudioError::Plan(
                "Arrangement edits require the same project.",
            ));
        }
        if arrangement_edit
            && self.signals.monitor_mask.load() != [0; 2]
            && old.is_some_and(|old| !TrackPlan::preserves_audio_slots(&old.tracks, &plan.tracks))
        {
            return Err(AudioError::ArrangementMonitoring);
        }
        if clip_edit
            && (!same_fx
                || !old.is_some_and(|old| {
                    old.structure.origin == plan.structure.origin
                        && TrackPlan::same_layout(&old.tracks, &plan.tracks)
                        && self.mix.automation == plan.mix.automation
                        && self.mix.bus_automation == plan.mix.bus_automation
                }))
        {
            return Err(AudioError::Plan(
                "Clip edits require the same project and tracks.",
            ));
        }
        if !retry_effects
            && !retimed
            && same_fx
            && old.is_some_and(|old| old.structure == plan.structure)
        {
            return self.sync_mix(&plan.mix, None);
        }
        let (end_ticks, media) = validate_plan(&plan)?;
        let mut loop_range = match mode {
            InstallMode::Stop | InstallMode::RetryEffects => self.request.loop_range.clone(),
            InstallMode::Edit(range) | InstallMode::Arrangement(range) => range,
        };
        if end_ticks == 0 {
            loop_range = None;
        } else if let Some(range) = &mut loop_range
            && !valid_loop(range, end_ticks)
        {
            range.range_ticks = 0..end_ticks;
        }
        let seamless = arrangement_edit
            && self.request.playing
            && self.signals.state() == (self.request.epoch, Gate::Running)
            && !self.signals.panic.load(Acquire)
            && !self.signals.shutdown.load(Acquire);
        self.revert_effect_preview();
        let old = self.request.plan.as_ref();
        let stopped = (!seamless).then(|| self.close_for_change());
        let track_ids: Arc<[u64]> = plan.tracks.iter().map(|track| track.id).collect();
        let controls = match old.filter(|_| clip_edit) {
            Some(old) => old.controls.for_clip_edit(&self.mix, self.live, &plan.mix),
            None => {
                self.layout_generation += 1;
                Coefficients::for_layout(
                    &plan.mix,
                    Arc::new(RenderLayout {
                        id: self.layout_generation,
                        tracks: Arc::clone(&track_ids),
                        buses: plan.mix.routing.buses.iter().map(|bus| bus.id).collect(),
                        ..RenderLayout::default()
                    }),
                    NOMINAL_RATE_HZ,
                )
            }
        };
        self.monitors.retain(|&device, monitor| {
            let kept = plan
                .mix
                .routing
                .built_ins()
                .any(|insert| insert.device == device);
            if !kept {
                monitor.set_enabled(false);
            }
            kept
        });
        for (slot, insert) in plan.mix.routing.built_ins().enumerate() {
            if let Some(monitor) = self.monitors.get(&insert.device) {
                controls.install_monitor(slot, Arc::clone(monitor));
            }
        }
        // Another project may number its tracks like this one.
        let same_project = old.is_some_and(|old| old.structure.origin == plan.structure.origin);
        self.channel_monitors.retain(|&channel, monitor| {
            let kept =
                same_project && controls.install_channel_monitor(channel, Arc::clone(monitor));
            if !kept {
                monitor.set_enabled(false);
            }
            kept
        });
        let curves = old
            .filter(|_| clip_edit)
            .map_or_else(Arc::default, |old| Arc::clone(&old.curves));
        curves.publish(&plan.mix.routing.curves);
        let arrangement = Arc::new(Arrangement {
            opener,
            structure: plan.structure,
            track_ids,
            tracks: plan.tracks,
            media: Arc::new(media),
            end_ticks,
            controls: Arc::new(controls),
            routing: Mutex::new(plan.mix.routing.clone()),
            curves,
            editor: old
                .filter(|_| clip_edit)
                .map_or_else(Arc::default, |old| Arc::clone(&old.editor)),
            fx: old
                .filter(|_| clip_edit)
                .map_or_else(Arc::default, |old| Arc::clone(&old.fx)),
            prepared: Mutex::default(),
        });

        if seamless {
            self.signals
                .arrangement
                .store(arrangement.controls.layout.id, Release);
            // The old final page may have completed while the new plan was built.
            self.signals
                .transition(self.request.epoch, Gate::Ended, Gate::Waiting);
            self.request.seamless = true;
            self.request.reuse_layout_change = true;
            self.request.plan = Some(arrangement);
            self.request.loop_range = loop_range;
            self.request.clip_edit = false;
            self.mix = plan.mix;
            self.live = None;
            return Ok(());
        }

        let (at, old_gate) = stopped.expect("a non-seamless install closes the gate");
        let at = at.clamp(end_ticks);
        let preserves_transport = clip_edit || arrangement_edit;
        let edit_fault = if preserves_transport {
            let latest = self.latest.lock().unwrap_or_else(|err| err.into_inner());
            let error =
                if latest.epoch == self.request.epoch && latest.state == PlaybackState::Fault {
                    latest.last_error.clone()
                } else {
                    None
                };
            error
                .or_else(|| self.request.edit_fault.clone())
                .or_else(|| {
                    (old_gate == Gate::Fault)
                        .then(|| "Playback failed. Check the source and output, then retry.".into())
                })
        } else {
            None
        };
        let keep_playing = preserves_transport
            && self.request.playing
            && is_prereading(old_gate)
            && edit_fault.is_none()
            && !self.signals.panic.load(Acquire)
            && !self.signals.shutdown.load(Acquire)
            && end_ticks != 0
            && (at.is_committing(&self.signals) || at.resolve(&self.signals) < end_ticks);

        self.request.plan = Some(arrangement);
        self.request.loop_range = loop_range;
        self.request.clip_edit = clip_edit;
        self.request.reuse_layout_change = (clip_edit || arrangement_edit)
            && self.request.reuse_layout_change
            || arrangement_edit && keep_playing;
        self.mix = plan.mix;
        self.live = None;
        self.change(at, keep_playing);
        self.request.edit_fault = edit_fault;
        if preserves_transport && old_gate == Gate::Fault {
            self.signals
                .transition(self.request.epoch, Gate::Stopped, Gate::Fault);
        }
        Ok(())
    }

    /// Loads every plug-in of the project again.
    fn reload_effects(&mut self) -> Result<(), AudioError> {
        let Some(plan) = &self.request.plan else {
            return Ok(());
        };
        let reload = ProjectPlan {
            structure: plan.structure,
            tracks: plan.tracks.clone(),
            mix: self.mix.clone(),
        };
        let opener = Arc::clone(&plan.opener);
        self.set_plan(reload, opener, InstallMode::RetryEffects)
    }

    fn sync_mix(&mut self, mix: &MixState, live: Option<(MixSlot, f32)>) -> Result<(), AudioError> {
        let plan = self.request.plan.as_ref().ok_or(AudioError::Empty)?;
        validate_mix(
            mix,
            plan.structure,
            self.mix.tracks.len(),
            self.mix.clip_gains_db.len(),
            live,
        )?;
        let changed_graph = !self.mix.routing.same_graph(&mix.routing);
        // A new map replaces the clocks and scores, even when the devices stay.
        let retimed = self.mix.tempo != mix.tempo;
        if changed_graph || retimed {
            let editors = plan.editors();
            // While the song plays, a plug-in is replaced without a gap instead.
            let is_stopped = !self.request.playing
                && self.request.audition.is_none()
                && self.request.recording.is_none();
            let state_only = self
                .mix
                .routing
                .editor_state_only(&mix.routing, |device, unit| {
                    editors.iter().any(|editor| {
                        editor.already_applied(device, unit)
                            || is_stopped && editor.can_restore(device)
                    })
                });
            if !retimed && state_only && restore_states(&editors, &self.mix.routing, &mix.routing) {
                plan.sync_mirrors(&self.mix.routing, &mix.routing)?;
                plan.routing
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone_from(&mix.routing);
            } else {
                let opener = Arc::clone(&plan.opener);
                let tracks = plan.tracks.clone();
                self.set_plan(
                    ProjectPlan {
                        structure: mix.structure,
                        tracks,
                        mix: mix.clone(),
                    },
                    opener,
                    InstallMode::Arrangement(self.request.loop_range.clone()),
                )?;
                return self.sync_preview(live);
            }
        }
        plan.curves.publish(&mix.routing.curves);
        plan.controls.publish(&self.mix, self.live, mix, live);
        if changed_graph {
            self.mix.routing.clone_from(&mix.routing);
        } else {
            // Built-in effects change their settings and bypass within the same graph.
            let update = |routing: &mut RoutingPlan| {
                for (before, after) in routing.built_ins_mut().zip(mix.routing.built_ins()) {
                    before.bypassed = after.bypassed;
                    before.unit.clone_from(&after.unit);
                }
            };
            update(&mut self.mix.routing);
            update(
                &mut plan
                    .routing
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()),
            );
            for (before, after) in self.mix.routing.buses.iter_mut().zip(&mix.routing.buses) {
                before.mix = after.mix;
            }
            self.mix.routing.sends.copy_from_slice(&mix.routing.sends);
            self.mix.routing.curves.clone_from(&mix.routing.curves);
        }
        if self.mix.tracks != mix.tracks {
            self.mix.tracks.copy_from_slice(&mix.tracks);
        }
        if self.mix.clip_gains_db != mix.clip_gains_db {
            self.mix.clip_gains_db.copy_from_slice(&mix.clip_gains_db);
        }
        self.mix.master = mix.master;
        self.live = live;
        self.revert_effect_preview();
        Ok(())
    }

    fn sync_preview(&mut self, live: Option<(MixSlot, f32)>) -> Result<(), AudioError> {
        let plan = self.request.plan.as_ref().ok_or(AudioError::Empty)?;
        if !live_valid(live, &self.mix) {
            return Err(AudioError::Plan(
                "The live adjustment is outside its supported range.",
            ));
        }
        plan.controls.publish_preview(&self.mix, self.live, live);
        self.live = live;
        self.revert_effect_preview();
        Ok(())
    }

    fn preview_effect(
        &mut self,
        device: DeviceId,
        values: Option<&[(EffectParameter, f32)]>,
    ) -> Result<(), AudioError> {
        let plan = self.request.plan.as_ref().ok_or(AudioError::Empty)?;
        let (slot, insert) = self
            .mix
            .routing
            .built_ins()
            .enumerate()
            .find(|(_, insert)| insert.device == device)
            .ok_or(AudioError::Plan("The effect is not in this project."))?;
        let Some(values) = values else {
            if self.effect_preview == Some(slot) {
                self.revert_effect_preview();
            }
            return Ok(());
        };
        let effect = insert.unit.key().built_in();
        if !values.iter().all(|&(parameter, value)| {
            effect == Some(parameter.effect())
                && !parameter.spec().structural
                && parameter.accepts(value)
        }) {
            return Err(AudioError::Plan(
                "The live adjustment is outside its supported range.",
            ));
        }
        publish_effect(&plan.controls, &self.mix.routing, slot, values);
        // Only one effect plays uncommitted settings at a time.
        if let Some(previous) = self.effect_preview.replace(slot)
            && previous != slot
        {
            publish_effect(&plan.controls, &self.mix.routing, previous, &[]);
        }
        Ok(())
    }

    fn monitor_effect(
        &mut self,
        device: DeviceId,
        enabled: bool,
    ) -> Result<Arc<EffectMonitor>, AudioError> {
        // Turning taps off must work even after the effect has left the project.
        if !enabled && let Some(monitor) = self.monitors.get(&device) {
            monitor.set_enabled(false);
            return Ok(Arc::clone(monitor));
        }
        let plan = self.request.plan.as_ref().ok_or(AudioError::Empty)?;
        let slot = self
            .mix
            .routing
            .built_ins()
            .position(|insert| insert.device == device)
            .ok_or(AudioError::Plan("The effect is not in this project."))?;
        let monitor = Arc::clone(self.monitors.entry(device).or_default());
        monitor.set_enabled(enabled);
        plan.controls.install_monitor(slot, Arc::clone(&monitor));
        Ok(monitor)
    }

    fn monitor_channel(
        &mut self,
        channel: ChannelId,
        enabled: bool,
    ) -> Result<Arc<EffectMonitor>, AudioError> {
        // Turning a tap off must work even after the channel has left the project.
        if !enabled && let Some(monitor) = self.channel_monitors.get(&channel) {
            monitor.set_enabled(false);
            return Ok(Arc::clone(monitor));
        }
        let plan = self.request.plan.as_ref().ok_or(AudioError::Empty)?;
        let monitor = self
            .channel_monitors
            .get(&channel)
            .map_or_else(Arc::default, Arc::clone);
        if !plan
            .controls
            .install_channel_monitor(channel, Arc::clone(&monitor))
        {
            return Err(AudioError::Plan("The channel is not in this project."));
        }
        monitor.set_enabled(enabled);
        self.channel_monitors.insert(channel, Arc::clone(&monitor));
        Ok(monitor)
    }

    fn revert_effect_preview(&mut self) {
        if let Some(slot) = self.effect_preview.take()
            && let Some(plan) = &self.request.plan
        {
            publish_effect(&plan.controls, &self.mix.routing, slot, &[]);
        }
    }

    fn play(&mut self) -> Result<(), AudioError> {
        if self.signals.panic.load(Acquire) {
            return Err(AudioError::PanicLatched);
        }
        let end = self.end_ticks();
        if end == 0 {
            return Err(AudioError::Empty);
        }
        if !self.is_playing() {
            let position = self.close_at_position();
            let at = if position.at_end(&self.signals, end) {
                Anchor::at(0)
            } else {
                position
            };
            self.change(at, true);
        }
        Ok(())
    }

    fn stop(&mut self) {
        let at = self.close_at_position();
        self.request.audition = None;
        self.change(at, false);
    }

    fn seek(&mut self, at_ticks: u64) {
        let playing = self.is_playing();
        self.change(Anchor::at(at_ticks), playing);
    }

    fn set_loop(&mut self, range: Option<LoopRange>) -> Result<(), AudioError> {
        if range
            .as_ref()
            .is_some_and(|range| !valid_loop(range, self.end_ticks()))
        {
            return Err(AudioError::Plan(
                "Loop at least one beat inside the song, or loop the whole song if it is shorter.",
            ));
        }
        if range != self.request.loop_range {
            let playing = self.is_playing();
            let at = self.close_at_position();
            self.request.loop_range = range;
            self.change(at, playing);
        }
        Ok(())
    }

    fn panic_output(&self) {
        self.signals.panic.store(true, Release);
        self.signals.close();
    }

    fn resume_output(&mut self) {
        if self.signals.panic.load(Acquire) {
            self.stop();
            self.signals.panic.store(false, Release);
        }
    }
}

/// The rate of controls that no output has asked for yet. Every output rebuilds the beat grid
/// at its own rate with [`Coefficients::for_rate`].
const NOMINAL_RATE_HZ: u32 = 48_000;

fn loop_at_tempo(
    tempo: &TempoMap,
    range: Option<Range<Time>>,
) -> Result<Option<LoopRange>, AudioError> {
    let Some(range) = range else {
        return Ok(None);
    };
    Ok(Some(LoopRange {
        range_ticks: range.start.ticks()..range.end.ticks(),
        minimum_ticks: tempo
            .minimum_loop_end(range.start)?
            .ticks()
            .saturating_sub(range.start.ticks()),
    }))
}

fn valid_loop(range: &LoopRange, end_ticks: u64) -> bool {
    let duration = range
        .range_ticks
        .end
        .saturating_sub(range.range_ticks.start);
    let whole_song = range.range_ticks.start == 0 && range.range_ticks.end == end_ticks;
    duration != 0
        && range.range_ticks.end <= end_ticks
        && (whole_song || duration >= range.minimum_ticks)
}

fn gain_valid(db: f32) -> bool {
    (-48.0..=6.0).contains(&db)
}
fn validate_preview_gain(db: f32) -> Result<(), AudioError> {
    if (-60.0..=6.0).contains(&db) {
        Ok(())
    } else {
        Err(AudioError::Plan(
            "Preview level must be between −60 and +6 dB.",
        ))
    }
}

fn pan_valid(pan: f32) -> bool {
    (-100.0..=100.0).contains(&pan)
}

fn live_valid(live: Option<(MixSlot, f32)>, mix: &MixState) -> bool {
    live.is_none_or(|(slot, value)| {
        !mix.automation_reads(slot)
            && match slot {
                MixSlot::TrackGain(i) => i < mix.tracks.len() && gain_valid(value),
                MixSlot::TrackPan(i) => i < mix.tracks.len() && pan_valid(value),
                MixSlot::ClipGain(i) => i < mix.clip_gains_db.len() && gain_valid(value),
                MixSlot::SendLevel(i) => {
                    i < mix.routing.sends.len() && SendRoute::level_valid(value)
                }
                MixSlot::SendPan(i) => i < mix.routing.sends.len() && pan_valid(value),
                MixSlot::BusGain(i) => i < mix.routing.buses.len() && gain_valid(value),
                MixSlot::BusPan(i) => i < mix.routing.buses.len() && pan_valid(value),
                MixSlot::MasterGain => gain_valid(value),
                MixSlot::MasterBalance => pan_valid(value),
            }
    })
}

fn validate_mix(
    mix: &MixState,
    structure: StructureKey,
    tracks: usize,
    clips: usize,
    live: Option<(MixSlot, f32)>,
) -> Result<(), AudioError> {
    if mix.structure != structure || mix.tracks.len() != tracks || mix.clip_gains_db.len() != clips
    {
        return Err(AudioError::Plan(
            "Mix slots do not match the current project structure.",
        ));
    }
    for (automation, slots) in [
        (&mix.automation, tracks),
        (&mix.bus_automation, mix.routing.buses.len()),
    ] {
        if !automation.is_empty() && (automation.len() != slots || mix.tempo.is_none()) {
            return Err(AudioError::Plan(
                "Fader automation requires matching mix slots and a tempo map.",
            ));
        }
    }
    if !mix.routing.valid(tracks) {
        return Err(AudioError::Plan("Invalid plug-in or FX routing slots."));
    }
    if !mix.routing.instruments.is_empty() && mix.tempo.is_none() {
        return Err(AudioError::Plan("Plug-in instruments require a tempo map."));
    }
    if !live_valid(live, mix)
        || mix
            .routing
            .buses
            .iter()
            .any(|bus| !gain_valid(bus.mix.gain_db) || !pan_valid(bus.mix.pan_percent))
        || mix
            .routing
            .sends
            .iter()
            .any(|send| !SendRoute::level_valid(send.level_db) || !pan_valid(send.pan))
        || !gain_valid(mix.master.gain_db)
        || !pan_valid(mix.master.balance_percent)
        || mix
            .tracks
            .iter()
            .any(|track| !gain_valid(track.gain_db) || !pan_valid(track.pan_percent))
        || mix.clip_gains_db.iter().any(|&db| !gain_valid(db))
    {
        return Err(AudioError::Plan(
            "Mix contains an invalid gain, pan, or live slot.",
        ));
    }
    Ok(())
}

fn validate_plan(plan: &ProjectPlan) -> Result<(u64, HashSet<MediaKey>), AudioError> {
    if plan.tracks.len() > MAX_TRACKS {
        return Err(AudioError::TrackLimit {
            count: plan.tracks.len(),
        });
    }
    let mut end_ticks = 0;
    let mut tracks = HashSet::new();
    let mut clips = HashSet::new();
    let mut sources = HashSet::new();
    for (slot, track) in plan.tracks.iter().enumerate() {
        if plan
            .mix
            .routing
            .instruments
            .get(slot)
            .is_some_and(Option::is_some)
            && track.kind != crate::TrackKind::Instrument
        {
            return Err(AudioError::Plan("A plug-in instrument has no MIDI track."));
        }
        if !tracks.insert(track.id) {
            return Err(AudioError::Plan("Duplicate source track ID."));
        }
        let by_id: HashMap<u64, &ClipPlan> =
            track.clips.iter().map(|clip| (clip.id, clip)).collect();
        // The fade-in each crossfade gives its incoming clip, which always starts later.
        let mut incoming: HashMap<u64, u64> = HashMap::new();
        let mut previous = 0..0;
        for clip in &track.clips {
            if !clips.insert(clip.id) {
                return Err(AudioError::Plan("Duplicate clip ID."));
            }
            let start = clip.range_ticks.start;
            let end = clip.range_ticks.end;
            let after_previous = match track.kind {
                crate::TrackKind::Audio => previous.start,
                crate::TrackKind::Instrument => previous.end,
            };
            if start >= end || start < after_previous {
                return Err(AudioError::Plan(
                    "Clips must have valid ordered ranges, and only WAV clips may overlap.",
                ));
            }
            match (&clip.source, track.kind) {
                (
                    ClipSource::Wav {
                        media,
                        source_start_ticks,
                        source_duration_ticks,
                        ..
                    },
                    crate::TrackKind::Audio,
                ) => {
                    if source_start_ticks
                        .checked_add(end - start)
                        .is_none_or(|at| at > *source_duration_ticks)
                    {
                        return Err(AudioError::Plan(crate::INVALID_SOURCE_RANGE));
                    }
                    sources.insert(*media);
                    let range_error = AudioError::Plan("Invalid WAV fade or crossfade bounds.");
                    let length = end - start;
                    let fades = clip.fades;
                    let head = incoming.remove(&clip.id);
                    if (head.is_some() && fades.in_ticks != 0)
                        || (fades.crossfade.is_some() && fades.out_ticks != 0)
                    {
                        return Err(range_error);
                    }
                    let tail = fades
                        .crossfade
                        .map_or(fades.out_ticks, |(_, [before, _])| before);
                    if head
                        .unwrap_or(fades.in_ticks)
                        .checked_add(tail)
                        .is_none_or(|sum| sum > length)
                    {
                        return Err(range_error);
                    }
                    if let Some((peer, [before, after])) = fades.crossfade {
                        let has_peer = by_id.get(&peer).is_some_and(|next| {
                            next.range_ticks.start == end
                                && matches!(next.source, ClipSource::Wav { source_start_ticks, .. }
                                    if before <= source_start_ticks)
                        });
                        if !has_peer
                            || (before == 0 && after == 0)
                            || source_start_ticks
                                .checked_add(length)
                                .and_then(|end| end.checked_add(after))
                                .is_none_or(|end| end > *source_duration_ticks)
                            || incoming.insert(peer, after).is_some()
                        {
                            return Err(range_error);
                        }
                    }
                }
                (ClipSource::Midi(_), crate::TrackKind::Instrument)
                    if clip.fades.in_ticks == 0
                        && clip.fades.out_ticks == 0
                        && clip.fades.crossfade.is_none() => {}
                _ => return Err(AudioError::Plan("A clip does not match its source track.")),
            }
            previous = start..end;
            end_ticks = end_ticks.max(end);
        }
    }
    validate_mix(
        &plan.mix,
        plan.structure,
        plan.tracks.len(),
        clips.len(),
        None,
    )?;
    Ok((end_ticks, sources))
}

fn read_request(
    request: &Request,
    arrangement: &Arrangement,
    plan: Arc<Prepared>,
    position_ticks: u64,
) -> ReadRequest {
    let rate_hz = plan.rate_hz;
    if let Some(recording) = &request.recording {
        let schedule = &recording.run.schedule;
        let delay = arrangement.latency();
        return ReadRequest {
            epoch: request.epoch,
            plan,
            routing: None,
            opener: Arc::clone(&arrangement.opener),
            at: schedule.start_frame(),
            loop_range: schedule.loop_range(),
            repeat_short: false,
            end: schedule.stop_frame().map_or(ReadEnd::OpenEnded, |end| {
                ReadEnd::Until(end.saturating_add(delay))
            }),
        };
    }
    let at = frame_at(position_ticks, rate_hz).min(plan.end);
    let mut repeat_short = false;
    let loop_range = request.loop_range.as_ref().and_then(|range| {
        let a = frame_at(range.range_ticks.start, rate_hz);
        let b = frame_at(range.range_ticks.end, rate_hz).min(plan.end);
        repeat_short = b.saturating_sub(a) < crate::streaming::PAGE_FRAMES as u64;
        (a < b).then_some(a..b)
    });
    let end = if arrangement.latency() == 0 {
        ReadEnd::Song
    } else {
        ReadEnd::Until(plan.end.saturating_add(arrangement.latency()))
    };
    ReadRequest {
        epoch: request.epoch,
        plan,
        routing: None,
        opener: Arc::clone(&arrangement.opener),
        at,
        loop_range,
        repeat_short,
        end,
    }
}

struct Mailbox<T> {
    value: Mutex<(T, bool)>,
    changed: Condvar,
}

impl<T: Default> Default for Mailbox<T> {
    fn default() -> Self {
        Self {
            value: Mutex::default(),
            changed: Condvar::new(),
        }
    }
}

impl<T> Mailbox<T> {
    fn publish(&self, write: impl FnOnce(&mut T)) {
        let mut state = self.value.lock().unwrap_or_else(|err| err.into_inner());
        write(&mut state.0);
        state.1 = true;
        self.changed.notify_one();
    }

    fn wake(&self) {
        self.publish(|_| {});
    }

    fn read<R>(&self, read: impl FnOnce(&mut T) -> R) -> R {
        let mut state = self.value.lock().unwrap_or_else(|err| err.into_inner());
        state.1 = false;
        read(&mut state.0)
    }

    fn wait(&self, interval: Option<Duration>) {
        let state = self.value.lock().unwrap_or_else(|err| err.into_inner());
        let clean = |state: &mut (T, bool)| !state.1;
        if let Some(interval) = interval {
            drop(self.changed.wait_timeout_while(state, interval, clean));
        } else {
            drop(self.changed.wait_while(state, clean));
        }
    }
}

enum DiskRead {
    Song(ReadRequest),
    Audition(crate::audition::AuditionRead),
}

#[derive(Default)]
struct DiskUpdate {
    pipe: Option<Option<DiskPipe>>,
    request: Option<Option<DiskRead>>,
    swap: Option<PrepareSwap>,
    fx: Option<PrepareEffects>,
    ready_swap: Option<ReadRequest>,
    retain: Option<Retain>,
    shutdown: bool,
}

type EffectsResult = Arc<Mutex<Option<Result<EffectGraphs, String>>>>;

struct PrepareEffects {
    arrangement: Arc<Arrangement>,
    rate_hz: u32,
    device_frames: u32,
    monitoring: MonitoringSettings,
    manual: bool,
    cancel: crate::plugin::Cancellation,
    result: EffectsResult,
}

impl PrepareEffects {
    fn prepare(self) {
        if self.cancel.cancelled() {
            return;
        }
        let result = self.arrangement.prepare_fx(
            self.rate_hz,
            self.device_frames,
            self.monitoring,
            self.manual,
            &self.cancel,
        );
        *self
            .result
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(result);
    }
}

struct PrepareSwap {
    request: Request,
    arrangement: Arc<Arrangement>,
    previous: Option<Arc<Arrangement>>,
    rate_hz: u32,
    device_frames: u32,
    manual: bool,
    cancel: crate::plugin::Cancellation,
}

impl PrepareSwap {
    fn prepare(self, signals: &Signals) -> Option<ReadRequest> {
        let wanted = || {
            !self.cancel.cancelled()
                && signals.can_read(self.request.epoch)
                && signals.arrangement.load(Acquire) == self.arrangement.controls.layout.id
        };
        if !wanted() {
            return None;
        }
        let plan = self.arrangement.prepare(self.rate_hz, wanted)?;
        let routing = match prepare_fx_change(
            &self.arrangement,
            self.previous.as_deref(),
            self.rate_hz,
            self.device_frames,
            self.request.monitoring,
            self.manual,
            &self.cancel,
        ) {
            Ok(routing) => routing,
            Err(_) => {
                if wanted()
                    && signals
                        .arrangement
                        .compare_exchange(
                            self.arrangement.controls.layout.id,
                            self.previous
                                .as_ref()
                                .map_or(0, |plan| plan.controls.layout.id),
                            AcqRel,
                            Acquire,
                        )
                        .is_ok()
                    && signals.state() == (self.request.epoch, Gate::Waiting)
                {
                    signals.transition(self.request.epoch, Gate::Waiting, Gate::Ended);
                }
                return None;
            }
        };
        wanted().then(|| {
            let mut read = read_request(&self.request, &self.arrangement, plan, 0);
            read.routing = routing;
            read
        })
    }
}

fn prepare_fx_change(
    plan: &Arrangement,
    previous: Option<&Arrangement>,
    rate_hz: u32,
    device_frames: u32,
    settings: MonitoringSettings,
    manual: bool,
    cancel: &crate::plugin::Cancellation,
) -> Result<Option<EffectGraphs>, String> {
    if previous.is_some_and(|old| old.controls.layout.id == plan.controls.layout.id) {
        return Ok(None);
    }
    plan.prepare_fx(rate_hz, device_frames, settings, manual, cancel)
        .map(Some)
}

#[derive(Default)]
struct PrepUpdate {
    swap: Option<PrepareSwap>,
    fx: Option<PrepareEffects>,
    stop: bool,
}

struct Retain {
    origin: u64,
    media: Arc<HashSet<MediaKey>>,
    rate_hz: Option<u32>,
}

type DiskError = Mutex<Option<(u64, String)>>;

impl DiskUpdate {
    fn apply(self, disk: &mut DiskPump) {
        if let Some(pipe) = self.pipe {
            disk.set_pipe(pipe);
        }
        if let Some(retain) = self.retain {
            disk.reconcile(retain.origin, Some(&retain.media), retain.rate_hz);
        }
        match self.request {
            Some(Some(DiskRead::Song(read))) => disk.set_request(Some(read)),
            Some(Some(DiskRead::Audition(read))) => disk.set_audition(read),
            Some(None) => disk.set_request(None),
            None => {}
        }
        if let Some(read) = self.ready_swap {
            disk.reserve(read);
        }
    }
}

fn disk_main(
    signals: Arc<Signals>,
    mailbox: &Mailbox<DiskUpdate>,
    requests: &Mailbox<Request>,
    errors: &DiskError,
    preparation: &Mailbox<PrepUpdate>,
) {
    let mut disk = DiskPump::new(Arc::clone(&signals));
    loop {
        let mut update = mailbox.read(std::mem::take);
        if update.shutdown {
            break;
        }
        if let Some(swap) = update.swap.take() {
            preparation.publish(|update| update.swap = Some(swap));
        }
        if let Some(fx) = update.fx.take() {
            preparation.publish(|update| update.fx = Some(fx));
        }
        update.apply(&mut disk);
        match disk.pump() {
            Ok(true) => continue,
            Ok(false) => {}
            Err((epoch, error)) => {
                if signals.fault(epoch) {
                    *errors.lock().unwrap_or_else(|err| err.into_inner()) = Some((epoch, error));
                    requests.wake();
                }
            }
        }
        // While stopped, only a request can make disk progress. While prereading,
        // the callback recycles pages without issuing a wakeup or taking a lock.
        mailbox.wait(disk.has_read_work().then_some(CONTROL_INTERVAL));
    }
}

/// One engine per audio project. All device operations and disk work run on its own threads.
/// Call `shutdown` on release, then `join` on a background executor to collect cleanup errors.
pub struct AudioEngine {
    client: Client,
    session_mix: Option<SessionMix>,
    tempo: TempoMap,
    next_recording: u64,
    midi_keys: rtrb::Producer<MidiPacket>,
    #[cfg(any(test, feature = "test-support"))]
    manual: Option<manual::Boundary>,
    mailbox: Arc<Mailbox<Request>>,
    notifications: async_channel::Receiver<()>,
    control: Option<JoinHandle<Result<Option<JoinHandle<()>>, AudioError>>>,
}

impl AudioEngine {
    pub fn new() -> Result<Self, AudioError> {
        Self::with_backend(CpalBackend)
    }

    fn with_backend(
        backend: impl OutputBackend + InputBackend + Send + 'static,
    ) -> Result<Self, AudioError> {
        let client = Client::new();
        let mailbox = Arc::new(Mailbox::default());
        let (notify, notifications) = async_channel::bounded(1);
        let signals = Arc::clone(&client.signals);
        let requests = Arc::clone(&mailbox);
        let status = Arc::clone(&client.latest);
        let (midi_keys, midi_input) = RingBuffer::new(MIDI_QUEUE_CAPACITY);
        let control = thread::Builder::new()
            .name("foil-audio-control".into())
            .spawn(move || control_main(backend, signals, requests, status, notify, midi_input))?;
        Ok(Self {
            client,
            session_mix: None,
            tempo: TempoMap::audio(),
            next_recording: 1,
            midi_keys,
            #[cfg(any(test, feature = "test-support"))]
            manual: None,
            mailbox,
            notifications,
            control: Some(control),
        })
    }

    fn publish(&self) {
        self.mailbox
            .publish(|request| request.clone_from(&self.client.request));
    }

    pub fn set_project(&mut self, session: &Session) -> Result<(), AudioError> {
        self.stop_preview();
        self.install_project(session, InstallMode::Stop)
    }

    /// Auditions a checked WAV on the selected output, without moving the song cursor.
    pub fn start_preview(
        &mut self,
        source: SourceInfo,
        looping: bool,
        gain_db: f32,
    ) -> Result<(), AudioError> {
        let rate_hz = self.preview_rate()?;
        validate_preview_gain(gain_db)?;
        Time::from_frames(source.total_frames(), source.rate_hz())?;
        self.start_preview_source(
            PreviewSource::Wav(Arc::new(source)),
            rate_hz,
            looping,
            gain_db,
        );
        Ok(())
    }

    /// Auditions one instrument note without changing the project, playback or MIDI route.
    pub fn preview_note(
        &mut self,
        session: &Session,
        track: ChannelId,
        note: MidiMessage,
        held: bool,
    ) -> Result<u64, AudioError> {
        self.require_no_live()?;
        if self.session_mix.as_ref().is_none_or(|binding| {
            binding.mix.structure != project::structure(session)
                || binding.revision != session.revision()
        }) {
            return Err(AudioError::Plan(
                "The project changed before previewing the note.",
            ));
        }
        let channel = session
            .channel(track)
            .filter(|channel| channel.is_instrument())
            .ok_or(AudioError::Plan(
                "Select an instrument track before previewing a note.",
            ))?;
        if note.status & 0xf0 != 0x90
            || note.data2 == 0
            || MidiMessage::from_bytes(&note.bytes()).is_none()
        {
            return Err(AudioError::Plan("Preview requires a valid MIDI Note On."));
        }
        let rate_hz = self.preview_rate()?;
        if !session.is_audible(track) {
            // A silent note is still the latest preview action, and supersedes any prior source.
            self.client.cancel_preview();
            self.publish();
            return Ok(self.client.signals.preview.generation());
        }
        let unit = channel
            .instrument_device()
            .map(|device| {
                session
                    .plugin_state(device)
                    .cloned()
                    .ok_or(AudioError::Plan("Missing instrument state."))
            })
            .transpose()?;
        Ok(self.start_preview_source(
            PreviewSource::Note {
                track,
                unit,
                note,
                held,
            },
            rate_hz,
            false,
            0.,
        ))
    }

    /// Whether the callback has yet to commit audio for this note generation.
    pub fn note_preview_pending(&self, generation: u64) -> bool {
        self.client.signals.preview.note_preview_pending(generation)
    }

    /// Releases only the matching note preview, leaving any newer preview untouched.
    pub fn stop_note_preview(&mut self, generation: u64) {
        if self
            .client
            .note_preview()
            .is_some_and(|request| request.generation == generation)
        {
            self.stop_preview();
        }
    }

    fn preview_rate(&self) -> Result<u32, AudioError> {
        self.require_no_live()?;
        self.require_no_recording()?;
        let signals = &self.client.signals;
        let request = &self.client.request;
        if signals.panic.load(Acquire) {
            return Err(AudioError::PanicLatched);
        }
        if signals.shutdown.load(Acquire) {
            return Err(AudioError::Plan("The audio output is closing."));
        }
        if request.audition.is_some() {
            return Err(AudioError::Plan(
                "Close the A/B comparison before starting a preview.",
            ));
        }
        if signals.output_generation.load(Acquire) != request.output_generation {
            return Err(AudioError::Plan(
                "Wait for the selected audio output before starting a preview.",
            ));
        }
        let latest = self
            .client
            .latest
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let choice = request
            .output
            .as_deref()
            .or(latest.selected.as_ref())
            .ok_or(AudioError::Plan(
                "Select an audio output before starting a preview.",
            ))?;
        if latest.epoch == request.epoch
            && latest.state == PlaybackState::Fault
            && latest.actual.is_none()
        {
            return Err(AudioError::Plan(
                "Retry the selected audio output before starting a preview.",
            ));
        }
        Ok(resolve_output(&latest.catalog, choice)?.choice.rate_hz)
    }

    fn start_preview_source(
        &mut self,
        source: PreviewSource,
        rate_hz: u32,
        looping: bool,
        gain_db: f32,
    ) -> u64 {
        let gate = &self.client.signals.preview;
        let generation = gate.advance();
        gate.set_gain(gain_db);
        self.client.request.preview = Some(PreviewRequest {
            generation,
            source,
            rate_hz,
            start: Time::ZERO,
            looping,
            playing: true,
        });
        self.publish();
        generation
    }

    /// Moves only the file cursor. Seeking an ended preview does not restart it.
    pub fn seek_preview(&mut self, at: Time) -> Result<(), AudioError> {
        let status = self
            .file_preview_status()
            .ok_or(AudioError::Plan("No file preview is open."))?;
        let request = self
            .client
            .request
            .preview
            .as_mut()
            .ok_or(AudioError::Plan("No file preview is open."))?;
        let PreviewSource::Wav(source) = &request.source else {
            return Err(AudioError::Plan("No file preview is open."));
        };
        let duration = Time::from_frames(source.total_frames(), source.rate_hz())?;
        request.start = at.min(duration);
        request.playing = status.is_active();
        request.generation = self.client.signals.preview.advance();
        self.publish();
        Ok(())
    }

    /// Adjusts the preview output only; the song mix and current file position are unchanged.
    pub fn set_preview(&mut self, looping: bool, gain_db: f32) -> Result<(), AudioError> {
        validate_preview_gain(gain_db)?;
        let status = self
            .file_preview_status()
            .ok_or(AudioError::Plan("No file preview is open."))?;
        let request = self
            .client
            .request
            .preview
            .as_mut()
            .ok_or(AudioError::Plan("No file preview is open."))?;
        let changed = request.looping != looping;
        if changed {
            request.looping = looping;
            request.start = status.position();
            request.playing = status.is_active();
            request.generation = self.client.signals.preview.advance();
        }
        self.client.signals.preview.set_gain(gain_db);
        if changed {
            self.publish();
        }
        Ok(())
    }

    fn file_preview_status(&mut self) -> Option<PreviewStatus> {
        if self.client.note_preview().is_some() {
            return None;
        }
        self.poll().preview
    }

    /// Stops only a file preview, even if a note superseded the browser's last status.
    pub fn stop_file_preview(&mut self) {
        if self.client.request.preview.is_some() && self.client.note_preview().is_none() {
            self.stop_preview();
        }
    }

    pub fn stop_preview(&mut self) {
        if self.client.request.preview.is_some() {
            self.client.cancel_preview();
            self.publish();
        }
    }

    fn cancel_note_preview(&mut self) {
        if self.client.note_preview().is_some() {
            self.stop_preview();
        }
    }

    /// Installs a clip-only change and its updated loop without changing the output selection.
    /// Active playback re-prerolls at the last consumed position; stopped playback stays stopped.
    pub fn apply_clip_edit(
        &mut self,
        session: &Session,
        loop_range: Option<Range<Time>>,
    ) -> Result<(), AudioError> {
        let loop_range = loop_at_tempo(session.tempo(), loop_range)?;
        self.install_project(session, InstallMode::Edit(loop_range))
    }

    /// Replaces the arrangement of this project without interrupting a running output stream.
    /// Audible changes take effect together at the next available queued page boundary.
    pub fn apply_arrangement(
        &mut self,
        session: &Session,
        loop_range: Option<Range<Time>>,
    ) -> Result<(), AudioError> {
        let loop_range = loop_at_tempo(session.tempo(), loop_range)?;
        self.install_project(session, InstallMode::Arrangement(loop_range))
    }

    fn install_project(&mut self, session: &Session, mode: InstallMode) -> Result<(), AudioError> {
        self.require_no_live()?;
        self.require_no_recording()?;
        if self
            .session_mix
            .as_ref()
            .is_some_and(|binding| binding.mix.structure == project::structure(session))
        {
            return self.sync_mix(session, None);
        }
        self.cancel_note_preview();
        let (binding, plan, opener) = SessionMix::prepare(session)?;
        #[cfg(any(test, feature = "test-support"))]
        let opener = self
            .manual
            .as_ref()
            .and_then(|manual| manual.opener.clone())
            .unwrap_or(opener);
        let old = self.client.request.plan.clone();
        if self.client.request.audition.is_some() {
            self.client.stop();
            self.publish();
        }
        self.client.set_plan(plan, opener, mode)?;
        self.reconcile_input(old.as_deref());
        if self
            .client
            .request
            .midi_input
            .as_ref()
            .is_some_and(|route| {
                old.as_ref()
                    .is_none_or(|old| old.structure.origin != session.origin())
                    || !session
                        .channels()
                        .iter()
                        .any(|channel| channel.id() == route.track && channel.is_instrument())
            })
        {
            self.change_midi_route(None);
        }
        self.session_mix = Some(binding);
        self.tempo = session.tempo().clone();
        self.publish();
        Ok(())
    }

    pub fn play(&mut self) -> Result<(), AudioError> {
        self.require_no_live()?;
        self.require_no_recording()?;
        if self.client.request.audition.is_some() {
            self.stop();
        }
        self.client.play()?;
        self.publish();
        Ok(())
    }

    pub fn stop(&mut self) {
        if self.client.request.live.is_some() {
            return;
        }
        self.clear_midi_notes();
        if self.client.request.recording.is_some() {
            self.stop_recording();
            return;
        }
        self.client.stop();
        self.publish();
    }

    pub fn seek(&mut self, at: Time) {
        if self.client.request.live.is_some() {
            return;
        }
        if self.client.request.recording.is_some() {
            return;
        }
        if self.client.request.audition.is_some() {
            self.client.stop();
        }
        self.client.seek(at.ticks());
        self.publish();
    }

    pub fn set_loop(&mut self, range: Option<Range<Time>>) -> Result<(), AudioError> {
        self.require_no_live()?;
        self.require_no_recording()?;
        if self.client.request.audition.is_some() {
            return Err(AudioError::Plan(
                "Close the comparison before changing the project loop.",
            ));
        }
        self.client.set_loop(loop_at_tempo(&self.tempo, range)?)?;
        self.publish();
        Ok(())
    }

    /// Publishes committed controls and an optional uncommitted drag value for one parameter.
    pub fn sync_mix(
        &mut self,
        session: &Session,
        live: Option<(Param, f32)>,
    ) -> Result<(), AudioError> {
        self.require_no_live()?;
        self.require_no_recording()?;
        let binding = self.session_mix.as_ref().ok_or(AudioError::Empty)?;
        let live = binding.preview(session, live)?;
        if binding.revision == session.revision() {
            return self.client.sync_preview(live);
        }
        self.cancel_note_preview();
        let binding = self.session_mix.as_mut().ok_or(AudioError::Empty)?;
        binding.read_values(session);
        let graph_change = !binding.mix.routing.same_graph(&self.client.mix.routing);
        self.client.sync_mix(&binding.mix, live)?;
        binding.revision = session.revision();
        if let Some(plan) = &self.client.request.plan {
            for editor in plan.editors() {
                editor.update_revision(binding.revision);
            }
        }
        if self.client.request.audition.is_some() {
            self.stop();
        } else if graph_change {
            self.publish();
        }
        Ok(())
    }

    /// Plays uncommitted settings of one built-in effect, publishing any committed edit first.
    /// `None`, or the next mix sync, returns it to the project's values.
    pub fn preview_effect(
        &mut self,
        session: &Session,
        device: DeviceId,
        values: Option<&[(EffectParameter, f32)]>,
    ) -> Result<(), AudioError> {
        self.require_no_live()?;
        self.require_no_recording()?;
        let binding = self.session_mix.as_ref().ok_or(AudioError::Empty)?;
        if binding.mix.structure != project::structure(session) {
            return Err(AudioError::Plan(
                "The mix belongs to a different project structure.",
            ));
        }
        if binding.revision != session.revision() {
            self.sync_mix(session, None)?;
        }
        self.client.preview_effect(device, values)
    }

    /// Turns the input and output taps of one built-in effect on or off. The returned monitor
    /// follows the effect across graph changes until the effect leaves the project.
    pub fn monitor_effect(
        &mut self,
        device: DeviceId,
        enabled: bool,
    ) -> Result<Arc<EffectMonitor>, AudioError> {
        self.require_no_live()?;
        self.client.monitor_effect(device, enabled)
    }

    /// Turns the output tap of one track, return, or Master on or off. A track is heard after
    /// its fader. The returned monitor follows the channel across graph changes until the
    /// channel leaves the project.
    pub fn monitor_channel(
        &mut self,
        channel: ChannelId,
        enabled: bool,
    ) -> Result<Arc<EffectMonitor>, AudioError> {
        self.require_no_live()?;
        self.client.monitor_channel(channel, enabled)
    }

    /// Fails for an effect Foil processes itself: no plug-in is loaded for it.
    fn require_plugin(&self, device: DeviceId) -> Result<(), AudioError> {
        let plan = self.client.request.plan.as_ref().ok_or(AudioError::Empty)?;
        let routing = plan
            .routing
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if routing.built_ins().any(|insert| insert.device == device) {
            return Err(AudioError::Plan("This effect has no plug-in window."));
        }
        Ok(())
    }

    /// Schedules the native editor on the current playback instance, without opening audio I/O.
    /// Observe `EffectSlotStatus::editor_open` for acknowledgement. The receipt reports a
    /// definitive open failure or a clean native close. Disconnection alone proves neither.
    pub fn open_plugin_editor(
        &mut self,
        device: foil_project::session::DeviceId,
        revision: u64,
    ) -> Result<Receiver<Result<(), Arc<str>>>, AudioError> {
        self.require_no_recording()?;
        if self
            .session_mix
            .as_ref()
            .is_some_and(|binding| binding.revision != revision)
        {
            return Err(AudioError::Plan(
                "The project changed before the plug-in editor could open.",
            ));
        }
        self.require_plugin(device)?;
        let plan = self.client.request.plan.as_ref().ok_or(AudioError::Empty)?;
        let routing = plan
            .routing
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !routing
            .devices()
            .any(|insert| insert.device == device && !insert.bypassed)
        {
            return Err(AudioError::Plan(
                "Enable the plug-in before opening its editor.",
            ));
        }
        drop(routing);
        let tag = EditorTag {
            origin: plan.structure.origin,
            revision,
        };
        let (receipt, outcome) = mpsc::channel();
        self.submit_plugin_editor(EditorAction::Open(device, tag, receipt))?;
        Ok(outcome)
    }

    /// Asks the running plug-in for its parameters, without opening audio I/O.
    pub fn plugin_parameters(
        &mut self,
        device: DeviceId,
    ) -> Result<Receiver<ParameterList>, AudioError> {
        self.require_plugin(device)?;
        let (receipt, list) = mpsc::channel();
        self.submit_plugin_editor(EditorAction::Parameters(device, receipt))?;
        Ok(list)
    }

    pub fn close_plugin_editor(
        &mut self,
        device: foil_project::session::DeviceId,
    ) -> Result<(), AudioError> {
        self.submit_plugin_editor(EditorAction::Close(device, None))
    }

    fn submit_plugin_editor(&mut self, action: EditorAction) -> Result<(), AudioError> {
        self.require_no_live()?;
        let plan = self.client.request.plan.as_ref().ok_or(AudioError::Empty)?;
        let mut commands = plan
            .editor
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if commands.pending.len() >= MAX_TRACKS {
            return Err(AudioError::Plan(
                "Plug-in editor commands are busy. Try again.",
            ));
        }
        commands.pending.push_back(action);
        drop(commands);
        self.mailbox.wake();
        Ok(())
    }

    pub fn drain_plugin_state_events(&mut self) -> Vec<PluginEditorState> {
        let mut events = Vec::new();
        if let Some(plan) = &self.client.request.plan {
            for editor in plan.editors() {
                editor.drain(&mut events);
            }
        }
        events
    }

    /// Request a terminal gesture flush; publication must wait for `poll_au_editor_flush`.
    pub fn request_plugin_editor_flush(&mut self) -> Result<u64, AudioError> {
        self.request_plugin_editor_completion(EditorAction::Flush)
    }

    /// Close the editor and capture its last gesture. Await with `poll_au_editor_flush`.
    pub fn request_plugin_editor_close(&mut self, device: DeviceId) -> Result<u64, AudioError> {
        self.request_plugin_editor_completion(|serial| EditorAction::Close(device, Some(serial)))
    }

    fn request_plugin_editor_completion(
        &mut self,
        action: impl FnOnce(u64) -> EditorAction,
    ) -> Result<u64, AudioError> {
        self.require_no_live()?;
        let plan = self.client.request.plan.as_ref().ok_or(AudioError::Empty)?;
        let mut commands = plan
            .editor
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if commands.pending.len() >= MAX_TRACKS {
            return Err(AudioError::Plan(
                "Plug-in editor commands are busy. Try again.",
            ));
        }
        commands.serial += 1;
        let serial = commands.serial;
        commands.pending.push_back(action(serial));
        drop(commands);
        self.mailbox.wake();
        Ok(serial)
    }

    pub fn poll_plugin_editor_flush(&self, serial: u64) -> Result<bool, AudioError> {
        let plan = self.client.request.plan.as_ref().ok_or(AudioError::Empty)?;
        let commands = plan
            .editor
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some((failed, reason)) = &commands.error
            && *failed == serial
        {
            return Err(AudioError::Effects(reason.to_string()));
        }
        let Some((submitted, editors)) = &commands.flush else {
            return Ok(false);
        };
        if *submitted != serial {
            return Ok(false);
        }
        let telemetry = plan.fx.lock().unwrap_or_else(|error| error.into_inner());
        let mut complete = true;
        for editor in editors {
            if !telemetry
                .chains
                .iter()
                .filter(|fault| fault.primary)
                .filter_map(|fault| fault.editor.as_ref())
                .any(|current| Arc::ptr_eq(current, editor))
            {
                return Err(AudioError::Plan(
                    "The plug-in changed before publishing its editor state.",
                ));
            }
            match editor.flush(serial) {
                Some(Err(reason)) => return Err(AudioError::Effects(reason.to_string())),
                Some(Ok(())) => {}
                None => complete = false,
            }
        }
        Ok(complete)
    }

    /// Revalidates a failed playback attempt from the stopped frame without changing the selection.
    /// If an idle output failed, refreshes it without starting playback.
    pub fn retry(&mut self) -> Result<(), AudioError> {
        self.require_no_live()?;
        self.require_no_recording()?;
        if self.client.request.audition.is_some() {
            self.stop();
            self.refresh_outputs();
            return Ok(());
        }
        let retry_effects = self
            .client
            .latest
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .effects_error
            .is_some()
            || self.client.request.plan.as_ref().is_some_and(|plan| {
                plan.fx
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .chains
                    .iter()
                    .any(|chain| chain.is_stopped())
            });
        if retry_effects {
            self.client.reload_effects()?;
        }
        if self.client.signals.state().1 == Gate::Fault {
            self.client.play()?;
        } else {
            let latest = self
                .client
                .latest
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            let idle_fault =
                latest.epoch == self.client.request.epoch && latest.state == PlaybackState::Fault;
            drop(latest);
            if idle_fault || self.client.request.edit_fault.is_some() {
                self.client.stop();
            }
        }
        self.refresh_outputs();
        Ok(())
    }

    /// Loads the plug-ins again if one could not take the settings of the song as it was.
    fn reload_outdated_effects(&mut self) -> Result<(), AudioError> {
        let request = &self.client.request;
        let is_outdated = request
            .plan
            .as_ref()
            .is_some_and(|plan| plan.editors().iter().any(|editor| editor.is_outdated()));
        if is_outdated
            && request.audition.is_none()
            && request.recording.is_none()
            && request.live.is_none()
        {
            self.client.reload_effects()?;
            self.publish();
        }
        Ok(())
    }

    pub fn refresh_outputs(&mut self) {
        self.client.request.refresh += 1;
        self.publish();
    }

    /// Refreshes the input list without selecting an input or opening a stream.
    pub fn refresh_inputs(&mut self) {
        self.client.request.input_refresh += 1;
        self.publish();
    }

    /// Returns the requested route synchronously, even while connecting a port.
    pub fn midi_input(&self) -> Option<&MidiInputRoute> {
        self.client.request.midi_input.as_deref()
    }

    /// Refreshes the MIDI port list without connecting to any port.
    pub fn refresh_midi_inputs(&mut self) {
        self.client.request.midi_refresh += 1;
        self.publish();
    }

    /// Routes MIDI to a single instrument. Enabling monitoring can open the selected
    /// audio output while stopped, but never opens an audio input.
    pub fn set_midi_input(&mut self, route: Option<MidiInputRoute>) -> Result<(), AudioError> {
        self.require_no_live()?;
        self.require_no_recording()?;
        if let Some(route) = &route {
            self.require_audition_closed()?;
            let track = self.client.request.plan.as_ref().and_then(|plan| {
                plan.tracks
                    .iter()
                    .find(|track| ChannelId::Track(track.id) == route.track)
            });
            if track.is_none_or(|track| track.kind != crate::TrackKind::Instrument)
                || route.channel.is_some_and(|channel| channel >= 16)
            {
                return Err(AudioError::Plan(
                    "Select an instrument track and a valid MIDI channel.",
                ));
            }
            if route.monitor && self.client.signals.panic.load(Acquire) {
                return Err(AudioError::PanicLatched);
            }
        }
        if self.midi_input() != route.as_ref() {
            self.cancel_note_preview();
        }
        self.change_midi_route(route);
        self.publish();
        Ok(())
    }

    fn change_midi_route(&mut self, route: Option<MidiInputRoute>) {
        self.client.signals.midi.estimated.store(false, Relaxed);
        self.client.request.midi_input = route.map(Arc::new);
        self.client.request.midi_serial += 1;
        self.client
            .signals
            .midi
            .request_route(self.client.request.midi_serial);
    }

    /// Sends one computer-keyboard event stamped on the common monotonic clock.
    pub fn send_midi(&mut self, message: MidiMessage) -> Result<(), AudioError> {
        self.enqueue_midi(message, self.client.signals.midi.now_ns())
    }

    fn enqueue_midi(&mut self, message: MidiMessage, at_ns: i64) -> Result<(), AudioError> {
        if self.client.signals.panic.load(Acquire) {
            return Err(AudioError::PanicLatched);
        }
        let route = self
            .client
            .request
            .effective_midi()
            .filter(|route| matches!(route.source, MidiInputSource::ComputerKeyboard))
            .ok_or(AudioError::Plan(
                "Select the computer keyboard MIDI input first.",
            ))?;
        let sent = enqueue_keyboard(
            &mut self.midi_keys,
            &self.client.signals.midi,
            route,
            message,
            at_ns,
        );
        self.mailbox.wake();
        sent
    }

    /// Drops queued input and silences live voices without changing the selected route.
    pub fn clear_midi_notes(&self) {
        self.client.signals.midi.clear();
    }

    /// Selects the processing policy without enabling, arming or requesting access to any input.
    pub fn set_monitoring_mode(
        &mut self,
        mode: MonitoringMode,
        process_frames: u32,
        instruments: bool,
    ) -> Result<(), AudioError> {
        self.require_no_live()?;
        self.require_no_recording()?;
        let status = self.poll();
        let device_frames = device_block(&status).ok_or(AudioError::Plan(
            "Select an output with a known device buffer before changing monitoring processing.",
        ))?;
        if !MonitoringSettings::valid_block(device_frames, process_frames) {
            return Err(AudioError::Plan(
                "The processing block must be one, two, four or eight device blocks and no larger than 4096 frames.",
            ));
        }
        if mode == MonitoringMode::NativeDirect && process_frames <= device_frames {
            return Err(AudioError::Plan(
                "Native Direct requires a processing block larger than the device block.",
            ));
        }
        if mode == MonitoringMode::HardwareDirect {
            return Err(AudioError::Plan(
                "Hardware Direct is not safe on the selected device. Use Native Direct.",
            ));
        }
        let settings = MonitoringSettings {
            mode,
            process_frames: Some(process_frames),
            instruments,
        };
        if self.client.request.monitoring != settings {
            let playing = self.client.is_playing();
            let at = self.client.close_at_position();
            self.client.request.monitoring = settings;
            self.client.change(at, playing);
            self.publish();
        }
        Ok(())
    }

    /// Commits an exact device/rate/buffer. Rejected choices leave the previous stream unchanged.
    /// Changing it stops playback without opening a stream until the next Play.
    pub fn select_output(&mut self, choice: OutputChoice) -> Result<(), AudioError> {
        self.require_no_live()?;
        self.require_no_recording()?;
        let latest = self
            .client
            .latest
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        resolve_output(&latest.catalog, &choice)?;
        let selected = self
            .client
            .request
            .output
            .as_deref()
            .or(latest.selected.as_ref());
        if selected == Some(&choice) {
            return Ok(());
        }
        drop(latest);
        self.client.cancel_preview();
        self.clear_midi_notes();
        self.client.stop();
        self.client.request.output = Some(Arc::new(choice));
        self.client.request.monitoring = MonitoringSettings::default();
        self.client.request.output_generation += 1;
        self.client.signals.monitor_mask.set([0; 2]);
        self.client.request.input_generation += 1;
        self.publish();
        Ok(())
    }

    pub fn panic_output(&self) {
        self.client.panic_output();
        if let Some(port) = &self.client.request.live {
            port.kill();
        }
        self.client.signals.preview.advance();
        self.clear_midi_notes();
        self.client.signals.monitor_mask.set([0; 2]);
        if let Some(recording) = &self.client.request.recording {
            recording.run.stop(StopCause::Panic);
        }
        self.mailbox.wake();
    }

    pub fn resume_output(&mut self) {
        if self.client.request.recording.is_some() {
            return;
        }
        self.client.resume_output();
        self.publish();
    }

    pub fn meter_serial(&self) -> u64 {
        self.client.signals.meter_serial.load(Acquire)
    }

    /// A capacity-one wakeup receiver. Clone once for the UI task, then call `poll` on wakeup.
    pub fn notifications(&self) -> async_channel::Receiver<()> {
        self.notifications.clone()
    }

    pub fn poll(&mut self) -> EngineStatus {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(manual) = &self.manual {
            manual.observe(&self.client.request);
        }
        let reload_error = self.reload_outdated_effects().err();
        let mut latest = self
            .client
            .latest
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let meters = latest.meters.take();
        let mut result = latest.clone();
        drop(latest);
        let request = &self.client.request;
        let latest_epoch = result.epoch;
        let latest_structure = result.structure;
        let mut latest_ids = None;
        let mut latest_buses = None;
        if result.epoch != request.epoch {
            let reuse_output = latest_structure
                .is_some_and(|structure| request.reuses_structure(structure, &result.track_ids));
            result.epoch = request.epoch;
            result.structure = request.plan.as_ref().map(|plan| plan.structure);
            latest_ids = Some(std::mem::replace(
                &mut result.track_ids,
                request
                    .plan
                    .as_ref()
                    .map_or_else(Arc::default, |plan| Arc::clone(&plan.track_ids)),
            ));
            latest_buses = Some(std::mem::replace(
                &mut result.bus_ids,
                request
                    .plan
                    .as_ref()
                    .map_or_else(Arc::default, |plan| Arc::clone(&plan.controls.layout.buses)),
            ));
            result.last_error = request.edit_fault.clone();
            result.state = if result.last_error.is_some() {
                PlaybackState::Fault
            } else {
                match self.client.signals.state().1 {
                    Gate::Ended => PlaybackState::Ended,
                    Gate::Fault => PlaybackState::Fault,
                    _ if request.playing => PlaybackState::Opening,
                    _ => PlaybackState::Stopped,
                }
            };
            result.position_frames = None;
            let requested_output_changed = request
                .output
                .as_deref()
                .is_some_and(|choice| result.selected.as_ref() != Some(choice));
            if requested_output_changed || result.actual.is_some() && !reuse_output {
                result.actual = None;
                result.estimated_block_frames = None;
                result.observed_block_frames = None;
                result.estimated_latency = None;
                result.realtime_denied = false;
            }
            if let Some(choice) = request.output.as_deref() {
                result.selected = Some(choice.clone());
            }
        }
        if let Some(recording) = &request.recording {
            if result.epoch != latest_epoch {
                result.recording = recording.status();
            }
            if result.recording.id == Some(recording.run.id) {
                result.recording.recorded_frames = recording.run.recorded_frames.load(Acquire);
                result.recording.elapsed_frames = recording.run.elapsed_frames.load(Acquire);
                result.output_timing_estimated |= recording.run.output_estimated.load(Relaxed);
                result.input_timing_estimated |= recording.run.input_estimated.load(Relaxed);
            }
        }
        if request.live.is_none() {
            result.live = None;
        }
        result.panic_latched = self.client.signals.panic.load(Acquire);
        let preview_generation = self.client.signals.preview.generation();
        result.preview_generation = preview_generation;
        result.preview = request
            .preview
            .as_ref()
            .filter(|preview| {
                preview.generation == preview_generation
                    && !result.panic_latched
                    && !self.client.signals.shutdown.load(Acquire)
            })
            .map(|preview| {
                result
                    .preview
                    .take()
                    .filter(|status| status.generation == preview.generation)
                    .unwrap_or_else(|| preview.status())
            });
        result.audition =
            audition::status(request, &self.client.signals, result.last_error.clone());
        if result.audition.is_some() {
            result.state = PlaybackState::Stopped;
        }
        result.meters = meters
            .filter(|_| result.audition.is_none())
            .and_then(|frame| {
                rebase_meter(
                    frame,
                    latest_structure,
                    latest_ids.as_deref().unwrap_or(&result.track_ids),
                    latest_buses.as_deref().unwrap_or(&result.bus_ids),
                    &result,
                )
            });
        result.position_ticks = self.client.position();
        if let Some(actual) = &result.actual {
            result.position_frames = Some(frame_at(result.position_ticks, actual.choice.rate_hz));
        }
        #[cfg(any(test, feature = "test-support"))]
        if self.manual.is_some() && result.position_frames.is_none() {
            result.position_frames = result
                .selected
                .as_ref()
                .map(|choice| frame_at(result.position_ticks, choice.rate_hz));
        }
        if self
            .control
            .as_ref()
            .is_some_and(|thread| thread.is_finished())
            && !self.client.signals.shutdown.load(Acquire)
        {
            result.state = PlaybackState::Fault;
            if result.last_error.is_none() {
                result.last_error = Some("The audio control thread stopped unexpectedly.".into());
            }
        }
        if result.panic_latched {
            result.state = PlaybackState::Stopped;
        }
        if let Some(error) = reload_error {
            result.effects_error = Some(error.to_string().into());
        }
        result
    }

    pub fn shutdown(&self) {
        self.client.signals.shutdown.store(true, Release);
        self.client.signals.preview.advance();
        self.clear_midi_notes();
        self.client.signals.close();
        if let Some(recording) = &self.client.request.recording {
            recording.run.stop(StopCause::Shutdown);
        }
        self.mailbox.wake();
    }

    pub fn join(mut self) -> Result<(), AudioError> {
        self.shutdown();
        if let Some(control) = self.control.take()
            && let Some(record) = control
                .join()
                .map_err(|_| AudioError::ThreadFailed("Control"))??
        {
            record
                .join()
                .map_err(|_| AudioError::ThreadFailed("Recording"))?;
        }
        Ok(())
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn merge_meter(aggregate: &mut Option<MeterFrame>, frame: MeterFrame) {
    if let Some(aggregate) = aggregate {
        aggregate.merge(frame);
    } else {
        *aggregate = Some(frame);
    }
}

fn rebase_meter(
    frame: MeterFrame,
    structure: Option<StructureKey>,
    ids: &[u64],
    buses: &[foil_project::session::ChannelId],
    status: &EngineStatus,
) -> Option<MeterFrame> {
    if frame.epoch == status.epoch && structure == status.structure && !status.panic_latched {
        return Some(frame);
    }
    if !structure
        .zip(status.structure)
        .is_some_and(|(old, new)| old.origin == new.origin)
    {
        return None;
    }
    let mut rebased = MeterFrame {
        epoch: status.epoch,
        track_count: status.track_ids.len(),
        bus_count: status.bus_ids.len(),
        ..MeterFrame::default()
    };
    for (slot, id) in status.track_ids.iter().enumerate() {
        let old = if structure == status.structure {
            Some(slot)
        } else {
            ids.iter().position(|old| old == id)
        };
        if let Some(reading) = old.and_then(|index| frame.tracks().get(index)) {
            rebased.readings[slot].overload_serial = reading.overload_serial;
            rebased.serial = rebased.serial.max(reading.overload_serial);
        }
    }
    for (slot, id) in status.bus_ids.iter().enumerate() {
        if let Some(reading) = buses
            .iter()
            .position(|old| old == id)
            .and_then(|index| frame.buses().get(index))
        {
            rebased.buses[slot].overload_serial = reading.overload_serial;
            rebased.serial = rebased.serial.max(reading.overload_serial);
        }
    }
    let master = frame.master().overload_serial;
    rebased.readings[rebased.track_count].overload_serial = master;
    rebased.serial = rebased.serial.max(master);
    (rebased.serial != 0).then_some(rebased)
}

trait OutputBackend {
    type Stream;

    fn catalog(&mut self) -> DeviceCatalog;
    fn start(
        &mut self,
        output: &OutputConfig,
        renderer: Renderer,
    ) -> Result<DeviceStream<Self::Stream>, cpal::Error>;

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn watches_heartbeat(&self) -> bool {
        true
    }

    fn manual_recording(&self) -> bool {
        false
    }
}

trait InputBackend {
    type InputStream;

    fn input_catalog(&mut self) -> DeviceCatalog;
    fn start_input(
        &mut self,
        config: &InputConfig,
        capture: Capture,
    ) -> Result<DeviceStream<Self::InputStream>, cpal::Error>;
}

struct CpalBackend;

impl OutputBackend for CpalBackend {
    type Stream = cpal::Stream;

    fn catalog(&mut self) -> DeviceCatalog {
        device::catalog()
    }

    fn start(
        &mut self,
        output: &OutputConfig,
        renderer: Renderer,
    ) -> Result<DeviceStream<Self::Stream>, cpal::Error> {
        DeviceStream::start(output, renderer)
    }
}

impl InputBackend for CpalBackend {
    type InputStream = cpal::Stream;

    fn input_catalog(&mut self) -> DeviceCatalog {
        device::input_catalog()
    }

    fn start_input(
        &mut self,
        config: &InputConfig,
        capture: Capture,
    ) -> Result<DeviceStream<Self::InputStream>, cpal::Error> {
        DeviceStream::start_input(config, capture)
    }
}

struct ActiveStream<S> {
    device: DeviceStream<S>,
    arrangement: Option<Arc<Arrangement>>,
    config: OutputConfig,
    meters: Consumer<MeterFrame>,
    heartbeat: Heartbeat,
    preview: PreviewDisk,
    monitoring: MonitoringSettings,
}

struct IdleEffects {
    arrangement: Arc<Arrangement>,
    output: OutputChoice,
    monitoring: MonitoringSettings,
    graphs: EffectGraphs,
}

struct Preparing {
    epoch: u64,
    layout: u64,
    cancel: crate::plugin::Cancellation,
}

impl Drop for Preparing {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct OpenStream {
    arrangement: Option<Arc<Arrangement>>,
    config: OutputConfig,
    recording: Option<RenderRecording>,
    read: Option<DiskRead>,
}

enum EffectsDestination {
    Open(Box<OpenStream>),
    Read(ReadRequest),
    Idle {
        output: OutputChoice,
        monitoring: MonitoringSettings,
    },
}

struct PendingEffects {
    result: EffectsResult,
    destination: EffectsDestination,
}

struct Control<B: OutputBackend + InputBackend> {
    backend: B,
    signals: Arc<Signals>,
    latest: Arc<Mutex<EngineStatus>>,
    notify: async_channel::Sender<()>,
    disk: Arc<Mailbox<DiskUpdate>>,
    status: EngineStatus,
    active: Option<ActiveStream<B::Stream>>,
    idle_effects: Option<IdleEffects>,
    preparing: Option<Preparing>,
    pending_effects: Option<PendingEffects>,
    /// The project whose plug-ins have been loaded, and so stay loaded while it is stopped.
    loaded: Option<u64>,
    editor_error: Option<(u64, Arc<str>)>,
    active_input: Option<DeviceStream<B::InputStream>>,
    midi: MidiControl,
    input_connection: Option<InputConnection>,
    input_xruns_closed: u64,
    monitor_drops_closed: u64,
    input_heartbeat: Option<Heartbeat>,
    last_input_generation: Option<u64>,
    recording: Option<InFlight>,
    last_recording: Option<RecordingId>,
    live: Option<LiveControl>,
    closing_meter: Option<MeterFrame>,
    meter_notice_pending: bool,
    preview_notice_pending: bool,
    xruns_closed: u64,
    epoch: Option<u64>,
    scheduled: Option<u64>,
    last_refresh: Option<u64>,
    last_input_refresh: Option<u64>,
    cache_scope: Option<(StructureKey, Option<u32>)>,
    last_notice: Instant,
    play_through_scope: Option<(Option<crate::DeviceId>, Option<crate::DeviceId>)>,
    last_device_block: Option<(OutputChoice, u32)>,
}

impl<B: OutputBackend + InputBackend> Control<B> {
    fn new(
        backend: B,
        signals: Arc<Signals>,
        latest: Arc<Mutex<EngineStatus>>,
        notify: async_channel::Sender<()>,
        disk: Arc<Mailbox<DiskUpdate>>,
        midi_input: Consumer<MidiPacket>,
    ) -> Self {
        Self {
            last_notice: backend.now(),
            play_through_scope: None,
            last_device_block: None,
            backend,
            signals,
            latest,
            notify,
            disk,
            status: EngineStatus::default(),
            active: None,
            idle_effects: None,
            preparing: None,
            pending_effects: None,
            loaded: None,
            editor_error: None,
            active_input: None,
            midi: MidiControl::new(midi_input),
            input_connection: None,
            input_xruns_closed: 0,
            monitor_drops_closed: 0,
            input_heartbeat: None,
            last_input_generation: None,
            recording: None,
            last_recording: None,
            live: None,
            closing_meter: None,
            meter_notice_pending: false,
            preview_notice_pending: false,
            xruns_closed: 0,
            epoch: None,
            scheduled: None,
            last_refresh: None,
            last_input_refresh: None,
            cache_scope: None,
        }
    }

    fn close_stream(&mut self) {
        if let Some(active) = self.active.take() {
            self.xruns_closed += active.device.telemetry.xruns.load(Relaxed);
            // Keep the consumer and disk side alive until the final callback has finished.
            drop(active.device);
            self.midi.close_output();
            self.signals.committing_epoch.store(0, SeqCst);
            if let Some(frame) = active.arrangement.as_ref().and_then(|arrangement| {
                let layout = &arrangement.controls.layout;
                layout
                    .overloads
                    .take(
                        self.status.epoch,
                        layout.id,
                        arrangement.track_ids.len(),
                        layout.buses.len(),
                    )
                    .and_then(|frame| {
                        rebase_meter(
                            frame,
                            Some(arrangement.structure),
                            &arrangement.track_ids,
                            &layout.buses,
                            &self.status,
                        )
                    })
            }) {
                merge_meter(&mut self.closing_meter, frame);
            }
            self.disk.publish(|update| {
                update.pipe = Some(None);
                update.request = Some(None);
            });
        }
    }

    fn start_input(&mut self, config: &InputConfig, capture: Capture) -> Result<(), AudioError> {
        self.close_input();
        match self.backend.start_input(config, capture) {
            Ok(device) => {
                self.active_input = Some(device);
                self.input_heartbeat = Some(Heartbeat::new(self.backend.now()));
                self.status.actual_input = Some(config.clone());
                self.status.input_last_error = None;
                Ok(())
            }
            Err(error) => Err(AudioError::InputStream(device::input_open_error(error))),
        }
    }

    fn report_input_error(&mut self, error: &str) {
        self.status.input_error_serial = self.status.input_error_serial.saturating_add(1);
        self.status.input_last_error = Some(error.into());
    }

    fn close_input(&mut self) {
        self.status.actual_input = None;
        self.status.monitoring = false;
        self.input_heartbeat = None;
        if let Some(input) = self.active_input.take() {
            let telemetry = input.telemetry;
            drop(input._stream);
            self.input_xruns_closed += telemetry.xruns.load(Relaxed);
        }
        if let Some(connection) = self.input_connection.take() {
            self.monitor_drops_closed += connection.signals.monitor_dropped_frames();
        }
        self.status.input_meters = Arc::default();
    }

    fn observe_input(&mut self) {
        if let Some(input) = &self.active_input {
            let telemetry = &input.telemetry;
            let timeout = self.backend.watches_heartbeat()
                && self.input_heartbeat.as_mut().is_some_and(|heartbeat| {
                    heartbeat.timed_out(self.backend.now(), telemetry, true)
                });
            if let Some(error) = telemetry.input_fault() {
                self.input_fault(error, StopCause::CaptureLost);
            } else if timeout {
                self.input_fault(StopCause::InputTimeout.message(), StopCause::InputTimeout);
            } else {
                self.status.observed_input_block_frames = telemetry.frames();
                self.status.input_latency = telemetry.latency();
                self.status.input_timing_estimated = telemetry.timing_estimated();
                self.status.input_xruns = self.input_xruns_closed + telemetry.xruns.load(Relaxed);
                return;
            }
        }
        self.status.observed_input_block_frames = None;
        self.status.input_latency = None;
        self.status.input_timing_estimated = false;
        self.status.input_xruns = self.input_xruns_closed;
    }

    fn emit(&mut self, meter: Option<MeterFrame>) {
        let mut latest = self.latest.lock().unwrap_or_else(|err| err.into_inner());
        let pending = latest.meters.take().and_then(|frame| {
            rebase_meter(
                frame,
                latest.structure,
                &latest.track_ids,
                &latest.bus_ids,
                &self.status,
            )
        });
        let audition_notice = |status: &EngineStatus| {
            status
                .audition
                .as_ref()
                .map(|a| (a.generation, a.state, a.side, a.heard_b))
        };
        let immediate = latest.epoch != self.status.epoch
            || audition_notice(&latest) != audition_notice(&self.status)
            || latest
                .preview
                .as_ref()
                .map(|preview| (preview.generation, preview.phase))
                != self
                    .status
                    .preview
                    .as_ref()
                    .map(|preview| (preview.generation, preview.phase))
            || latest.state != self.status.state
            || latest.structure != self.status.structure
            || latest.panic_latched != self.status.panic_latched
            || !Arc::ptr_eq(&latest.catalog, &self.status.catalog)
            || !Arc::ptr_eq(&latest.input_catalog, &self.status.input_catalog)
            || latest.input_last_error != self.status.input_last_error
            || latest.input_error_serial != self.status.input_error_serial
            || !Arc::ptr_eq(&latest.midi_ports, &self.status.midi_ports)
            || latest.midi_input != self.status.midi_input
            || latest.midi_last_error != self.status.midi_last_error
            || latest.midi_overflow != self.status.midi_overflow
            || latest.midi_dropped_events != self.status.midi_dropped_events
            || latest.midi_timing_estimated != self.status.midi_timing_estimated
            || latest.input_xruns != self.status.input_xruns
            || latest.actual_input != self.status.actual_input
            || latest.selected_input != self.status.selected_input
            || latest.monitoring != self.status.monitoring
            || latest.monitoring_mode != self.status.monitoring_mode
            || latest.effects != self.status.effects
            || latest.effects_latency_frames != self.status.effects_latency_frames
            || latest.effect_slots != self.status.effect_slots
            || latest.plugin_editor_sequence != self.status.plugin_editor_sequence
            || latest.effects_error != self.status.effects_error
            || latest.recording.id != self.status.recording.id
            || latest.recording.phase != self.status.recording.phase
            || latest.recording.directory != self.status.recording.directory
            || latest.recording_losses != self.status.recording_losses
            || latest.selected != self.status.selected
            || latest.actual != self.status.actual
            || latest.last_error != self.status.last_error
            || latest.xruns != self.status.xruns
            || latest.dropouts != self.status.dropouts
            || latest.realtime_denied != self.status.realtime_denied
            || live_notice(&latest) != live_notice(&self.status);
        self.meter_notice_pending |= meter.is_some();
        self.preview_notice_pending |= latest.preview != self.status.preview;
        let now = self.backend.now();
        // A manual Live output is stepped faster than real time and read after every block.
        let due = now.duration_since(self.last_notice) >= Duration::from_millis(33)
            || self.live.is_some() && self.backend.manual_recording();
        let changed = immediate
            || (due
                && (*latest != self.status
                    || self.meter_notice_pending
                    || self.preview_notice_pending));
        if changed {
            self.last_notice = now;
            self.meter_notice_pending = false;
            self.preview_notice_pending = false;
            latest.clone_from(&self.status);
        } else if self.preview_notice_pending {
            // Seeking and loop changes use the last consumed frame even between UI notices.
            latest.preview.clone_from(&self.status.preview);
        }
        latest.meters = match (pending, meter) {
            (Some(mut previous), Some(next)) => {
                previous.merge(next);
                Some(previous)
            }
            (previous, next) => next.or(previous),
        };
        drop(latest);
        if changed {
            match self.notify.try_send(()) {
                Ok(())
                | Err(
                    async_channel::TrySendError::Full(_) | async_channel::TrySendError::Closed(_),
                ) => {}
            }
        }
    }

    fn refresh(&mut self, sequence: u64) {
        if self.last_refresh != Some(sequence) {
            let catalog = self.backend.catalog();
            if self.status.selected.is_none() {
                self.status.selected = default_output(&catalog).ok();
            }
            self.status.catalog = Arc::new(catalog);
            self.last_refresh = Some(sequence);
            let epoch = self.status.epoch;
            if self
                .status
                .preview
                .as_ref()
                .is_some_and(PreviewStatus::is_active)
                && self.active.as_ref().is_some_and(|active| {
                    resolve_output(&self.status.catalog, &active.config.choice).is_err()
                })
            {
                let error = Arc::<str>::from("The selected audio output is no longer available.");
                if let Some(preview) = &mut self.status.preview {
                    preview.phase = PreviewPhase::Fault;
                    preview.error = Some(Arc::clone(&error));
                }
                self.fault(epoch, error);
                self.close_stream();
            }
            if epoch != 0
                && self.signals.audition_epoch.load(Acquire) == epoch
                && self.active.as_ref().is_some_and(|active| {
                    resolve_output(&self.status.catalog, &active.config.choice).is_err()
                })
                && self.fault(epoch, "The audio output is no longer available.".into())
            {
                self.close_stream();
            }
        }
    }

    fn read(&mut self, request: &Request, plan: &Arrangement, rate_hz: u32) -> Option<ReadRequest> {
        let prepared = plan.prepare(rate_hz, || self.signals.can_read(request.epoch))?;
        let read = read_request(request, plan, prepared, self.status.position_ticks);
        if request.recording.is_none() && request.clip_edit && read.at == read.plan.end {
            if self
                .signals
                .transition(request.epoch, Gate::Waiting, Gate::Ended)
            {
                self.status.position_ticks = plan.end_ticks;
            }
            None
        } else {
            Some(read)
        }
    }

    fn start(
        &mut self,
        request: &Request,
        plan: &Arc<Arrangement>,
        config: OutputConfig,
        recording: Option<RenderRecording>,
    ) -> Result<(), String> {
        let reading = request.playing && self.signals.can_read(request.epoch);
        let read = if reading {
            let Some(read) = self.read(request, plan, config.choice.rate_hz) else {
                return Ok(());
            };
            Some(DiskRead::Song(read))
        } else if recording.is_none()
            && (self.input_connection.is_some()
                || self.midi.active_route().is_some_and(|route| route.monitor))
        {
            None
        } else {
            return Ok(());
        };
        self.open_stream(request, Some(Arc::clone(plan)), config, recording, read)
    }

    fn take_idle_graphs(
        &mut self,
        plan: &Arrangement,
        output: &OutputChoice,
    ) -> Option<EffectGraphs> {
        // apply() already discarded idle graphs with stale monitoring settings.
        self.idle_effects
            .take_if(|idle| {
                idle.arrangement.controls.layout.id == plan.controls.layout.id
                    && idle.output == *output
            })
            .map(|idle| idle.graphs)
    }

    fn preparing_idle(&self, output: &OutputChoice, settings: MonitoringSettings) -> bool {
        self.pending_effects.as_ref().is_some_and(|pending| {
            matches!(&pending.destination, EffectsDestination::Idle { output: pending_output, monitoring }
                if pending_output == output && *monitoring == settings)
        })
    }

    fn open_stream(
        &mut self,
        request: &Request,
        arrangement: Option<Arc<Arrangement>>,
        config: OutputConfig,
        recording: Option<RenderRecording>,
        read: Option<DiskRead>,
    ) -> Result<(), String> {
        let mut graphs = EffectGraphs::default();
        if let Some(plan) = &arrangement {
            let device_frames = self.device_frames(&config.choice);
            if let Some(idle) = self.take_idle_graphs(plan, &config.choice) {
                graphs = idle;
            } else if self.preparing_idle(&config.choice, request.monitoring) {
                // Play can arrive while an editor's graph is still being prepared.
                // Make that same result the stream's graph rather than spawning a second host.
                self.pending_effects.as_mut().unwrap().destination =
                    EffectsDestination::Open(Box::new(OpenStream {
                        arrangement,
                        config,
                        recording,
                        read,
                    }));
                return Ok(());
            } else if plan.effects_empty() {
                graphs = EffectGraphs::new(
                    None,
                    None,
                    request.monitoring.effective(device_frames) == MonitoringMode::NativeDirect,
                    request.monitoring.instruments,
                )?;
            } else {
                let plan = Arc::clone(plan);
                let rate_hz = config.choice.rate_hz;
                let open = OpenStream {
                    arrangement,
                    config,
                    recording,
                    read,
                };
                self.queue_effects(
                    request,
                    plan,
                    rate_hz,
                    device_frames,
                    EffectsDestination::Open(Box::new(open)),
                );
                return Ok(());
            }
        }
        self.finish_open_stream(
            request,
            OpenStream {
                arrangement,
                config,
                recording,
                read,
            },
            graphs,
        )
    }

    fn finish_open_stream(
        &mut self,
        request: &Request,
        open: OpenStream,
        graphs: EffectGraphs,
    ) -> Result<(), String> {
        let OpenStream {
            arrangement,
            config,
            recording,
            mut read,
        } = open;
        let needs_read = read.is_some();
        let allowed = |signals: &Signals| {
            (!needs_read || signals.can_read(request.epoch))
                && !signals.panic.load(Acquire)
                && !signals.shutdown.load(Acquire)
        };
        if !allowed(&self.signals) {
            return Ok(());
        }
        let rate_hz = config.choice.rate_hz;
        let (pipe, render_pipe) = pipes();
        let (meter_tx, meters) = RingBuffer::new(METER_CAPACITY);
        let mut renderer = Renderer::new(render_pipe, meter_tx, Arc::clone(&self.signals), rate_hz);
        let (preview, preview_render) = PreviewDisk::new(self.backend.manual_recording());
        renderer.set_preview(preview_render);
        let (clock_origin, monitor) = self
            .input_connection
            .as_mut()
            .map_or((self.backend.now(), None), |connection| {
                (connection.clock_origin, connection.monitor.take())
            });
        if let Some(arrangement) = &arrangement {
            if let Some(DiskRead::Song(read)) = &mut read {
                let latency = graphs.latency();
                read.end = if let Some(recording) = &request.recording {
                    recording
                        .run
                        .schedule
                        .stop_frame()
                        .map_or(ReadEnd::OpenEnded, |end| {
                            ReadEnd::Until(end.saturating_add(latency))
                        })
                } else if latency == 0 {
                    ReadEnd::Song
                } else {
                    ReadEnd::Until(read.plan.end.saturating_add(latency))
                };
            }
            // The same running device can gain its first instrument at a layout boundary.
            let midi = Box::new(MidiRenderer::new(
                self.midi.open_output(&self.signals.midi),
                rate_hz,
                self.signals.midi.clock_offset_ns(clock_origin),
                recording
                    .as_ref()
                    .is_some_and(|rec| rec.midi_playback.is_some()),
            ));
            renderer.configure(RenderSetup {
                controls: arrangement.controls.for_rate(rate_hz),
                graphs,
                midi,
                monitor,
                recording,
                clock_origin,
            });
        }
        if matches!(read, Some(DiskRead::Song(_))) {
            self.status.state = PlaybackState::Opening;
            self.emit(None);
        }
        let device = self.start_device(&config, renderer)?;
        if !allowed(&self.signals) {
            self.midi.close_output();
            return Ok(());
        }
        self.active = Some(ActiveStream {
            device,
            arrangement,
            config,
            meters,
            heartbeat: Heartbeat::new(self.backend.now()),
            preview,
            monitoring: request.monitoring,
        });
        self.disk.publish(|update| {
            update.pipe = Some(Some(pipe));
            update.request = Some(read);
        });
        Ok(())
    }

    fn apply_midi(&mut self, request: &Request) {
        self.midi.update(
            &self.signals,
            request.effective_midi(),
            request.midi_serial,
            request.midi_refresh,
        );
        if let Some(recording) = request
            .recording
            .as_ref()
            .filter(|recording| recording.run.midi_route().is_some())
            && let Some(fault) = self.midi.fault(&self.signals.midi)
        {
            recording.run.stop(fault);
        }
    }

    fn open_midi_monitor(&mut self, request: &Request) {
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.arrangement.is_some())
            || self.pending_effects.is_some()
            || self.status.last_error.is_some()
            || request.recording.is_some()
            || self.signals.panic.load(Acquire)
            || !self.midi.active_route().is_some_and(|route| route.monitor)
        {
            return;
        }
        let Some(plan) = &request.plan else {
            return;
        };
        // A standalone preview stream has no MIDI renderer. Replace it only when monitoring
        // was explicitly requested, not just to hear another preview.
        if self.active.is_some() {
            self.close_stream();
        }
        let output = self
            .status
            .selected
            .as_ref()
            .map_or_else(
                || default_output(&self.status.catalog),
                |choice| Ok(choice.clone()),
            )
            .and_then(|choice| resolve_output(&self.status.catalog, &choice));
        let opened = output
            .map_err(|error| error.to_string())
            .and_then(|output| {
                self.status.selected = Some(output.choice.clone());
                self.start(request, plan, output, None)
            });
        if let Err(error) = opened {
            self.fault(request.epoch, error.into());
        }
    }

    fn preparation(&mut self, epoch: u64, layout: u64) -> crate::plugin::Cancellation {
        self.preparing
            .get_or_insert_with(|| Preparing {
                epoch,
                layout,
                cancel: crate::plugin::Cancellation::default(),
            })
            .cancel
            .clone()
    }

    fn queue_effects(
        &mut self,
        request: &Request,
        arrangement: Arc<Arrangement>,
        rate_hz: u32,
        device_frames: u32,
        destination: EffectsDestination,
    ) {
        if self.pending_effects.is_some() {
            self.preparing = None;
        }
        let cancel = self.preparation(request.epoch, arrangement.controls.layout.id);
        let result = EffectsResult::default();
        let job = PrepareEffects {
            arrangement,
            rate_hz,
            device_frames,
            monitoring: request.monitoring,
            manual: self.backend.manual_recording(),
            cancel,
            result: Arc::clone(&result),
        };
        self.pending_effects = Some(PendingEffects {
            result,
            destination,
        });
        self.disk.publish(|update| update.fx = Some(job));
    }

    fn finish_effects(&mut self, request: &Request) {
        let Some(result) = self.pending_effects.as_ref().and_then(|pending| {
            pending
                .result
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take()
        }) else {
            return;
        };
        let Some(pending) = self.pending_effects.take() else {
            return;
        };
        if result.is_ok() {
            self.loaded = request.plan.as_ref().map(|plan| plan.structure.origin);
        }
        match pending.destination {
            EffectsDestination::Open(open) => {
                if open.recording.is_some()
                    && request
                        .recording
                        .as_ref()
                        .is_some_and(|recording| recording.run.cause().is_some())
                {
                    return;
                }
                let monitor = self.input_connection.is_some()
                    || self.midi.active_route().is_some_and(|route| route.monitor);
                if open.read.is_none()
                    && !monitor
                    && !request.preview.as_ref().is_some_and(|preview| {
                        preview.playing && preview.generation == self.signals.preview.generation()
                    })
                {
                    return;
                }
                if let Err(error) =
                    result.and_then(|graphs| self.finish_open_stream(request, *open, graphs))
                {
                    if let Some(recording) = &request.recording {
                        recording.run.fail(StopCause::Output, &error);
                    }
                    if let Some(preview) = request
                        .preview
                        .as_ref()
                        .filter(|preview| preview.generation == self.signals.preview.generation())
                    {
                        self.status.preview = Some(preview.failed(error.clone()));
                    }
                    self.fault(request.epoch, error.into());
                }
            }
            EffectsDestination::Read(read) => match result {
                Ok(graphs) if self.signals.can_read(request.epoch) => {
                    self.install_fx_read(read, graphs);
                }
                Ok(_) => {}
                Err(error) => {
                    self.fault(request.epoch, error.into());
                }
            },
            EffectsDestination::Idle { output, monitoring } => {
                if let Some(plan) = &request.plan {
                    match result {
                        Ok(graphs) => {
                            self.idle_effects = Some(IdleEffects {
                                arrangement: Arc::clone(plan),
                                output,
                                monitoring,
                                graphs,
                            })
                        }
                        Err(error) => {
                            let mut editor = plan.editor.lock().unwrap_or_else(|e| e.into_inner());
                            let reason: Arc<str> = error.into();
                            editor.pending.retain(|action| {
                                match action {
                                    EditorAction::Open(_, _, receipt) => {
                                        answer(receipt, Err(reason.clone()));
                                    }
                                    EditorAction::Parameters(_, receipt) => {
                                        answer(receipt, Err(reason.clone()));
                                    }
                                    _ => return true,
                                }
                                false
                            });
                            self.editor_error = Some((plan.controls.layout.id, reason));
                        }
                    }
                }
            }
        }
    }

    fn apply(&mut self, request: &Request) {
        if let Some(port) = &request.live {
            self.apply_live(request, port);
            return;
        }
        self.end_live();
        if let Some(preparing) = &mut self.preparing {
            let stale = self.signals.state().0 != request.epoch
                || request
                    .plan
                    .as_ref()
                    .is_none_or(|plan| plan.controls.layout.id != preparing.layout)
                || self.signals.panic.load(Acquire)
                || request
                    .recording
                    .as_ref()
                    .is_some_and(|recording| recording.run.cause().is_some());
            let idle_matches = self.pending_effects.as_ref().is_some_and(|pending| {
                matches!(&pending.destination, EffectsDestination::Idle { output, monitoring }
                    if request.output.as_deref().or(self.status.selected.as_ref()) == Some(output)
                        && *monitoring == request.monitoring)
            });
            if stale || preparing.epoch != request.epoch && !idle_matches {
                self.preparing = None;
                self.pending_effects = None;
            } else {
                preparing.epoch = request.epoch;
            }
        }
        let stale_idle =
            self.idle_effects.as_ref().is_some_and(|idle| {
                !request.plan.as_ref().is_some_and(|plan| {
                    plan.controls.layout.id == idle.arrangement.controls.layout.id
                }) || request
                    .output
                    .as_ref()
                    .is_some_and(|output| **output != idle.output)
                    || request.monitoring != idle.monitoring
            });
        if stale_idle {
            self.idle_effects = None;
            self.editor_error = None;
        } else if let (Some(idle), Some(plan)) = (&mut self.idle_effects, &request.plan) {
            idle.arrangement = Arc::clone(plan);
        }
        self.apply_request(request);
        if self.epoch == Some(request.epoch) {
            self.finish_effects(request);
            self.apply_editor_requests(request);
            self.keep_effects_loaded(request);
            self.apply_preview(request);
            self.signals
                .output_generation
                .store(request.output_generation, Release);
        }
    }

    fn apply_preview(&mut self, request: &Request) {
        let preview = request.preview.as_ref().filter(|preview| {
            preview.generation == self.signals.preview.generation()
                && !self.signals.panic.load(Acquire)
                && request.recording.is_none()
                && request.audition.is_none()
        });
        let Some(preview) = preview else {
            if let Some(active) = &mut self.active {
                active.preview.apply(&self.signals.preview, None);
            }
            self.status.preview = None;
            return;
        };
        if self.status.preview.as_ref().is_some_and(|status| {
            status.generation == preview.generation && status.phase == PreviewPhase::Fault
        }) {
            return;
        }
        let previous = self
            .status
            .preview
            .as_ref()
            .filter(|status| status.generation == preview.generation);
        if self.active.is_none()
            && self.pending_effects.is_none()
            && preview.playing
            && previous.is_none_or(PreviewStatus::is_active)
        {
            let opened = self.open_preview_output(request, preview);
            if let Err(error) = opened {
                self.fault(request.epoch, error.as_str().into());
                self.status.preview = Some(preview.failed(error));
                return;
            }
        }
        if let Some(active) = &mut self.active {
            let continuation = self
                .status
                .preview
                .as_ref()
                .filter(|status| {
                    active.preview.generation() != preview.generation
                        && status.generation == preview.generation
                })
                .map(|status| PreviewRequest {
                    start: status.position(),
                    playing: status.is_active(),
                    ..preview.clone()
                });
            active.preview.apply(
                &self.signals.preview,
                continuation.as_ref().or(Some(preview)),
            );
        }
    }

    fn open_preview_output(
        &mut self,
        request: &Request,
        preview: &PreviewRequest,
    ) -> Result<(), String> {
        if let Some(error) = &self.status.last_error {
            return Err(error.to_string());
        }
        let choice = self
            .status
            .selected
            .as_ref()
            .filter(|choice| choice.rate_hz == preview.rate_hz)
            .ok_or("Select an audio output before starting a preview.")?;
        let output =
            resolve_output(&self.status.catalog, choice).map_err(|error| error.to_string())?;
        let arrangement = if matches!(&preview.source, PreviewSource::Wav(_)) {
            request.plan.clone()
        } else {
            None
        };
        self.open_stream(request, arrangement, output, None, None)
    }

    fn apply_input_refresh(&mut self, request: &Request) {
        if self.last_input_refresh != Some(request.input_refresh) {
            self.status.input_catalog = Arc::new(self.backend.input_catalog());
            self.last_input_refresh = Some(request.input_refresh);
            // Live keeps a running microphone until its stream faults or stops calling back.
            if request.live.is_none()
                && let Some(actual) = &self.status.actual_input
                && let Err(error) = crate::resolve_input(
                    &self.status.input_catalog,
                    actual.choice(),
                    actual.rate_hz(),
                )
            {
                self.input_fault(&error.to_string(), StopCause::CaptureLost);
            }
        }
    }

    fn apply_request(&mut self, request: &Request) {
        if self.signals.state().0 == request.epoch {
            self.apply_midi(request);
        }
        self.apply_input_refresh(request);
        if self.epoch == Some(request.epoch) {
            if request.seamless
                && let (Some(active), Some(plan)) = (&self.active, &request.plan)
                && self.scheduled != Some(plan.controls.layout.id)
            {
                let layout = plan.controls.layout.id;
                let previous = active.arrangement.clone();
                let rate_hz = active.config.choice.rate_hz;
                let device_frames = active
                    .device
                    .telemetry
                    .frames()
                    .or(active.device.estimated_frames)
                    .unwrap_or(256);
                self.scheduled = Some(layout);
                let cancel = self.preparation(request.epoch, layout);
                self.disk.publish(|update| {
                    update.swap = Some(PrepareSwap {
                        request: request.clone(),
                        arrangement: Arc::clone(plan),
                        previous,
                        rate_hz,
                        device_frames,
                        manual: self.backend.manual_recording(),
                        cancel,
                    })
                });
            }
            self.open_midi_monitor(request);
            return;
        }
        if self.signals.state().0 != request.epoch || request.anchor.is_committing(&self.signals) {
            return;
        }
        self.epoch = Some(request.epoch);
        self.scheduled = None;
        self.status.epoch = request.epoch;
        self.status.last_error = request.edit_fault.clone();
        self.status.state = if self.status.last_error.is_some() {
            PlaybackState::Fault
        } else {
            PlaybackState::Stopped
        };
        let old_structure = self.status.structure;
        self.status.structure = request.plan.as_ref().map(|plan| plan.structure);
        let old_ids = std::mem::replace(
            &mut self.status.track_ids,
            request
                .plan
                .as_ref()
                .map_or_else(Arc::default, |plan| Arc::clone(&plan.track_ids)),
        );
        let old_buses = std::mem::replace(
            &mut self.status.bus_ids,
            request
                .plan
                .as_ref()
                .map_or_else(Arc::default, |plan| Arc::clone(&plan.controls.layout.buses)),
        );
        self.closing_meter = self.closing_meter.take().and_then(|frame| {
            rebase_meter(frame, old_structure, &old_ids, &old_buses, &self.status)
        });
        self.status.position_ticks = request.anchor.resolve(&self.signals);
        self.signals
            .automation_anchor_ticks
            .store(self.status.position_ticks, Release);
        self.status.position_frames = None;
        if let Some(choice) = request.output.as_deref() {
            self.status.selected = Some(choice.clone());
        }
        if let Some(audition) = &request.audition {
            if let Err(error) = self.start_audition(request, audition) {
                self.fault(request.epoch, error.into());
            }
            return;
        }
        self.status.audition = None;
        let incompatible = self.active.as_ref().is_some_and(|active| {
            active.arrangement.as_ref().is_none_or(|arrangement| {
                !request.reuses_structure(arrangement.structure, &arrangement.track_ids)
            }) || self.status.selected.as_ref() != Some(&active.config.choice)
                || active.monitoring != request.monitoring
        });
        let monitor_needs_layout = !request.playing
            && (self.input_connection.is_some()
                || self.midi.active_route().is_some_and(|route| route.monitor))
            && self
                .active
                .as_ref()
                .and_then(|active| active.arrangement.as_ref())
                .zip(request.plan.as_ref())
                .is_some_and(|(active, plan)| active.controls.layout.id != plan.controls.layout.id);
        if incompatible || monitor_needs_layout {
            self.close_stream();
            if self.input_connection.is_some() {
                self.last_input_generation = None;
            }
        } else if let (Some(active), Some(plan)) = (&mut self.active, &request.plan)
            && let Some(arrangement) = &mut active.arrangement
            && arrangement.controls.layout.id == plan.controls.layout.id
        {
            *arrangement = Arc::clone(plan);
        } else if !request.playing
            && let Some(old) = self
                .active
                .as_ref()
                .and_then(|active| active.arrangement.as_ref())
        {
            // The stream keeps the old plug-ins until it plays again, but the project no longer
            // hears about changes in their windows.
            old.editors().iter().for_each(|editor| editor.close_all());
        }
        self.retain_media(request);
        if self.apply_recording(request) {
            return;
        }
        self.apply_monitor(request);
        if !request.playing || !self.signals.can_read(request.epoch) {
            self.disk.publish(|update| update.request = Some(None));
            self.open_midi_monitor(request);
            return;
        }
        if let (Some(active), Some(plan)) = (&self.active, &request.plan) {
            let same_layout = active
                .arrangement
                .as_ref()
                .is_some_and(|current| current.controls.layout.id == plan.controls.layout.id);
            let output = active.config.choice.clone();
            let frames = active
                .device
                .telemetry
                .frames()
                .or(active.device.estimated_frames)
                .unwrap_or(256);
            match self.read(request, plan, output.rate_hz) {
                Some(read) if !same_layout => {
                    if let Some(graphs) = self.take_idle_graphs(plan, &output) {
                        self.install_fx_read(read, graphs);
                    } else if self.preparing_idle(&output, request.monitoring) {
                        self.pending_effects.as_mut().unwrap().destination =
                            EffectsDestination::Read(read);
                    } else {
                        self.queue_effects(
                            request,
                            Arc::clone(plan),
                            output.rate_hz,
                            frames,
                            EffectsDestination::Read(read),
                        );
                    }
                }
                read => self
                    .disk
                    .publish(|update| update.request = Some(read.map(DiskRead::Song))),
            }
        } else if let Some(plan) = &request.plan {
            let output = self
                .status
                .selected
                .as_ref()
                .map_or_else(
                    || default_output(&self.status.catalog),
                    |choice| Ok(choice.clone()),
                )
                .and_then(|choice| resolve_output(&self.status.catalog, &choice));
            match output {
                Ok(output) => {
                    self.status.selected = Some(output.choice.clone());
                    if let Err(error) = self.start(request, plan, output, None) {
                        self.fault(request.epoch, error.into());
                    }
                }
                Err(error) => {
                    let error = self
                        .status
                        .catalog
                        .enumeration_error
                        .clone()
                        .unwrap_or_else(|| error.to_string());
                    self.fault(request.epoch, error.into());
                }
            }
        }
    }

    fn install_fx_read(&self, mut read: ReadRequest, graphs: EffectGraphs) {
        let latency = graphs.latency();
        if latency != 0 {
            read.end = ReadEnd::Until(read.plan.end.saturating_add(latency));
        }
        read.routing = Some(graphs);
        self.disk
            .publish(|update| update.request = Some(Some(DiskRead::Song(read))));
    }

    fn retain_media(&mut self, request: &Request) {
        if let Some(plan) = &request.plan {
            let rate_hz = self.status.selected.as_ref().map(|choice| choice.rate_hz);
            let key = (plan.structure, rate_hz);
            if self.cache_scope != Some(key) {
                self.cache_scope = Some(key);
                let retain = Retain {
                    origin: plan.structure.origin,
                    media: Arc::clone(&plan.media),
                    rate_hz,
                };
                self.disk.publish(|update| update.retain = Some(retain));
            }
        }
    }

    fn fault(&mut self, epoch: u64, error: Arc<str>) -> bool {
        if self.signals.state().0 != epoch {
            return false;
        }
        if self.signals.audition_epoch.load(Acquire) == epoch && epoch != 0 {
            self.signals.audition_fault.store(epoch, Release);
        }
        self.signals.fault(epoch);
        self.status.last_error = Some(error);
        self.status.state = PlaybackState::Fault;
        true
    }

    fn take_meters(&mut self) -> Option<MeterFrame> {
        let mut aggregate = self.closing_meter.take();
        if let Some(active) = &mut self.active
            && let Some(arrangement) = &active.arrangement
        {
            let layout = &arrangement.controls.layout;
            while let Ok(frame) = active.meters.pop() {
                if frame.epoch == self.status.epoch
                    && frame.layout == layout.id
                    && !self.status.panic_latched
                {
                    merge_meter(&mut aggregate, frame);
                }
            }
            if let Some(frame) = layout.overloads.take(
                self.status.epoch,
                layout.id,
                arrangement.track_ids.len(),
                layout.buses.len(),
            ) {
                merge_meter(&mut aggregate, frame);
            }
        }
        aggregate
    }

    fn device_frames(&self, choice: &OutputChoice) -> u32 {
        self.last_device_block
            .as_ref()
            .filter(|(known, _)| known == choice)
            .map(|(_, frames)| *frames)
            .or_else(|| device::preferred_device_block(choice))
            .unwrap_or(256)
    }

    /// Loads the plug-ins of `plan` without playing it.
    fn load_idle_effects(
        &mut self,
        request: &Request,
        plan: &Arc<Arrangement>,
    ) -> Result<(), String> {
        let output = self
            .status
            .selected
            .clone()
            .ok_or("Select an output before opening a plug-in editor.")?;
        resolve_output(&self.status.catalog, &output).map_err(|error| error.to_string())?;
        let frames = self.device_frames(&output);
        self.queue_effects(
            request,
            Arc::clone(plan),
            output.rate_hz,
            frames,
            EffectsDestination::Idle {
                output,
                monitoring: request.monitoring,
            },
        );
        Ok(())
    }

    /// An edit such as Undo can replace loaded plug-ins while nothing plays. Without this they
    /// would only load again with the next playback.
    fn keep_effects_loaded(&mut self, request: &Request) {
        let Some(plan) = &request.plan else { return };
        let is_current = self
            .active
            .as_ref()
            .and_then(|active| active.arrangement.as_ref())
            .is_some_and(|active| active.controls.layout.id == plan.controls.layout.id);
        if self.loaded != Some(plan.structure.origin)
            || is_current
            || self.idle_effects.is_some()
            || self.pending_effects.is_some()
            || request.playing
            || request.audition.is_some()
            || request.recording.is_some()
            || self.status.last_error.is_some()
            || self.signals.panic.load(Acquire)
            || plan.effects_empty()
            || plan.effects_failed()
        {
            return;
        }
        // Without an output nothing can load yet, and the output says so itself.
        self.load_idle_effects(request, plan).ok();
    }

    /// The editor of the graph that plays `device`, or nothing while that graph is prepared.
    fn ready_editor(
        &mut self,
        request: &Request,
        plan: &Arc<Arrangement>,
        device: DeviceId,
    ) -> Result<Option<Arc<EditorControl>>, String> {
        // A candidate's telemetry is populated before its page is audible.
        // Do not open an editor until the requested graph actually owns the slot.
        let layout = plan.controls.layout.id;
        let active_layout = self
            .active
            .as_ref()
            .and_then(|active| active.arrangement.as_ref())
            .map(|active| active.controls.layout.id);
        if self.active.is_some() && active_layout != Some(layout) {
            if request.playing {
                if self.signals.arrangement.load(Acquire) == layout
                    || self.pending_effects.is_some()
                {
                    return Ok(None);
                }
                return Err("The plug-in graph is not ready. Retry the slot.".to_owned());
            }
            if request.audition.is_some() {
                return Err("Close the comparison before opening a plug-in editor.".to_owned());
            }
        }
        if active_layout != Some(layout) && self.idle_effects.is_none() {
            if self.pending_effects.is_none() {
                self.load_idle_effects(request, plan)?;
            }
            return Ok(None);
        }
        let editors = plan.editors();
        let editor = editors.into_iter().find(|editor| editor.contains(device));
        editor.map(Some).ok_or_else(|| {
            plan.fx
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .chains
                .iter()
                .find_map(|chain| chain.slot(device)?.reason)
                .map_or_else(
                    || "The plug-in is not ready to open. Check its slot and retry.".to_owned(),
                    |reason| reason.to_string(),
                )
        })
    }

    fn apply_editor_requests(&mut self, request: &Request) {
        let Some(plan) = &request.plan else { return };
        let requeue = |action| {
            plan.editor
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .pending
                .push_front(action);
        };
        loop {
            let action = plan
                .editor
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .pending
                .pop_front();
            let Some(action) = action else { break };
            match action {
                EditorAction::Open(device, tag, receipt) => {
                    let result = match self.ready_editor(request, plan, device) {
                        Ok(None) => {
                            requeue(EditorAction::Open(device, tag, receipt));
                            break;
                        }
                        Ok(Some(editor)) => editor
                            .submit(EditorAction::Open(device, tag, receipt.clone()))
                            .map_err(str::to_owned),
                        Err(error) => Err(error),
                    };
                    self.editor_error = result.err().map(|error| {
                        let reason: Arc<str> = error.into();
                        answer(&receipt, Err(reason.clone()));
                        (plan.controls.layout.id, reason)
                    });
                }
                EditorAction::Parameters(device, receipt) => {
                    let result = match self.ready_editor(request, plan, device) {
                        Ok(None) => {
                            requeue(EditorAction::Parameters(device, receipt));
                            break;
                        }
                        Ok(Some(editor)) => editor
                            .submit(EditorAction::Parameters(device, receipt.clone()))
                            .map_err(str::to_owned),
                        Err(error) => Err(error),
                    };
                    if let Err(error) = result {
                        answer(&receipt, Err(error.into()));
                    }
                }
                EditorAction::Close(device, serial) => {
                    let editor = plan
                        .editors()
                        .into_iter()
                        .find(|editor| editor.contains(device));
                    if let Some(serial) = serial {
                        let result = editor
                            .ok_or("The plug-in changed before its editor could close.")
                            .and_then(|editor| {
                                editor.submit(EditorAction::Close(device, Some(serial)))?;
                                Ok(editor)
                            });
                        let mut commands = plan
                            .editor
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        match result {
                            Ok(editor) => commands.flush = Some((serial, vec![editor])),
                            Err(error) => commands.error = Some((serial, error.into())),
                        }
                    } else {
                        self.editor_error = editor
                            .and_then(|editor| {
                                editor.submit(EditorAction::Close(device, None)).err()
                            })
                            .map(|error| (plan.controls.layout.id, error.into()));
                    }
                }
                EditorAction::Flush(serial) => {
                    let editors = plan.editors();
                    let result = editors
                        .iter()
                        .try_for_each(|editor| editor.submit(EditorAction::Flush(serial)));
                    let mut commands = plan
                        .editor
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    match result {
                        Ok(()) => commands.flush = Some((serial, editors)),
                        Err(error) => commands.error = Some((serial, error.into())),
                    }
                }
                EditorAction::Restore(..) => {
                    unreachable!("state restores go straight to monitor mirrors")
                }
            }
        }
    }

    fn observe_fx(&mut self, request: &Request) {
        let scope = (
            self.status
                .selected_input
                .as_ref()
                .map(|input| input.id().clone()),
            self.status
                .selected
                .as_ref()
                .map(|output| output.id.clone()),
        );
        if self.play_through_scope.as_ref() != Some(&scope) {
            self.status.hardware_monitoring_unavailable = Some(
                device::hardware_direct_unavailable(scope.0.as_ref(), scope.1.as_ref()).into(),
            );
            self.play_through_scope = Some(scope);
        }
        if self.status.estimated_block_frames.is_none()
            && let Some(choice) = &self.status.selected
        {
            if !self
                .last_device_block
                .as_ref()
                .is_some_and(|(known, _)| known == choice)
            {
                self.last_device_block =
                    device::preferred_device_block(choice).map(|frames| (choice.clone(), frames));
            }
            self.status.estimated_block_frames =
                self.last_device_block.as_ref().map(|(_, frames)| *frames);
        }
        let block = device_block(&self.status);
        self.status.processing_block_frames = block.map(|frames| request.monitoring.block(frames));
        self.status.monitoring_mode = block.map_or(MonitoringMode::Standard, |frames| {
            request.monitoring.effective(frames)
        });
        self.status.low_latency_instruments = request.monitoring.instruments;
        let active = self
            .idle_effects
            .as_ref()
            .map(|idle| &idle.arrangement)
            .or_else(|| {
                self.active
                    .as_ref()
                    .and_then(|active| active.arrangement.as_ref())
            });
        if let Some(plan) = active {
            let telemetry = plan.fx.lock().unwrap_or_else(|error| error.into_inner());
            self.status.effects_latency_frames = telemetry.latency;
            let snapshot = telemetry
                .chains
                .iter()
                .map(|fault| fault.status())
                .chain(telemetry.exclusions.iter().cloned());
            if !snapshot.clone().eq(self.status.effects.iter().cloned()) {
                self.status.effects = snapshot.collect();
            }
        } else {
            self.status.effects_latency_frames = 0;
            self.status.effects = Arc::default();
        }
        if let Some(plan) = request.plan.as_ref() {
            let routing = plan
                .routing
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let telemetry = plan.fx.lock().unwrap_or_else(|error| error.into_inner());
            self.status.effects_error = self
                .editor_error
                .as_ref()
                .filter(|(layout, _)| *layout == plan.controls.layout.id)
                .map(|(_, error)| Arc::clone(error))
                .or_else(|| telemetry.error.clone())
                .or_else(|| {
                    telemetry
                        .chains
                        .iter()
                        .filter(|fault| fault.primary)
                        .find_map(|fault| fault.editor.as_ref()?.last_error())
                });
            self.status.plugin_editor_sequence = telemetry
                .chains
                .iter()
                .filter_map(|fault| fault.editor.as_ref())
                .map(|editor| editor.sequence())
                .sum();
            let plugins = routing
                .devices()
                .filter(|insert| insert.unit.key().built_in().is_none());
            let slots = plugins.map(|insert| {
                let state = if insert.bypassed {
                    EffectSlotState::Bypassed
                } else if telemetry.error.is_some() {
                    EffectSlotState::Failed
                } else {
                    EffectSlotState::Preparing
                };
                let fallback = || EffectSlotStatus {
                    device: insert.device,
                    state,
                    editor_open: false,
                    reason: telemetry.error.clone(),
                    failure: telemetry.error.as_ref().map(|_| EffectFailureKind::Render),
                    dropouts: 0,
                    installed_version: None,
                    missing_parameters: Arc::default(),
                    sidechain: false,
                    turnaround: None,
                };
                if insert.bypassed {
                    fallback()
                } else {
                    telemetry
                        .chains
                        .iter()
                        .find_map(|fault| fault.slot(insert.device))
                        .unwrap_or_else(fallback)
                }
            });
            if !slots.clone().eq(self.status.effect_slots.iter().cloned()) {
                self.status.effect_slots = slots.collect();
            }
        } else {
            self.status.effect_slots = Arc::default();
            self.status.plugin_editor_sequence = 0;
            self.status.effects_error = None;
        }
    }

    fn observe(&mut self, request: &Request, error: Option<(u64, String)>) {
        let epoch = request.epoch;
        if self.epoch != Some(epoch) {
            return;
        }
        if self.live.is_some() {
            self.observe_live();
            return;
        }
        if let Some((source_epoch, error)) = error
            && source_epoch == epoch
        {
            self.fault(epoch, error.into());
        }
        let (current, gate) = self.signals.state();
        if current != epoch {
            return;
        }
        let position = self.signals.position(epoch);
        if let (Some(active), Some(plan)) = (&mut self.active, &request.plan)
            && let Some(arrangement) = &mut active.arrangement
            && arrangement.controls.layout.id != plan.controls.layout.id
            && self.signals.rendered_layout.load(Acquire) == plan.controls.layout.id
        {
            *arrangement = Arc::clone(plan);
            self.status.structure = Some(plan.structure);
            self.status.track_ids = Arc::clone(&plan.track_ids);
            self.status.bus_ids = Arc::clone(&plan.controls.layout.buses);
            self.closing_meter = None;
            self.retain_media(request);
        }
        self.status.panic_latched = self.signals.panic.load(Acquire);
        if self.status.panic_latched || self.status.last_error.is_none() {
            self.status.state = state_for_gate(gate, self.status.panic_latched, position.is_some());
        }
        if request.audition.is_none()
            && let Some((frame, rate_hz)) = position
        {
            self.status.position_frames = Some(frame);
            self.status.position_ticks = ticks_at(frame, rate_hz);
        }
        if let Some(active) = &mut self.active {
            let telemetry = &active.device.telemetry;
            let timeout = self.backend.watches_heartbeat()
                && active.heartbeat.timed_out(
                    self.backend.now(),
                    telemetry,
                    is_prereading(gate)
                        || self.status.monitoring
                        || self
                            .status
                            .preview
                            .as_ref()
                            .is_some_and(PreviewStatus::is_active)
                        || self.midi.active_route().is_some_and(|route| route.monitor),
                );
            let fault = telemetry.fault().or(if timeout {
                Some("The audio output stopped responding. Retry or select another output.")
            } else {
                None
            });
            if let Some(fault) = fault {
                if let Some(preview) = request
                    .preview
                    .as_ref()
                    .filter(|preview| preview.generation == self.signals.preview.generation())
                {
                    self.status.preview = Some(preview.failed(fault));
                }
                if self.fault(epoch, fault.into()) {
                    self.close_stream();
                    self.signals.midi.clear();
                }
            } else {
                self.status.position_frames.get_or_insert_with(|| {
                    frame_at(self.status.position_ticks, active.config.choice.rate_hz)
                });
                self.status.estimated_block_frames = active.device.estimated_frames;
                self.status.observed_block_frames = telemetry.frames();
                if let Some(frames) = self
                    .status
                    .observed_block_frames
                    .or(active.device.estimated_frames)
                    && !self
                        .last_device_block
                        .as_ref()
                        .is_some_and(|(choice, old)| {
                            choice == &active.config.choice && *old == frames
                        })
                {
                    self.last_device_block = Some((active.config.choice.clone(), frames));
                }
                self.status.estimated_latency = telemetry.latency();
                self.status.output_timing_estimated = telemetry.timing_estimated();
                self.status.realtime_denied = telemetry.realtime_denied.load(Relaxed);
                self.status.xruns = self.xruns_closed + telemetry.xruns.load(Relaxed);
                if self.status.actual.as_ref() != Some(&active.config) {
                    self.status.actual = Some(active.config.clone());
                }
            }
        }
        if self.active.is_none() {
            self.status.actual = None;
            self.status.estimated_block_frames = None;
            self.status.observed_block_frames = None;
            self.status.estimated_latency = None;
            self.status.output_timing_estimated = false;
            self.status.realtime_denied = false;
            self.status.xruns = self.xruns_closed;
        }
        if self.status.panic_latched {
            self.status.state = PlaybackState::Stopped;
        }
        if let Some(preview) = request.preview.as_ref().filter(|preview| {
            preview.generation == self.signals.preview.generation() && !self.status.panic_latched
        }) && !self
            .status
            .preview
            .as_ref()
            .is_some_and(|status| status.generation == preview.generation && !status.is_active())
        {
            self.status.preview = Some(
                self.active
                    .as_ref()
                    .map_or_else(|| preview.status(), |active| active.preview.status(preview)),
            );
        }
        self.status.dropouts = self.signals.dropouts.load(Relaxed);
        self.status.non_finite_samples = self.signals.non_finite.load(Relaxed);
        self.observe_input();
        self.observe_recording(request);
        self.observe_monitor(request);
        self.observe_fx(request);
        self.midi.forward(&self.signals);
        if self.status.midi_input.as_ref() != self.midi.active_route() {
            self.status.midi_input = self.midi.active_route().cloned();
        }
        self.status.midi_ports = Arc::clone(&self.midi.ports);
        self.status.midi_dropped_events = self.signals.midi.dropped.load(Relaxed);
        self.status.midi_timing_estimated = self.signals.midi.estimated.load(Relaxed);
        let midi_fault = self.midi.fault(&self.signals.midi);
        self.status.midi_overflow = midi_fault == Some(StopCause::MidiOverflow);
        self.status.midi_last_error = self
            .midi
            .error
            .clone()
            .or_else(|| midi_fault.map(|fault| fault.message().into()));
        let meter = self.take_meters();
        self.status.audition =
            audition::status(request, &self.signals, self.status.last_error.clone());
        if self.status.audition.is_some() {
            self.status.state = PlaybackState::Stopped;
        }
        self.emit(meter);
    }
}

fn control_main(
    backend: impl OutputBackend + InputBackend,
    signals: Arc<Signals>,
    requests: Arc<Mailbox<Request>>,
    latest: Arc<Mutex<EngineStatus>>,
    notify: async_channel::Sender<()>,
    midi_input: Consumer<MidiPacket>,
) -> Result<Option<JoinHandle<()>>, AudioError> {
    let disk = Arc::new(Mailbox::default());
    let errors = Arc::new(DiskError::default());
    let preparation = Arc::new(Mailbox::<PrepUpdate>::default());
    let prep_mailbox = Arc::clone(&preparation);
    let prep_signals = Arc::clone(&signals);
    let prep_disk = Arc::clone(&disk);
    let prep_requests = Arc::clone(&requests);
    let preparer = thread::Builder::new()
        .name("foil-audio-disk-prepare".into())
        .spawn(move || {
            loop {
                let update = prep_mailbox.read(std::mem::take);
                if update.stop {
                    break;
                }
                if let Some(read) = update.swap.and_then(|swap| swap.prepare(&prep_signals)) {
                    prep_disk.publish(|update: &mut DiskUpdate| update.ready_swap = Some(read));
                }
                if let Some(fx) = update.fx {
                    fx.prepare();
                    prep_requests.wake();
                }
                prep_mailbox.wait(None);
            }
        })?;
    let disk_signals = Arc::clone(&signals);
    let disk_requests = Arc::clone(&requests);
    let disk_mailbox = Arc::clone(&disk);
    let disk_errors = Arc::clone(&errors);
    let finished = Arc::new(AtomicBool::new(false));
    let disk_finished = Arc::clone(&finished);
    let disk_preparation = Arc::clone(&preparation);
    let worker = thread::Builder::new()
        .name("foil-audio-disk".into())
        .spawn(move || {
            struct WakeOnExit<'a>(&'a AtomicBool, &'a Mailbox<Request>);
            impl Drop for WakeOnExit<'_> {
                fn drop(&mut self) {
                    self.0.store(true, Release);
                    self.1.wake();
                }
            }
            let _wake = WakeOnExit(&disk_finished, &disk_requests);
            disk_main(
                disk_signals,
                &disk_mailbox,
                &disk_requests,
                &disk_errors,
                &disk_preparation,
            );
        });
    let mut control = Control::new(
        backend,
        Arc::clone(&signals),
        latest,
        notify,
        disk,
        midi_input,
    );
    let worker = match worker {
        Ok(worker) => worker,
        Err(error) => {
            preparation.publish(|update| update.stop = true);
            preparer
                .join()
                .map_err(|_| AudioError::ThreadFailed("Disk preparation"))?;
            let error = AudioError::Thread(error);
            let epoch = signals.state().0;
            control.status.epoch = epoch;
            control.fault(epoch, error.to_string().into());
            control.emit(None);
            return Err(error);
        }
    };
    loop {
        let request = requests.read(|request| request.clone());
        if signals.shutdown.load(Acquire) || finished.load(Acquire) {
            break;
        }
        control.refresh(request.refresh);
        control.apply(&request);
        if control.epoch == Some(request.epoch) {
            let error = errors.lock().unwrap_or_else(|err| err.into_inner()).take();
            control.observe(&request, error);
        }
        requests.wait(
            (control.active.is_some()
                || control.idle_effects.is_some()
                || control.active_input.is_some()
                || control.recording.is_some()
                || control.live.is_some()
                || control.midi.needs_poll()
                || control.epoch != Some(request.epoch))
            .then_some(CONTROL_INTERVAL),
        );
    }
    signals.close();
    control.preparing = None;
    control.pending_effects = None;
    control.close_input();
    control.close_stream();
    control.idle_effects = None;
    let record = control.shutdown_recording();
    control.disk.publish(|update| update.shutdown = true);
    preparation.publish(|update| update.stop = true);
    let preparation = preparer
        .join()
        .map_err(|_| AudioError::ThreadFailed("Disk preparation"));
    worker
        .join()
        .map_err(|_| AudioError::ThreadFailed("Disk"))
        .inspect_err(|error| {
            let epoch = signals.state().0;
            control.status.epoch = epoch;
            control.fault(epoch, error.to_string().into());
            control.emit(None);
        })
        .and(preparation)
        .and(crate::render::drain_retired_graphs().map_err(AudioError::Effects))
        .map(|()| record)
}

#[cfg(test)]
mod midi_record_tests;

#[cfg(test)]
mod note_preview_tests;

#[cfg(test)]
#[path = "engine/performance/input_tests.rs"]
mod performance_input_tests;

#[cfg(test)]
mod record_tests;

#[cfg(test)]
mod threaded_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TICKS_PER_SECOND;
    use crate::streaming::{PAGE_COUNT, PAGE_FRAMES};
    use crate::{
        ClipPlan, MasterMix, MeterBallistics, SourceChannels, SourceError, SourceReader, TrackMix,
        peak_db,
    };
    use std::{
        io,
        sync::atomic::{AtomicBool, AtomicUsize},
    };

    const HZ: u32 = 48_000;
    const FRAME: u64 = TICKS_PER_SECOND / HZ as u64;

    #[derive(Default)]
    struct Reads {
        calls: AtomicUsize,
        frames: AtomicUsize,
        open: AtomicUsize,
        max_open: AtomicUsize,
        bad: AtomicBool,
    }

    struct Virtual {
        samples: fn(u64, u64, u32) -> [f32; 2],
        duration_ticks: u64,
        reads: Arc<Reads>,
    }

    struct Reader {
        media: MediaKey,
        samples: fn(u64, u64, u32) -> [f32; 2],
        frames: u64,
        hz: u32,
        reads: Arc<Reads>,
    }

    impl SourceOpener for Virtual {
        fn validate(&self, media: MediaKey) -> Result<(), SourceError> {
            if media.id == 1 && self.reads.bad.load(Relaxed) {
                return Err(io::Error::new(io::ErrorKind::NotFound, "Original.wav changed").into());
            }
            Ok(())
        }

        fn open(&self, media: MediaKey, hz: u32) -> Result<Box<dyn SourceReader>, SourceError> {
            let open = self.reads.open.fetch_add(1, Relaxed) + 1;
            self.reads.max_open.fetch_max(open, Relaxed);
            Ok(Box::new(Reader {
                media,
                samples: self.samples,
                frames: frame_at(self.duration_ticks, hz),
                hz,
                reads: Arc::clone(&self.reads),
            }))
        }
    }

    impl SourceReader for Reader {
        fn read_at(&mut self, first: u64, out: &mut [[f32; 2]]) -> Result<usize, SourceError> {
            self.reads.calls.fetch_add(1, Relaxed);
            let count = out.len().min(self.frames.saturating_sub(first) as usize);
            self.reads.frames.fetch_add(count, Relaxed);
            for (i, frame) in out[..count].iter_mut().enumerate() {
                *frame = (self.samples)(self.media.id, first + i as u64, self.hz);
            }
            Ok(count)
        }
    }

    impl Drop for Reader {
        fn drop(&mut self) {
            self.reads.open.fetch_sub(1, Relaxed);
        }
    }

    pub(super) fn session(count: usize, end_frames: u64, channels: SourceChannels) -> ProjectPlan {
        // Session origins come from a process-wide counter; a fixed small origin collides with a
        // real Session built by another test in the same process and skips its plan install.
        let structure = StructureKey {
            origin: u64::MAX / 2,
            structure_revision: 1,
        };
        let tracks = (0..count as u64)
            .map(|i| TrackPlan {
                id: 800 + i,
                kind: crate::TrackKind::Audio,
                play_overlaps: false,
                clips: vec![ClipPlan {
                    id: 20_000 + i,
                    range_ticks: 0..end_frames * FRAME,
                    layer: 0,
                    fades: crate::FadePlan::default(),
                    source: ClipSource::Wav {
                        media: MediaKey {
                            id: i + 1,
                            fingerprint: 3,
                        },
                        channels,
                        source_start_ticks: 0,
                        source_duration_ticks: end_frames * FRAME,
                        virtual_pcm: false,
                    },
                }],
            })
            .collect();
        ProjectPlan {
            tracks,
            structure,
            mix: MixState {
                structure,
                tracks: vec![TrackMix::default(); count],
                clip_gains_db: vec![0.0; count],
                master: MasterMix::default(),
                ..MixState::default()
            },
        }
    }

    // Internal plans let the lower-level tests exercise frame boundaries and unsupported
    // structure independently of what Session's import command permits.
    struct Harness {
        engine: AudioEngine,
        output: ManualOutput,
        opener: Arc<dyn SourceOpener>,
    }

    impl std::ops::Deref for Harness {
        type Target = AudioEngine;

        fn deref(&self) -> &AudioEngine {
            &self.engine
        }
    }

    impl std::ops::DerefMut for Harness {
        fn deref_mut(&mut self) -> &mut AudioEngine {
            &mut self.engine
        }
    }

    impl Harness {
        fn set_plan(&mut self, plan: ProjectPlan) -> Result<(), AudioError> {
            self.engine
                .client
                .set_plan(plan, Arc::clone(&self.opener), InstallMode::Stop)?;
            self.engine.publish();
            Ok(())
        }

        fn sync_mix(
            &mut self,
            mix: &MixState,
            live: Option<(MixSlot, f32)>,
        ) -> Result<(), AudioError> {
            self.engine.client.sync_mix(mix, live)
        }

        fn seek(&mut self, ticks: u64) {
            self.engine.seek(Time::from_ticks(ticks));
        }

        fn set_loop(&mut self, range: Range<u64>) -> Result<(), AudioError> {
            self.engine.set_loop(Some(
                Time::from_ticks(range.start)..Time::from_ticks(range.end),
            ))
        }

        fn select_rate(&mut self, rate_hz: u32) -> Result<(), AudioError> {
            let mut choice = self.engine.poll().selected.unwrap();
            choice.rate_hz = rate_hz;
            self.engine.select_output(choice)
        }

        fn pump(&mut self) -> bool {
            self.output.pump()
        }

        fn render(&mut self, out: &mut [f32], channels: usize) {
            self.output.render(out, channels);
        }

        fn cache_usage(&self) -> (usize, usize) {
            self.output.cache_usage()
        }
    }

    fn driver(
        plan: ProjectPlan,
        samples: fn(u64, u64, u32) -> [f32; 2],
        seconds: u64,
    ) -> (Harness, Arc<Reads>) {
        let reads = Arc::new(Reads::default());
        let opener: Arc<dyn SourceOpener> = Arc::new(Virtual {
            samples,
            duration_ticks: seconds * TICKS_PER_SECOND,
            reads: Arc::clone(&reads),
        });
        let (engine, output) = AudioEngine::with_manual_source(HZ, Arc::clone(&opener)).unwrap();
        let mut playback = Harness {
            engine,
            output,
            opener,
        };
        playback.set_plan(plan).unwrap();
        (playback, reads)
    }

    fn pump(driver: &mut Harness) -> usize {
        let mut pages = 0;
        while driver.pump() {
            pages += 1;
        }
        pages
    }

    fn near(actual: f32, expected: f32) {
        assert!((actual - expected).abs() < 1e-5, "{actual} != {expected}");
    }

    fn pair(actual: &[f32], expected: [f32; 2]) {
        near(actual[0], expected[0]);
        near(actual[1], expected[1]);
    }

    #[test]
    fn curve_edits_reach_the_running_graph_without_another_layout() {
        use foil_project::session::{
            Command, Param,
            automation::{
                AutomationEdit, AutomationOp, AutomationPoint, Interpolation, PluginParameter,
            },
            routing::{PluginKey, PluginState, RoutingEdit, RoutingOp},
        };

        let mut song = Session::empty();
        song.execute(Command::AddAudioTrack).unwrap();
        let channel = song.channels()[0].id();
        let key = PluginKey::Clap {
            id: "org.foil.fixture".into(),
            version: "1".into(),
            instrument: false,
        };
        let unit = PluginState::new(key, "Fixture", Arc::from([]));
        let insert = RoutingOp::Insert {
            channel,
            index: 0,
            unit,
        };
        let edit = RoutingEdit::new(&song, insert);
        song.execute(Command::Routing(edit)).unwrap();
        let device = song.channels()[0].plugins().next().unwrap();
        let param = Param::Plugin { device, address: 1 };
        let parameter = Arc::new(PluginParameter::new("Mix", "", 0. ..1., false).unwrap());

        let (mut engine, _) = AudioEngine::with_manual_output(48_000).unwrap();
        engine.set_project(&song).unwrap();
        let running = |engine: &AudioEngine| {
            let plan = engine.client.request.plan.as_ref().unwrap();
            let addresses = plan.curves.addresses(&[DeviceId::Plugin(device)]);
            (plan.controls.layout.id, addresses[0].to_vec())
        };
        let (layout, none) = running(&engine);
        assert!(none.is_empty());
        for (op, expected) in [
            (
                AutomationOp::Insert(AutomationPoint::new(0, 0.5, Interpolation::Linear)),
                &[1][..],
            ),
            (AutomationOp::SetEnabled(false), &[]),
        ] {
            let edit = AutomationEdit::plugin(&song, param, Arc::clone(&parameter), op);
            song.execute(Command::Automation(edit)).unwrap();
            engine.sync_mix(&song, None).unwrap();
            assert_eq!(running(&engine), (layout, expected.to_vec()));
        }
        // A clip edit keeps the graph, so it has to keep the table that graph reads.
        song.execute(Command::Undo).unwrap();
        engine.apply_clip_edit(&song, None).unwrap();
        assert_eq!(running(&engine), (layout, vec![1]));
    }

    #[test]
    fn editor_state_sync_also_publishes_routing_values() {
        use foil_project::session::{
            ChannelId, DeviceId,
            routing::{AuKey, PluginKey, PluginState},
        };

        let mut plan = session(1, 24_000, SourceChannels::Stereo);
        let device = DeviceId::Plugin("00000000-0000-0000-0000-000000000001".parse().unwrap());
        let state = |bytes: &'static [u8]| {
            PluginState::new(
                PluginKey::AudioUnit {
                    component: AuKey::new(u32::from_be_bytes(*b"aufx"), 1, 1),
                    version: 1,
                },
                "Fixture",
                Arc::from(bytes),
            )
        };
        plan.mix.tempo = Some(TempoMap::audio());
        plan.mix.routing.tempo = plan.mix.tempo.clone();
        plan.mix.routing.sources = vec![vec![crate::routing::Insert {
            device,
            unit: state(b"old"),
            bypassed: true,
            key: None,
        }]];
        plan.mix.routing.outputs = vec![None];
        plan.mix.routing.buses = vec![crate::routing::Bus {
            id: ChannelId::Fx("00000000-0000-0000-0000-000000000002".parse().unwrap()),
            chain: Vec::new(),
            mix: TrackMix {
                audible: true,
                ..TrackMix::default()
            },
            output: None,
        }];
        plan.mix.routing.sends = vec![crate::routing::Send {
            enabled: true,
            locked: true,
            ..crate::routing::Send::default()
        }];
        let mut mix = plan.mix.clone();
        let (mut driver, _) = driver(plan, |_, _, _| [0.25; 2], 1);
        driver.play().unwrap();
        pump(&mut driver);
        let mut out = [0.; 512];
        driver.render(&mut out, 2);
        pair(&out[510..], [0.5; 2]);

        let arrangement = driver.engine.client.request.plan.as_ref().unwrap();
        let layout = arrangement.controls.layout.id;
        let fault = Arc::new(FxFault::new(
            "Fixture".into(),
            Arc::from([device]),
            crate::routing::ChainRole::Insert,
            Some(true),
        ));
        fault
            .editor
            .as_ref()
            .unwrap()
            .acknowledge_state(device, Arc::from(&b"new"[..]));
        arrangement.fx.lock().unwrap().chains.push(fault);
        mix.routing.sources[0][0].unit = state(b"new");
        mix.routing.sends[0].level_db = -6.;
        mix.routing.buses[0].mix.gain_db = -6.;
        driver.sync_mix(&mix, None).unwrap();

        assert_eq!(
            driver
                .engine
                .client
                .request
                .plan
                .as_ref()
                .unwrap()
                .controls
                .layout
                .id,
            layout
        );
        driver.render(&mut out, 2);
        pair(&out[510..], [0.25 + 0.25 * 10_f32.powf(-12. / 20.); 2]);
    }

    #[test]
    fn au_instrument_editor_state_sync_survives_a_failed_native_mirror() {
        use foil_project::session::{
            DeviceId,
            routing::{AuKey, PluginKey, PluginState},
        };

        let mut plan = session(1, 24_000, SourceChannels::Stereo);
        plan.tracks.push(TrackPlan {
            id: 801,
            kind: crate::TrackKind::Instrument,
            play_overlaps: false,
            clips: Vec::new(),
        });
        plan.mix.tracks.push(TrackMix::default());
        let device = DeviceId::Plugin("b2083cc5-26a5-4d55-aa1c-a5e7925a9853".parse().unwrap());
        let state = |bytes: &'static [u8]| {
            PluginState::new(
                PluginKey::AudioUnit {
                    component: AuKey::new(u32::from_be_bytes(*b"aumu"), 1, 1),
                    version: 1,
                },
                "Instrument",
                Arc::from(bytes),
            )
        };
        plan.mix.tempo = Some(TempoMap::audio());
        plan.mix.routing.tempo = plan.mix.tempo.clone();
        plan.mix.routing.sources = vec![vec![], vec![]];
        plan.mix.routing.outputs = vec![None; 2];
        plan.mix.routing.instruments = vec![
            None,
            Some(crate::routing::Insert {
                device,
                unit: state(b"before"),
                bypassed: false,
                key: None,
            }),
        ];
        let mut mix = plan.mix.clone();
        let (mut driver, _) = driver(plan, |_, _, _| [0.25; 2], 1);
        let arrangement = Arc::clone(driver.engine.client.request.plan.as_ref().unwrap());
        let instrument = |primary| {
            Arc::new(FxFault::new(
                "Instrument".into(),
                Arc::from([device]),
                crate::routing::ChainRole::Instrument,
                Some(primary),
            ))
        };
        let primary = instrument(true);
        let mirror = instrument(false);
        primary
            .editor
            .as_ref()
            .unwrap()
            .acknowledge_state(device, Arc::from(&b"after"[..]));
        mirror.fail(EffectFailureKind::Render, "Mirror stopped".into());
        arrangement
            .fx
            .lock()
            .unwrap()
            .chains
            .extend([Arc::clone(&primary), Arc::clone(&mirror)]);

        mix.routing.instruments[1].as_mut().unwrap().unit = state(b"after");
        driver.sync_mix(&mix, None).unwrap();
        assert!(Arc::ptr_eq(
            driver.engine.client.request.plan.as_ref().unwrap(),
            &arrangement
        ));
        assert!(arrangement.routing.lock().unwrap().same_graph(&mix.routing));
        assert!(!primary.is_stopped());
        assert_eq!(mirror.status().error.as_deref(), Some("Mirror stopped"));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn au_instrument_arrangement_swap_and_undo_keep_the_loop_and_unrelated_audio() {
        use foil_project::session::{
            DeviceId,
            routing::{AuKey, PluginKey, PluginState},
        };

        let initial = session(1, 3, SourceChannels::Stereo);
        let mut with_au = initial.clone();
        with_au.structure.structure_revision += 1;
        with_au.mix.structure = with_au.structure;
        with_au.tracks.push(TrackPlan {
            id: 801,
            kind: crate::TrackKind::Instrument,
            play_overlaps: false,
            clips: Vec::new(),
        });
        with_au.mix.tracks.push(TrackMix::default());
        with_au.mix.tempo = Some(TempoMap::audio());
        with_au.mix.routing.tempo = with_au.mix.tempo.clone();
        with_au.mix.routing.sources = vec![vec![], vec![]];
        with_au.mix.routing.outputs = vec![None; 2];
        let device = DeviceId::Plugin("daae03be-195f-4057-91af-501fb9176623".parse().unwrap());
        with_au.mix.routing.instruments = vec![
            None,
            Some(crate::routing::Insert {
                device,
                unit: PluginState::new(
                    PluginKey::AudioUnit {
                        component: AuKey::new(u32::from_be_bytes(*b"aumu"), 1, 1),
                        version: 1,
                    },
                    "Unavailable instrument",
                    Arc::from([]),
                ),
                bypassed: false,
                key: None,
            }),
        ];

        let waveform = |_: u64, frame: u64, _: u32| [0.125 + frame as f32 / 16., 0.];
        let mut undo = initial.clone();
        undo.structure.structure_revision += 2;
        undo.mix.structure = undo.structure;
        let (mut driver, _) = driver(initial, waveform, 1);
        driver.set_loop(0..3 * FRAME).unwrap();
        driver.play().unwrap();
        pump(&mut driver);
        let mut out = [0.; 128 * 2];
        driver.render(&mut out, 2);
        let epoch = driver.poll().epoch;
        let mut position = 128;
        for (plan, has_au) in [(with_au, true), (undo, false)] {
            let structure = plan.structure;
            let loop_range = driver.engine.client.request.loop_range.clone();
            driver
                .engine
                .client
                .set_plan(
                    plan,
                    Arc::clone(&driver.opener),
                    InstallMode::Arrangement(loop_range),
                )
                .unwrap();
            driver.engine.publish();
            for _ in 0..(PAGE_COUNT + 2) * PAGE_FRAMES / 128 {
                pump(&mut driver);
                driver.render(&mut out, 2);
                for stereo in out.as_chunks::<2>().0 {
                    pair(stereo, waveform(1, position % 3, HZ));
                    position += 1;
                }
                if driver.poll().structure == Some(structure) {
                    break;
                }
            }
            let status = driver.poll();
            assert_eq!(status.structure, Some(structure));
            assert_eq!(status.position_frames, Some(position % 3));
            assert_eq!(status.epoch, epoch);
            assert_eq!(status.state, PlaybackState::Playing);
            assert_eq!(
                status
                    .effect_slots
                    .iter()
                    .find(|slot| slot.device == device)
                    .map(|slot| slot.state),
                has_au.then_some(EffectSlotState::Failed)
            );
        }
        assert_eq!(driver.output.output_starts(), 1);
    }

    #[test]
    fn mixer_applies_live_and_committed_gains_and_balances_on_real_samples() {
        let plan = session(2, 24_000, SourceChannels::Mono);
        let mut mix = plan.mix.clone();
        let mut plan = plan;
        let ClipSource::Wav { channels, .. } = &mut plan.tracks[1].clips[0].source else {
            unreachable!()
        };
        *channels = SourceChannels::Stereo;
        let (mut driver, _) = driver(
            plan,
            |media, _, _| if media == 1 { [0.5, 0.5] } else { [0.25, -0.5] },
            1,
        );
        mix.tracks[1].audible = false;
        driver.sync_mix(&mix, None).unwrap();
        driver.play().unwrap();
        assert_eq!(pump(&mut driver), PAGE_COUNT);
        let mut out = [0.; 240 * 4];
        driver.render(&mut out[..4], 4);
        pair(&out, [0.353553, 0.353553]);
        driver
            .sync_mix(&mix, Some((MixSlot::TrackPan(0), -100.0)))
            .unwrap();
        driver.render(&mut out, 4);
        assert!(out[0] > 0.353553 && out[0] < 0.5);
        pair(&out[956..], [0.5, 0.0]);
        assert!(out.as_chunks::<4>().0.iter().all(|f| f[2..] == [0., 0.]));
        mix.tracks[0].gain_db = -6.;
        mix.tracks[0].pan_percent = -100.;
        driver.sync_mix(&mix, None).unwrap();
        driver.render(&mut out, 4);
        pair(&out[956..], [0.5 * 0.501187, 0.]);
        mix.clip_gains_db[0] = -6.;
        mix.master.gain_db = -6.;
        mix.master.balance_percent = 50.;
        mix.tracks[1].audible = true;
        driver.sync_mix(&mix, None).unwrap();
        driver.render(&mut out, 4);
        pair(
            &out[956..],
            [
                (0.5 * 0.501187 * 0.501187 + 0.25) * 0.501187 * 0.5,
                -0.5 * 0.501187,
            ],
        );
        mix.tracks[0].audible = false;
        mix.master = MasterMix::default();
        driver.sync_mix(&mix, None).unwrap();
        driver.render(&mut out, 4);
        pair(&out[956..], [0.25, -0.5]);
        mix.master.mute = true;
        driver.sync_mix(&mix, None).unwrap();
        driver.render(&mut out, 4);
        pair(&out[956..], [0.0, 0.0]);
    }

    #[test]
    fn pans_mono_and_stereo_in_both_directions_and_balances_master_left() {
        for (channels, pan, balance, expected) in [
            (SourceChannels::Mono, 100., 0., [0., 0.5]),
            (SourceChannels::Mono, 50., 0., [0.1913417, 0.4619398]),
            (SourceChannels::Mono, -50., 0., [0.4619398, 0.1913417]),
            (SourceChannels::Stereo, 50., 0., [0.25, -0.25]),
            (SourceChannels::Stereo, -50., 0., [0.5, -0.125]),
            (SourceChannels::Stereo, 0., -25., [0.5, -0.1875]),
        ] {
            let mut plan = session(1, 512, channels);
            plan.mix.tracks[0].pan_percent = pan;
            plan.mix.master.balance_percent = balance;
            let samples: fn(u64, u64, u32) -> [f32; 2] = match channels {
                SourceChannels::Mono => |_, _, _| [0.5; 2],
                SourceChannels::Stereo => |_, _, _| [0.5, -0.25],
            };
            let (mut driver, _) = driver(plan, samples, 1);
            let mut out = [0.0; 2];
            driver.play().unwrap();
            pump(&mut driver);
            driver.render(&mut out, 2);
            pair(&out, expected);
        }
    }

    #[test]
    fn ramps_linearly_for_221_frames_and_retargets_only_changed_coefficients() {
        let plan = session(1, 4_096, SourceChannels::Stereo);
        let mut mix = plan.mix.clone();
        let (mut driver, _) = driver(plan, |_, _, _| [0.5; 2], 1);
        driver.select_rate(44_100).unwrap();
        driver.play().unwrap();
        pump(&mut driver);
        let mut out = [0.0; 222 * 2];
        driver.render(&mut out[..2], 2);
        pair(&out, [0.5; 2]);

        let target = 0.5 * 10_f32.powf(-6.0 / 20.0);
        mix.tracks[0].gain_db = -6.0;
        driver.sync_mix(&mix, None).unwrap();
        driver.render(&mut out[..73 * 2], 2);
        // Publish a different coefficient snapshot without changing the track target.
        mix.master.balance_percent = 25.0;
        driver.sync_mix(&mix, None).unwrap();
        driver.render(&mut out[73 * 2..], 2);
        for (i, frame) in out.as_chunks::<2>().0.iter().enumerate() {
            near(
                frame[1],
                0.5 + (target - 0.5) * (i + 1).min(221) as f32 / 221.0,
            );
        }

        mix.tracks[0].gain_db = 0.0;
        driver.sync_mix(&mix, None).unwrap();
        driver.render(&mut out[..55 * 2], 2);
        let midpoint = target + (0.5 - target) * 55.0 / 221.0;
        near(out[55 * 2 - 1], midpoint);
        mix.tracks[0].gain_db = -12.0;
        driver.sync_mix(&mix, None).unwrap();
        driver.render(&mut out, 2);
        let target = 0.5 * 10_f32.powf(-12.0 / 20.0);
        for (i, frame) in out.as_chunks::<2>().0.iter().enumerate() {
            near(
                frame[1],
                midpoint + (target - midpoint) * (i + 1).min(221) as f32 / 221.0,
            );
        }
    }

    #[test]
    fn integer_callbacks_convert_stereo_and_fill_spare_channels_and_tail_with_equilibrium() {
        fn check<T: cpal::SizedSample + cpal::FromSample<f32> + PartialEq + std::fmt::Debug>(
            positive: T,
            negative: T,
            silence: T,
        ) {
            let plan = session(1, 1, SourceChannels::Stereo);
            let (mut driver, _) = driver(plan, |_, _, _| [0.5, -0.5], 1);
            let mut out = [positive; 12];
            driver.play().unwrap();
            pump(&mut driver);
            driver.output.render_converted(&mut out, 4);
            assert_eq!(out[..4], [positive, negative, silence, silence]);
            assert_eq!(out[4..], [silence; 8]);
            driver.stop();
            out.fill(positive);
            driver.output.render_converted(&mut out, 4);
            assert_eq!(out, [silence; 12]);
        }
        check::<i32>(1 << 30, -(1 << 30), 0);
        check::<i16>(16_384, -16_384, 0);
        check::<u16>(49_152, 16_384, 32_768);
    }

    #[test]
    fn clipping_in_a_partial_window_survives_stop_without_a_further_callback() {
        let plan = session(1, 8_000, SourceChannels::Stereo);
        let (mut driver, _) = driver(plan, |_, _, _| [1.5, 0.], 1);
        driver.play().unwrap();
        pump(&mut driver);
        driver.render(&mut [0.0; 256 * 2], 2);
        driver.stop();
        let status = driver.poll();
        assert_eq!(status.state, PlaybackState::Stopped);
        let frame = status.meters.unwrap();
        assert_eq!(frame.epoch, status.epoch);
        let reading = frame.master();
        assert_eq!(reading.peak, [0.; 2]);
        let mut meter = MeterBallistics::default();
        meter.advance(Some(reading), Duration::ZERO);
        assert!(meter.clipped);
        assert!(
            meter
                .sides
                .iter()
                .all(|side| side.level_db == f32::NEG_INFINITY)
        );
    }

    #[test]
    fn seek_discards_queued_and_partial_levels_but_preserves_clip_events() {
        let plan = session(1, 20_000, SourceChannels::Stereo);
        let (mut driver, _) = driver(
            plan,
            |_, frame, _| {
                if frame < 2_000 {
                    [1.5, 0.75]
                } else {
                    [0.125, -0.25]
                }
            },
            1,
        );
        driver.play().unwrap();
        pump(&mut driver);
        let mut out = [0.0; 1_856 * 2];
        driver.render(&mut out, 2); // one queued window and one partial window
        driver.seek(3_000 * FRAME);
        driver.render(&mut out, 2); // recycle and flush without consuming the new epoch
        let status = driver.poll();
        let stale = status.meters.unwrap();
        assert_eq!(stale.epoch, status.epoch);
        assert_eq!(stale.master().peak, [0.; 2]);
        assert_ne!(stale.master().overload_serial, 0);
        pump(&mut driver);
        assert!(driver.poll().meters.is_none());
        driver.render(&mut out, 2);
        let fresh = driver.poll().meters.unwrap();
        assert_eq!(fresh.epoch, status.epoch);
        assert_eq!(fresh.master().peak, [0.125, 0.25]);
        assert_eq!(fresh.master().overload_serial, 0);
    }

    #[test]
    fn structure_change_preserves_only_surviving_track_latches_by_id() {
        let plan = session(2, 8_000, SourceChannels::Stereo);
        let (mut driver, _) = driver(
            plan.clone(),
            |media, _, _| if media == 2 { [1.5, 0.] } else { [0.25, 0.] },
            1,
        );
        driver.play().unwrap();
        pump(&mut driver);
        driver.render(&mut [0.0; 256 * 2], 2);

        let mut next = plan;
        next.structure.structure_revision += 1;
        next.mix.structure = next.structure;
        next.tracks.remove(0);
        next.mix.tracks.remove(0);
        next.mix.clip_gains_db.remove(0);
        driver.set_plan(next).unwrap();
        assert!(!driver.pump()); // closes the old stream without one more callback
        let status = driver.poll();
        assert_eq!(&*status.track_ids, &[801]);
        let reading = status.meters.unwrap().tracks()[0];
        assert_eq!(reading.peak, [0.; 2]);
        assert_ne!(reading.overload_serial, 0);
    }

    #[test]
    fn post_fader_overload_hold_and_reset() {
        let mut plan = session(3, 20_000, SourceChannels::Stereo);
        plan.mix.tracks[2].audible = false;
        let mut mix = plan.mix.clone();
        let (mut driver, _) = driver(plan, |_, _, _| [0.75, -0.25], 1);
        driver.play().unwrap();
        pump(&mut driver);
        let mut out = [0.; 1600 * 2];
        driver.render(&mut out, 2);
        pair(&out, [1., -0.5]);
        let frame = driver.poll().meters.unwrap();
        assert_eq!(frame.tracks()[0].peak, [0.75, 0.25]);
        assert_eq!(frame.tracks()[2].peak, [0., 0.]);
        assert_eq!(frame.master().peak, [1.5, 0.5]);
        near(peak_db(frame.master().peak[0]), 3.521825);

        let mut ballistics = MeterBallistics::default();
        ballistics.advance(Some(frame.master()), Duration::ZERO);
        assert!(ballistics.clipped);
        ballistics.reset_clip(driver.meter_serial());
        ballistics.advance(Some(frame.master()), Duration::ZERO);
        assert!(!ballistics.clipped);
        ballistics.advance(None, Duration::from_millis(500));
        near(ballistics.number_db(), 3.521825);
        near(ballistics.sides[0].level_db, 3.521825 - 12.);
        ballistics.advance(None, Duration::from_millis(750));
        near(ballistics.number_db(), 3.521825 - 6.);
        near(ballistics.sides[0].level_db, 3.521825 - 30.);

        driver.render(&mut out, 2);
        let fresh = driver.poll().meters.unwrap();
        ballistics.advance(Some(fresh.master()), Duration::ZERO);
        assert!(ballistics.clipped);
        mix.tracks[1].audible = false;
        driver.sync_mix(&mix, None).unwrap();
        driver.render(&mut out, 2);
        pair(&out[out.len() - 2..], [0.75, -0.25]);
    }

    #[test]
    fn meter_queue_merges_overload_on_full_and_flushes_short_eof() {
        let plan = session(1, 1600 * 10 + 1, SourceChannels::Stereo);
        let (mut driver, _) = driver(
            plan,
            |_, frame, _| {
                if frame == 1600 * 9 + 5 {
                    [1.25, 0.]
                } else {
                    [0., 0.5]
                }
            },
            1,
        );
        driver.play().unwrap();
        let mut out = [0.; 1600 * 2];
        pump(&mut driver);
        for _ in 0..10 {
            driver.render(&mut out, 2);
        }
        assert_eq!(driver.poll().meters.unwrap().master().peak, [0., 0.5]);
        driver.render(&mut out[..2], 2);
        let status = driver.poll();
        assert_eq!(status.state, PlaybackState::Ended);
        let combined = status.meters.unwrap().master();
        assert_eq!(combined.peak, [1.25, 0.5]);
        assert_ne!(combined.overload_serial, 0);
    }

    #[test]
    fn clips_skip_gaps_zero_length_intervals_and_isolate_clip_ramps() {
        let mut plan = session(1, 2, SourceChannels::Stereo);
        let mut next = plan.tracks[0].clips[0].clone();
        next.id += 1;
        next.range_ticks = 6 * FRAME..8 * FRAME;
        let mut zero = next.clone();
        zero.id += 1;
        zero.range_ticks = FRAME * 4..FRAME * 4 + 1;
        plan.tracks[0].clips.extend([zero, next]);
        plan.mix.clip_gains_db = vec![0., 0., -6.];
        let (mut driver, _) = driver(plan, |_, _, _| [0.5, -0.5], 1);
        driver.play().unwrap();
        assert_eq!(pump(&mut driver), 1);
        let mut out = [0.; 32];
        driver.render(&mut out[..2], 2);
        pair(&out, [0.5, -0.5]);
        driver.render(&mut out, 2);
        pair(&out[..2], [0.5, -0.5]);
        assert_eq!(out[2..10], [0.; 8]);
        pair(&out[10..], [0.5 * 0.501187, -0.5 * 0.501187]);
        pair(&out[12..], [0.5 * 0.501187, -0.5 * 0.501187]);
        assert_eq!(out[14..], [0.; 18]);
        let status = driver.poll();
        assert_eq!(status.state, PlaybackState::Ended);
        assert_eq!(status.position_frames, Some(8));
        assert_eq!(status.dropouts, 0);
    }

    #[test]
    fn exact_loop_wrap_lead_in_and_explicit_seek_after_out() {
        let plan = session(1, 96_000, SourceChannels::Stereo);
        let waveform = |_: u64, frame: u64, _: u32| [frame as f32 / 96_000., 0.];
        let (mut driver, _) = driver(plan, waveform, 3);
        assert!(driver.set_loop(FRAME..FRAME * 24_000).is_err());
        driver.set_loop(FRAME * 10_000..FRAME * 34_000).unwrap();
        driver.seek(FRAME * 33_999);
        driver.play().unwrap();
        pump(&mut driver);
        let mut out = [0.; 8];
        driver.render(&mut out, 2);
        for (sample, frame) in out
            .as_chunks::<2>()
            .0
            .iter()
            .zip([33_999, 10_000, 10_001, 10_002])
        {
            pair(sample, waveform(1, frame, HZ));
        }
        assert_eq!(driver.poll().position_frames, Some(10_003));
        driver.seek(FRAME * 9_999);
        driver.render(&mut out, 2);
        pump(&mut driver);
        driver.render(&mut out, 2);
        for (sample, frame) in out.as_chunks::<2>().0.iter().zip(9_999..10_003) {
            pair(sample, waveform(1, frame, HZ));
        }
        driver.seek(FRAME * 95_998);
        driver.render(&mut out, 2);
        pump(&mut driver);
        driver.render(&mut out, 2);
        pair(&out, waveform(1, 95_998, HZ));
        assert_eq!(out[4..], [0.; 4]);
        assert_eq!(driver.poll().state, PlaybackState::Ended);
    }

    #[test]
    fn very_short_song_repeats_inside_a_page_without_drift() {
        for period in [1, 3] {
            let plan = session(1, period, SourceChannels::Stereo);
            let (mut driver, reads) =
                driver(plan, |_, frame, _| [0.5 + frame as f32 * 0.125, 0.], 1);
            driver.set_loop(0..period * FRAME).unwrap();
            driver.play().unwrap();
            assert_eq!(pump(&mut driver), PAGE_COUNT);
            let mut out = [0.; 4097 * 2];
            driver.render(&mut out, 2);
            for (index, stereo) in out.as_chunks::<2>().0.iter().enumerate() {
                pair(stereo, [0.5 + (index as u64 % period) as f32 * 0.125, 0.]);
            }
            assert_eq!(driver.poll().position_frames, Some(4097 % period));
            assert_eq!(reads.calls.load(Relaxed), 1);
        }
    }

    #[test]
    fn seek_preroll_counts_only_pages_from_the_current_epoch() {
        let plan = session(1, 48_000, SourceChannels::Stereo);
        let waveform = |_: u64, frame: u64, _: u32| [0.125 + frame as f32 / 48_000., 0.];
        let (mut driver, reads) = driver(plan, waveform, 1);
        driver.play().unwrap();
        for _ in 0..4 {
            assert!(driver.pump());
        }
        let mut out = [0.; 2];
        driver.render(&mut out, 2);
        pair(&out, waveform(1, 0, HZ));

        let target = 8 * 2048;
        driver.seek(target * FRAME);
        // The callback still holds a partially consumed page and the ready
        // queue has three old pages ahead of the three new ones.
        for _ in 0..3 {
            assert!(driver.pump());
        }
        assert_eq!(reads.calls.load(Relaxed), 7);
        driver.render(&mut out, 2);
        assert_eq!(out, [0.; 2]);
        let status = driver.poll();
        assert_eq!(status.state, PlaybackState::Buffering);
        assert_eq!(status.position_frames, Some(target));
        assert_eq!(status.dropouts, 0);

        assert!(driver.pump());
        driver.render(&mut out, 2);
        pair(&out, waveform(1, target, HZ));
        assert_eq!(driver.poll().position_frames, Some(target + 1));
    }

    #[test]
    fn starvation_saturation_and_rate_changes_preserve_the_right_position() {
        let plan = session(1, 96_000, SourceChannels::Stereo);
        let waveform = |_: u64, frame: u64, hz: u32| [0.25 + frame as f32 / (4. * hz as f32), 0.];
        let (mut driver, reads) = driver(plan, waveform, 2);
        driver.play().unwrap();
        let mut out = vec![10.; (PAGE_COUNT * PAGE_FRAMES + 7) * 2];
        for ready in 1..=3 {
            assert!(driver.pump());
            assert_eq!(reads.calls.load(Relaxed), ready);
            driver.render(&mut out[..2], 2);
            assert_eq!(out[..2], [0., 0.]);
            let status = driver.poll();
            assert_eq!(status.state, PlaybackState::Buffering);
            assert_eq!(status.position_frames, Some(0));
            assert_eq!(status.dropouts, 0);
        }
        assert!(driver.pump());
        driver.render(&mut out[..2], 2);
        pair(&out, waveform(1, 0, HZ));
        assert_eq!(driver.poll().state, PlaybackState::Playing);
        assert_eq!(pump(&mut driver), 4);
        driver.render(&mut out[2..], 2);
        pair(
            &out[(PAGE_COUNT * PAGE_FRAMES - 1) * 2..],
            waveform(1, (PAGE_COUNT * PAGE_FRAMES - 1) as u64, HZ),
        );
        assert!(
            out[PAGE_COUNT * PAGE_FRAMES * 2..]
                .iter()
                .all(|&sample| sample == 0.)
        );
        let ready_at = (PAGE_COUNT * PAGE_FRAMES) as u64;
        let status = driver.poll();
        assert_eq!(status.position_frames, Some(ready_at));
        assert_eq!(status.dropouts, 1);
        assert_eq!(status.state, PlaybackState::Buffering);
        let before_refill = reads.calls.load(Relaxed);
        for ready in 1..=3 {
            assert!(driver.pump());
            assert_eq!(reads.calls.load(Relaxed), before_refill + ready);
            driver.render(&mut out[..2], 2);
            assert_eq!(out[..2], [0., 0.]);
            let status = driver.poll();
            assert_eq!(status.state, PlaybackState::Buffering);
            assert_eq!(status.position_frames, Some(ready_at));
            assert_eq!(status.dropouts, 1);
        }
        assert!(driver.pump());
        // The priority signal can release waveform work as soon as the
        // rebuffer threshold is met, even before the next callback.
        assert_eq!(driver.poll().state, PlaybackState::Playing);
        driver.render(&mut out[..2], 2);
        pair(&out, waveform(1, ready_at, HZ));
        assert_eq!(driver.poll().dropouts, 1);
        pump(&mut driver);
        driver.seek(FRAME * 1900);
        driver.seek(FRAME * 32_000);
        driver.stop();
        driver.play().unwrap();
        driver.render(&mut out[..2], 2);
        assert_eq!(out[..2], [0., 0.]);
        pump(&mut driver);
        driver.render(&mut out[..2], 2);
        pair(&out, waveform(1, 32_000, HZ));
        let previous = driver.poll();
        let elapsed = previous.position_ticks;
        let id = previous.catalog.devices[1].id.clone();
        let choice = OutputChoice {
            id,
            rate_hz: 44_100,
            ..previous.selected.unwrap()
        };
        driver.select_output(choice.clone()).unwrap();
        driver.render(&mut out[..2], 2);
        assert_eq!(out[..2], [0., 0.]);
        let changed = driver.poll();
        assert_eq!(changed.state, PlaybackState::Stopped);
        assert_eq!(changed.position_ticks, elapsed);
        assert_eq!(changed.position_frames, Some(frame_at(elapsed, 44_100)));
        assert!(changed.actual.is_none());
        assert!(changed.last_error.is_none());
        assert!(!driver.pump());
        assert_eq!(driver.cache_usage(), (0, 0));
        assert_eq!(reads.open.load(Relaxed), 0);
        driver.play().unwrap();
        pump(&mut driver);
        driver.render(&mut out[..2], 2);
        pair(&out, waveform(1, changed.position_frames.unwrap(), 44_100));
        assert_eq!(driver.poll().actual.unwrap().choice, choice);
    }

    #[test]
    fn changed_cached_source_faults_atomically_and_panic_survives_structure_change() {
        let plan = session(2, 100_000, SourceChannels::Stereo);
        let (mut driver, reads) = driver(plan.clone(), |_, _, _| [0.1, 0.], 3);
        driver.play().unwrap();
        pump(&mut driver);
        let mut out = [0.; 2];
        driver.render(&mut out, 2);
        pair(&out, [0.2, 0.]);
        driver.seek(0);
        driver.render(&mut out, 2);
        reads.bad.store(true, Relaxed);
        assert_eq!(pump(&mut driver), 0);
        driver.render(&mut out, 2);
        assert_eq!(out, [0., 0.]);
        let fault = driver.poll();
        assert_eq!(fault.state, PlaybackState::Fault);
        assert!(fault.last_error.unwrap().contains("Original.wav"));
        assert_eq!(fault.dropouts, 0);
        driver.panic_output();
        let mut next = plan;
        next.structure.structure_revision += 1;
        next.mix.structure = next.structure;
        next.tracks.remove(0);
        next.mix.tracks.remove(0);
        next.mix.clip_gains_db.remove(0);
        driver.set_plan(next).unwrap();
        assert!(driver.poll().panic_latched);
        let installed = driver.poll();
        assert_eq!(installed.track_ids.as_ref(), &[801]);
        assert!(installed.last_error.is_none());
        assert_eq!(pump(&mut driver), 0);
        assert_eq!(driver.cache_usage().0, 1);
        assert!(matches!(driver.play(), Err(AudioError::PanicLatched)));
        driver.select_rate(44_100).unwrap();
        driver.resume_output();
        assert_eq!(pump(&mut driver), 0);
        driver.render(&mut out, 2);
        assert_eq!(out, [0., 0.]);
        driver.play().unwrap();
        pump(&mut driver);
        driver.render(&mut out, 2);
        pair(&out, [0.1, 0.]);
    }

    #[test]
    fn long_sources_seek_without_scanning_and_reuse_bounded_cached_pages() {
        let end = u64::from(HZ) * 7200;
        let plan = session(32, end, SourceChannels::Stereo);
        let (mut driver, reads) = driver(
            plan,
            |_, frame, _| {
                [
                    if frame.is_multiple_of(2) {
                        0.003
                    } else {
                        -0.003
                    },
                    0.,
                ]
            },
            7200,
        );
        driver.play().unwrap();
        assert_eq!(pump(&mut driver), PAGE_COUNT);
        assert_eq!(reads.frames.load(Relaxed), 32 * PAGE_COUNT * PAGE_FRAMES);
        let mut out = [0.; 2];
        driver.render(&mut out, 2);
        pair(&out, [0.096, 0.]);
        driver.seek((end - 17) * FRAME);
        driver.render(&mut out, 2);
        assert_eq!(pump(&mut driver), 1);
        driver.render(&mut out, 2);
        pair(&out, [-0.096, 0.]);
        assert_eq!(driver.poll().position_frames, Some(end - 16));
        assert_eq!(reads.calls.load(Relaxed), 32 * (PAGE_COUNT + 1));
        driver.seek(0);
        driver.render(&mut out, 2);
        assert_eq!(pump(&mut driver), PAGE_COUNT);
        assert_eq!(reads.calls.load(Relaxed), 32 * (PAGE_COUNT + 1));

        let mut block = [0.; PAGE_FRAMES * 2];
        for _ in 0..121 {
            driver.render(&mut block, 2);
            assert_eq!(pump(&mut driver), 1);
        }
        assert_eq!(driver.cache_usage(), (32, 64 * 1024 * 1024));
        assert!(reads.frames.load(Relaxed) < 10_000_000);

        let before_seek = reads.calls.load(Relaxed);
        driver.seek(128 * PAGE_FRAMES as u64 * FRAME);
        driver.render(&mut out, 2);
        assert!(driver.pump());
        assert_eq!(reads.calls.load(Relaxed), before_seek);
        driver.seek(0);
        driver.render(&mut out, 2);
        assert!(driver.pump());
        assert_eq!(reads.calls.load(Relaxed), before_seek + 32);

        driver.shutdown();
        assert_eq!(pump(&mut driver), 0);
        assert_eq!(driver.cache_usage(), (0, 0));
        assert_eq!(reads.open.load(Relaxed), 0);
    }

    #[test]
    fn open_readers_never_exceed_the_limit_even_with_more_media_than_tracks() {
        let mut plan = session(MAX_TRACKS, 1, SourceChannels::Stereo);
        let mut second = plan.tracks[0].clips[0].clone();
        second.id += MAX_TRACKS as u64;
        let ClipSource::Wav { media, .. } = &mut second.source else {
            unreachable!()
        };
        media.id += MAX_TRACKS as u64;
        second.range_ticks = FRAME..FRAME * 2;
        plan.tracks[0].clips.push(second);
        plan.mix.clip_gains_db.push(0.0);
        let (mut driver, reads) = driver(plan, |_, _, _| [0.005, 0.], 1);
        driver.play().unwrap();
        assert_eq!(pump(&mut driver), 1);
        let mut out = [0.0; 4];
        driver.render(&mut out, 2);
        pair(&out, [0.64, 0.0]);
        pair(&out[2..], [0.005, 0.0]);
        assert_eq!(reads.calls.load(Relaxed), 129);
        assert_eq!(reads.max_open.load(Relaxed), 128);
        assert_eq!(reads.open.load(Relaxed), 128);
        assert_eq!(driver.cache_usage(), (128, 129 * 2048 * 8));
    }

    #[test]
    fn fractional_clip_boundaries_pad_or_truncate_without_shifting_adjacent_audio() {
        let mut plan = session(1, 2, SourceChannels::Stereo);
        let first = &mut plan.tracks[0].clips[0];
        first.range_ticks = FRAME / 2 - 1..FRAME * 3 / 2 + 1;
        let ClipSource::Wav {
            source_duration_ticks,
            ..
        } = &mut first.source
        else {
            unreachable!()
        };
        *source_duration_ticks = first.range_ticks.end - first.range_ticks.start;
        let mut second = first.clone();
        second.id += 1;
        second.range_ticks = FRAME * 3 / 2 + 1..FRAME * 3 + 1;
        let ClipSource::Wav {
            media,
            source_duration_ticks,
            ..
        } = &mut second.source
        else {
            unreachable!()
        };
        media.id += 1;
        *source_duration_ticks = second.range_ticks.end - second.range_ticks.start;
        plan.tracks[0].clips.push(second);
        plan.mix.clip_gains_db.push(0.0);
        let (mut driver, reads) = driver(
            plan,
            |media, frame, _| [media as f32 * 0.125 + frame as f32 * 0.125, 0.],
            1,
        );
        driver.play().unwrap();
        assert_eq!(pump(&mut driver), 1);
        let mut out = [0.0; 8];
        driver.render(&mut out, 2);
        assert_eq!(out, [0.125, 0.0, 0.0, 0.0, 0.25, 0.0, 0.0, 0.0]);
        let status = driver.poll();
        assert_eq!(status.state, PlaybackState::Ended);
        assert_eq!(status.position_frames, Some(3));
        // Cache pages stop at each file's rounded EOF, not the shorter output span.
        assert_eq!(reads.frames.load(Relaxed), 3);
    }

    #[test]
    fn source_origin_before_project_start_rounds_half_frame_toward_later_time() {
        for (trim, first_source_frame) in [
            (FRAME / 2 - 1, 0),
            (FRAME / 2, 0),
            (FRAME / 2 + 1, 1),
            (FRAME * 3 / 2, 1),
            (FRAME * 3 / 2 + 1, 2),
        ] {
            let mut plan = session(1, 8, SourceChannels::Stereo);
            let clip = &mut plan.tracks[0].clips[0];
            clip.range_ticks = 0..3 * FRAME;
            let ClipSource::Wav {
                source_start_ticks, ..
            } = &mut clip.source
            else {
                unreachable!()
            };
            *source_start_ticks = trim;
            let waveform = |_, frame, _| [frame as f32 / 8.0, -(frame as f32) / 16.0];
            let (mut driver, _) = driver(plan, waveform, 1);
            driver.play().unwrap();
            pump(&mut driver);
            let mut out = [0.0; 6];
            driver.render(&mut out, 2);
            for (i, sample) in out.as_chunks::<2>().0.iter().enumerate() {
                pair(sample, waveform(1, first_source_frame + i as u64, HZ));
            }
            assert_eq!(driver.poll().state, PlaybackState::Ended);
        }
    }

    #[test]
    fn rejects_clip_edits_from_another_project_or_track_order_without_stopping() {
        let plan = session(2, 8, SourceChannels::Stereo);
        let waveform = |_: u64, frame: u64, _: u32| [(frame as f32 + 1.) / 16., 0.];
        let (mut driver, _) = driver(plan.clone(), waveform, 1);
        driver.play().unwrap();
        pump(&mut driver);
        let mut out = [0.; 2];
        driver.render(&mut out, 2);
        assert_eq!(out, [0.125, 0.]);
        let before = driver.poll();

        let mut reordered = plan.clone();
        reordered.structure.structure_revision += 1;
        reordered.mix.structure = reordered.structure;
        reordered.tracks.swap(0, 1);
        let mut other = plan;
        other.structure.origin += 1;
        other.mix.structure = other.structure;
        let opener = Arc::clone(&driver.opener);
        for replacement in [reordered, other] {
            assert!(matches!(
                driver.engine.client.set_plan(
                    replacement,
                    Arc::clone(&opener),
                    InstallMode::Edit(None)
                ),
                Err(AudioError::Plan(
                    "Clip edits require the same project and tracks."
                ))
            ));
        }

        driver.render(&mut out, 2);
        assert_eq!(out, [0.25, 0.]);
        let after = driver.poll();
        assert_eq!(after.state, PlaybackState::Playing);
        assert_eq!(after.structure, before.structure);
        assert_eq!(after.position_frames, Some(2));
    }

    #[test]
    fn tempo_map_overlapping_wav_clips_validate_and_end_at_the_latest_clip() {
        let mut plan = session(1, 8, SourceChannels::Stereo);
        let mut covering = plan.tracks[0].clips[0].clone();
        covering.id += 1;
        covering.layer = 1;
        covering.range_ticks = FRAME..3 * FRAME;
        plan.tracks[0].clips.push(covering);
        plan.mix.clip_gains_db.push(0.);
        assert_eq!(validate_plan(&plan).unwrap().0, 8 * FRAME);
    }

    #[test]
    fn tempo_map_review_midi_clips_still_may_not_overlap() {
        use foil_project::session::midi::{MidiClipInput, MidiEdit, MidiOp};

        let mut session = Session::empty();
        let part = |name, start| MidiClipInput::new(name, start, 3_840, vec![], vec![]);
        let edit = MidiEdit::new(
            &session,
            vec![MidiOp::AddTrack {
                name: "Piano".into(),
                clips: vec![part("First", 0), part("Second", 3_840)],
            }],
        );
        session
            .execute(foil_project::session::Command::Midi(edit))
            .unwrap();
        let (_, mut plan, _) = SessionMix::prepare(&session).unwrap();
        validate_plan(&plan).unwrap();

        // Only the order of the ranges is wrong: both clips stay MIDI on an instrument track.
        plan.tracks[0].clips[1].range_ticks.start -= 1;
        assert!(matches!(
            validate_plan(&plan),
            Err(AudioError::Plan(
                "Clips must have valid ordered ranges, and only WAV clips may overlap."
            ))
        ));
    }

    #[test]
    fn tempo_map_crossfade_peers_are_found_by_id_and_stay_inside_their_sources() {
        let mut plan = session(1, 8, SourceChannels::Stereo);
        let mut cover = plan.tracks[0].clips[0].clone();
        cover.id += 1;
        cover.layer = 1;
        cover.range_ticks = FRAME..2 * FRAME;
        let mut right = plan.tracks[0].clips[0].clone();
        right.id += 2;
        right.range_ticks = 4 * FRAME..8 * FRAME;
        let ClipSource::Wav {
            source_start_ticks, ..
        } = &mut right.source
        else {
            unreachable!()
        };
        *source_start_ticks = 2 * FRAME;
        let left = &mut plan.tracks[0].clips[0];
        left.range_ticks = 0..4 * FRAME;
        left.fades.crossfade = Some((right.id, [FRAME, FRAME]));
        let peer = right.id;
        plan.tracks[0].clips.extend([cover, right]);
        plan.mix.clip_gains_db = vec![0.; 3];
        assert_eq!(validate_plan(&plan).unwrap().0, 8 * FRAME);

        for crossfade in [
            // The clip next in order does not end where the crossfade is.
            (peer - 1, [FRAME, FRAME]),
            // The incoming clip has too little source before its start.
            (peer, [3 * FRAME, FRAME]),
            // The outgoing source ends before the tail does.
            (peer, [FRAME, 5 * FRAME]),
        ] {
            let mut invalid = plan.clone();
            invalid.tracks[0].clips[0].fades.crossfade = Some(crossfade);
            assert!(matches!(
                validate_plan(&invalid),
                Err(AudioError::Plan("Invalid WAV fade or crossfade bounds."))
            ));
        }
    }

    #[test]
    fn rejects_out_of_bounds_source_intervals_before_replacing_the_plan() {
        let plan = session(1, 2, SourceChannels::Stereo);
        let (mut driver, _) = driver(plan.clone(), |_, _, _| [0.25, -0.25], 1);
        for (start, duration) in [(1, 2 * FRAME), (u64::MAX, u64::MAX)] {
            let mut invalid = plan.clone();
            invalid.structure.structure_revision += 1;
            invalid.mix.structure = invalid.structure;
            let clip = &mut invalid.tracks[0].clips[0];
            let ClipSource::Wav {
                source_start_ticks,
                source_duration_ticks,
                ..
            } = &mut clip.source
            else {
                unreachable!()
            };
            *source_start_ticks = start;
            *source_duration_ticks = duration;
            assert!(matches!(
                driver.set_plan(invalid),
                Err(AudioError::Plan("A WAV clip exceeds its source range."))
            ));
        }
        driver.play().unwrap();
        pump(&mut driver);
        let mut out = [0.0; 4];
        driver.render(&mut out, 2);
        assert_eq!(out, [0.25, -0.25, 0.25, -0.25]);
        assert_eq!(driver.poll().state, PlaybackState::Ended);
    }

    #[test]
    fn non_finite_output_becomes_silence_and_track_limit_is_atomic() {
        let plan = session(1, 2, SourceChannels::Stereo);
        let (mut driver, _) = driver(plan, |_, _, _| [f32::NAN, -2.], 1);
        let mut too_many = session(129, 100, SourceChannels::Stereo);
        too_many.structure.structure_revision += 1;
        too_many.mix.structure = too_many.structure;
        assert!(matches!(
            driver.set_plan(too_many),
            Err(AudioError::TrackLimit { count: 129 })
        ));
        driver.play().unwrap();
        pump(&mut driver);
        let mut out = [f32::NAN; 4];
        driver.render(&mut out, 2);
        assert_eq!(out, [0., -1., 0., -1.]);
        assert_eq!(driver.poll().non_finite_samples, 2);
    }

    #[test]
    fn tempo_map_loop_minimum_follows_the_beat_at_the_loop_start() {
        use foil_project::time::{MeterChange, TempoPoint, TempoRate, Transition};

        let point = |pulse, bpm| {
            TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), Transition::Hold)
        };
        // Bar 3 starts at four seconds: 2/2 at 60 BPM, a two-second beat.
        let map = TempoMap::new(
            vec![point(0, 120.), point(7_680, 60.)],
            vec![
                MeterChange::new(1, 4, 4).unwrap(),
                MeterChange::new(3, 2, 2).unwrap(),
            ],
        )
        .unwrap();
        let seconds = |seconds: u64| Time::from_frames(seconds * 48_000, 48_000).unwrap();
        for (start, beat) in [(0, seconds(1).ticks() / 2), (4, seconds(2).ticks())] {
            let start = seconds(start);
            let range = start..Time::from_ticks(start.ticks() + beat);
            let mut range = loop_at_tempo(&map, Some(range)).unwrap().unwrap();
            let song_end = seconds(20).ticks();
            assert!(valid_loop(&range, song_end));
            range.range_ticks.end -= 1;
            assert!(!valid_loop(&range, song_end));
        }
    }

    #[test]
    fn tempo_map_change_installs_new_controls_for_the_same_structure() {
        let mut plan = session(1, 24_000, SourceChannels::Stereo);
        plan.mix.tempo = Some(TempoMap::audio());
        plan.mix.routing.tempo = plan.mix.tempo.clone();
        let mut mix = plan.mix.clone();
        let (mut driver, _) = driver(plan, |_, _, _| [0.25; 2], 1);
        let layout = |driver: &Harness| {
            let plan = driver.engine.client.request.plan.as_ref().unwrap();
            plan.controls.layout.id
        };
        let before = layout(&driver);
        driver.engine.client.sync_mix(&mix, None).unwrap();
        assert_eq!(layout(&driver), before);

        mix.tempo = Some(TempoMap::demo());
        mix.routing.tempo = mix.tempo.clone();
        driver.engine.client.sync_mix(&mix, None).unwrap();
        assert_ne!(layout(&driver), before);
        assert!(driver.engine.client.mix.tempo == mix.tempo);
    }

    #[test]
    fn tempo_map_edit_reinstalls_the_song_and_a_marker_edit_does_not() {
        use crate::project::tests::{add_piano, set_marker, set_tempo_points};
        use foil_project::session::midi::{MidiClipInput, NoteInput};

        let mut session = Session::empty();
        add_piano(
            &mut session,
            MidiClipInput::new(
                "Part",
                0,
                7_680,
                vec![NoteInput::new(0, 69, 3_840, 960, 100)],
                vec![],
            ),
        );
        let (mut engine, mut output) = AudioEngine::with_manual_output(HZ).unwrap();
        engine.set_project(&session).unwrap();
        let layout = |engine: &AudioEngine| {
            let plan = engine.client.request.plan.as_ref().unwrap();
            plan.controls.layout.id
        };
        let installed = layout(&engine);

        set_marker(&mut session, "Chorus", 3_840);
        engine.apply_arrangement(&session, None).unwrap();
        assert_eq!(layout(&engine), installed);

        // The note moves from two seconds to one second plus two 60 BPM quarters.
        set_tempo_points(&mut session, &[(0, 120.), (1_920, 60.)]);
        engine.apply_arrangement(&session, None).unwrap();
        assert_ne!(layout(&engine), installed);
        engine.play().unwrap();
        let mut pcm = vec![[0.; 2]; 4 * HZ as usize];
        for block in pcm.chunks_mut(512) {
            while output.pump() {}
            output.render(block.as_flattened_mut(), 2);
        }
        let onset = 3 * HZ as usize;
        assert!(pcm[..onset].iter().all(|frame| *frame == [0.; 2]));
        assert!(pcm[onset..onset + 64].iter().any(|frame| *frame != [0.; 2]));
    }
}
