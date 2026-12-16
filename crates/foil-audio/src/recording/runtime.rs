use std::{
    fmt,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::*},
    },
};

use foil_project::{
    session::{Session, storage::ProjectFile},
    time::TempoMap,
};

use super::{
    FrameSchedule, InputSetup, RecordSchedule, RecordingFile, RecordingLayout, RecordingPass,
    RecordingRegistration, RecordingTrack, StoredRecording,
};
use crate::{AudioError, StructureKey, project};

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
    pub(crate) setup: InputSetup,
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
                        RecordingTrack::new(channel.id(), track.route().channels())
                            .map(|track| (slot, track))
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if tracks.is_empty() {
            return Err(AudioError::Plan(
                "Arm an audio track with an input route before recording.",
            ));
        }
        let tempo = *session.tempo();
        schedule.validate(&tempo)?;
        let base = session
            .to_project_file()
            .map_err(AudioError::RecordingSnapshot)?;
        Ok(Self {
            structure: project::structure(session),
            revision: session.revision(),
            setup,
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
    pub passes: Vec<RecordingPass>,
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
    pub(crate) armed: [u64; 2],
    stop: AtomicU8,
    input_fault: AtomicU8,
    input_complete: AtomicBool,
    detail: Mutex<Option<String>>,
    pub(crate) output_closed: AtomicBool,
    pub(crate) elapsed_frames: AtomicU64,
    pub(crate) recorded_frames: AtomicU64,
    pub(crate) last_write_end: AtomicU64,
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
        if plan.setup.correction_frames().unsigned_abs() > rate_hz {
            return Err(crate::InputSelectionError::Correction(rate_hz).into());
        }
        let schedule = plan.schedule.compile(&plan.tempo, rate_hz)?;
        let layout = RecordingLayout::new(
            rate_hz,
            plan.tracks.iter().map(|&(_, track)| track).collect(),
            schedule.first_record_frame(),
            schedule.pass_frames(),
            schedule.loop_range().is_some(),
        )?;
        let mut armed = [0; 2];
        for &(slot, _) in &plan.tracks {
            armed[slot / 64] |= 1 << (slot % 64);
        }
        Ok(Self {
            id,
            origin: plan.structure.origin,
            revision: plan.revision,
            rate_hz,
            schedule,
            destination: plan.destination.clone(),
            layout,
            armed,
            stop: AtomicU8::new(0),
            input_fault: AtomicU8::new(0),
            input_complete: AtomicBool::new(false),
            detail: Mutex::default(),
            output_closed: AtomicBool::new(false),
            elapsed_frames: AtomicU64::new(0),
            recorded_frames: AtomicU64::new(0),
            last_write_end: AtomicU64::new(0),
            output_estimated: AtomicBool::new(false),
            input_estimated: AtomicBool::new(false),
            result: Mutex::default(),
        })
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
            passes,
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
