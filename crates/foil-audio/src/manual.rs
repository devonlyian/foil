use super::*;
use crate::{
    BufferChoice, BufferSupport, DeviceConfig, DeviceId, DeviceRecord, SampleFormat,
    device::Telemetry,
};

pub(super) struct Boundary {
    pub(super) opener: Option<Arc<dyn SourceOpener>>,
    control: Arc<Mutex<Control<ManualBackend>>>,
}

/// The device and disk sides of an `AudioEngine` with no threads or physical device.
/// Pump and render independently on the calling thread; only render consumes audio time.
pub struct ManualOutput {
    mailbox: Arc<Mailbox<Request>>,
    control: Arc<Mutex<Control<ManualBackend>>>,
    disk: DiskPump,
}

struct ManualBackend {
    catalog: DeviceCatalog,
    input_starts: usize,
    output_starts: usize,
    input_open_fails: bool,
    /// The first output is gone from the system.
    output_unplugged: bool,
    /// Every input is gone from the system.
    inputs_unplugged: bool,
    /// Listed instead of the devices that are there.
    output_listing: Option<DeviceCatalog>,
    input_listing: Option<DeviceCatalog>,
    /// Stream heartbeats are watched once set, on a clock this far ahead.
    heartbeat_clock: Option<Duration>,
}

pub(super) fn catalog(rate_hz: u32) -> DeviceCatalog {
    let id = DeviceId::new(cpal::ALL_HOSTS[0], "foil-test-output");
    let config = DeviceConfig {
        channels: 2,
        min_rate_hz: 44_100,
        max_rate_hz: 48_000,
        format: SampleFormat::F32,
        buffer: BufferSupport::Range { min: 32, max: 256 },
    };
    let record = DeviceRecord {
        id: id.clone(),
        name: "Manual output".into(),
        default_rate_hz: Some(rate_hz),
        configs: vec![config],
        unavailable_reason: None,
    };
    let secondary = DeviceRecord {
        id: DeviceId::new(cpal::ALL_HOSTS[0], "foil-test-secondary"),
        ..record.clone()
    };
    DeviceCatalog {
        devices: vec![record, secondary],
        default_id: Some(id),
        enumeration_error: None,
    }
}

pub(super) fn input_catalog(rate_hz: u32) -> DeviceCatalog {
    let mut devices = Vec::with_capacity(2);
    for channels in [1, 3] {
        devices.push(DeviceRecord {
            id: DeviceId::new(cpal::ALL_HOSTS[0], format!("foil-test-input-{channels}")),
            name: "Manual input".into(),
            default_rate_hz: Some(rate_hz),
            configs: vec![DeviceConfig {
                channels,
                min_rate_hz: rate_hz,
                max_rate_hz: rate_hz,
                format: SampleFormat::F32,
                buffer: BufferSupport::Range { min: 32, max: 256 },
            }],
            unavailable_reason: None,
        });
    }
    DeviceCatalog {
        devices,
        ..DeviceCatalog::default()
    }
}

impl InputBackend for ManualBackend {
    type InputStream = Capture;

    fn input_catalog(&mut self) -> DeviceCatalog {
        if let Some(listing) = &self.input_listing {
            return listing.clone();
        }
        if self.inputs_unplugged {
            return DeviceCatalog::default();
        }
        self.catalog.devices[0]
            .default_rate_hz
            .map_or_else(DeviceCatalog::default, input_catalog)
    }

    fn start_input(
        &mut self,
        config: &InputConfig,
        capture: Capture,
    ) -> Result<DeviceStream<Self::InputStream>, cpal::Error> {
        if self.input_open_fails || self.inputs_unplugged {
            return Err(cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable));
        }
        self.input_starts += 1;
        Ok(DeviceStream {
            telemetry: Arc::clone(capture.telemetry()),
            _stream: capture,
            estimated_frames: match config.choice().buffer() {
                BufferChoice::Fixed(frames) => Some(frames),
                BufferChoice::Default => None,
            },
        })
    }
}

impl OutputBackend for ManualBackend {
    type Stream = Renderer;

    fn catalog(&mut self) -> DeviceCatalog {
        if let Some(listing) = &self.output_listing {
            return listing.clone();
        }
        let mut catalog = self.catalog.clone();
        if self.output_unplugged {
            catalog.devices.remove(0);
            catalog.default_id = None;
        }
        catalog
    }

    fn watches_heartbeat(&self) -> bool {
        self.heartbeat_clock.is_some()
    }

    fn now(&self) -> Instant {
        Instant::now() + self.heartbeat_clock.unwrap_or_default()
    }

    fn manual_recording(&self) -> bool {
        true
    }

    fn start(
        &mut self,
        output: &OutputConfig,
        renderer: Renderer,
    ) -> Result<DeviceStream<Self::Stream>, cpal::Error> {
        if self.output_unplugged && output.choice.id == self.catalog.devices[0].id {
            return Err(cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable));
        }
        self.output_starts += 1;
        Ok(DeviceStream {
            _stream: renderer,
            telemetry: Arc::new(Telemetry::default()),
            estimated_frames: match output.choice.buffer {
                BufferChoice::Fixed(frames) => Some(frames),
                BufferChoice::Default => None,
            },
        })
    }
}

impl AudioEngine {
    /// Uses real session WAVs, but runs disk preparation and the callback only when driven by a test.
    pub fn with_manual_output(rate_hz: u32) -> Result<(Self, ManualOutput), AudioError> {
        Self::manual_output(rate_hz, None)
    }

    /// Replaces the WAV opener with a virtual source implementation. `MediaKey::id` is the session's `MediaId::get()`.
    pub fn with_manual_source(
        rate_hz: u32,
        opener: Arc<dyn SourceOpener>,
    ) -> Result<(Self, ManualOutput), AudioError> {
        Self::manual_output(rate_hz, Some(opener))
    }

    fn manual_output(
        rate_hz: u32,
        opener: Option<Arc<dyn SourceOpener>>,
    ) -> Result<(Self, ManualOutput), AudioError> {
        let catalog = catalog(rate_hz);
        let choice = OutputChoice {
            id: catalog.devices[0].id.clone(),
            rate_hz,
            buffer: BufferChoice::Default,
        };
        resolve_output(&catalog, &choice)?;
        let mut client = Client::new();
        client.signals.midi.manual.store(true, Relaxed);
        client.request.output = Some(Arc::new(choice));
        let mailbox = Arc::new(Mailbox::default());
        mailbox.publish(|request: &mut Request| request.clone_from(&client.request));
        let (notify, notifications) = async_channel::bounded(1);
        let disk = DiskPump::new(Arc::clone(&client.signals));
        let (midi_keys, midi_input) = RingBuffer::new(MIDI_QUEUE_CAPACITY);
        let mut control = Control::new(
            ManualBackend {
                catalog,
                input_starts: 0,
                output_starts: 0,
                input_open_fails: false,
                output_unplugged: false,
                inputs_unplugged: false,
                output_listing: None,
                input_listing: None,
                heartbeat_clock: None,
            },
            Arc::clone(&client.signals),
            Arc::clone(&client.latest),
            notify,
            Arc::new(Mailbox::default()),
            midi_input,
        );
        control.refresh(client.request.refresh);
        control.apply(&client.request);
        control.observe(&client.request, None);
        let control = Arc::new(Mutex::new(control));
        let output = ManualOutput {
            mailbox: Arc::clone(&mailbox),
            control: Arc::clone(&control),
            disk,
        };
        let engine = Self {
            client,
            session_mix: None,
            tempo: TempoMap::audio(),
            next_recording: 1,
            midi_keys,
            manual: Some(Boundary { opener, control }),
            mailbox,
            notifications,
            control: None,
        };
        Ok((engine, output))
    }

    /// For ManualOutput fixtures with a manually advanced playback clock.
    pub fn send_midi_at(
        &mut self,
        message: MidiMessage,
        monotonic_ns: u64,
    ) -> Result<(), AudioError> {
        self.enqueue_midi(message, monotonic_ns.min(i64::MAX as u64) as i64)
    }
}

impl Boundary {
    pub(super) fn observe(&self, request: &Request) {
        let mut control = self.control.lock().unwrap_or_else(|err| err.into_inner());
        if control.epoch == Some(request.epoch) {
            control.observe(request, None);
        } else {
            // A poll does not apply commands. Capture the callback's last clip events
            // before the next pump, then let the shared poll rebase them to the new epoch.
            let meter = control.take_meters();
            control.emit(meter);
        }
    }
}

impl Drop for ManualOutput {
    fn drop(&mut self) {
        let mut control = self.control.lock().unwrap_or_else(|err| err.into_inner());
        control.close_input();
        control.close_stream();
        let record = control.shutdown_recording();
        debug_assert!(record.is_none());
    }
}

impl ManualOutput {
    /// Number of synthetic output streams started over this engine's lifetime.
    pub fn output_starts(&self) -> usize {
        self.control
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .backend
            .output_starts
    }

    /// Lists or disconnects synthetic MIDI ports without accessing host MIDI devices.
    pub fn set_midi_ports(&mut self, ports: Vec<MidiPort>) {
        let mut control = self
            .control
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let signals = Arc::clone(&control.signals);
        control.midi.set_manual_ports(&signals, ports);
    }

    /// Feeds the selected synthetic MIDI port with a device timestamp and a manual arrival time.
    pub fn midi_port_at(&mut self, bytes: &[u8], device_us: u64, arrival_ns: u64) {
        self.control
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .midi
            .manual_port_event(device_us, arrival_ns.min(i64::MAX as u64) as i64, bytes);
    }

    /// Simulates a listed input becoming unavailable when the device is opened.
    pub fn set_input_open_failure(&mut self, fails: bool) {
        self.control
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .backend
            .input_open_fails = fails;
    }

    /// Hot-unplugs the alternate synthetic output and publishes the new device catalog.
    pub fn disconnect_secondary_output(&mut self) {
        let mut control = self.control.lock().unwrap_or_else(|err| err.into_inner());
        control.backend.catalog.devices.truncate(1);
        let request = self.mailbox.read(|request| request.clone());
        control.refresh(u64::MAX);
        control.observe(&request, None);
    }

    /// The open output stream reports that its device went away.
    pub fn disconnect_output(&mut self) {
        let control = self.control.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(active) = &control.active {
            active
                .device
                .telemetry
                .error(cpal::ErrorKind::DeviceNotAvailable);
            active.device._stream.output_fault(false);
        }
    }

    /// The open input stream reports that its device went away.
    pub fn disconnect_input(&mut self) {
        let control = self.control.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(active) = &control.active_input {
            active.telemetry.error(cpal::ErrorKind::DeviceNotAvailable);
        }
    }

    /// Removes or returns the first output in the system's device list, without a stream error.
    /// The engine sees it on the next device refresh; opening it meanwhile fails.
    pub fn set_output_plugged(&mut self, plugged: bool) {
        self.control
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .backend
            .output_unplugged = !plugged;
    }

    /// Removes or returns every input, like [`Self::set_output_plugged`].
    pub fn set_inputs_plugged(&mut self, plugged: bool) {
        self.control
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .backend
            .inputs_unplugged = !plugged;
    }

    /// Replaces what later output refreshes list, without touching a device or stream: a
    /// failed, partial or empty enumeration, or other configurations. `None` lists the devices.
    pub fn set_output_listing(&mut self, listing: Option<DeviceCatalog>) {
        self.control
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .backend
            .output_listing = listing;
    }

    /// The input side of [`Self::set_output_listing`].
    pub fn set_input_listing(&mut self, listing: Option<DeviceCatalog>) {
        self.control
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .backend
            .input_listing = listing;
    }

    /// Watches stream heartbeats from now on, moving their clock `by` further ahead. A stream
    /// that had no callback since the last pump times out once enough time has passed.
    pub fn advance_heartbeat_clock(&mut self, by: Duration) {
        let mut control = self.control.lock().unwrap_or_else(|err| err.into_inner());
        *control.backend.heartbeat_clock.get_or_insert_default() += by;
    }

    /// Number of synthetic input streams started over this engine's lifetime.
    pub fn input_starts(&self) -> usize {
        self.control
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .backend
            .input_starts
    }

    /// Service playback workers without refilling disk pages, to isolate a disk underrun.
    pub fn pump_effects(&mut self) -> bool {
        self.control
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .active
            .as_mut()
            .is_some_and(|active| active.device._stream.pump_effects())
    }

    /// Applies pending commands and prepares at most one page. False means full, stopped, or EOF.
    pub fn pump(&mut self) -> bool {
        let mut control = self.control.lock().unwrap_or_else(|err| err.into_inner());
        if control.signals.shutdown.load(Acquire) {
            control.preparing = None;
            control.pending_effects = None;
            control.close_input();
            control.close_stream();
            let record = control.shutdown_recording();
            debug_assert!(record.is_none());
            self.disk.set_pipe(None);
            self.disk.reconcile(0, None, None);
            return false;
        }
        let request = self.mailbox.read(|request| request.clone());
        control.refresh(request.refresh);
        control.apply(&request);
        loop {
            let mut update = control.disk.read(std::mem::take);
            let fx = update.fx.take();
            update.ready_swap = update
                .swap
                .take()
                .and_then(|swap| swap.prepare(&control.signals));
            update.apply(&mut self.disk);
            let Some(fx) = fx else { break };
            fx.prepare();
            control.apply(&request);
        }
        let (wrote, error) = match self.disk.pump() {
            Ok(wrote) => (wrote, None),
            Err(error) => (false, Some(error)),
        };
        let processed = control
            .active
            .as_mut()
            .is_some_and(|active| active.device._stream.pump_effects());
        let idle = control
            .idle_effects
            .as_mut()
            .is_some_and(|idle| idle.graphs.pump());
        control.observe(&request, error);
        wrote || processed || idle
    }

    /// Calls the same callback renderer as CPAL. Does not pump disk or apply control commands.
    pub fn render(&mut self, output: &mut [f32], channels: usize) {
        let mut control = self.control.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(active) = &mut control.active {
            if let Some(frames) = output.len().checked_div(channels) {
                active.device.telemetry.observe_frames(frames);
            }
            active.device._stream.render(output, channels);
        } else {
            output.fill(0.0);
        }
    }

    /// Supplies a playback timestamp on the same clock as `capture_at`.
    pub fn render_at(&mut self, output: &mut [f32], channels: usize, playback_ns: u64) {
        let mut control = self.control.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(active) = &mut control.active {
            if let Some(frames) = output.len().checked_div(channels) {
                active.device.telemetry.observe_frames(frames);
            }
            active.device._stream.render_into(
                output,
                channels,
                0.0,
                |sample| sample,
                Some((playback_ns.min(i64::MAX as u64) as i64, false)),
            );
        } else {
            output.fill(0.0);
        }
    }

    /// Advances one control turn and one worker turn without running either callback.
    /// Use `pump` independently to prepare accompaniment pages.
    pub fn pump_recording(&mut self) -> bool {
        let mut control = self.control.lock().unwrap_or_else(|err| err.into_inner());
        let request = self.mailbox.read(|request| request.clone());
        control.refresh(request.refresh);
        control.apply(&request);
        if control.signals.shutdown.load(Acquire) {
            control.preparing = None;
            control.pending_effects = None;
            control.close_input();
            control.close_stream();
            let record = control.shutdown_recording();
            debug_assert!(record.is_none());
            return false;
        }
        let progress = control.pump_record_writer();
        control.observe(&request, None);
        progress
    }

    /// Feeds the active input stream with samples timestamped on the manual clock.
    pub fn capture_at(&mut self, samples: &[f32], channels: usize, capture_ns: u64) {
        let mut control = self.control.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(active) = &mut control.active_input {
            active._stream.capture_manual(samples, channels, capture_ns);
        }
    }

    #[cfg(test)]
    pub(super) fn render_converted<T: cpal::SizedSample + cpal::FromSample<f32>>(
        &mut self,
        output: &mut [T],
        channels: usize,
    ) {
        let mut control = self.control.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(active) = &mut control.active {
            device::render_converted(
                &mut active.device._stream,
                &active.device.telemetry,
                output,
                channels,
                None,
            );
        } else {
            output.fill(T::EQUILIBRIUM);
        }
    }

    #[cfg(test)]
    pub(super) fn cache_usage(&self) -> (usize, usize) {
        self.disk.cache_usage()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        InputChoice, InputRoute, InputSelectionError, InputSetup, TrackInput,
        recording::CaptureRead, resolve_input,
    };
    use foil_project::session::{
        Command,
        midi::{MidiEdit, MidiOp},
    };

    #[test]
    fn recording_input_rejects_an_instrument_route() {
        let (mut engine, mut device) = AudioEngine::with_manual_output(48_000).unwrap();
        let mut session = Session::empty();
        session
            .execute(Command::Midi(MidiEdit::new(
                &session,
                vec![MidiOp::AddTrack {
                    name: "Piano".into(),
                    clips: Vec::new(),
                }],
            )))
            .unwrap();
        session.execute(Command::AddAudioTrack).unwrap();
        let piano = session.channels()[0].id();
        let audio = session.channels()[1].id();
        engine.set_project(&session).unwrap();

        let catalog = engine.poll().input_catalog;
        let choice = InputChoice::new(catalog.devices[0].id.clone(), 1, BufferChoice::Default);
        let setup = |track| {
            InputSetup::new(
                choice.clone(),
                vec![TrackInput::new(track, InputRoute::Mono(0), false, true)],
                0,
            )
        };
        assert_eq!(
            setup(piano).validate(&session, 48_000),
            Err(InputSelectionError::Track(piano)),
        );
        assert!(matches!(
            engine.set_input(Some(setup(piano))),
            Err(AudioError::Input(InputSelectionError::Track(track))) if track == piano
        ));
        device.pump();
        assert_eq!(device.input_starts(), 0);

        engine.set_input(Some(setup(audio))).unwrap();
        device.pump();
        let status = engine.poll();
        assert!(status.monitoring);
        assert_eq!(status.track_ids.as_ref(), &[0, 1]);
    }

    #[test]
    fn manual_input_dispatches_at_the_supplied_capture_timestamp() {
        let (mut engine, mut device) = AudioEngine::with_manual_output(48_000).unwrap();
        let catalog = engine.poll().input_catalog;
        let choice = InputChoice::new(catalog.devices[0].id.clone(), 1, BufferChoice::Default);
        let config = resolve_input(&catalog, &choice, 48_000).unwrap();
        let mut session = Session::empty();
        session.execute(Command::AddAudioTrack).unwrap();
        let track = session.channels()[0].id();
        let setup = InputSetup::new(
            choice,
            vec![TrackInput::new(track, InputRoute::Mono(0), false, true)],
            0,
        );
        let (capture, mut pipes) = Capture::new(&config, &setup, false, Instant::now()).unwrap();
        {
            let mut control = device.control.lock().unwrap();
            control.start_input(&config, capture).unwrap();
        }
        device.capture_at(&[0.25, -0.5], 1, 30_000);
        let mut out = [0.0; 2];
        let read = pipes.monitor.as_mut().unwrap().read(&mut out);
        match read {
            CaptureRead::Block(block) => {
                assert_eq!(block.capture_ns, 30_000);
                assert_eq!(block.frames, 2);
                assert_eq!(out, [0.25, -0.5]);
            }
            read => panic!("expected manual input samples, got {read:?}"),
        }
    }
}
