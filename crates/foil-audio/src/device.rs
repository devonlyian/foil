use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::*},
    },
    time::{Duration, Instant},
};

use cpal::{
    DeviceId, ErrorKind, FromSample, OutputCallbackInfo, SizedSample, StreamInstant,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};

use crate::render::Renderer;

const RATES_HZ: [u32; 2] = [48_000, 44_100];
const FIXED_FRAMES: [u32; 4] = [32, 64, 128, 256];
const TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BufferChoice {
    #[default]
    Default,
    Fixed(u32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BufferSupport {
    Range { min: u32, max: u32 },
    Unknown,
}

impl BufferSupport {
    fn supports(self, choice: BufferChoice) -> bool {
        match (self, choice) {
            (_, BufferChoice::Default) => true,
            (Self::Range { min, max }, BufferChoice::Fixed(n)) => {
                FIXED_FRAMES.contains(&n) && (min..=max).contains(&n)
            }
            (Self::Unknown, BufferChoice::Fixed(_)) => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum SampleFormat {
    F32,
    I32,
    I16,
    U16,
    Unsupported,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeviceConfig {
    pub channels: u16,
    pub min_rate_hz: u32,
    pub max_rate_hz: u32,
    pub format: SampleFormat,
    pub buffer: BufferSupport,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeviceRecord {
    pub id: DeviceId,
    pub name: String,
    pub default_rate_hz: Option<u32>,
    pub configs: Vec<DeviceConfig>,
    pub unavailable_reason: Option<String>,
}

impl DeviceRecord {
    fn preferred(&self, rate_hz: u32) -> Option<(u16, SampleFormat)> {
        if self.unavailable_reason.is_some() || !RATES_HZ.contains(&rate_hz) {
            return None;
        }
        self.configs
            .iter()
            .filter(|config| {
                config.channels >= 2
                    && config.format != SampleFormat::Unsupported
                    && (config.min_rate_hz..=config.max_rate_hz).contains(&rate_hz)
            })
            .map(|config| (config.channels, config.format))
            .min()
    }

    pub fn rates_hz(&self) -> impl Iterator<Item = u32> + '_ {
        self.default_rate_hz
            .into_iter()
            .chain(
                RATES_HZ
                    .into_iter()
                    .filter(|rate| Some(*rate) != self.default_rate_hz),
            )
            .filter(|&rate| self.preferred(rate).is_some())
    }

    pub fn buffers(&self, rate_hz: u32) -> impl Iterator<Item = BufferChoice> + '_ {
        let preferred = self.preferred(rate_hz);
        [BufferChoice::Default]
            .into_iter()
            .chain(FIXED_FRAMES.map(BufferChoice::Fixed))
            .filter(move |&buffer| {
                self.configs.iter().any(|config| {
                    Some((config.channels, config.format)) == preferred
                        && (config.min_rate_hz..=config.max_rate_hz).contains(&rate_hz)
                        && config.buffer.supports(buffer)
                })
            })
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DeviceCatalog {
    pub devices: Vec<DeviceRecord>,
    pub default_id: Option<DeviceId>,
    pub enumeration_error: Option<String>,
}

impl DeviceCatalog {
    pub fn label(&self, id: &DeviceId) -> Option<String> {
        let device = self.devices.iter().find(|record| &record.id == id)?;
        let mut matching = self
            .devices
            .iter()
            .filter(|record| record.name == device.name);
        let first = matching.next()?;
        if matching.clone().next().is_none() {
            return Some(device.name.clone());
        }
        let ordinal = if &first.id == id {
            1
        } else {
            matching.position(|record| &record.id == id)? + 2
        };
        let channels = device
            .rates_hz()
            .next()
            .and_then(|rate| device.preferred(rate))
            .map(|(count, _)| count);
        Some(match channels {
            Some(count) => format!("{} ({ordinal}, {count} ch)", device.name),
            None => format!("{} ({ordinal})", device.name),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutputChoice {
    pub id: DeviceId,
    pub rate_hz: u32,
    pub buffer: BufferChoice,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutputConfig {
    pub choice: OutputChoice,
    pub channels: u16,
    pub format: SampleFormat,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum OutputSelectionError {
    #[error("No default audio output is available. Refresh the outputs or select a device.")]
    NoDefault,
    #[error(
        "The selected audio output is unavailable. Reconnect it and retry, or select another output."
    )]
    Disconnected,
    #[error("The selected device cannot be used: {0}")]
    Unavailable(String),
    #[error(
        "The selected output does not support stereo at {0} Hz with a supported sample format."
    )]
    Rate(u32),
    #[error("The selected output does not support {0:?} at this sample rate.")]
    Buffer(BufferChoice),
}

pub fn default_output(catalog: &DeviceCatalog) -> Result<OutputChoice, OutputSelectionError> {
    let id = catalog
        .default_id
        .as_ref()
        .ok_or(OutputSelectionError::NoDefault)?;
    let device = find(catalog, id)?;
    let rate_hz = device.rates_hz().next().ok_or(OutputSelectionError::Rate(
        device.default_rate_hz.unwrap_or(RATES_HZ[0]),
    ))?;
    Ok(OutputChoice {
        id: id.clone(),
        rate_hz,
        buffer: BufferChoice::Default,
    })
}

fn find<'a>(
    catalog: &'a DeviceCatalog,
    id: &DeviceId,
) -> Result<&'a DeviceRecord, OutputSelectionError> {
    let device = catalog
        .devices
        .iter()
        .find(|record| &record.id == id)
        .ok_or(OutputSelectionError::Disconnected)?;
    if let Some(reason) = &device.unavailable_reason {
        return Err(OutputSelectionError::Unavailable(reason.clone()));
    }
    Ok(device)
}

pub fn resolve_output(
    catalog: &DeviceCatalog,
    choice: &OutputChoice,
) -> Result<OutputConfig, OutputSelectionError> {
    let record = find(catalog, &choice.id)?;
    let (channels, format) = record
        .preferred(choice.rate_hz)
        .ok_or(OutputSelectionError::Rate(choice.rate_hz))?;
    if !record
        .buffers(choice.rate_hz)
        .any(|buffer| buffer == choice.buffer)
    {
        return Err(OutputSelectionError::Buffer(choice.buffer));
    }
    Ok(OutputConfig {
        choice: choice.clone(),
        channels,
        format,
    })
}

pub(crate) fn catalog() -> DeviceCatalog {
    if !cfg!(any(target_os = "macos", target_os = "windows")) {
        return DeviceCatalog {
            enumeration_error: Some("Audio output requires CoreAudio or WASAPI Shared.".into()),
            ..DeviceCatalog::default()
        };
    }
    let host = cpal::default_host();
    let default_id = host
        .default_output_device()
        .and_then(|device| device.id().ok());
    let mut records = DeviceCatalog {
        default_id,
        ..DeviceCatalog::default()
    };
    let devices = match host.output_devices() {
        Ok(devices) => devices,
        Err(error) => {
            records.enumeration_error = Some(error.to_string());
            return records;
        }
    };
    for device in devices {
        let id = match device.id() {
            Ok(id) => id,
            Err(error) => {
                records.enumeration_error = Some(error.to_string());
                continue;
            }
        };
        let mut record = DeviceRecord {
            id,
            name: String::new(),
            default_rate_hz: None,
            configs: Vec::new(),
            unavailable_reason: None,
        };
        match device.description() {
            Ok(description) => record.name = description.name().to_owned(),
            Err(error) => {
                record.name = record.id.to_string();
                record.unavailable_reason = Some(error.to_string());
            }
        }
        match device.supported_output_configs() {
            Ok(configs) => {
                record.configs.extend(configs.flat_map(|config| {
                    RATES_HZ.into_iter().filter_map(move |rate_hz| {
                        let config = config.try_with_sample_rate(rate_hz)?;
                        Some(DeviceConfig {
                            channels: config.channels(),
                            min_rate_hz: rate_hz,
                            max_rate_hz: rate_hz,
                            format: match config.sample_format() {
                                cpal::SampleFormat::F32 => SampleFormat::F32,
                                cpal::SampleFormat::I32 => SampleFormat::I32,
                                cpal::SampleFormat::I16 => SampleFormat::I16,
                                cpal::SampleFormat::U16 => SampleFormat::U16,
                                _ => SampleFormat::Unsupported,
                            },
                            buffer: match *config.buffer_size() {
                                cpal::SupportedBufferSize::Range { min, max } => {
                                    BufferSupport::Range { min, max }
                                }
                                cpal::SupportedBufferSize::Unknown => BufferSupport::Unknown,
                            },
                        })
                    })
                }));
                record.default_rate_hz = device
                    .default_output_config()
                    .ok()
                    .map(|config| config.sample_rate());
                if record.unavailable_reason.is_none() && record.rates_hz().next().is_none() {
                    record.unavailable_reason = Some("Requires 44.1 or 48 kHz, at least two channels, and f32, i32, i16 or u16 output.".into());
                }
            }
            Err(error) => record.unavailable_reason = Some(error.to_string()),
        }
        records.devices.push(record);
    }
    records
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fatal {
    Disconnected = 1,
    Changed,
    Invalidated,
    Denied,
    Other,
}

#[derive(Default)]
pub(crate) struct Telemetry {
    pub heartbeat: AtomicU64,
    frames: AtomicU32,
    latency_ns: AtomicU64,
    pub xruns: AtomicU64,
    pub realtime_denied: AtomicBool,
    fatal: AtomicU8,
}

impl Telemetry {
    fn observe(&self, frames: usize, info: &OutputCallbackInfo) {
        let time = info.timestamp();
        let latency =
            if time.callback == StreamInstant::ZERO || time.playback == StreamInstant::ZERO {
                None
            } else {
                time.playback.checked_duration_since(time.callback)
            };
        // Zero also covers streams that have not reported a latency yet.
        let ns = latency
            .and_then(|d| u64::try_from(d.as_nanos()).ok())
            .and_then(|ns| ns.checked_add(1))
            .unwrap_or(0);
        self.latency_ns.store(ns, Relaxed);
        self.observe_frames(frames);
    }

    pub fn observe_frames(&self, frames: usize) {
        self.frames
            .store(frames.min(u32::MAX as usize) as u32, Relaxed);
        self.heartbeat.fetch_add(1, Release);
    }

    pub fn error(&self, kind: ErrorKind) {
        let fatal = match kind {
            ErrorKind::Xrun => {
                self.xruns.fetch_add(1, Relaxed);
                return;
            }
            ErrorKind::RealtimeDenied => {
                self.realtime_denied.store(true, Relaxed);
                return;
            }
            ErrorKind::DeviceNotAvailable => Fatal::Disconnected,
            ErrorKind::DeviceChanged => Fatal::Changed,
            ErrorKind::StreamInvalidated => Fatal::Invalidated,
            ErrorKind::PermissionDenied => Fatal::Denied,
            _ => Fatal::Other,
        };
        self.fatal
            .compare_exchange(0, fatal as u8, Release, Relaxed)
            .ok();
    }

    pub fn fault(&self) -> Option<&'static str> {
        match self.fatal.load(Acquire) {
            0 => None,
            1 => Some(
                "The audio output disconnected. Reconnect it and retry, or select another output.",
            ),
            2 => Some("The system changed the audio route. Refresh the outputs and retry."),
            3 => Some(
                "The audio output configuration was invalidated. Refresh the outputs and retry.",
            ),
            4 => Some(
                "The operating system denied access to the selected audio output. Grant access and retry.",
            ),
            _ => Some("The audio output failed. Retry or select another output."),
        }
    }

    pub fn frames(&self) -> Option<u32> {
        let frames = self.frames.load(Relaxed);
        (frames != 0).then_some(frames)
    }

    pub fn latency(&self) -> Option<Duration> {
        if self.heartbeat.load(Acquire) == 0 {
            return None;
        }
        self.latency_ns
            .load(Relaxed)
            .checked_sub(1)
            .map(Duration::from_nanos)
    }
}

pub(crate) struct Heartbeat {
    seen: u64,
    last: Instant,
}

impl Heartbeat {
    pub fn new(now: Instant) -> Self {
        Self { seen: 0, last: now }
    }

    pub fn timed_out(&mut self, now: Instant, telemetry: &Telemetry, playing: bool) -> bool {
        let count = telemetry.heartbeat.load(Acquire);
        if count != self.seen || !playing {
            self.seen = count;
            self.last = now;
        }
        playing && now.duration_since(self.last) >= TIMEOUT
    }
}

pub(crate) struct DeviceStream<S> {
    pub _stream: S,
    pub telemetry: Arc<Telemetry>,
    pub estimated_frames: Option<u32>,
}

impl DeviceStream<cpal::Stream> {
    pub fn start(output: &OutputConfig, mut renderer: Renderer) -> Result<Self, cpal::Error> {
        let host = cpal::default_host();
        let device = host
            .device_by_id(&output.choice.id)
            .ok_or_else(|| cpal::Error::new(ErrorKind::DeviceNotAvailable))?;
        let config = cpal::StreamConfig {
            channels: output.channels,
            sample_rate: output.choice.rate_hz,
            buffer_size: match output.choice.buffer {
                BufferChoice::Default => cpal::BufferSize::Default,
                BufferChoice::Fixed(size) => cpal::BufferSize::Fixed(size),
            },
        };
        let channels = output.channels as usize;
        let telemetry = Arc::new(Telemetry::default());
        let stream = match output.format {
            SampleFormat::F32 => {
                let observe = Arc::clone(&telemetry);
                build(&device, config, &telemetry, move |out: &mut [f32], info| {
                    observe.observe(out.len() / channels, info);
                    if observe.fatal.load(Relaxed) == 0 {
                        renderer.render(out, channels);
                    } else {
                        out.fill(0.0);
                    }
                })?
            }
            SampleFormat::I32 => converted::<i32>(&device, config, &telemetry, renderer)?,
            SampleFormat::I16 => converted::<i16>(&device, config, &telemetry, renderer)?,
            SampleFormat::U16 => converted::<u16>(&device, config, &telemetry, renderer)?,
            SampleFormat::Unsupported => {
                return Err(cpal::Error::new(ErrorKind::UnsupportedConfig));
            }
        };
        stream.play()?;
        let estimated_frames = stream.buffer_size().ok();
        Ok(Self {
            _stream: stream,
            telemetry,
            estimated_frames,
        })
    }
}

fn build<T: SizedSample>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    telemetry: &Arc<Telemetry>,
    data: impl FnMut(&mut [T], &OutputCallbackInfo) + Send + 'static,
) -> Result<cpal::Stream, cpal::Error> {
    let errors = Arc::clone(telemetry);
    device.build_output_stream::<T, _, _>(
        config,
        data,
        move |error| errors.error(error.kind()),
        Some(TIMEOUT),
    )
}

fn converted<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    telemetry: &Arc<Telemetry>,
    mut renderer: Renderer,
) -> Result<cpal::Stream, cpal::Error> {
    let channels = config.channels as usize;
    let observe = Arc::clone(telemetry);
    build(device, config, telemetry, move |out: &mut [T], info| {
        observe.observe(out.len() / channels, info);
        render_converted(&mut renderer, &observe, out, channels);
    })
}

pub(crate) fn render_converted<T: SizedSample + FromSample<f32>>(
    renderer: &mut Renderer,
    telemetry: &Telemetry,
    out: &mut [T],
    channels: usize,
) {
    if telemetry.fatal.load(Relaxed) == 0 {
        renderer.render_into(out, channels, T::EQUILIBRIUM, T::from_sample);
    } else {
        out.fill(T::EQUILIBRIUM);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_the_concrete_default_and_best_format_without_fallback() {
        let id = |name: &str| DeviceId::new(cpal::default_host().id(), name);
        let device = |id, configs| DeviceRecord {
            id,
            name: "Speakers".into(),
            default_rate_hz: Some(44_100),
            configs,
            unavailable_reason: None,
        };
        let config = |channels, min_rate_hz, max_rate_hz, format, buffer| DeviceConfig {
            channels,
            min_rate_hz,
            max_rate_hz,
            format,
            buffer,
        };
        let catalog = DeviceCatalog {
            devices: vec![
                device(
                    id("a"),
                    vec![config(
                        2,
                        48_000,
                        48_000,
                        SampleFormat::F32,
                        BufferSupport::Unknown,
                    )],
                ),
                device(
                    id("b"),
                    vec![
                        config(4, 44_100, 48_000, SampleFormat::F32, BufferSupport::Unknown),
                        config(2, 44_100, 48_000, SampleFormat::I16, BufferSupport::Unknown),
                        config(
                            2,
                            44_100,
                            48_000,
                            SampleFormat::I32,
                            BufferSupport::Range { min: 48, max: 130 },
                        ),
                    ],
                ),
            ],
            default_id: Some(id("b")),
            enumeration_error: None,
        };
        let choice = default_output(&catalog).unwrap();
        assert_eq!(
            choice,
            OutputChoice {
                id: id("b"),
                rate_hz: 44_100,
                buffer: BufferChoice::Default
            }
        );
        assert_eq!(
            catalog.label(&choice.id).as_deref(),
            Some("Speakers (2, 2 ch)")
        );
        let out = resolve_output(&catalog, &choice).unwrap();
        assert_eq!((out.channels, out.format), (2, SampleFormat::I32));
        let other_buffers = catalog.devices[0].buffers(48_000).collect::<Vec<_>>();
        assert_eq!(other_buffers, vec![BufferChoice::Default]);
        assert_eq!(
            catalog.devices[1].buffers(44_100).collect::<Vec<_>>(),
            vec![
                BufferChoice::Default,
                BufferChoice::Fixed(64),
                BufferChoice::Fixed(128)
            ]
        );
        assert!(matches!(
            resolve_output(
                &catalog,
                &OutputChoice {
                    buffer: BufferChoice::Fixed(32),
                    ..choice.clone()
                }
            ),
            Err(OutputSelectionError::Buffer(_))
        ));
        assert!(matches!(
            resolve_output(
                &catalog,
                &OutputChoice {
                    rate_hz: 96_000,
                    ..choice
                }
            ),
            Err(OutputSelectionError::Rate(96_000))
        ));
        assert_eq!(
            default_output(&DeviceCatalog {
                default_id: None,
                ..catalog.clone()
            }),
            Err(OutputSelectionError::NoDefault)
        );
        assert_eq!(
            default_output(&DeviceCatalog {
                default_id: Some(id("gone")),
                ..catalog.clone()
            }),
            Err(OutputSelectionError::Disconnected)
        );
        let mut denied = catalog;
        denied.devices[1].unavailable_reason = Some("Permission denied".into());
        assert_eq!(
            default_output(&denied),
            Err(OutputSelectionError::Unavailable(
                "Permission denied".into()
            ))
        );
    }

    #[test]
    fn xruns_are_nonfatal_and_late_device_errors_are_isolated() {
        let old = Telemetry::default();
        let active = Telemetry::default();
        old.error(ErrorKind::DeviceNotAvailable);
        assert!(old.fault().unwrap().contains("disconnected"));
        active.error(ErrorKind::Xrun);
        active.error(ErrorKind::RealtimeDenied);
        assert!(active.fault().is_none());
        assert_eq!(active.xruns.load(Relaxed), 1);
        assert!(active.realtime_denied.load(Relaxed));
        let now = Instant::now();
        let mut heartbeat = Heartbeat::new(now);
        assert!(!heartbeat.timed_out(now + TIMEOUT, &active, false));
        assert!(!heartbeat.timed_out(now + TIMEOUT, &active, true));
        assert!(heartbeat.timed_out(now + TIMEOUT * 2, &active, true));
        active.heartbeat.fetch_add(1, Relaxed);
        assert!(!heartbeat.timed_out(now + TIMEOUT * 2, &active, true));
        active.error(ErrorKind::PermissionDenied);
        assert!(active.fault().unwrap().contains("denied"));
    }
}
