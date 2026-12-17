use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::*},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use foil_project::session::storage::ProjectFile;
use rtrb::{Consumer, Producer, RingBuffer};

use crate::{
    AudioError, MAX_TRACKS,
    midi::{MidiPlaybackEvent, MidiTapEvent},
    render::BLOCK_FRAMES,
};

use super::{
    CaptureConsumer, CaptureFault, CaptureRead, CaptureSignals, DenseRoute, RecordingJournal,
    RecordingResult, RecordingRun, RecordingStorageError, StopCause, TakeStore, align::Alignment,
};

#[derive(Clone, Copy)]
pub(crate) struct CommitBlock {
    pub(crate) stream_frame: u64,
    pub(crate) midi_events: u16,
    pub(crate) midi_reset: bool,
    pub(crate) playback_ns: i64,
    pub(crate) frames: usize,
    pub(crate) writing: bool,
    pub(crate) callback_start: bool,
}

pub(crate) fn commit_pipe(rate_hz: u32) -> (Producer<CommitBlock>, Consumer<CommitBlock>) {
    // 2 seconds of 32-frame callbacks plus sub-block splits at mute gates and pages.
    RingBuffer::new((rate_hz as usize * 2).div_ceil(32) + 128)
}

pub(crate) struct WorkerInput {
    pub(crate) capture: Option<WorkerCapture>,
    pub(crate) output: Consumer<CommitBlock>,
    pub(crate) midi: Option<WorkerMidi>,
}

pub(crate) struct WorkerMidi {
    pub(crate) tap: Consumer<MidiTapEvent>,
    pub(crate) playback: Producer<MidiPlaybackEvent>,
}

pub(crate) struct WorkerCapture {
    pub(crate) capture: CaptureConsumer,
    pub(crate) signals: Arc<CaptureSignals>,
    pub(crate) routes: Vec<DenseRoute>,
    pub(crate) channels: usize,
    pub(crate) correction_frames: i32,
    pub(crate) shared_clock: bool,
}

impl CaptureFault {
    pub(crate) fn stop_cause(self) -> StopCause {
        match self {
            Self::Overflow => StopCause::CaptureOverflow,
            Self::Alignment | Self::NonFinite => StopCause::CaptureInvalid,
            Self::Xrun => StopCause::InputXrun,
            Self::Device => StopCause::CaptureLost,
        }
    }
}

#[derive(Default)]
pub(crate) struct WorkerLink {
    pub(crate) ready: Mutex<Option<PathBuf>>,
    pub(crate) input: Mutex<Option<WorkerInput>>,
    pub(crate) primed: AtomicBool,
    pub(crate) done: Mutex<Option<RecordingResult>>,
}

pub(crate) struct RecordTask {
    pub(crate) link: Arc<WorkerLink>,
    mode: Mode,
}

// Manual tests advance the same worker without opening physical streams or starting threads.
enum Mode {
    Thread(JoinHandle<()>),
    Manual(Box<Writer>),
}

impl RecordTask {
    pub(crate) fn start(
        run: Arc<RecordingRun>,
        base: ProjectFile,
        manual: bool,
    ) -> Result<Self, AudioError> {
        let link = Arc::new(WorkerLink::default());
        let mut writer = Writer {
            run,
            link: Arc::clone(&link),
            base: Some(base),
            store: None,
            input: None,
            done: false,
        };
        let mode = if manual {
            Mode::Manual(Box::new(writer))
        } else {
            Mode::Thread(
                thread::Builder::new()
                    .name("foil-audio-record".into())
                    .spawn(move || {
                        while !writer.done {
                            if !writer.pump(Instant::now()) {
                                thread::park_timeout(Duration::from_millis(2));
                            }
                        }
                    })?,
            )
        };
        Ok(Self { link, mode })
    }

    pub(crate) fn pump(&mut self, now: Instant) -> bool {
        match &mut self.mode {
            Mode::Manual(writer) if !writer.done => writer.pump(now),
            _ => false,
        }
    }

    pub(crate) fn thread_stopped(&self) -> bool {
        matches!(&self.mode, Mode::Thread(handle) if handle.is_finished())
    }

    pub(crate) fn into_thread(self) -> Option<JoinHandle<()>> {
        match self.mode {
            Mode::Thread(handle) => Some(handle),
            Mode::Manual(_) => None,
        }
    }
}

struct Writer {
    run: Arc<RecordingRun>,
    link: Arc<WorkerLink>,
    base: Option<ProjectFile>,
    store: Option<TakeStore>,
    input: Option<Writing>,
    done: bool,
}

struct Writing {
    output: Consumer<CommitBlock>,
    midi: Option<WorkerMidi>,
    capture: Option<WritingCapture>,
}

impl Writing {
    fn next_block(
        &mut self,
        run: &RecordingRun,
        store: &mut TakeStore,
        now: Instant,
    ) -> Option<CommitBlock> {
        let block = self.output.pop().ok()?;
        if let (Some(source), Some(midi)) = (&mut self.midi, &mut store.midi) {
            match midi.commit(block, &mut source.tap, &mut source.playback, now) {
                Ok(0) => {}
                Ok(dropped) => {
                    run.midi_dropped.fetch_add(dropped, Relaxed);
                    run.stop(StopCause::MidiOverflow);
                }
                Err(error) => {
                    run.fail(StopCause::Storage, error.to_string());
                    // Do not checkpoint a partially written MIDI block.
                    store.midi = None;
                }
            }
        }
        Some(block)
    }
}

struct WritingCapture {
    input: WorkerCapture,
    alignment: Alignment,
    captured: Vec<f32>,
    tracks: Vec<f32>,
    pending: Option<(CommitBlock, usize)>,
    drain_since: Option<Instant>,
    source_fault: bool,
}

impl WritingCapture {
    fn new(input: WorkerCapture, rate_hz: u32) -> Self {
        let samples = input.channels * BLOCK_FRAMES;
        let alignment = Alignment::new(
            rate_hz,
            input.channels,
            input.correction_frames,
            input.shared_clock,
        );
        let track_samples = input
            .routes
            .iter()
            .map(|route| 1 + usize::from(route.right.is_some()))
            .sum::<usize>()
            * BLOCK_FRAMES;
        Self {
            input,
            alignment,
            captured: vec![0.; samples],
            tracks: vec![0.; track_samples],
            pending: None,
            drain_since: None,
            source_fault: false,
        }
    }

    fn capture(&mut self, run: &RecordingRun) -> Result<bool, StopCause> {
        if self.source_fault || run.input_complete() {
            return Ok(false);
        }
        match self.input.capture.read(&mut self.captured) {
            CaptureRead::Block(block) => {
                if block.estimated {
                    run.input_estimated.store(true, Relaxed);
                }
                self.alignment
                    .input(block, &self.captured[..block.frames * self.input.channels])?;
                Ok(true)
            }
            CaptureRead::Empty => Ok(false),
            CaptureRead::Reprime | CaptureRead::NeedsSamples(_) => Err(StopCause::CaptureInvalid),
        }
    }

    fn write(
        &mut self,
        frame: i64,
        frames: usize,
        store: &mut TakeStore,
    ) -> Result<(), RecordingStorageError> {
        let mut slices: [&[f32]; MAX_TRACKS] = [&[]; MAX_TRACKS];
        let mut scratch = &mut self.tracks[..];
        for (samples, route) in slices.iter_mut().zip(&self.input.routes) {
            let count = 1 + usize::from(route.right.is_some());
            let (track, rest) = scratch.split_at_mut(frames * count);
            scratch = rest;
            self.alignment.copy_track(frame, *route, track);
            *samples = track;
        }
        store.write_block(&slices[..self.input.routes.len()])
    }
}

impl Writer {
    fn finish(&mut self) {
        let mut location = None;
        let preserved = self.store.take().and_then(|store| {
            let directory = store.directory().to_owned();
            location = Some(directory);
            if self.run.cause().is_some_and(StopCause::failed)
                && store.remaining_frames() < self.run.layout.max_file_frames()
            {
                match store.abandon() {
                    Ok(stored) => {
                        if let Some(error) = stored.sync_error() {
                            self.run.fail(StopCause::Storage, error.to_string());
                        }
                        Some(stored)
                    }
                    Err(error) => {
                        self.run.fail(StopCause::Storage, error.to_string());
                        None
                    }
                }
            } else {
                match store.finish() {
                    Ok(stored) => Some(stored),
                    Err(error) => {
                        self.run.fail(StopCause::Storage, error.to_string());
                        if let Some(error) = error.inspection_error {
                            self.run.fail(StopCause::Storage, error.to_string());
                        }
                        error.preserved.map(|stored| {
                            if let Some(error) = stored.sync_error() {
                                self.run.fail(StopCause::Storage, error.to_string());
                            }
                            *stored
                        })
                    }
                }
            }
        });
        let result = self.run.result(preserved, location);
        *self.link.done.lock().unwrap_or_else(|err| err.into_inner()) = Some(result);
        self.done = true;
    }

    fn pump(&mut self, now: Instant) -> bool {
        if let Some(base) = self.base.take() {
            if self.run.cause().is_some() {
                self.finish();
                return true;
            }
            let journal = RecordingJournal::new(self.run.destination.recovery_dir.clone());
            match TakeStore::new(
                &journal,
                self.run.destination.project.as_deref(),
                base,
                self.run.layout.clone(),
            ) {
                Ok(store) => {
                    *self
                        .link
                        .ready
                        .lock()
                        .unwrap_or_else(|err| err.into_inner()) =
                        Some(store.directory().to_owned());
                    self.store = Some(store);
                }
                Err(error) => {
                    self.run.fail(StopCause::Storage, error.to_string());
                    self.finish();
                }
            }
            return true;
        }
        if self.input.is_none() {
            let input = self
                .link
                .input
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .take();
            if let Some(input) = input {
                self.input = Some(Writing {
                    output: input.output,
                    midi: input.midi,
                    capture: input
                        .capture
                        .map(|capture| WritingCapture::new(capture, self.run.rate_hz)),
                });
            } else {
                if self.run.output_closed.load(Acquire) {
                    self.finish();
                    return true;
                }
                return false;
            }
        }
        let (Some(writing), Some(store)) = (&mut self.input, &mut self.store) else {
            return false;
        };
        let output_closed = self.run.output_closed.load(Acquire);
        if writing
            .capture
            .as_ref()
            .is_none_or(|capture| capture.pending.is_none())
        {
            if let Some(block) = writing.next_block(&self.run, store, now) {
                let Some(capture) = &mut writing.capture else {
                    return true;
                };
                match capture.alignment.output(block) {
                    Ok(()) => capture.pending = Some((block, 0)),
                    Err(cause) => {
                        self.run.stop(cause);
                        writing.capture = None;
                        return true;
                    }
                }
            } else if writing.capture.is_none() {
                if output_closed {
                    self.run.complete_input();
                    self.finish();
                    return true;
                }
                return false;
            }
        }
        let Some(capture) = &mut writing.capture else {
            return false;
        };
        let last_write_end = self.run.last_write_end.load(Acquire) as i64;
        if output_closed
            && (last_write_end == 0
                || capture.alignment.has_origin()
                    && capture.alignment.pending_end() >= last_write_end)
        {
            self.run.complete_input();
        }
        if let Some(fault) = capture.input.signals.fault() {
            self.run.report_input_fault(fault.stop_cause());
        }
        let captured = match capture.capture(&self.run) {
            Ok(captured) => captured,
            Err(cause) => {
                self.run.report_input_fault(cause);
                capture.source_fault = true;
                false
            }
        };
        let initial_frames = 1 + u64::from(capture.input.correction_frames.min(0).unsigned_abs());
        if capture.alignment.input_frames() >= initial_frames {
            self.link.primed.store(true, Release);
        }
        if let Some((block, used)) = capture.pending {
            let block_end = (block.stream_frame + block.frames as u64) as i64;
            let first = block.stream_frame as i64 + used as i64;
            let terminal_input = output_closed
                && !captured
                && (self.run.pending_input_fault().is_some()
                    || self.run.cause().is_some_and(|cause| !cause.drain_input()));
            if output_closed && !self.run.input_complete() {
                if (terminal_input || last_write_end <= capture.alignment.projected_end())
                    && let Err(cause) = capture.alignment.flush()
                {
                    self.run.stop(cause);
                    writing.capture = None;
                    return true;
                }
                if capture.alignment.has_origin()
                    && capture.alignment.pending_end() >= last_write_end
                {
                    self.run.complete_input();
                }
            }
            if !block.writing {
                if capture.alignment.has_origin() {
                    capture.alignment.discard_before(block_end);
                }
                capture.pending = None;
                return true;
            }
            let frames = if capture.alignment.has_origin() {
                (capture.alignment.pending_end().min(block_end) - first).max(0) as usize
            } else {
                0
            };
            if frames != 0 {
                let outcome = capture.write(first, frames, store);
                capture.alignment.discard_before(first + frames as i64);
                capture.pending = (used + frames != block.frames).then_some((block, used + frames));
                match outcome {
                    Ok(()) => return true,
                    Err(RecordingStorageError::SizeLimitReached) => {
                        self.run.stop(StopCause::SizeLimit)
                    }
                    Err(error) => self.run.fail(StopCause::Storage, error.to_string()),
                }
                writing.capture = None;
                return true;
            }
            if output_closed {
                if terminal_input {
                    if let Some(cause) = self.run.pending_input_fault() {
                        self.run.stop(cause);
                    }
                    writing.capture = None;
                    return true;
                }
                let since = *capture.drain_since.get_or_insert(now);
                if now.duration_since(since) >= Duration::from_secs(2) {
                    self.run.stop(StopCause::InputTimeout);
                    writing.capture = None;
                    return true;
                }
            }
            return captured;
        }
        if output_closed {
            self.run.complete_input();
            self.finish();
            return true;
        }
        captured
    }
}
