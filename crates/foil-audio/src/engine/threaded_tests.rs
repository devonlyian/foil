use std::{
    io,
    sync::{atomic::AtomicU64, mpsc},
};

use super::{tests::session, *};
use crate::{SourceChannels, SourceError, SourceReader, device::Telemetry};
use cpal::ErrorKind;

const HZ: u32 = 48_000;
const DEADLINE: Duration = Duration::from_secs(2);

struct Backend(Arc<Fake>);

struct Fake {
    start_time: Instant,
    millis: AtomicU64,
    clock_reads: AtomicU64,
    output: Mutex<Output>,
    catalogs: AtomicU64,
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
        manual::catalog(HZ)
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
        catalogs: AtomicU64::new(0),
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
        .set_plan(plan, Arc::clone(&source) as Arc<dyn SourceOpener>)
        .unwrap();
    engine.publish();
    (engine, fake, source)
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
    let (mut engine, fake, _) = setup();
    engine.play().unwrap();
    ready(&mut engine);
    let telemetry = fake.telemetry();
    engine.stop();
    let stop_epoch = engine.client.request.epoch;
    until(|| {
        let latest = engine.latest.lock().unwrap();
        (latest.epoch == stop_epoch && latest.state == PlaybackState::Stopped).then_some(())
    });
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
    assert!(fault.last_error.unwrap().contains("disconnected"));
    let catalogs = fake.catalogs.load(Relaxed);
    engine.retry().unwrap();
    let epoch = engine.client.request.epoch;
    until(|| {
        let latest = engine.latest.lock().unwrap();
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
    until(|| engine.latest.lock().unwrap().meters.is_some().then_some(()));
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
