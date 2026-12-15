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

struct ManualBackend(DeviceCatalog);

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

impl OutputBackend for ManualBackend {
    type Stream = Renderer;

    fn catalog(&mut self) -> DeviceCatalog {
        self.0.clone()
    }

    fn watches_heartbeat(&self) -> bool {
        false
    }

    fn start(
        &mut self,
        output: &OutputConfig,
        renderer: Renderer,
    ) -> Result<DeviceStream<Self::Stream>, cpal::Error> {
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
        client.request.output = Some(Arc::new(choice));
        let mailbox = Arc::new(Mailbox::default());
        mailbox.publish(|request: &mut Request| request.clone_from(&client.request));
        let latest = Arc::new(Mutex::default());
        let (notify, notifications) = async_channel::bounded(1);
        let disk = DiskPump::new(Arc::clone(&client.signals));
        let mut control = Control::new(
            ManualBackend(catalog),
            Arc::clone(&client.signals),
            Arc::clone(&latest),
            notify,
            Arc::new(Mailbox::default()),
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
            manual: Some(Boundary { opener, control }),
            mailbox,
            latest,
            notifications,
            control: None,
        };
        Ok((engine, output))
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
        self.control
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .close_stream();
    }
}

impl ManualOutput {
    /// Applies pending commands and prepares at most one page. False means full, stopped, or EOF.
    pub fn pump(&mut self) -> bool {
        let mut control = self.control.lock().unwrap_or_else(|err| err.into_inner());
        if control.signals.shutdown.load(Acquire) {
            control.close_stream();
            self.disk.set_pipe(None);
            self.disk.reconcile(0, None, None);
            return false;
        }
        let request = self.mailbox.read(|request| request.clone());
        control.refresh(request.refresh);
        control.apply(&request);
        control.disk.read(std::mem::take).apply(&mut self.disk);
        let (wrote, error) = match self.disk.pump() {
            Ok(wrote) => (wrote, None),
            Err(error) => (false, Some(error)),
        };
        control.observe(&request, error);
        wrote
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
            );
        } else {
            output.fill(T::EQUILIBRIUM);
        }
    }

    #[cfg(test)]
    pub(super) fn cache_counts(&self) -> (usize, usize) {
        self.disk.cache_counts()
    }
}
