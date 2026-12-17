use std::{
    io,
    sync::{atomic::AtomicU64, mpsc},
};

use super::{tests::session, *};
use crate::{BufferChoice, SourceChannels, SourceError, SourceReader, device::Telemetry};
use cpal::ErrorKind;

const HZ: u32 = 48_000;
const DEADLINE: Duration = Duration::from_secs(2);

struct Backend(Arc<Fake>);

struct Fake {
    start_time: Instant,
    millis: AtomicU64,
    clock_reads: AtomicU64,
    output: Mutex<Output>,
    input: Mutex<Option<Capture>>,
    catalogs: AtomicU64,
    secondary_connected: AtomicBool,
    input_connected: AtomicBool,
    input_denied: AtomicBool,
    input_starts: AtomicU64,
}

#[derive(Default)]
struct Output {
    callback: Option<(Renderer, Arc<Telemetry>)>,
    starts: Vec<OutputChoice>,
    fail: Option<ErrorKind>,
    events: Vec<Event>,
}

#[derive(Debug, Eq, PartialEq)]
enum Event {
    StreamClosed,
    ReaderReleased,
}

struct Stream(Arc<Fake>);

impl Drop for Stream {
    fn drop(&mut self) {
        let mut output = self.0.output.lock().unwrap();
        drop(output.callback.take());
        output.events.push(Event::StreamClosed);
    }
}

impl OutputBackend for Backend {
    type Stream = Stream;

    fn catalog(&mut self) -> DeviceCatalog {
        self.0.catalogs.fetch_add(1, Relaxed);
        let mut catalog = manual::catalog(HZ);
        if !self.0.secondary_connected.load(Relaxed) {
            catalog.devices.truncate(1);
        }
        catalog
    }

    fn start(
        &mut self,
        output: &OutputConfig,
        renderer: Renderer,
    ) -> Result<DeviceStream<Stream>, cpal::Error> {
        let mut fake = self.0.output.lock().unwrap();
        fake.starts.push(output.choice.clone());
        if let Some(kind) = fake.fail.take() {
            return Err(cpal::Error::new(kind));
        }
        assert!(fake.callback.is_none());
        let telemetry = Arc::new(Telemetry::default());
        fake.callback = Some((renderer, Arc::clone(&telemetry)));
        Ok(DeviceStream {
            _stream: Stream(Arc::clone(&self.0)),
            telemetry,
            estimated_frames: Some(128),
        })
    }

    fn now(&self) -> Instant {
        self.0.clock_reads.fetch_add(1, Relaxed);
        self.0.start_time + Duration::from_millis(self.0.millis.load(Relaxed))
    }
}

struct InputStream(Arc<Fake>);

impl Drop for InputStream {
    fn drop(&mut self) {
        drop(self.0.input.lock().unwrap().take());
    }
}

impl InputBackend for Backend {
    type InputStream = InputStream;

    fn input_catalog(&mut self) -> DeviceCatalog {
        let mut catalog = manual::input_catalog(HZ);
        if !self.0.input_connected.load(Relaxed) {
            catalog.devices.clear();
        }
        catalog
    }

    fn start_input(
        &mut self,
        config: &InputConfig,
        capture: Capture,
    ) -> Result<DeviceStream<Self::InputStream>, cpal::Error> {
        if self.0.input_denied.load(Relaxed) {
            return Err(cpal::Error::new(ErrorKind::PermissionDenied));
        }
        if !self
            .input_catalog()
            .devices
            .iter()
            .any(|record| &record.id == config.choice().id())
        {
            return Err(cpal::Error::new(ErrorKind::DeviceNotAvailable));
        }
        self.0.input_starts.fetch_add(1, Relaxed);
        let telemetry = Arc::clone(capture.telemetry());
        let mut input = self.0.input.lock().unwrap();
        assert!(input.is_none());
        *input = Some(capture);
        Ok(DeviceStream {
            telemetry,
            _stream: InputStream(Arc::clone(&self.0)),
            estimated_frames: Some(128),
        })
    }
}

impl Fake {
    fn render(&self, out: &mut [[f32; 2]]) {
        let mut output = self.output.lock().unwrap();
        let (renderer, telemetry) = output.callback.as_mut().unwrap();
        telemetry.observe_frames(out.len());
        renderer.render(out.as_flattened_mut(), 2);
    }

    fn telemetry(&self) -> Arc<Telemetry> {
        self.output
            .lock()
            .unwrap()
            .callback
            .as_ref()
            .unwrap()
            .1
            .clone()
    }

    fn advance(&self, engine: &AudioEngine, millis: u64) {
        self.millis.fetch_add(millis, Relaxed);
        engine.mailbox.wake();
    }

    fn settle(&self, engine: &AudioEngine) {
        // An active pass reads the clock in observe and again in emit. Waiting
        // for more than one pass also lets the preceding nonblocking send finish.
        let after = self.clock_reads.load(Relaxed) + 3;
        engine.mailbox.wake();
        until(|| (self.clock_reads.load(Relaxed) >= after).then_some(()));
    }
}

struct Source {
    fake: Arc<Fake>,
    pause: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
    unavailable: AtomicBool,
}

impl SourceOpener for Source {
    fn validate(&self, _: MediaKey) -> Result<(), SourceError> {
        let pause = self.pause.lock().unwrap().take();
        if let Some((entered, release)) = pause {
            entered.send(()).unwrap();
            release.recv_timeout(DEADLINE).unwrap();
            return Err(io::Error::other("superseded disk error").into());
        }
        if self.unavailable.load(Relaxed) {
            return Err(io::Error::other("current disk error").into());
        }
        Ok(())
    }

    fn open(&self, _: MediaKey, _: u32) -> Result<Box<dyn SourceReader>, SourceError> {
        Ok(Box::new(Reader(Arc::clone(&self.fake))))
    }
}

struct Reader(Arc<Fake>);

impl SourceReader for Reader {
    fn read_at(&mut self, first: u64, out: &mut [[f32; 2]]) -> Result<usize, SourceError> {
        for (i, sample) in out.iter_mut().enumerate() {
            *sample = [0.125 + (first + i as u64) as f32 / HZ as f32 * 0.25, -0.25];
        }
        Ok(out.len())
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.0
            .output
            .lock()
            .unwrap()
            .events
            .push(Event::ReaderReleased);
    }
}

fn setup() -> (AudioEngine, Arc<Fake>, Arc<Source>) {
    let fake = Arc::new(Fake {
        start_time: Instant::now(),
        millis: AtomicU64::new(0),
        clock_reads: AtomicU64::new(0),
        output: Mutex::default(),
        input: Mutex::default(),
        catalogs: AtomicU64::new(0),
        secondary_connected: AtomicBool::new(true),
        input_connected: AtomicBool::new(true),
        input_denied: AtomicBool::new(false),
        input_starts: AtomicU64::new(0),
    });
    let mut engine = AudioEngine::with_backend(Backend(Arc::clone(&fake))).unwrap();
    let source = Arc::new(Source {
        fake: Arc::clone(&fake),
        pause: Mutex::default(),
        unavailable: AtomicBool::new(false),
    });
    let plan = session(1, 4 * u64::from(HZ), SourceChannels::Stereo);
    engine
        .client
        .set_plan(
            plan,
            Arc::clone(&source) as Arc<dyn SourceOpener>,
            InstallMode::Stop,
        )
        .unwrap();
    engine.publish();
    (engine, fake, source)
}

#[test]
fn input_refresh_is_independent_of_output_refresh_and_does_not_open_input() {
    let (mut engine, fake, _) = setup();
    let initial = until(|| {
        let status = engine.poll();
        (!status.catalog.devices.is_empty() && !status.input_catalog.devices.is_empty())
            .then_some(status)
    });
    let epoch = initial.epoch;
    let output_refreshes = fake.catalogs.load(Relaxed);
    fake.input_connected.store(false, Relaxed);
    engine.refresh_inputs();
    let refreshed = until(|| {
        let status = engine.poll();
        status.input_catalog.devices.is_empty().then_some(status)
    });
    assert_eq!(refreshed.epoch, epoch);
    assert!(Arc::ptr_eq(&refreshed.catalog, &initial.catalog));
    assert_eq!(fake.catalogs.load(Relaxed), output_refreshes);
    assert_eq!(fake.input_starts.load(Relaxed), 0);
    engine.shutdown();
    engine.join().unwrap();
}

#[test]
fn input_start_rejects_denial_and_device_removal_without_an_output_fault() {
    use crate::{InputChoice, InputRoute, InputSetup, TrackInput, resolve_input};
    use foil_project::session::ChannelId;

    let (engine, fake, _) = setup();
    let catalog = manual::input_catalog(HZ);
    let id = catalog.devices[0].id.clone();
    let choice = InputChoice::new(id, 1, BufferChoice::Default);
    let config = resolve_input(&catalog, &choice, HZ).unwrap();
    let setup = InputSetup::new(
        choice,
        vec![TrackInput::new(
            ChannelId::Track(0),
            InputRoute::Mono(0),
            false,
            true,
        )],
        0,
    );
    let (notify, _) = async_channel::bounded(1);
    let mut control = Control::new(
        Backend(Arc::clone(&fake)),
        Arc::default(),
        Arc::default(),
        notify,
        Arc::default(),
        RingBuffer::new(MIDI_QUEUE_CAPACITY).1,
    );
    let open = |control: &mut Control<Backend>| {
        let (capture, pipes) = Capture::new(&config, &setup, false, fake.start_time).unwrap();
        control.start_input(&config, capture).map(|()| pipes)
    };
    fake.input_denied.store(true, Relaxed);
    assert!(matches!(
        open(&mut control),
        Err(AudioError::InputStream(message)) if message.contains("System Settings")
    ));
    assert_eq!(control.status.last_error, None);
    assert!(control.active_input.is_none());

    fake.input_denied.store(false, Relaxed);
    fake.input_connected.store(false, Relaxed);
    assert!(matches!(
        open(&mut control),
        Err(AudioError::InputStream(message)) if message.contains("Refresh inputs")
    ));
    assert_eq!(control.status.last_error, None);
    assert_eq!(fake.input_starts.load(Relaxed), 0);

    fake.input_connected.store(true, Relaxed);
    let _pipes = open(&mut control).unwrap();
    let telemetry = Arc::clone(&control.active_input.as_ref().unwrap().telemetry);
    telemetry.error(ErrorKind::Xrun);
    telemetry.error(ErrorKind::DeviceNotAvailable);
    control.observe_input();
    assert!(control.active_input.is_none());
    assert_eq!(control.status.input_xruns, 1);
    assert_eq!(control.status.xruns, 0);
    assert_eq!(control.status.last_error, None);
    engine.shutdown();
    engine.join().unwrap();
}

#[test]
fn recording_device_heartbeat_finalizes_once_without_restarting() {
    use crate::{
        InputChoice, InputRoute, RecordSchedule, RecordingDestination, RecordingEnd, TrackInput,
    };
    use foil_project::session::Command;

    let (mut engine, fake, _) = setup();
    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    engine.set_project(&session).unwrap();
    let id = until(|| {
        engine
            .poll()
            .input_catalog
            .devices
            .first()
            .map(|device| device.id.clone())
    });
    let input = InputSetup::new(
        InputChoice::new(id, 1, BufferChoice::Default),
        vec![TrackInput::new(track, InputRoute::Mono(0), true, false)],
        0,
    );
    let request = engine
        .start_recording(
            RecordingPlan::new(
                &session,
                input,
                RecordSchedule::new(Time::ZERO, None, None, 0, false),
                RecordingDestination::new(directory.path().join("recovery"), None),
            )
            .unwrap(),
        )
        .unwrap();

    until(|| engine.poll().actual_input.is_some().then_some(()));
    assert!(fake.output.lock().unwrap().callback.is_none());
    fake.input
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .capture_manual(&[0.5; 256], 1, 0);
    ready(&mut engine);
    fake.render(&mut [[0.; 2]; 128]);
    fake.settle(&engine);
    fake.advance(&engine, 1_500);
    fake.input.lock().unwrap().as_mut().unwrap().capture_manual(
        &[0.5; 128],
        1,
        256 * 1_000_000_000 / u64::from(HZ),
    );
    fake.settle(&engine);
    fake.advance(&engine, 501);

    let result = until(|| engine.take_recording_result());
    assert_eq!(result.id, request);
    assert_eq!(result.common_frames, 128);
    assert!(
        matches!(&result.end, RecordingEnd::Failed(message) if message.contains("audio output stopped responding"))
    );
    assert!(result.registration.is_some());
    applied(&engine, PlaybackState::Stopped);
    assert!(engine.take_recording_result().is_none());
    assert_eq!(fake.input_starts.load(Relaxed), 1);
    let status = engine.poll();
    assert!(status.actual.is_none() && status.actual_input.is_none());
    assert_eq!(status.position_frames, None);
    assert_eq!(status.position(), Time::from_frames(128, HZ).unwrap());
    finish(engine);
}

fn expect_recording_denied_after_storage_preparation(mixed: bool) {
    use crate::{
        InputChoice, InputRoute, RecordSchedule, RecordingDestination, RecordingEnd, TrackInput,
    };
    use foil_project::session::Command;

    let (mut engine, fake, _) = setup();
    let directory = tempfile::tempdir().unwrap();
    let recovery = directory.path().join("recovery");
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    if mixed {
        use foil_project::session::midi::{MidiEdit, MidiOp};
        let midi = MidiEdit::new(
            &session,
            vec![MidiOp::AddTrack {
                name: "Keyboard".into(),
                clips: Vec::new(),
            }],
        );
        session.execute(Command::Midi(midi)).unwrap();
    }
    engine.set_project(&session).unwrap();
    let input = until(|| {
        engine
            .poll()
            .input_catalog
            .devices
            .first()
            .map(|device| device.id.clone())
    });
    fake.input_denied.store(true, Relaxed);
    let setup = InputSetup::new(
        InputChoice::new(input, 1, BufferChoice::Default),
        vec![TrackInput::new(
            session.channels()[0].id(),
            InputRoute::Mono(0),
            true,
            false,
        )],
        0,
    );
    let plan = RecordingPlan::new(
        &session,
        setup,
        RecordSchedule::new(Time::ZERO, None, None, 0, false),
        RecordingDestination::new(recovery.clone(), None),
    )
    .unwrap();
    let plan = if mixed {
        plan.with_midi(MidiInputRoute {
            track: session.channels()[1].id(),
            source: MidiInputSource::ComputerKeyboard,
            channel: None,
            monitor: true,
            mode: foil_project::session::midi::MidiRecordMode::Merge,
        })
        .unwrap()
    } else {
        plan
    };
    engine.start_recording(plan).unwrap();
    let result = until(|| engine.take_recording_result());
    assert!(
        matches!(&result.end, RecordingEnd::Failed(message) if message.contains("System Settings"))
    );
    assert!(result.registration.is_none() && !result.directory.exists());
    assert!(result.midi_passes.is_empty() && result.files.is_empty());
    assert!(fake.output.lock().unwrap().starts.is_empty());
    assert!(
        crate::recording::RecordingJournal::new(recovery)
            .leftovers()
            .is_empty()
    );
    finish(engine);
}

#[test]
fn recording_denied_after_storage_preparation_discards_the_empty_run() {
    expect_recording_denied_after_storage_preparation(false);
}

#[test]
fn midi_record_denied_wav_input_starts_neither_half() {
    expect_recording_denied_after_storage_preparation(true);
}

#[test]
fn recording_monitor_reuses_both_streams_across_a_playing_clip_edit() {
    use crate::{InputChoice, InputRoute, TrackInput};
    use foil_project::session::ChannelId;

    let (mut engine, fake, source) = setup();
    let input = until(|| {
        engine
            .poll()
            .input_catalog
            .devices
            .first()
            .map(|device| device.id.clone())
    });
    let track = ChannelId::Track(800);
    engine
        .set_input(Some(InputSetup::new(
            InputChoice::new(input, 1, BufferChoice::Default),
            vec![TrackInput::new(track, InputRoute::Mono(0), false, true)],
            0,
        )))
        .unwrap();
    until(|| engine.poll().monitoring.then_some(()));
    engine.play().unwrap();
    ready(&mut engine);
    fake.render(&mut [[0.; 2]; 64]);

    let previous = engine.client.request.plan.clone();
    prepare_clip_edit(&mut engine, &source, 32);
    engine.reconcile_input(previous.as_deref());
    engine.publish();
    fake.render(&mut []); // Return queued pages from the previous epoch.
    ready(&mut engine);
    assert_eq!(fake.input_starts.load(Relaxed), 1);
    assert_eq!(fake.output.lock().unwrap().starts.len(), 1);

    // After the transport stops, the same renderer must use the edited graph's live controls.
    engine.stop();
    let plan = engine.client.request.plan.as_ref().unwrap();
    let mut mix = engine.client.mix.clone();
    mix.structure = plan.structure;
    mix.tracks[0].pan_percent = -100.;
    engine.client.sync_mix(&mix, None).unwrap();
    applied(&engine, PlaybackState::Stopped);
    {
        let mut input = fake.input.lock().unwrap();
        let input = input.as_mut().unwrap();
        input.capture_manual(&[0.5; 128], 1, 0);
        input.capture_manual(&[0.5; 128], 1, 128 * 1_000_000_000 / u64::from(HZ));
    }
    let mut rendered = [[0.; 2]; 64];
    fake.render(&mut rendered);
    assert_eq!(rendered, [[0.5, 0.]; 64]);
    finish(engine);
}

fn prepare_clip_edit(engine: &mut AudioEngine, source: &Arc<Source>, source_offset_frames: u64) {
    let old = engine.client.request.plan.as_ref().unwrap();
    let mut plan = session(1, 4 * u64::from(HZ), SourceChannels::Stereo);
    plan.structure.structure_revision = old.structure.structure_revision + 1;
    plan.mix.structure = plan.structure;
    let clip = &mut plan.tracks[0].clips[0];
    let ClipSource::Wav {
        source_start_ticks, ..
    } = &mut clip.source
    else {
        unreachable!()
    };
    *source_start_ticks = ticks_at(source_offset_frames, HZ);
    clip.range_ticks.end -= *source_start_ticks;
    engine
        .client
        .set_plan(
            plan,
            Arc::clone(source) as Arc<dyn SourceOpener>,
            InstallMode::Edit(None),
        )
        .unwrap();
}

#[track_caller]
fn until<T>(mut condition: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = condition() {
            return value;
        }
        assert!(
            start.elapsed() < DEADLINE,
            "audio thread did not reach the expected state"
        );
        thread::yield_now();
    }
}

#[track_caller]
fn status(engine: &mut AudioEngine, wanted: PlaybackState) -> EngineStatus {
    until(|| {
        let status = engine.poll();
        (status.state == wanted).then_some(status)
    })
}

#[track_caller]
fn applied(engine: &AudioEngine, wanted: PlaybackState) -> EngineStatus {
    until(|| {
        let latest = engine.client.latest.lock().unwrap();
        (latest.epoch == engine.client.request.epoch && latest.state == wanted)
            .then(|| latest.clone())
    })
}

fn select_secondary(engine: &mut AudioEngine) -> OutputChoice {
    let catalog = until(|| {
        let catalog = engine.poll().catalog;
        (catalog.devices.len() == 2).then_some(catalog)
    });
    let choice = OutputChoice {
        id: catalog.devices[1].id.clone(),
        rate_hz: HZ,
        buffer: BufferChoice::Fixed(64),
    };
    engine.select_output(choice.clone()).unwrap();
    choice
}

#[track_caller]
fn ready(engine: &mut AudioEngine) {
    until(|| {
        let status = engine.poll();
        (status.actual.is_some() && engine.client.signals.state() == (status.epoch, Gate::Running))
            .then_some(())
    });
}

fn finish(engine: AudioEngine) {
    let notifications = engine.notifications();
    engine.shutdown();
    let (send, done) = mpsc::sync_channel(1);
    let joiner = thread::spawn(move || send.send(engine.join()).unwrap());
    done.recv_timeout(DEADLINE).unwrap().unwrap();
    joiner.join().unwrap();
    assert!(notifications.is_closed());
}

#[test]
fn publication_between_read_and_idle_wait_is_not_lost() {
    let mailbox = Arc::new(Mailbox::<u32>::default());
    assert_eq!(mailbox.read(|request| *request), 0);
    // This write wins the race with the consumer going to sleep.
    mailbox.publish(|request| *request = 42);
    let (send, received) = mpsc::sync_channel(1);
    let reader = thread::spawn(move || {
        mailbox.wait(None);
        send.send(mailbox.read(|request| *request)).unwrap();
    });
    assert_eq!(received.recv_timeout(DEADLINE).unwrap(), 42);
    reader.join().unwrap();
}

#[test]
fn heartbeat_timeout_closes_the_stream_and_shutdown_returns_disk_resources() {
    let (mut engine, fake, _) = setup();
    let controls = Arc::downgrade(&engine.client.request.plan.as_ref().unwrap().controls);
    engine.play().unwrap();
    ready(&mut engine);
    fake.advance(&engine, 2_000);
    let fault = status(&mut engine, PlaybackState::Fault);
    assert!(fault.last_error.unwrap().contains("stopped responding"));
    assert!(fault.actual.is_none());
    assert_eq!(fake.output.lock().unwrap().events, [Event::StreamClosed]);
    finish(engine);
    assert_eq!(
        fake.output.lock().unwrap().events,
        [Event::StreamClosed, Event::ReaderReleased]
    );
    assert!(controls.upgrade().is_none());
}

#[test]
fn shutdown_stops_the_callback_before_reclaiming_live_disk_resources() {
    let (mut engine, fake, _) = setup();
    engine.play().unwrap();
    ready(&mut engine);
    let mut out = [[0.0; 2]; 1];
    fake.render(&mut out);
    assert_eq!(out, [[0.125, -0.25]]);
    status(&mut engine, PlaybackState::Playing);
    finish(engine);
    assert_eq!(
        fake.output.lock().unwrap().events,
        [Event::StreamClosed, Event::ReaderReleased]
    );
}

#[test]
fn failed_start_does_not_fall_back_and_retry_opens_only_the_selected_device() {
    let (mut engine, fake, _) = setup();
    fake.output.lock().unwrap().fail = Some(ErrorKind::PermissionDenied);
    engine.play().unwrap();
    let fault = status(&mut engine, PlaybackState::Fault);
    assert!(
        fault
            .last_error
            .unwrap()
            .contains("Could not start the selected audio output")
    );
    let selected = fault.selected.unwrap();
    assert_eq!(fault.catalog.devices.len(), 2);
    assert!(fault.actual.is_none());
    assert_eq!(
        fake.output.lock().unwrap().starts,
        std::slice::from_ref(&selected)
    );
    engine.retry().unwrap();
    ready(&mut engine);
    assert_eq!(
        fake.output.lock().unwrap().starts,
        [selected.clone(), selected]
    );
    finish(engine);
}

#[test]
fn telemetry_fault_closes_idle_output_and_retry_refreshes_without_playing() {
    let (mut engine, fake, source) = setup();
    engine.play().unwrap();
    ready(&mut engine);
    let telemetry = fake.telemetry();
    engine.stop();
    applied(&engine, PlaybackState::Stopped);
    telemetry.error(ErrorKind::Xrun);
    telemetry.error(ErrorKind::RealtimeDenied);
    until(|| {
        let status = engine.poll();
        (status.xruns == 1 && status.realtime_denied).then_some(())
    });
    telemetry.error(ErrorKind::DeviceNotAvailable);
    let fault = status(&mut engine, PlaybackState::Fault);
    assert_eq!(fault.xruns, 1);
    assert!(fault.actual.is_none());
    assert!(
        fault
            .last_error
            .as_deref()
            .unwrap()
            .contains("disconnected")
    );
    prepare_clip_edit(&mut engine, &source, 12_000);
    assert_eq!(engine.poll().last_error, fault.last_error);
    engine.publish();
    assert_eq!(
        applied(&engine, PlaybackState::Fault).last_error,
        fault.last_error
    );

    let catalogs = fake.catalogs.load(Relaxed);
    engine.retry().unwrap();
    let epoch = engine.client.request.epoch;
    until(|| {
        let latest = engine.client.latest.lock().unwrap();
        (fake.catalogs.load(Relaxed) > catalogs
            && latest.epoch == epoch
            && latest.state == PlaybackState::Stopped)
            .then_some(())
    });
    assert!(engine.poll().last_error.is_none());
    assert_eq!(fake.output.lock().unwrap().starts.len(), 1);
    finish(engine);
}

#[test]
fn late_disk_error_after_seek_and_late_error_from_replaced_device_are_isolated() {
    let (mut engine, fake, source) = setup();
    let (entered, at_read) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    *source.pause.lock().unwrap() = Some((entered, resume));
    engine.play().unwrap();
    at_read.recv_timeout(DEADLINE).unwrap();
    let retired = fake.telemetry();
    engine.seek(Time::from_frames(12_000, HZ).unwrap());
    release.send(()).unwrap();
    ready(&mut engine);
    let mut out = [[0.0; 2]; 1];
    fake.render(&mut out);
    assert_eq!(out, [[0.1875, -0.25]]);
    let playing = status(&mut engine, PlaybackState::Playing);
    assert_eq!(playing.position_frames, Some(12_001));
    assert!(playing.last_error.is_none());

    let mut choice = playing.selected.unwrap();
    choice.id = playing.catalog.devices[1].id.clone();
    engine.select_output(choice.clone()).unwrap();
    engine.play().unwrap();
    ready(&mut engine);
    retired.error(ErrorKind::DeviceChanged);
    fake.render(&mut out);
    assert!(out[0][0] > 0.1875);
    let playing = status(&mut engine, PlaybackState::Playing);
    assert_eq!(playing.position_frames, Some(12_002));
    assert_eq!(playing.actual.unwrap().choice, choice);
    assert!(playing.last_error.is_none());

    source.unavailable.store(true, Relaxed);
    engine.seek(Time::ZERO);
    engine.play().unwrap();
    fake.render(&mut out); // return old pages so the real worker can read again
    let fault = status(&mut engine, PlaybackState::Fault);
    assert_eq!(fault.epoch, engine.client.request.epoch);
    assert_eq!(fault.position(), Time::ZERO);
    assert!(fault.last_error.unwrap().contains("current disk error"));
    fake.render(&mut out);
    assert_eq!(out, [[0.; 2]]);
    finish(engine);
}

#[test]
fn clip_edits_wait_for_the_final_consumer_position_and_reuse_the_stream() {
    let (mut engine, fake, source) = setup();
    let choice = select_secondary(&mut engine);
    engine.play().unwrap();
    ready(&mut engine);
    fake.render(&mut [[0.; 2]; 64]);
    let playing = status(&mut engine, PlaybackState::Playing);
    let actual = playing.actual.unwrap();
    let old_epoch = playing.epoch;
    let telemetry = fake.telemetry();
    let signals = Arc::clone(&engine.client.signals);

    // Stage a callback after its final gate check but before it publishes
    // the rest of the block. The callback itself need not wait on a test hook.
    signals.committing_epoch.store(old_epoch, SeqCst);
    assert_eq!(signals.committing_state(), (old_epoch, Gate::Running));
    for offset in [12_000, 24_000] {
        prepare_clip_edit(&mut engine, &source, offset);
        engine.publish();
        // Two mailbox reads ensure at least one pass has completed with
        // this request. The control thread must not apply it yet.
        for _ in 0..2 {
            engine.mailbox.wake();
            until(|| (!engine.mailbox.value.lock().unwrap().1).then_some(()));
        }
        assert_eq!(engine.client.latest.lock().unwrap().epoch, old_epoch);
        assert_eq!(engine.poll().position(), Time::from_frames(64, HZ).unwrap());
    }

    signals.set_position(old_epoch, 256, HZ);
    signals.committing_epoch.store(0, SeqCst);
    engine.mailbox.wake();
    fake.render(&mut []); // recycle old-generation pages without consuming new audio
    ready(&mut engine);
    let mut out = [[0.; 2]];
    fake.render(&mut out);
    assert_eq!(out, [[0.125 + 24_256.0 / HZ as f32 * 0.25, -0.25]]);
    let resumed = status(&mut engine, PlaybackState::Playing);
    assert_eq!(resumed.position_frames, Some(257));
    assert_eq!(resumed.actual.as_ref(), Some(&actual));
    assert_eq!(resumed.dropouts, 0);

    engine.stop();
    applied(&engine, PlaybackState::Stopped);
    prepare_clip_edit(&mut engine, &source, 36_000);
    engine.publish();
    let stopped = applied(&engine, PlaybackState::Stopped);
    assert_eq!(stopped.position_frames, Some(257));
    assert_eq!(stopped.actual.as_ref(), Some(&actual));
    fake.render(&mut out);
    assert_eq!(out, [[0.; 2]]);

    engine.play().unwrap();
    fake.render(&mut []);
    ready(&mut engine);
    fake.render(&mut out);
    assert_eq!(out, [[0.125 + 36_257.0 / HZ as f32 * 0.25, -0.25]]);
    let playing = status(&mut engine, PlaybackState::Playing);
    assert_eq!(playing.actual.as_ref(), Some(&actual));
    assert!(Arc::ptr_eq(&telemetry, &fake.telemetry()));
    assert_eq!(fake.output.lock().unwrap().starts, [choice]);
    finish(engine);
}

#[test]
fn clip_edits_discard_superseded_disk_errors_but_report_current_failures() {
    let (mut engine, fake, source) = setup();
    let (entered, at_read) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    *source.pause.lock().unwrap() = Some((entered, resume));
    engine.play().unwrap();
    at_read.recv_timeout(DEADLINE).unwrap();
    let telemetry = fake.telemetry();

    prepare_clip_edit(&mut engine, &source, 12_000);
    engine.publish();
    applied(&engine, PlaybackState::Buffering);
    release.send(()).unwrap();
    ready(&mut engine);
    fake.render(&mut [[0.; 2]; 4]);
    let playing = status(&mut engine, PlaybackState::Playing);
    assert_eq!(playing.position_frames, Some(4));
    assert!(playing.last_error.is_none());

    source.unavailable.store(true, Relaxed);
    prepare_clip_edit(&mut engine, &source, 24_000);
    engine.publish();
    fake.render(&mut []);
    let fault = applied(&engine, PlaybackState::Fault);
    assert_eq!(fault.position(), Time::from_frames(4, HZ).unwrap());
    assert!(fault.last_error.unwrap().contains("current disk error"));
    let mut out = [[1.; 2]];
    fake.render(&mut out);
    assert_eq!(out, [[0.; 2]]);

    source.unavailable.store(false, Relaxed);
    engine.retry().unwrap();
    ready(&mut engine);
    fake.render(&mut out);
    assert_eq!(out, [[0.125 + 24_004.0 / HZ as f32 * 0.25, -0.25]]);
    assert!(
        status(&mut engine, PlaybackState::Playing)
            .last_error
            .is_none()
    );
    assert!(Arc::ptr_eq(&telemetry, &fake.telemetry()));
    assert_eq!(fake.output.lock().unwrap().starts.len(), 1);
    finish(engine);
}

#[test]
fn editing_a_disconnected_output_does_not_play_on_reconnect() {
    let (mut engine, fake, source) = setup();
    let choice = select_secondary(&mut engine);
    engine.play().unwrap();
    ready(&mut engine);
    let retired = fake.telemetry();
    fake.render(&mut [[0.; 2]; 64]);
    status(&mut engine, PlaybackState::Playing);
    fake.secondary_connected.store(false, Relaxed);
    retired.error(ErrorKind::DeviceNotAvailable);
    let fault = status(&mut engine, PlaybackState::Fault);
    assert!(
        fault
            .last_error
            .as_deref()
            .unwrap()
            .contains("disconnected")
    );
    assert!(fault.actual.is_none());

    prepare_clip_edit(&mut engine, &source, 12_000);
    let pending = engine.poll();
    assert_eq!(pending.state, PlaybackState::Fault);
    assert_eq!(pending.last_error, fault.last_error);
    engine.publish();
    let edited = applied(&engine, PlaybackState::Fault);
    assert_eq!(edited.last_error, fault.last_error);
    assert_eq!(edited.position(), Time::from_frames(64, HZ).unwrap());

    engine.refresh_outputs();
    until(|| {
        let catalog = engine.poll().catalog;
        (catalog.devices.len() == 1).then_some(())
    });
    fake.secondary_connected.store(true, Relaxed);
    engine.refresh_outputs();
    let reconnected = until(|| {
        let status = engine.poll();
        (status.catalog.devices.len() == 2).then_some(status)
    });
    assert_eq!(reconnected.state, PlaybackState::Fault);
    assert_eq!(reconnected.last_error, fault.last_error);
    assert_eq!(reconnected.selected.as_ref(), Some(&choice));
    assert!(reconnected.actual.is_none());
    assert_eq!(
        fake.output.lock().unwrap().starts,
        std::slice::from_ref(&choice)
    );

    engine.retry().unwrap();
    ready(&mut engine);
    let mut out = [[0.; 2]];
    fake.render(&mut out);
    assert_eq!(out, [[0.125 + 12_064.0 / HZ as f32 * 0.25, -0.25]]);
    let resumed = status(&mut engine, PlaybackState::Playing);
    assert_eq!(resumed.actual.unwrap().choice, choice);
    assert!(resumed.last_error.is_none());
    assert_eq!(fake.output.lock().unwrap().starts, [choice.clone(), choice]);
    finish(engine);
}

#[test]
fn notifications_coalesce_and_meter_only_updates_are_throttled() {
    let (mut engine, fake, _) = setup();
    let notifications = engine.notifications();
    engine.play().unwrap();
    ready(&mut engine);
    fake.render(&mut [[0.0; 2]; 1]);
    status(&mut engine, PlaybackState::Playing);
    fake.settle(&engine);
    assert!(notifications.try_recv().is_ok());
    assert_eq!(
        notifications.try_recv(),
        Err(async_channel::TryRecvError::Empty)
    );

    fake.render(&mut [[0.0; 2]; 1_599]);
    until(|| {
        engine
            .client
            .latest
            .lock()
            .unwrap()
            .meters
            .is_some()
            .then_some(())
    });
    assert_eq!(
        notifications.try_recv(),
        Err(async_channel::TryRecvError::Empty)
    );
    fake.advance(&engine, 33);
    until(|| notifications.try_recv().ok());
    fake.advance(&engine, 33);
    fake.settle(&engine);
    assert_eq!(
        notifications.try_recv(),
        Err(async_channel::TryRecvError::Empty)
    );
    let meter = engine.poll().meters.unwrap();
    assert_eq!(
        meter.master().peak,
        [0.125 + 1_599.0 / HZ as f32 * 0.25, 0.25]
    );
    assert!(engine.poll().meters.is_none());
    finish(engine);
}
