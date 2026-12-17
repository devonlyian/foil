use foil_project::session::{ChannelId, storage::ProjectFile};
use rtrb::RingBuffer;

use super::*;
use crate::{
    InputSelectionError, TrackInput, TrackKind,
    recording::{
        CaptureSignals, DenseRoute, Monitor, MonitorMask, RecordTask, RecordingPhase,
        WorkerCapture, WorkerInput, WorkerMidi, commit_pipe,
    },
};

pub(super) struct RecordingRequest {
    pub(super) run: Arc<RecordingRun>,
    setup: Option<InputSetup>,
    base: Mutex<Option<ProjectFile>>,
}

impl RecordingRequest {
    pub(super) fn status(&self) -> RecordingStatus {
        RecordingStatus {
            id: Some(self.run.id),
            phase: RecordingPhase::Preparing,
            rate_hz: Some(self.run.rate_hz),
            ..RecordingStatus::default()
        }
    }
}

impl AudioEngine {
    pub(super) fn require_no_recording(&self) -> Result<(), AudioError> {
        if let Some(request) = &self.client.request.recording {
            let result = request
                .run
                .result
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            return Err(if result.is_some() {
                AudioError::RecordingResultPending
            } else {
                AudioError::RecordingBusy
            });
        }
        Ok(())
    }

    /// Select input routing without arming a stream. An enabled monitor is an explicit
    /// request to open the selected input and output while stopped.
    pub fn set_input(&mut self, setup: Option<InputSetup>) -> Result<(), AudioError> {
        self.require_no_recording()?;
        self.require_audition_closed()?;
        if self.client.is_playing() {
            return Err(AudioError::Plan(
                "Stop playback before changing the recording setup.",
            ));
        }
        let mut mask = [0; 2];
        if let Some(setup) = &setup {
            let arrangement = self.client.request.plan.as_ref().ok_or(AudioError::Empty)?;
            let latest = self
                .client
                .latest
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            let output = output_config(&self.client.request, &latest)?;
            resolve_setup(&latest, setup, output.choice.rate_hz)?;
            let mut assigned = [0; 2];
            for track in setup.tracks() {
                let slot = track_slot(&arrangement.tracks, track.track())
                    .ok_or(InputSelectionError::Track(track.track()))?;
                if MonitorMask::contains(assigned, slot) {
                    return Err(InputSelectionError::DuplicateTrack(track.track()).into());
                }
                assigned[slot / 64] |= 1 << (slot % 64);
                track.route().validate(setup.device().channels())?;
                if track.is_monitored() {
                    mask[slot / 64] |= 1 << (slot % 64);
                }
            }
        }
        if mask != [0; 2] && self.client.signals.panic.load(Acquire) {
            return Err(AudioError::PanicLatched);
        }
        let request = &mut self.client.request;
        if request.input.as_deref() == setup.as_ref()
            && self.client.signals.monitor_mask.load() == mask
        {
            return Ok(());
        }
        let at = self.client.close_at_position();
        self.client.signals.monitor_mask.set(mask);
        self.client.request.input = setup.map(Arc::new);
        self.client.request.input_generation += 1;
        self.client.change(at, false);
        self.publish();
        Ok(())
    }

    /// Prevents new live signal at the next block boundary, without exchanging streams.
    pub fn disable_monitor(&self, track: ChannelId) {
        if let Some(slot) = self
            .client
            .request
            .plan
            .as_ref()
            .and_then(|plan| track_slot(&plan.tracks, track))
        {
            self.client.signals.monitor_mask.disable(slot);
            self.mailbox.wake();
        }
    }

    pub fn set_click(&mut self, enabled: bool) {
        self.client.signals.click.store(enabled, Release);
    }

    pub fn start_recording(&mut self, plan: RecordingPlan) -> Result<RecordingId, AudioError> {
        self.require_no_recording()?;
        self.require_audition_closed()?;
        if self.client.signals.panic.load(Acquire) {
            return Err(AudioError::PanicLatched);
        }
        if self.client.is_playing() {
            return Err(AudioError::Plan("Stop playback before recording."));
        }
        let request = &self.client.request;
        if !self
            .session_mix
            .as_ref()
            .is_some_and(|mix| mix.revision == plan.revision && mix.mix.structure == plan.structure)
        {
            return Err(AudioError::Plan(
                "The project changed before recording. Confirm the recording setup and try again.",
            ));
        }
        let latest = self
            .client
            .latest
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let output = output_config(request, &latest)?;
        if let Some(setup) = &plan.setup {
            resolve_setup(&latest, setup, output.choice.rate_hz)?;
        }
        drop(latest);
        if self.client.signals.monitor_mask.load() != [0; 2]
            && request
                .input
                .as_deref()
                .zip(plan.setup.as_ref())
                .is_some_and(|(old, setup)| {
                    !same_monitored_routes(
                        old,
                        setup,
                        request.plan.as_ref().map_or(&[], |plan| &plan.tracks),
                        self.client.signals.monitor_mask.load(),
                    )
                })
        {
            return Err(AudioError::Plan(
                "Confirm the changed input routes before recording while monitoring.",
            ));
        }
        let id = RecordingId(self.next_recording);
        let run = Arc::new(RecordingRun::new(id, &plan, output.choice.rate_hz)?);
        let at = Time::from_frames(run.schedule.start_frame(), run.rate_hz)?;
        self.next_recording = self.next_recording.checked_add(1).ok_or(AudioError::Plan(
            "No more recording request IDs are available.",
        ))?;
        if let Some(route) = run.midi_route()
            && self.midi_input().is_none_or(|old| {
                old.track != route.track
                    || old.source != route.source
                    || old.channel != route.channel
            })
        {
            self.clear_midi_notes();
        }
        self.client.cancel_preview();
        self.client.signals.click.store(run.schedule.click, Release);
        self.client.signals.close();
        self.client.request.recording = Some(Arc::new(RecordingRequest {
            run,
            setup: plan.setup,
            base: Mutex::new(Some(plan.base)),
        }));
        self.client.change(Anchor::at(at.ticks()), true);
        self.publish();
        Ok(id)
    }

    pub fn stop_recording(&mut self) {
        if let Some(recording) = &self.client.request.recording {
            recording.run.stop(StopCause::Stop);
            self.clear_midi_notes();
            self.client.signals.close();
            self.mailbox.wake();
        }
    }

    pub fn take_recording_result(&mut self) -> Option<RecordingResult> {
        let result = self
            .client
            .request
            .recording
            .as_ref()?
            .run
            .result
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take()?;
        let anchor = self.client.close_at_position();
        self.clear_midi_notes();
        self.client.request.recording = None;
        self.client.change(anchor, false);
        self.publish();
        Some(result)
    }

    pub(super) fn reconcile_input(&mut self, previous: Option<&Arrangement>) {
        let request = &mut self.client.request;
        if previous
            .zip(request.plan.as_ref())
            .is_some_and(|(old, new)| {
                old.structure.origin == new.structure.origin
                    && TrackPlan::preserves_audio_slots(&old.tracks, &new.tracks)
            })
        {
            return;
        }
        let Some(setup) = request.input.take() else {
            return;
        };
        let mask = self.client.signals.monitor_mask.load();
        let next = request.plan.as_ref();
        if let Some((previous, next)) = previous.zip(next)
            && previous.structure.origin == next.structure.origin
        {
            let mut new_mask = [0; 2];
            let tracks = setup
                .tracks()
                .iter()
                .copied()
                .filter(|track| {
                    let Some(next_slot) = track_slot(&next.tracks, track.track()) else {
                        return false;
                    };
                    if track_slot(&previous.tracks, track.track())
                        .is_some_and(|slot| MonitorMask::contains(mask, slot))
                    {
                        new_mask[next_slot / 64] |= 1 << (next_slot % 64);
                    }
                    true
                })
                .collect();
            request.input = Some(Arc::new(InputSetup::new(
                setup.device().clone(),
                tracks,
                setup.correction_frames(),
            )));
            self.client.signals.monitor_mask.set(new_mask);
        } else {
            self.client.signals.monitor_mask.set([0; 2]);
        }
        request.input_generation += 1;
    }
}

fn track_slot(tracks: &[TrackPlan], track: ChannelId) -> Option<usize> {
    tracks
        .iter()
        .position(|plan| plan.kind == TrackKind::Audio && ChannelId::Track(plan.id) == track)
}

fn same_monitored_routes(
    old: &InputSetup,
    new: &InputSetup,
    tracks: &[TrackPlan],
    mask: [u64; 2],
) -> bool {
    old.device() == new.device()
        && old.tracks().iter().all(|old| {
            !track_slot(tracks, old.track()).is_some_and(|slot| MonitorMask::contains(mask, slot))
                || new
                    .tracks()
                    .iter()
                    .any(|track| track.track() == old.track() && track.route() == old.route())
        })
}

fn output_config(request: &Request, status: &EngineStatus) -> Result<OutputConfig, AudioError> {
    let choice = request.output.as_deref().or(status.selected.as_ref());
    Ok(if let Some(choice) = choice {
        resolve_output(&status.catalog, choice)?
    } else {
        resolve_output(&status.catalog, &default_output(&status.catalog)?)?
    })
}

fn resolve_setup(
    status: &EngineStatus,
    setup: &InputSetup,
    rate_hz: u32,
) -> Result<InputConfig, AudioError> {
    if setup.correction_frames().unsigned_abs() > rate_hz {
        return Err(InputSelectionError::Correction(rate_hz).into());
    }
    Ok(crate::resolve_input(
        &status.input_catalog,
        setup.device(),
        rate_hz,
    )?)
}

pub(super) struct InputConnection {
    pub(super) signals: Arc<CaptureSignals>,
    pub(super) clock_origin: Instant,
    pub(super) monitor: Option<Monitor>,
    meters: Vec<(ChannelId, DenseRoute)>,
    dense_channels: usize,
}

pub(super) struct InFlight {
    request: Arc<RecordingRequest>,
    task: RecordTask,
    render: Option<RenderRecording>,
}
impl InFlight {
    fn prepare_render(&mut self, capture: Option<WorkerCapture>) {
        let run = &self.request.run;
        let (commits, output) = commit_pipe(run.rate_hz);
        let capture_signals = capture.as_ref().map(|capture| Arc::clone(&capture.signals));
        let (midi_tap, midi_playback, midi) = if run.midi_route().is_some() {
            let (tap_out, tap) = RingBuffer::new(crate::midi::MIDI_QUEUE_CAPACITY);
            let (playback, playback_in) = RingBuffer::new(crate::midi::MIDI_QUEUE_CAPACITY);
            (
                Some(tap_out),
                Some(playback_in),
                Some(WorkerMidi { tap, playback }),
            )
        } else {
            (None, None, None)
        };
        let ready = capture.is_none();
        *self
            .task
            .link
            .input
            .lock()
            .unwrap_or_else(|err| err.into_inner()) = Some(WorkerInput {
            capture,
            output,
            midi,
        });
        self.render = Some(RenderRecording {
            run: Arc::clone(run),
            commits,
            capture: capture_signals,
            file_limit: run.layout.max_file_frames(),
            midi_tap,
            midi_playback,
        });
        if ready {
            self.task.link.primed.store(true, Release);
        }
    }
}

impl<B: OutputBackend + InputBackend> Control<B> {
    /// Installing a record request deliberately invalidates a monitor renderer before
    /// asking the worker to prepare storage. No callback holds the old input alive.
    pub(super) fn apply_recording(&mut self, request: &Request) -> bool {
        let Some(recording) = &request.recording else {
            return false;
        };
        if self.last_recording == Some(recording.run.id) {
            return true;
        }
        self.last_recording = Some(recording.run.id);
        self.close_stream();
        self.close_input();
        self.status.recording = recording.status();
        self.status.output_timing_estimated = false;
        self.status.selected_input = recording.setup.as_ref().map(|setup| setup.device().clone());
        if self.signals.panic.load(Acquire) {
            recording.run.stop(StopCause::Panic);
        }
        let base = recording
            .base
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take()
            .expect("single recording request application");
        match RecordTask::start(
            Arc::clone(&recording.run),
            base,
            self.backend.manual_recording(),
        ) {
            Ok(task) => {
                self.recording = Some(InFlight {
                    request: Arc::clone(recording),
                    task,
                    render: None,
                })
            }
            Err(error) => {
                recording.run.fail(StopCause::Storage, error.to_string());
                self.finish_recording(request, &recording.run, recording.run.result(None, None));
            }
        }
        true
    }

    fn connect_input(
        &mut self,
        request: &Request,
        setup: &InputSetup,
        output: &OutputConfig,
        record: Option<&mut InFlight>,
    ) -> Result<(), AudioError> {
        let config = resolve_setup(&self.status, setup, output.choice.rate_hz)?;
        let arrangement = request.plan.as_ref().ok_or(AudioError::Empty)?;
        let mask = self.signals.monitor_mask.load();
        let running = record.is_some();
        let tracks: Vec<_> = setup
            .tracks()
            .iter()
            .filter_map(|track| {
                let slot = track_slot(&arrangement.tracks, track.track())?;
                let monitor = MonitorMask::contains(mask, slot);
                let armed = running && track.is_armed();
                (monitor || armed).then_some((
                    slot,
                    TrackInput::new(track.track(), track.route(), armed, monitor),
                ))
            })
            .collect();
        let filtered = InputSetup::new(
            setup.device().clone(),
            tracks.iter().map(|&(_, track)| track).collect(),
            setup.correction_frames(),
        );
        let clock_origin = self.backend.now();
        let (mut capture, mut pipes) = Capture::new(&config, &filtered, running, clock_origin)?;
        if let Some(record) = &record {
            capture.bind_recording(Arc::clone(&record.request.run), Arc::clone(&self.signals));
        }
        let telemetry = Arc::clone(capture.telemetry());
        let channels = pipes.channels.len();
        let mut routes = [None; MAX_TRACKS];
        let mut meters = Vec::with_capacity(tracks.len());
        for &(slot, track) in &tracks {
            let route = DenseRoute::resolve(track.route(), &pipes)
                .expect("capture contains active channels");
            if track.is_monitored() {
                routes[slot] = Some(route);
            }
            meters.push((track.track(), route));
        }
        let monitor = pipes.monitor.take().map(|consumer| {
            Monitor::new(
                consumer,
                telemetry,
                Arc::clone(&self.signals.monitor_underruns),
                Arc::clone(&self.signals.monitor_mask),
                routes,
                (channels, config.rate_hz()),
            )
        });
        if record
            .as_ref()
            .is_some_and(|record| record.request.run.cause().is_some())
        {
            return Ok(());
        }
        self.start_input(&config, capture)?;
        if let Some(record) = record {
            let run = &record.request.run;
            let record_routes = run
                .layout
                .tracks()
                .iter()
                .map(|track| {
                    meters
                        .iter()
                        .find_map(|(id, route)| (*id == track.track()).then_some(*route))
                        .expect("armed route is in capture layout")
                })
                .collect();
            record.prepare_render(Some(WorkerCapture {
                capture: pipes
                    .record
                    .take()
                    .expect("armed routes create a recording queue"),
                signals: Arc::clone(&pipes.signals),
                routes: record_routes,
                channels,
                correction_frames: setup.correction_frames(),
                // Two streams of the same duplex device were opened at the same rate.
                // Driver timestamp jitter must not resample that device's dry input.
                shared_clock: *config.choice().id() == output.choice.id,
            }));
        }
        self.status.monitoring = monitor.is_some();
        self.input_connection = Some(InputConnection {
            signals: pipes.signals,
            clock_origin,
            monitor,
            meters,
            dense_channels: channels,
        });
        Ok(())
    }

    pub(super) fn apply_monitor(&mut self, request: &Request) {
        if self.last_input_generation == Some(request.input_generation) {
            return;
        }
        self.last_input_generation = Some(request.input_generation);
        let had_monitor = self.input_connection.is_some();
        self.close_input();
        self.status.selected_input = request.input.as_ref().map(|setup| setup.device().clone());
        self.status.input_last_error = None;
        if had_monitor || self.signals.monitor_mask.load() != [0; 2] {
            self.close_stream();
            self.open_monitor(request);
        }
    }

    fn open_monitor(&mut self, request: &Request) {
        let (Some(plan), Some(setup)) = (&request.plan, &request.input) else {
            return;
        };
        if self.signals.monitor_mask.load() == [0; 2] || self.signals.panic.load(Acquire) {
            return;
        }
        let open = (|| {
            let output = output_config(request, &self.status).map_err(|error| error.to_string())?;
            self.connect_input(request, setup, &output, None)
                .map_err(|error| error.to_string())?;
            self.start(request, plan, output, None)
        })();
        if let Err(error) = open {
            self.report_input_error(&error);
            self.signals.monitor_mask.set([0; 2]);
            self.close_input();
        }
    }

    pub(super) fn observe_monitor(&mut self, request: &Request) {
        if self.recording.is_none()
            && self.signals.monitor_mask.load() == [0; 2]
            && self.input_connection.is_some()
        {
            self.close_input();
            if !is_prereading(self.signals.state().1) {
                self.close_stream();
            }
        }
        let mask = self.signals.monitor_mask.load();
        self.status.monitoring = self.active_input.is_some() && mask != [0; 2];
        self.status.monitor_dropped_frames = self.monitor_drops_closed
            + self
                .input_connection
                .as_ref()
                .map_or(0, |connection| connection.signals.monitor_dropped_frames());
        self.status.monitor_underruns = self.signals.monitor_underruns.load(Relaxed);
        if let Some(connection) = &self.input_connection
            && (self.status.input_meters.is_empty()
                || self.backend.now().duration_since(self.last_notice) >= Duration::from_millis(33))
        {
            let mut dense = [(0., 0); MAX_TRACKS * 2];
            for (slot, meter) in dense.iter_mut().take(connection.dense_channels).enumerate() {
                *meter = connection.signals.meter(slot);
            }
            let readings = connection.meters.iter().map(|&(track, route)| {
                let (left, left_overloads) = dense[route.left];
                let (right, right_overloads) = route
                    .right
                    .map_or((left, left_overloads), |slot| dense[slot]);
                InputMeter {
                    track,
                    peak: [left, right],
                    overloads: left_overloads.max(right_overloads),
                }
            });
            self.status.input_meters = readings.collect();
        }
        // A spontaneous loss must not reconnect a microphone until the user re-enables it.
        if self.active.is_none()
            && self.active_input.is_some()
            && self.recording.is_none()
            && self.status.state == PlaybackState::Fault
        {
            self.signals.monitor_mask.set([0; 2]);
            self.close_input();
        }
        if self.status.selected_input.is_none() {
            self.status.selected_input = request.input.as_ref().map(|setup| setup.device().clone());
        }
    }

    pub(super) fn observe_recording(&mut self, request: &Request) {
        let Some(mut record) = self.recording.take() else {
            return;
        };
        let run = Arc::clone(&record.request.run);
        let gate = self.signals.state().1;
        if gate == Gate::Fault {
            run.fail(
                StopCause::Output,
                self.status
                    .last_error
                    .as_deref()
                    .unwrap_or_else(|| StopCause::Output.message()),
            );
        }
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.device.telemetry.xruns.load(Relaxed) != 0)
        {
            run.stop(StopCause::OutputXrun);
        }
        if let Some(fault) = self
            .input_connection
            .as_ref()
            .and_then(|input| input.signals.fault())
        {
            run.report_input_fault(fault.stop_cause());
        }
        let ready = record
            .task
            .link
            .ready
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take();
        if let Some(path) = ready {
            self.status.recording.directory = Some(path);
            if run.cause().is_none() {
                if let Some(setup) = record.request.setup.clone() {
                    let opened = output_config(request, &self.status).and_then(|output| {
                        if output.choice.rate_hz != run.rate_hz {
                            return Err(AudioError::Plan(
                                "The output sample rate changed before recording.",
                            ));
                        }
                        self.connect_input(request, &setup, &output, Some(&mut record))
                    });
                    if let Err(error) = opened {
                        let message = error.to_string();
                        self.report_input_error(&message);
                        run.fail_input(StopCause::CaptureLost, &message);
                    }
                } else {
                    record.prepare_render(None);
                }
            }
        }
        if run.cause().is_none()
            && record.task.link.primed.load(Acquire)
            && run
                .midi_route()
                .is_none_or(|route| self.midi.active_route() == Some(route))
            && let (Some(render), Some(plan)) = (record.render.take(), &request.plan)
        {
            let opened = output_config(request, &self.status)
                .map_err(|error| error.to_string())
                .and_then(|output| {
                    if output.choice.rate_hz != run.rate_hz {
                        return Err("The output sample rate changed before recording.".into());
                    }
                    self.start(request, plan, output, Some(render))
                });
            if let Err(error) = opened {
                run.fail(StopCause::Output, error);
            }
        }
        let recorded_frames = run.recorded_frames.load(Acquire);
        let elapsed = run.elapsed_frames.load(Acquire);
        let count_end = run.schedule.count_in_frames();
        self.status.recording.elapsed_frames = elapsed;
        self.status.recording.recorded_frames = recorded_frames;
        self.status.output_timing_estimated |= run.output_estimated.load(Relaxed);
        self.status.input_timing_estimated |= run.input_estimated.load(Relaxed);
        let worker_stopped = record.task.thread_stopped();
        let result = record
            .task
            .link
            .done
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take();
        let result = result.or_else(|| {
            worker_stopped.then(|| run.worker_failed(self.status.recording.directory.clone()))
        });
        if run.cause().is_some() || result.is_some() {
            self.signals.close();
            self.status.recording.phase = RecordingPhase::Finalizing;
            if run.cause().is_some_and(StopCause::failed) {
                self.signals.monitor_mask.set([0; 2]);
                self.close_input();
            } else if run.input_complete() {
                self.close_input();
            }
            // Closing may race an in-flight commit; the worker must not see a closed
            // output queue before the last such position and timestamp are published.
            if self.signals.committing_epoch.load(SeqCst) != request.epoch || result.is_some() {
                self.close_stream();
                run.output_closed.store(true, Release);
            }
            if let Some(result) = result {
                self.finish_recording(request, &run, result);
                return;
            }
        } else if gate == Gate::Running {
            self.status.recording.phase = if elapsed < count_end {
                let consumed = (0..run.schedule.count_in_beats())
                    .take_while(|&beat| run.schedule.grid.frame(u64::from(beat) + 1) <= elapsed)
                    .count() as u8;
                RecordingPhase::CountingIn(run.schedule.count_in_beats() - consumed)
            } else {
                let position = self
                    .signals
                    .position(request.epoch)
                    .map_or(run.schedule.start_frame(), |(position, _)| position);
                if run.schedule.gate(position, 1).0 {
                    RecordingPhase::Recording(
                        run.schedule
                            .pass_frames()
                            .map_or(1, |frames| recorded_frames / frames + 1),
                    )
                } else if run.schedule.loop_range().is_some() {
                    RecordingPhase::WaitingForPunch
                } else {
                    RecordingPhase::Preroll
                }
            };
        }
        self.recording = Some(record);
    }

    fn finish_recording(&mut self, request: &Request, run: &RecordingRun, result: RecordingResult) {
        self.close_stream();
        self.close_input();
        self.status.selected_input = request.input.as_ref().map(|setup| setup.device().clone());
        self.status.recording = RecordingStatus::default();
        self.status.state = PlaybackState::Stopped;
        if run.cause().is_some_and(|cause| {
            matches!(
                cause,
                StopCause::CaptureOverflow | StopCause::CommitOverflow | StopCause::MidiOverflow
            )
        }) {
            self.status.recording_losses += 1;
        }
        let midi_dropped = run.midi_dropped.load(Relaxed);
        if midi_dropped != 0 {
            let midi = &self.signals.midi;
            midi.overflow(midi.generation.load(Acquire), midi_dropped as usize);
        }
        self.signals.close();
        self.open_monitor(request);
        *run.result.lock().unwrap_or_else(|err| err.into_inner()) = Some(result);
    }

    pub(super) fn input_fault(&mut self, error: &str, cause: StopCause) {
        self.report_input_error(error);
        self.signals.monitor_mask.set([0; 2]);
        if let Some(record) = &self.recording {
            record.request.run.fail_input(cause, error);
        }
        self.close_input();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn pump_record_writer(&mut self) -> bool {
        self.recording
            .as_mut()
            .is_some_and(|record| record.task.pump(self.backend.now()))
    }

    pub(super) fn shutdown_recording(&mut self) -> Option<JoinHandle<()>> {
        let mut record = self.recording.take()?;
        record.request.run.stop(StopCause::Shutdown);
        record.request.run.output_closed.store(true, Release);
        while record.task.pump(self.backend.now()) {}
        record.task.into_thread()
    }
}
