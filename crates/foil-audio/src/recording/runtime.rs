use std::{
    fmt,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::*},
    },
};

use foil_project::{
    session::{ChannelId, Session, midi::MidiRecordMode, storage::ProjectFile},
    time::TempoMap,
};

use super::{
    FrameSchedule, InputSetup, RecordSchedule, RecordedMidiPass, RecordingFile, RecordingLayout,
    RecordingPass, RecordingRegistration, RecordingTrack, StoredRecording, midi::MidiSchedule,
};
use crate::{AudioError, MidiInputRoute, StructureKey, project};

#[derive(Clone, Debug)]
pub struct RecordingDestination {
    pub(crate) recovery_dir: PathBuf,
    pub(crate) project: Option<PathBuf>,
}

impl RecordingDestination {
    pub fn new(recovery_dir: PathBuf, project: Option<PathBuf>) -> Self {
        Self {
            recovery_dir,
            project,
        }
    }

    pub fn recovery_dir(&self) -> &Path {
        &self.recovery_dir
    }
    pub fn project(&self) -> Option<&Path> {
        self.project.as_deref()
    }
}

/// A fixed project revision and input routing. Building a plan does not open files or devices.
#[derive(Debug)]
pub struct RecordingPlan {
    pub(crate) structure: StructureKey,
    pub(crate) revision: u64,
    pub(crate) setup: Option<InputSetup>,
    midi: Option<(usize, MidiInputRoute)>,
    instruments: Vec<(usize, ChannelId)>,
    pub(crate) schedule: RecordSchedule,
    pub(crate) destination: RecordingDestination,
    pub(crate) base: ProjectFile,
    pub(crate) tracks: Vec<(usize, RecordingTrack)>,
    pub(crate) tempo: TempoMap,
}

impl RecordingPlan {
    pub fn new(
        session: &Session,
        setup: InputSetup,
        schedule: RecordSchedule,
        destination: RecordingDestination,
    ) -> Result<Self, AudioError> {
        // Both supported device rates are checked at start, when the actual rate is known.
        setup.validate(session, 48_000)?;
        let tracks = session
            .channels()
            .iter()
            .filter(|channel| channel.id().is_source())
            .enumerate()
            .filter_map(|(slot, channel)| {
                setup
                    .tracks()
                    .iter()
                    .find(|track| track.track() == channel.id() && track.is_armed())
                    .map(|track| {
                        RecordingTrack::new(channel, track.route().channels())
                            .map(|track| (slot, track))
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if tracks.is_empty() {
            return Err(AudioError::Plan(
                "Arm an audio track with an input route before recording.",
            ));
        }
        Self::prepare(session, Some(setup), schedule, destination, tracks)
    }

    pub fn midi(
        session: &Session,
        route: MidiInputRoute,
        schedule: RecordSchedule,
        destination: RecordingDestination,
    ) -> Result<Self, AudioError> {
        Self::prepare(session, None, schedule, destination, Vec::new())?.with_midi(route)
    }

    pub fn with_midi(mut self, route: MidiInputRoute) -> Result<Self, AudioError> {
        let &(slot, _) = self
            .instruments
            .iter()
            .find(|(_, track)| *track == route.track)
            .ok_or(AudioError::Plan(
                "Choose an instrument track for MIDI recording.",
            ))?;
        if route.channel.is_some_and(|channel| channel >= 16) {
            return Err(AudioError::Plan("Choose All or MIDI channel 1–16."));
        }
        self.midi = Some((slot, route));
        Ok(self)
    }

    fn prepare(
        session: &Session,
        setup: Option<InputSetup>,
        schedule: RecordSchedule,
        destination: RecordingDestination,
        tracks: Vec<(usize, RecordingTrack)>,
    ) -> Result<Self, AudioError> {
        let tempo = session.tempo().clone();
        schedule.validate(&tempo)?;
        let base = session
            .to_project_file()
            .map_err(AudioError::RecordingSnapshot)?;
        Ok(Self {
            structure: project::structure(session),
            revision: session.revision(),
            setup,
            midi: None,
            instruments: session
                .channels()
                .iter()
                .filter(|channel| channel.id().is_source())
                .enumerate()
                .filter(|(_, channel)| channel.is_instrument())
                .map(|(slot, channel)| (slot, channel.id()))
                .collect(),
            schedule,
            destination,
            base,
            tracks,
            tempo,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct RecordingId(pub(crate) u64);

impl RecordingId {
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RecordingPhase {
    #[default]
    Idle,
    Preparing,
    CountingIn(u8),
    Preroll,
    WaitingForPunch,
    Recording(u64),
    Finalizing,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RecordingStatus {
    pub id: Option<RecordingId>,
    pub phase: RecordingPhase,
    pub elapsed_frames: u64,
    pub recorded_frames: u64,
    pub rate_hz: Option<u32>,
    pub directory: Option<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RecordingEnd {
    Stopped,
    ScheduleEnded,
    SizeLimitReached,
    Panic,
    Shutdown,
    Failed(String),
}

impl fmt::Display for RecordingEnd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stopped => "Stopped",
            Self::ScheduleEnded => "Punch complete",
            Self::SizeLimitReached => "WAV size limit reached",
            Self::Panic => "Output was muted by Panic.",
            Self::Shutdown => "The audio project closed.",
            Self::Failed(message) => message,
        })
    }
}

/// Owned exactly once by the consumer. Release the registration only after applying the
/// passes and saving a recovery snapshot. Dropping it leaves the run available for recovery.
#[derive(Debug)]
#[non_exhaustive]
pub struct RecordingResult {
    pub id: RecordingId,
    pub origin: u64,
    pub revision: u64,
    pub rate_hz: u32,
    pub files: Vec<RecordingFile>,
    pub common_frames: u64,
    /// First-generation MIDI extent before clipping it to the WAV files, if armed.
    pub midi_frames: Option<u64>,
    pub passes: Vec<RecordingPass>,
    pub midi_passes: Vec<RecordedMidiPass>,
    pub end: RecordingEnd,
    pub directory: PathBuf,
    pub registration: Option<RecordingRegistration>,
}

impl RecordingResult {
    /// A short final pass stays on its original lane when a full pass precedes it.
    pub fn activates(&self, pass: &RecordingPass) -> bool {
        pass.activates()
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StopCause {
    Stop = 1,
    ScheduleEnd,
    SizeLimit,
    Panic,
    Shutdown,
    CaptureLost,
    CaptureInvalid,
    CaptureOverflow,
    Clock,
    Output,
    Starved,
    CommitOverflow,
    Storage,
    InputTimeout,
    InputXrun,
    OutputXrun,
    MidiOverflow,
    MidiDisconnected,
    MidiTiming,
}

impl StopCause {
    fn from_raw(raw: u8) -> Option<Self> {
        Some(match raw {
            1 => Self::Stop,
            2 => Self::ScheduleEnd,
            3 => Self::SizeLimit,
            4 => Self::Panic,
            5 => Self::Shutdown,
            6 => Self::CaptureLost,
            7 => Self::CaptureInvalid,
            8 => Self::CaptureOverflow,
            9 => Self::Clock,
            10 => Self::Output,
            11 => Self::Starved,
            12 => Self::CommitOverflow,
            13 => Self::Storage,
            14 => Self::InputTimeout,
            15 => Self::InputXrun,
            16 => Self::OutputXrun,
            17 => Self::MidiOverflow,
            18 => Self::MidiDisconnected,
            19 => Self::MidiTiming,
            _ => return None,
        })
    }

    pub(crate) fn drain_input(self) -> bool {
        matches!(self, Self::Stop | Self::ScheduleEnd)
    }
    pub(crate) fn failed(self) -> bool {
        !matches!(self, Self::Stop | Self::ScheduleEnd | Self::SizeLimit)
    }

    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::CaptureLost => "The audio input disconnected.",
            Self::InputXrun => "The audio input reported an xrun.",
            Self::OutputXrun => "The audio output reported an xrun.",
            Self::MidiOverflow => "The recording MIDI queue lost events.",
            Self::MidiDisconnected => "The MIDI input disconnected.",
            Self::MidiTiming => "The MIDI input clock became discontinuous.",
            Self::CaptureInvalid => "The input sent malformed or non-finite samples.",
            Self::CaptureOverflow => "The recording input queue lost samples.",
            Self::Clock => {
                "The device clocks became discontinuous or drifted beyond the recording limit."
            }
            Self::Output => "The audio output stopped.",
            Self::Starved => "The audio output ran out of accompaniment data.",
            Self::CommitOverflow => "The recording output queue lost a committed block.",
            Self::Storage => "The recording files could not be written.",
            Self::InputTimeout => "The audio input did not supply the remaining samples in time.",
            _ => "Recording stopped.",
        }
    }
}

pub(crate) struct RecordingRun {
    pub(crate) id: RecordingId,
    pub(crate) origin: u64,
    pub(crate) revision: u64,
    pub(crate) rate_hz: u32,
    pub(crate) schedule: FrameSchedule,
    pub(crate) destination: RecordingDestination,
    pub(crate) layout: RecordingLayout,
    pub(crate) suppressed: [u64; 2],
    midi_route: Option<MidiInputRoute>,
    stop: AtomicU8,
    input_fault: AtomicU8,
    input_complete: AtomicBool,
    detail: Mutex<Option<String>>,
    pub(crate) output_closed: AtomicBool,
    pub(crate) elapsed_frames: AtomicU64,
    pub(crate) recorded_frames: AtomicU64,
    pub(crate) last_write_end: AtomicU64,
    pub(crate) midi_dropped: AtomicU64,
    pub(crate) output_estimated: AtomicBool,
    pub(crate) input_estimated: AtomicBool,
    pub(crate) result: Mutex<Option<RecordingResult>>,
}

impl RecordingRun {
    pub(crate) fn new(
        id: RecordingId,
        plan: &RecordingPlan,
        rate_hz: u32,
    ) -> Result<Self, AudioError> {
        if plan
            .setup
            .as_ref()
            .is_some_and(|setup| setup.correction_frames().unsigned_abs() > rate_hz)
        {
            return Err(crate::InputSelectionError::Correction(rate_hz).into());
        }
        let schedule = plan.schedule.compile(&plan.tempo, rate_hz)?;
        let midi_route = plan.midi.as_ref().map(|(_, route)| route);
        let midi = midi_route.map(|route| MidiSchedule::new(route, &schedule));
        let layout = RecordingLayout::with_midi(
            rate_hz,
            plan.tracks.iter().map(|&(_, track)| track).collect(),
            schedule.first_record_frame(),
            schedule.pass_frames(),
            schedule.loop_range().is_some(),
            midi,
        )?;
        let mut suppressed = [0; 2];
        for &(slot, _) in &plan.tracks {
            suppressed[slot / 64] |= 1 << (slot % 64);
        }
        if let Some((slot, route)) = &plan.midi
            && route.mode != MidiRecordMode::Merge
        {
            suppressed[slot / 64] |= 1 << (slot % 64);
        }
        Ok(Self {
            id,
            origin: plan.structure.origin,
            revision: plan.revision,
            rate_hz,
            schedule,
            destination: plan.destination.clone(),
            layout,
            suppressed,
            midi_route: midi_route.cloned(),
            stop: AtomicU8::new(0),
            input_fault: AtomicU8::new(0),
            input_complete: AtomicBool::new(false),
            detail: Mutex::default(),
            output_closed: AtomicBool::new(false),
            elapsed_frames: AtomicU64::new(0),
            recorded_frames: AtomicU64::new(0),
            last_write_end: AtomicU64::new(0),
            midi_dropped: AtomicU64::new(0),
            output_estimated: AtomicBool::new(false),
            input_estimated: AtomicBool::new(false),
            result: Mutex::default(),
        })
    }

    pub(crate) fn midi_route(&self) -> Option<&MidiInputRoute> {
        self.midi_route.as_ref()
    }

    pub(crate) fn cause(&self) -> Option<StopCause> {
        StopCause::from_raw(self.stop.load(Acquire))
    }

    pub(crate) fn input_complete(&self) -> bool {
        self.input_complete.load(Acquire)
    }

    pub(crate) fn complete_input(&self) {
        self.input_complete.store(true, Release);
    }

    pub(crate) fn pending_input_fault(&self) -> Option<StopCause> {
        if self.input_complete() {
            return None;
        }
        StopCause::from_raw(self.input_fault.load(Acquire))
    }

    pub(crate) fn report_input_fault(&self, cause: StopCause) {
        if self.input_complete() {
            return;
        }
        self.input_fault
            .compare_exchange(0, cause as u8, AcqRel, Acquire)
            .ok();
        // While running, an input fault fixes the output boundary immediately.
        // After Stop, the still-queued prefix may already reach that boundary.
        // Only the writer can decide whether it needs the lost samples.
        self.stop
            .compare_exchange(0, cause as u8, AcqRel, Acquire)
            .ok();
    }

    pub(crate) fn fail_input(&self, cause: StopCause, message: &str) {
        self.report_input_fault(cause);
        if self.cause() == Some(cause) && !self.input_complete() {
            let mut detail = self.detail.lock().unwrap_or_else(|err| err.into_inner());
            detail.get_or_insert_with(|| message.into());
        }
    }

    pub(crate) fn stop(&self, cause: StopCause) {
        // Promote a failure only once. The writer calls this for a deferred
        // input fault only when the committed tail cannot be filled.
        self.stop
            .try_update(AcqRel, Acquire, |old| {
                (old == 0
                    || StopCause::from_raw(old).is_some_and(|old| {
                        (cause.failed() && !old.failed())
                            || (cause == StopCause::SizeLimit && old.drain_input())
                    }))
                .then_some(cause as u8)
            })
            .ok();
    }

    pub(crate) fn fail(&self, cause: StopCause, detail: impl Into<String>) {
        let mut current = self.detail.lock().unwrap_or_else(|err| err.into_inner());
        self.stop(cause);
        if self.cause() == Some(cause) && current.is_none() {
            *current = Some(detail.into());
        } else if cause == StopCause::Storage {
            let message =
                current.get_or_insert_with(|| self.cause().unwrap_or(cause).message().into());
            message.push('\n');
            message.push_str(&detail.into());
        }
    }

    pub(crate) fn result(
        &self,
        stored: Option<StoredRecording>,
        fallback: Option<PathBuf>,
    ) -> RecordingResult {
        let mut detail = self
            .detail
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take();
        let (directory, summary, registration) = match stored {
            Some(stored) => stored.into_parts(),
            None => (
                fallback.unwrap_or_else(|| {
                    self.destination
                        .project
                        .clone()
                        .unwrap_or_else(|| self.destination.recovery_dir.clone())
                }),
                super::RecordingSummary {
                    files: Vec::new(),
                    common_frames: 0,
                    midi_frames: None,
                    midi_passes: Vec::new(),
                },
                None,
            ),
        };
        let passes = match self.layout.passes(summary.common_frames) {
            Ok(passes) => passes.collect(),
            Err(error) => {
                detail = Some(error.to_string());
                Vec::new()
            }
        };
        let end = match detail {
            Some(message) => RecordingEnd::Failed(message),
            None => match self.cause() {
                Some(StopCause::ScheduleEnd) => RecordingEnd::ScheduleEnded,
                Some(StopCause::SizeLimit) => RecordingEnd::SizeLimitReached,
                Some(StopCause::Panic) => RecordingEnd::Panic,
                Some(StopCause::Shutdown) => RecordingEnd::Shutdown,
                Some(cause) if cause.failed() => RecordingEnd::Failed(cause.message().into()),
                _ => RecordingEnd::Stopped,
            },
        };
        RecordingResult {
            id: self.id,
            origin: self.origin,
            revision: self.revision,
            rate_hz: self.rate_hz,
            files: summary.files,
            common_frames: summary.common_frames,
            midi_frames: summary.midi_frames,
            passes,
            midi_passes: summary.midi_passes,
            end,
            directory,
            registration,
        }
    }

    pub(crate) fn worker_failed(&self, directory: Option<PathBuf>) -> RecordingResult {
        self.fail(
            StopCause::Storage,
            "The recording worker stopped unexpectedly.",
        );
        self.result(None, directory)
    }
}

pub(crate) fn audio_offset_ns(frames: u64, rate_hz: u32) -> i64 {
    (i128::from(frames) * 1_000_000_000 / i128::from(rate_hz)).min(i128::from(i64::MAX)) as i64
}
