//! Input device choices and routes for recording.

use std::collections::HashSet;

use foil_project::session::{Channel, ChannelId, Session};

use crate::{BufferChoice, DeviceCatalog, DeviceId, SampleFormat, device::RATES_HZ};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InputChoice {
    id: DeviceId,
    channels: u16,
    buffer: BufferChoice,
}

impl InputChoice {
    pub fn new(id: DeviceId, channels: u16, buffer: BufferChoice) -> Self {
        Self {
            id,
            channels,
            buffer,
        }
    }

    pub fn id(&self) -> &DeviceId {
        &self.id
    }

    pub const fn channels(&self) -> u16 {
        self.channels
    }

    pub const fn buffer(&self) -> BufferChoice {
        self.buffer
    }

    /// Buffers supported by this channel count at the selected output rate.
    pub fn available_buffers<'a>(
        &'a self,
        catalog: &'a DeviceCatalog,
        rate_hz: u32,
    ) -> impl Iterator<Item = BufferChoice> + 'a {
        let mut choice = self.clone();
        [BufferChoice::Default]
            .into_iter()
            .chain(crate::device::FIXED_FRAMES.map(BufferChoice::Fixed))
            .filter(move |&buffer| {
                choice.buffer = buffer;
                resolve_input(catalog, &choice, rate_hz).is_ok()
            })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputRoute {
    Mono(u16),
    Stereo(u16, u16),
}

impl InputRoute {
    pub const fn channels(self) -> u16 {
        match self {
            Self::Mono(_) => 1,
            Self::Stereo(..) => 2,
        }
    }

    fn indices(self) -> impl Iterator<Item = u16> {
        let (first, second) = match self {
            Self::Mono(index) => (index, None),
            Self::Stereo(first, second) => (first, Some(second)),
        };
        std::iter::once(first).chain(second)
    }

    pub(crate) fn validate(self, channels: u16) -> Result<(), InputSelectionError> {
        if let Self::Stereo(first, second) = self
            && first.checked_add(1) != Some(second)
        {
            return Err(InputSelectionError::StereoRoute);
        }
        if let Some(index) = self.indices().find(|&index| index >= channels) {
            return Err(InputSelectionError::Channel {
                channel: u32::from(index) + 1,
                channels,
            });
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrackInput {
    track: ChannelId,
    route: InputRoute,
    armed: bool,
    monitor: bool,
}

impl TrackInput {
    pub const fn new(track: ChannelId, route: InputRoute, armed: bool, monitor: bool) -> Self {
        Self {
            track,
            route,
            armed,
            monitor,
        }
    }

    pub const fn track(&self) -> ChannelId {
        self.track
    }

    pub const fn route(&self) -> InputRoute {
        self.route
    }

    pub const fn is_armed(&self) -> bool {
        self.armed
    }

    pub const fn is_monitored(&self) -> bool {
        self.monitor
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InputSetup {
    device: InputChoice,
    tracks: Vec<TrackInput>,
    correction_frames: i32,
}

impl InputSetup {
    pub fn new(device: InputChoice, tracks: Vec<TrackInput>, correction_frames: i32) -> Self {
        Self {
            device,
            tracks,
            correction_frames,
        }
    }

    pub fn device(&self) -> &InputChoice {
        &self.device
    }

    pub fn tracks(&self) -> &[TrackInput] {
        &self.tracks
    }

    pub const fn correction_frames(&self) -> i32 {
        self.correction_frames
    }

    /// Validate all routes, including unarmed routes, against the current project and output.
    pub fn validate(
        &self,
        session: &Session,
        output_rate_hz: u32,
    ) -> Result<(), InputSelectionError> {
        check_output_rate(output_rate_hz)?;
        if self.correction_frames.unsigned_abs() > output_rate_hz {
            return Err(InputSelectionError::Correction(output_rate_hz));
        }
        if session.is_demo() {
            return Err(InputSelectionError::Demo);
        }
        let mut seen = HashSet::with_capacity(self.tracks.len());
        for &track in &self.tracks {
            if !session
                .channel(track.track)
                .is_some_and(Channel::is_audio_track)
            {
                return Err(InputSelectionError::Track(track.track));
            }
            if !seen.insert(track.track) {
                return Err(InputSelectionError::DuplicateTrack(track.track));
            }
            track.route.validate(self.device.channels)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InputConfig {
    choice: InputChoice,
    rate_hz: u32,
    format: SampleFormat,
}

impl InputConfig {
    pub fn choice(&self) -> &InputChoice {
        &self.choice
    }

    pub const fn rate_hz(&self) -> u32 {
        self.rate_hz
    }

    pub const fn format(&self) -> SampleFormat {
        self.format
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum InputSelectionError {
    #[error("Select an input device. Use Refresh inputs to update the device list.")]
    NoDevice,
    #[error(
        "The selected input disconnected. Reconnect it and use Refresh inputs, or select another input."
    )]
    Disconnected,
    #[error("Could not list audio inputs: {0}. Use Refresh inputs.")]
    Enumeration(String),
    #[error("The selected input is unavailable: {0}. Use Refresh inputs or select another input.")]
    Unavailable(String),
    #[error(
        "More than one input has the selected device ID. Reconnect the device and use Refresh inputs."
    )]
    DuplicateDevice,
    #[error(
        "Recording requires an output at 44,100 or 48,000 Hz. Open Audio output… to select one."
    )]
    OutputRate,
    #[error(
        "The selected input does not offer {0} channels. Select a supported channel count or use Refresh inputs."
    )]
    Channels(u16),
    #[error(
        "The selected input does not offer {channels} channels at {rate_hz} Hz. Open Audio output… to change the output rate or select another input."
    )]
    Rate { channels: u16, rate_hz: u32 },
    #[error(
        "The selected input only offers unsupported sample formats for this configuration. Use Refresh inputs or select another input."
    )]
    Format,
    #[error(
        "The selected input does not support a {0}-frame buffer for this configuration. Select a supported buffer or use Refresh inputs."
    )]
    Buffer(u32),
    #[error("Input channel {channel} is outside the selected device's {channels} channels.")]
    Channel { channel: u32, channels: u16 },
    #[error("Choose two adjacent input channels in ascending order for stereo.")]
    StereoRoute,
    #[error("Offset must be between -{0} and +{0} frames at the current output rate.")]
    Correction(u32),
    #[error("Recording and monitoring are unavailable in the demo project.")]
    Demo,
    #[error("Track {0:?} is not an available audio track.")]
    Track(ChannelId),
    #[error("Choose only one input route for track {0:?}.")]
    DuplicateTrack(ChannelId),
}

fn check_output_rate(rate_hz: u32) -> Result<(), InputSelectionError> {
    if RATES_HZ.contains(&rate_hz) {
        Ok(())
    } else {
        Err(InputSelectionError::OutputRate)
    }
}

/// Resolve exactly the selected device and channel count at the output's resolved rate.
pub fn resolve_input(
    catalog: &DeviceCatalog,
    choice: &InputChoice,
    output_rate_hz: u32,
) -> Result<InputConfig, InputSelectionError> {
    check_output_rate(output_rate_hz)?;
    let mut matches = catalog
        .devices
        .iter()
        .filter(|record| record.id == choice.id);
    let record = matches.next().ok_or_else(|| {
        catalog
            .enumeration_error
            .as_ref()
            .map_or(InputSelectionError::Disconnected, |error| {
                InputSelectionError::Enumeration(error.clone())
            })
    })?;
    if matches.next().is_some() {
        return Err(InputSelectionError::DuplicateDevice);
    }
    if let Some(reason) = &record.unavailable_reason {
        return Err(InputSelectionError::Unavailable(reason.clone()));
    }
    let configs = || {
        record
            .configs
            .iter()
            .filter(|config| config.channels == choice.channels)
    };
    if choice.channels == 0 || configs().next().is_none() {
        return Err(InputSelectionError::Channels(choice.channels));
    }
    let at_rate = || {
        configs()
            .filter(|config| (config.min_rate_hz..=config.max_rate_hz).contains(&output_rate_hz))
    };
    if at_rate().next().is_none() {
        return Err(InputSelectionError::Rate {
            channels: choice.channels,
            rate_hz: output_rate_hz,
        });
    }
    let supported = || at_rate().filter(|config| config.format != SampleFormat::Unsupported);
    if supported().next().is_none() {
        return Err(InputSelectionError::Format);
    }
    let format = supported()
        .filter(|config| config.buffer.supports(choice.buffer))
        .map(|config| config.format)
        .min()
        .ok_or(match choice.buffer {
            BufferChoice::Fixed(frames) => InputSelectionError::Buffer(frames),
            BufferChoice::Default => InputSelectionError::Format,
        })?;
    Ok(InputConfig {
        choice: choice.clone(),
        rate_hz: output_rate_hz,
        format,
    })
}

pub(crate) use capture::*;

mod capture {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering::*},
        },
        time::{Duration, Instant},
    };

    use cpal::{FromSample, InputStreamTimestamp, Sample, SizedSample, StreamInstant};
    use rtrb::{Consumer, Producer, RingBuffer};

    use super::*;
    use crate::{
        AudioError,
        device::Telemetry,
        recording::RecordingRun,
        render::{BLOCK_FRAMES, Signals},
    };

    const CAPTURE_BYTES: usize = 128 * 1024 * 1024;
    pub(crate) const MONITOR_FRAMES: usize = 8_192;
    const DESCRIPTOR_FRAMES: usize = 32;

    const fn capacity_error() -> AudioError {
        AudioError::Plan("Reduce the number of input channels.")
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    #[repr(u8)]
    pub(crate) enum CaptureFault {
        Overflow = 1,
        NonFinite,
        Alignment,
        Xrun,
        Device,
    }

    #[derive(Default)]
    pub(crate) struct CaptureMeter {
        peak: AtomicU32,
        overloads: AtomicU64,
    }

    #[derive(Default)]
    pub(crate) struct CaptureSignals {
        fault: AtomicU8,
        monitor_generation: AtomicU64,
        monitor_dropped_frames: AtomicU64,
        meters: Box<[CaptureMeter]>,
    }

    impl CaptureSignals {
        pub(crate) fn meter(&self, slot: usize) -> (f32, u64) {
            let meter = &self.meters[slot];
            (
                f32::from_bits(meter.peak.swap(0, Relaxed)),
                meter.overloads.load(Relaxed),
            )
        }

        pub(crate) fn fail(&self, fault: CaptureFault) {
            self.fault
                .compare_exchange(0, fault as u8, Release, Relaxed)
                .ok();
        }

        pub(crate) fn fault(&self) -> Option<CaptureFault> {
            match self.fault.load(Acquire) {
                1 => Some(CaptureFault::Overflow),
                2 => Some(CaptureFault::NonFinite),
                3 => Some(CaptureFault::Alignment),
                4 => Some(CaptureFault::Xrun),
                5 => Some(CaptureFault::Device),
                _ => None,
            }
        }

        pub(crate) fn monitor_dropped_frames(&self) -> u64 {
            self.monitor_dropped_frames.load(Relaxed)
        }

        fn discard_monitor(&self, frames: usize) {
            self.monitor_dropped_frames
                .fetch_add(frames as u64, Relaxed);
        }

        pub(crate) fn reset_monitor(&self, frames: usize) {
            self.discard_monitor(frames);
            self.monitor_generation.fetch_add(1, Release);
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) struct CaptureBlock {
        /// Monotonic input-stream frame index, including any dropped frames.
        pub(crate) first_frame: u64,
        /// Timestamp of this block's first frame relative to the shared stream origin.
        pub(crate) capture_ns: i64,
        pub(crate) frames: usize,
        pub(crate) estimated: bool,
        /// Sub-block times are inferred from the nominal rate, not clock observations.
        pub(crate) callback_start: bool,
    }

    #[derive(Clone, Copy)]
    struct Descriptor {
        block: CaptureBlock,
        generation: u64,
    }

    #[derive(Debug, Eq, PartialEq)]
    pub(crate) enum CaptureRead {
        Empty,
        Reprime,
        NeedsSamples(usize),
        Block(CaptureBlock),
    }

    struct CaptureProducer {
        samples: Producer<f32>,
        blocks: Producer<Descriptor>,
    }

    impl CaptureProducer {
        fn push(&mut self, block: CaptureBlock, generation: u64, samples: &[f32]) -> bool {
            if self.blocks.is_full() || self.samples.push_entire_slice(samples).is_err() {
                return false;
            }
            // Only this producer can use the checked descriptor slot. Its publication
            // follows sample publication so a consumer never sees an incomplete block.
            let pushed = self.blocks.push(Descriptor { block, generation });
            debug_assert!(pushed.is_ok());
            pushed.is_ok()
        }
    }

    pub(crate) struct CaptureConsumer {
        samples: Consumer<f32>,
        blocks: Consumer<Descriptor>,
        channels: usize,
        monitor: Option<Arc<CaptureSignals>>,
        generation: u64,
    }

    impl CaptureConsumer {
        pub(crate) fn queued_frames(&self) -> usize {
            self.samples.slots() / self.channels
        }

        pub(crate) fn reprime(&mut self) -> bool {
            let Some(monitor) = &self.monitor else {
                return false;
            };
            let generation = monitor.monitor_generation.load(Acquire);
            if generation == self.generation {
                return false;
            }
            self.generation = generation;
            self.discard_stale_monitor();
            true
        }

        fn discard_stale_monitor(&mut self) {
            let Some(monitor) = &self.monitor else { return };
            // Only drain the observed prefix, not new blocks racing the callback.
            for _ in 0..self.blocks.slots() {
                let Ok(block) = self.blocks.peek() else { break };
                if block.generation >= self.generation {
                    break;
                }
                let frames = block.block.frames;
                let Ok(samples) = self.samples.read_chunk(frames * self.channels) else {
                    break;
                };
                samples.commit_all();
                if self.blocks.pop().is_ok() {
                    monitor.discard_monitor(frames);
                }
            }
        }

        /// Discards whole descriptors without copying their sample payload.
        pub(crate) fn discard_monitor_prefix(&mut self, mut frames: usize) -> usize {
            for _ in 0..self.blocks.slots() {
                let Ok(descriptor) = self.blocks.peek() else {
                    break;
                };
                let len = descriptor.block.frames;
                if len > frames || descriptor.generation != self.generation {
                    break;
                }
                let Ok(samples) = self.samples.read_chunk(len * self.channels) else {
                    break;
                };
                samples.commit_all();
                let popped = self.blocks.pop();
                debug_assert!(popped.is_ok());
                self.note_monitor_drop(len);
                frames -= len;
            }
            frames
        }

        pub(crate) fn note_monitor_drop(&self, frames: usize) {
            if let Some(monitor) = &self.monitor {
                monitor.discard_monitor(frames);
            }
        }

        /// `Reprime` invalidates any monitor samples already buffered by the caller.
        pub(crate) fn read(&mut self, out: &mut [f32]) -> CaptureRead {
            if self.reprime() {
                return CaptureRead::Reprime;
            }

            let Ok(&descriptor) = self.blocks.peek() else {
                return CaptureRead::Empty;
            };
            // An input error callback can reset monitoring while a block is being published.
            if descriptor.generation != self.generation {
                if !self.reprime() {
                    self.discard_stale_monitor();
                }
                return CaptureRead::Reprime;
            }
            let block = descriptor.block;
            let len = block.frames * self.channels;
            if out.len() < len {
                return CaptureRead::NeedsSamples(len);
            }
            let Ok(samples) = self.samples.read_chunk(len) else {
                return CaptureRead::Empty;
            };
            let (head, tail) = samples.as_slices();
            let (left, right) = out[..len].split_at_mut(head.len());
            left.copy_from_slice(head);
            right.copy_from_slice(tail);
            samples.commit_all();
            let popped = self.blocks.pop();
            debug_assert!(popped.is_ok());
            if self.reprime() {
                if let Some(monitor) = &self.monitor {
                    monitor.discard_monitor(block.frames);
                }
                return CaptureRead::Reprime;
            }
            CaptureRead::Block(block)
        }
    }

    struct Capacity {
        channels: usize,
        frames: usize,
    }

    impl Capacity {
        fn sample_slots(&self) -> usize {
            self.channels * self.frames
        }

        fn descriptor_slots(&self) -> usize {
            self.frames.div_ceil(DESCRIPTOR_FRAMES)
        }

        fn bytes(&self) -> Option<usize> {
            self.channels
                .checked_mul(self.frames)?
                .checked_mul(size_of::<f32>())?
                .checked_add(
                    self.descriptor_slots()
                        .checked_mul(size_of::<Descriptor>())?,
                )
        }

        fn split(self, monitor: Option<Arc<CaptureSignals>>) -> (CaptureProducer, CaptureConsumer) {
            let (samples, read_samples) = RingBuffer::new(self.sample_slots());
            let (blocks, read_blocks) = RingBuffer::new(self.descriptor_slots());
            (
                CaptureProducer { samples, blocks },
                CaptureConsumer {
                    samples: read_samples,
                    blocks: read_blocks,
                    channels: self.channels,
                    monitor,
                    generation: 0,
                },
            )
        }
    }

    pub(crate) struct CapturePipes {
        pub(crate) record: Option<CaptureConsumer>,
        pub(crate) monitor: Option<CaptureConsumer>,
        pub(crate) signals: Arc<CaptureSignals>,
        pub(crate) channels: Arc<[u16]>,
    }

    impl CapturePipes {
        pub(crate) fn channel_slot(&self, channel: u16) -> Option<usize> {
            self.channels.binary_search(&channel).ok()
        }
    }

    /// Prepared on the control thread and moved into the one input callback.
    pub(crate) struct Capture {
        hardware_channels: usize,
        channels: Arc<[u16]>,
        rate_hz: u32,
        clock_origin: Instant,
        next_frame: u64,
        scratch: Vec<f32>,
        telemetry: Arc<Telemetry>,
        signals: Arc<CaptureSignals>,
        record: Option<CaptureProducer>,
        monitor: Option<CaptureProducer>,
        recording: Option<(Arc<RecordingRun>, Arc<Signals>)>,
    }

    impl Capture {
        pub(crate) fn new(
            config: &InputConfig,
            setup: &InputSetup,
            recording: bool,
            clock_origin: Instant,
        ) -> Result<(Self, CapturePipes), AudioError> {
            if config.choice() != setup.device() {
                return Err(AudioError::Plan(
                    "Input settings changed. Confirm the input setup before trying again.",
                ));
            }

            let mut channels = Vec::new();
            let mut record = false;
            let mut monitor = false;
            for track in setup.tracks() {
                let writing = recording && track.is_armed();
                record |= writing;
                monitor |= track.is_monitored();
                if writing || track.is_monitored() {
                    track.route().validate(config.choice.channels())?;
                    channels.extend(track.route().indices());
                }
            }
            if channels.is_empty() {
                return Err(AudioError::Plan(if recording {
                    "Arm an audio track with an input route before recording."
                } else {
                    "No audio tracks have monitoring enabled."
                }));
            }
            if recording && !record {
                return Err(AudioError::Plan(
                    "Arm an audio track with an input route before recording.",
                ));
            }
            channels.sort_unstable();
            channels.dedup();
            Self::with_channels(config, channels.into(), record, monitor, clock_origin)
        }

        fn with_channels(
            config: &InputConfig,
            channels: Arc<[u16]>,
            record: bool,
            monitor: bool,
            clock_origin: Instant,
        ) -> Result<(Self, CapturePipes), AudioError> {
            let rate_hz = config.rate_hz();
            let record_capacity = record.then(|| Capacity {
                channels: channels.len(),
                frames: rate_hz as usize * 2,
            });
            let monitor_capacity = monitor.then(|| Capacity {
                channels: channels.len(),
                frames: MONITOR_FRAMES,
            });
            let scratch_len = channels
                .len()
                .checked_mul(BLOCK_FRAMES)
                .ok_or_else(capacity_error)?;
            let bytes = record_capacity
                .iter()
                .chain(&monitor_capacity)
                .try_fold(
                    scratch_len
                        .checked_mul(size_of::<f32>())
                        .ok_or_else(capacity_error)?,
                    |bytes, capacity| bytes.checked_add(capacity.bytes()?),
                )
                .ok_or_else(capacity_error)?;
            if bytes > CAPTURE_BYTES {
                return Err(capacity_error());
            }
            // rtrb 0.4.1 only has an infallible constructor. Reserving the same total first turns a
            // refusal the allocator reports now into a user-facing error instead of an abort; only
            // memory taken by another thread between the probe and the rings can still abort.
            let mut probe = Vec::<u8>::new();
            probe
                .try_reserve_exact(bytes)
                .map_err(|_| capacity_error())?;
            // Keep the optimizer from eliding the paired allocation and free.
            drop(std::hint::black_box(probe));

            let mut scratch = Vec::new();
            scratch
                .try_reserve_exact(scratch_len)
                .map_err(|_| capacity_error())?;
            scratch.resize(scratch_len, 0.0);
            let signals = Arc::new(CaptureSignals {
                meters: (0..channels.len())
                    .map(|_| CaptureMeter::default())
                    .collect(),
                ..CaptureSignals::default()
            });
            let (record_tx, record_rx) = record_capacity.map(|cap| cap.split(None)).unzip();
            let (monitor_tx, monitor_rx) = monitor_capacity
                .map(|cap| cap.split(Some(Arc::clone(&signals))))
                .unzip();
            let capture = Self {
                hardware_channels: usize::from(config.choice.channels()),
                channels: Arc::clone(&channels),
                rate_hz,
                clock_origin,
                next_frame: 0,
                scratch,
                telemetry: Arc::new(Telemetry::default()),
                signals: Arc::clone(&signals),
                record: record_tx,
                monitor: monitor_tx,
                recording: None,
            };
            let pipes = CapturePipes {
                record: record_rx,
                monitor: monitor_rx,
                signals,
                channels,
            };
            Ok((capture, pipes))
        }

        pub(crate) fn bind_recording(&mut self, run: Arc<RecordingRun>, signals: Arc<Signals>) {
            self.recording = Some((run, signals));
        }

        fn stopped(&self) -> bool {
            self.recording.as_ref().is_some_and(|(run, signals)| {
                run.input_complete()
                    || signals.panic.load(Acquire)
                    || signals.shutdown.load(Acquire)
                    || run.cause().is_some_and(|cause| !cause.drain_input())
            })
        }

        pub(crate) fn telemetry(&self) -> &Arc<Telemetry> {
            &self.telemetry
        }

        pub(crate) fn signals(&self) -> &Arc<CaptureSignals> {
            &self.signals
        }

        pub(crate) fn capture_device<T: SizedSample>(
            &mut self,
            input: &[T],
            timestamp: InputStreamTimestamp,
            now: Instant,
        ) where
            f32: FromSample<T>,
        {
            let frames = input.len() / self.hardware_channels;
            let (latency, estimated) = input_latency(timestamp, frames, self.rate_hz);
            let relative_ns = duration_ns(now.saturating_duration_since(self.clock_origin))
                - duration_ns(self.clock_origin.saturating_duration_since(now));
            let capture_ns = relative_ns.saturating_sub(duration_ns(latency));
            self.capture(
                input,
                self.hardware_channels,
                capture_ns,
                Some((latency, estimated)),
            );
        }

        #[cfg(any(test, feature = "test-support"))]
        pub(crate) fn capture_manual(&mut self, input: &[f32], channels: usize, capture_ns: u64) {
            self.capture(
                input,
                channels,
                capture_ns.min(i64::MAX as u64) as i64,
                None,
            );
        }

        fn capture<T: Sample>(
            &mut self,
            input: &[T],
            channels: usize,
            capture_ns: i64,
            latency: Option<(Duration, bool)>,
        ) where
            f32: FromSample<T>,
        {
            if self.stopped() {
                return;
            }
            if channels != self.hardware_channels || !input.len().is_multiple_of(channels) {
                self.signals.fail(CaptureFault::Alignment);
                if self.monitor.is_some() {
                    self.signals
                        .reset_monitor(input.len() / self.hardware_channels);
                }
                return;
            }
            let frames = input.len() / channels;
            if frames == 0 {
                return;
            }
            self.telemetry.observe_input(frames, latency);
            let base = self.next_frame;
            self.next_frame += frames as u64;
            let dense = self.channels.len();
            for (chunk_ix, input) in input.chunks(BLOCK_FRAMES * channels).enumerate() {
                let offset = chunk_ix * BLOCK_FRAMES;
                let chunk_frames = input.len() / channels;
                let mut valid_frames = 0;
                'frames: for (frame, out) in input
                    .chunks_exact(channels)
                    .zip(self.scratch.chunks_exact_mut(dense))
                {
                    for (&ch, sample) in self.channels.iter().zip(out) {
                        *sample = frame[usize::from(ch)].to_sample::<f32>();
                        if !sample.is_finite() {
                            break 'frames;
                        }
                    }
                    valid_frames += 1;
                }
                if valid_frames != 0 {
                    let samples = &self.scratch[..valid_frames * dense];
                    for (slot, meter) in self.signals.meters.iter().enumerate() {
                        let peak = samples[slot..]
                            .iter()
                            .step_by(dense)
                            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
                        meter.peak.fetch_max(peak.to_bits(), Relaxed);
                        if peak > 1.0 {
                            meter.overloads.fetch_add(1, Relaxed);
                        }
                    }
                    let block = CaptureBlock {
                        first_frame: base + offset as u64,
                        capture_ns: capture_ns.saturating_add(frames_ns(offset, self.rate_hz)),
                        frames: valid_frames,
                        estimated: latency.is_some_and(|(_, estimated)| estimated),
                        callback_start: chunk_ix == 0,
                    };
                    if self.stopped() {
                        return;
                    }
                    if let Some(record) = &mut self.record
                        && self.signals.fault().is_none()
                        && !record.push(block, 0, samples)
                    {
                        self.signals.fail(CaptureFault::Overflow);
                        if self.monitor.is_none() {
                            return;
                        }
                    }
                    if let Some(monitor) = &mut self.monitor {
                        let generation = self.signals.monitor_generation.load(Relaxed);
                        if !monitor.push(block, generation, samples) {
                            self.signals.reset_monitor(valid_frames);
                        }
                    }
                }
                if valid_frames < chunk_frames {
                    self.signals.fail(CaptureFault::NonFinite);
                    if self.monitor.is_some() {
                        self.signals.reset_monitor(frames - offset - valid_frames);
                    }
                    return;
                }
            }
        }
    }

    fn frames_ns(frames: usize, rate_hz: u32) -> i64 {
        let ns = frames as u128 * 1_000_000_000 / u128::from(rate_hz);
        ns.min(i64::MAX as u128) as i64
    }

    fn duration_ns(duration: Duration) -> i64 {
        duration.as_nanos().min(i64::MAX as u128) as i64
    }

    fn input_latency(time: InputStreamTimestamp, frames: usize, rate_hz: u32) -> (Duration, bool) {
        if time.callback != StreamInstant::ZERO
            && time.capture != StreamInstant::ZERO
            && let Some(latency) = time.callback.checked_duration_since(time.capture)
            && !latency.is_zero()
        {
            (latency, false)
        } else {
            (
                Duration::from_nanos(frames_ns(frames, rate_hz) as u64),
                true,
            )
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use foil_project::{
            session::{Command, ImportBatch, PcmFormat, Placement, SourceInfo},
            time::Time,
        };
        use std::time::SystemTime;

        const HZ: u32 = 48_000;

        fn config(channels: u16) -> InputConfig {
            let id = DeviceId::new(cpal::ALL_HOSTS[0], "capture-test");
            InputConfig {
                choice: InputChoice::new(id, channels, BufferChoice::Default),
                rate_hz: HZ,
                format: SampleFormat::F32,
            }
        }

        fn setup(channels: u16, routes: &[(InputRoute, bool, bool)]) -> (InputConfig, InputSetup) {
            let config = config(channels);
            let tracks = routes
                .iter()
                .enumerate()
                .map(|(index, &(route, armed, monitor))| {
                    TrackInput::new(ChannelId::Track(index as u64), route, armed, monitor)
                })
                .collect();
            let setup = InputSetup::new(config.choice.clone(), tracks, 0);
            (config, setup)
        }

        fn block(queue: &mut CaptureConsumer, out: &mut [f32]) -> CaptureBlock {
            match queue.read(out) {
                CaptureRead::Block(block) => block,
                read => panic!("expected capture block, got {read:?}"),
            }
        }

        #[test]
        fn arming_is_not_monitoring_and_invalid_settings_are_rejected() {
            let (config, setup) = setup(3, &[(InputRoute::Mono(0), true, false)]);
            assert!(Capture::new(&config, &setup, false, Instant::now()).is_err());

            let mut session = Session::empty();
            let directory = tempfile::tempdir().unwrap();
            session
                .execute(Command::Import(ImportBatch::new(
                    session.origin(),
                    session.revision(),
                    vec![SourceInfo::new(
                        directory.path().join("fixture.wav"),
                        44 + 48_000 * 2,
                        SystemTime::UNIX_EPOCH,
                        HZ,
                        1,
                        48_000,
                        PcmFormat::I16,
                    )],
                    Time::ZERO,
                    Placement::SeparateTracks,
                )))
                .unwrap();
            assert_eq!(setup.validate(&session, HZ), Ok(()));
            let track = setup.tracks[0].track();
            let other = |route, correction| {
                InputSetup::new(
                    config.choice.clone(),
                    vec![TrackInput::new(track, route, false, false)],
                    correction,
                )
            };
            assert_eq!(
                other(InputRoute::Stereo(2, 1), 0).validate(&session, HZ),
                Err(InputSelectionError::StereoRoute),
            );
            assert_eq!(
                other(InputRoute::Stereo(1, 3), 0).validate(&session, HZ),
                Err(InputSelectionError::StereoRoute),
            );
            assert_eq!(
                other(InputRoute::Stereo(2, 3), 0).validate(&session, HZ),
                Err(InputSelectionError::Channel {
                    channel: 4,
                    channels: 3
                }),
            );
            assert_eq!(
                other(InputRoute::Mono(0), i32::MIN).validate(&session, HZ),
                Err(InputSelectionError::Correction(HZ)),
            );
            assert_eq!(
                other(InputRoute::Mono(0), -48_000).validate(&session, 44_100),
                Err(InputSelectionError::Correction(44_100)),
            );
            let dup = InputSetup::new(config.choice, vec![setup.tracks[0]; 2], 0);
            assert_eq!(
                dup.validate(&session, HZ),
                Err(InputSelectionError::DuplicateTrack(track))
            );
            session.execute(Command::Undo).unwrap();
            assert_eq!(
                setup.validate(&session, HZ),
                Err(InputSelectionError::Track(track))
            );
        }

        #[test]
        fn selected_input_is_exact_and_mono_does_not_require_a_stereo_config() {
            let mono = config(1);
            let stereo = DeviceId::new(cpal::ALL_HOSTS[0], "other-input");
            let advertised = crate::DeviceConfig {
                channels: 1,
                min_rate_hz: 48_000,
                max_rate_hz: 48_000,
                format: SampleFormat::I16,
                buffer: crate::BufferSupport::Range { min: 32, max: 256 },
            };
            let named = |id, configs| crate::DeviceRecord {
                id,
                name: "USB input".into(),
                default_rate_hz: Some(HZ),
                configs,
                unavailable_reason: None,
            };
            let mut catalog = DeviceCatalog {
                devices: vec![
                    named(
                        mono.choice.id.clone(),
                        vec![
                            advertised,
                            crate::DeviceConfig {
                                format: SampleFormat::F32,
                                ..advertised
                            },
                        ],
                    ),
                    named(
                        stereo.clone(),
                        vec![crate::DeviceConfig {
                            channels: 2,
                            ..advertised
                        }],
                    ),
                ],
                default_id: Some(stereo),
                enumeration_error: None,
            };
            assert_eq!(
                catalog.label(&mono.choice.id).as_deref(),
                Some("USB input (1, 1 ch)")
            );
            assert_eq!(resolve_input(&catalog, &mono.choice, HZ), Ok(mono.clone()));
            assert_eq!(
                resolve_input(&catalog, &mono.choice, 44_100),
                Err(InputSelectionError::Rate {
                    channels: 1,
                    rate_hz: 44_100
                }),
            );
            let bad_buffer = InputChoice::new(mono.choice.id.clone(), 1, BufferChoice::Fixed(16));
            assert_eq!(
                resolve_input(&catalog, &bad_buffer, HZ),
                Err(InputSelectionError::Buffer(16))
            );
            let bad_channels = InputChoice::new(mono.choice.id.clone(), 2, BufferChoice::Default);
            assert_eq!(
                resolve_input(&catalog, &bad_channels, HZ),
                Err(InputSelectionError::Channels(2))
            );
            catalog.devices[0].configs = vec![crate::DeviceConfig {
                format: SampleFormat::Unsupported,
                ..advertised
            }];
            assert_eq!(
                resolve_input(&catalog, &mono.choice, HZ),
                Err(InputSelectionError::Format)
            );
            catalog.devices.push(catalog.devices[0].clone());
            assert_eq!(
                resolve_input(&catalog, &mono.choice, HZ),
                Err(InputSelectionError::DuplicateDevice)
            );
            catalog.devices.retain(|device| device.id != mono.choice.id);
            assert_eq!(
                resolve_input(&catalog, &mono.choice, HZ),
                Err(InputSelectionError::Disconnected)
            );
        }

        #[test]
        fn capture_splits_converts_and_keeps_only_dense_shared_channels() {
            let (config, setup) = setup(
                4,
                &[
                    (InputRoute::Stereo(1, 2), true, false),
                    (InputRoute::Mono(2), true, true),
                ],
            );
            let origin = Instant::now();
            let (mut capture, mut pipes) = Capture::new(&config, &setup, true, origin).unwrap();
            assert_eq!(pipes.channel_slot(1), Some(0));
            assert_eq!(pipes.channel_slot(2), Some(1));
            assert_eq!(pipes.channel_slot(0), None);
            let time = InputStreamTimestamp {
                callback: StreamInstant::new(1, 10_000_000),
                capture: StreamInstant::new(1, 0),
            };
            let now = origin + Duration::from_millis(2);
            let pcm = [[0, i16::MIN, 16_384, i16::MAX]; BLOCK_FRAMES + 1];
            capture.capture_device(pcm.as_flattened(), time, now);

            let mut out = [f32::NAN; BLOCK_FRAMES * 2];
            for queue in [&mut pipes.record, &mut pipes.monitor] {
                let queue = queue.as_mut().unwrap();
                let first = block(queue, &mut out);
                assert_eq!(
                    first,
                    CaptureBlock {
                        first_frame: 0,
                        capture_ns: -8_000_000,
                        frames: BLOCK_FRAMES,
                        estimated: false,
                        callback_start: true,
                    }
                );
                assert!(
                    out.as_chunks::<2>()
                        .0
                        .iter()
                        .all(|&frame| frame == [-1.0, 0.5])
                );
                let tail = block(queue, &mut out);
                assert_eq!(tail.first_frame, BLOCK_FRAMES as u64);
                assert_eq!(tail.capture_ns, -8_000_000 + frames_ns(BLOCK_FRAMES, HZ));
                assert_eq!(tail.frames, 1);
            }
            assert_eq!(
                capture.telemetry().frames(),
                Some((BLOCK_FRAMES + 1) as u32)
            );
            assert_eq!(
                capture.telemetry().latency(),
                Some(Duration::from_millis(10))
            );

            let missing = InputStreamTimestamp {
                callback: StreamInstant::ZERO,
                capture: StreamInstant::ZERO,
            };
            capture.capture_device(&[0i32, 1 << 30, i32::MIN, 0], missing, now);
            capture.capture_device(&[0u16, 0, 49_152, 0], missing, now);
            capture.capture_manual(&[f32::NAN, 1.25, -0.25, f32::INFINITY], 4, 33_000_000);
            let record = pipes.record.as_mut().unwrap();
            let estimated = block(record, &mut out);
            assert!(estimated.estimated);
            assert_eq!(estimated.capture_ns, 2_000_000 - frames_ns(1, HZ));
            assert_eq!(&out[..2], &[0.5, -1.0]);
            block(record, &mut out);
            assert_eq!(&out[..2], &[-1.0, 0.5]);
            let manual = block(record, &mut out);
            assert_eq!(manual.capture_ns, 33_000_000);
            assert_eq!(&out[..2], &[1.25, -0.25]);
            assert_eq!(pipes.signals.fault(), None);
        }

        #[test]
        fn capture_keeps_the_prefix_at_the_first_invalid_frame() {
            let (config, setup) = setup(1, &[(InputRoute::Mono(0), true, false)]);
            let (mut capture, mut pipes) =
                Capture::new(&config, &setup, true, Instant::now()).unwrap();
            capture.capture_manual(&[0.25, -0.5, f32::NAN, 1.0], 1, 0);
            capture.capture_manual(&[0.0], 0, 0);
            capture.capture_manual(&[0.75], 1, 0);
            let record = pipes.record.as_mut().unwrap();
            let mut out = [0.0; 2];
            assert_eq!(block(record, &mut out).frames, 2);
            assert_eq!(out, [0.25, -0.5]);
            assert_eq!(record.read(&mut out), CaptureRead::Empty);
            assert_eq!(pipes.signals.fault(), Some(CaptureFault::NonFinite));

            let (mut capture, pipes) = Capture::new(&config, &setup, true, Instant::now()).unwrap();
            capture.capture_manual(&[0.125], 2, 0);
            assert_eq!(pipes.signals.fault(), Some(CaptureFault::Alignment));
        }

        #[test]
        fn capture_overflow_latches_even_after_draining() {
            let (config, setup) = setup(1, &[(InputRoute::Mono(0), true, false)]);
            let (mut capture, mut pipes) =
                Capture::new(&config, &setup, true, Instant::now()).unwrap();
            let kept = HZ as usize * 2;
            let queue = pipes.record.as_mut().unwrap();
            // 32-frame callbacks can use the entire duration without filling a padded sample ring.
            for at in (0..kept).step_by(32) {
                capture.capture_manual(&[0.25; 32], 1, frames_ns(at, HZ) as u64);
            }
            assert_eq!(queue.queued_frames(), kept);
            capture.capture_manual(&[0.5; 32], 1, 2_000_000_000);
            assert_eq!(pipes.signals.fault(), Some(CaptureFault::Overflow));

            let mut out = [0.0; 32];
            for expected in (0..kept).step_by(32) {
                assert_eq!(block(queue, &mut out).first_frame, expected as u64);
                assert_eq!(out, [0.25; 32]);
            }
            capture.capture_manual(&[0.75; 32], 1, 2_001_000_000);
            assert_eq!(queue.queued_frames(), 0);
            assert_eq!(queue.read(&mut out), CaptureRead::Empty);
        }

        #[test]
        fn monitor_drop_reprime_keeps_recording_contiguous() {
            let (config, setup) = setup(1, &[(InputRoute::Mono(0), true, true)]);
            let (mut capture, mut pipes) =
                Capture::new(&config, &setup, true, Instant::now()).unwrap();
            capture.capture_manual(&[0.125; MONITOR_FRAMES], 1, 0);
            capture.capture_manual(&[0.25; 32], 1, 200_000_000);
            let mut out = [0.0; BLOCK_FRAMES];
            let monitor = pipes.monitor.as_mut().unwrap();
            assert_eq!(monitor.read(&mut out), CaptureRead::Reprime);
            assert_eq!(monitor.read(&mut out), CaptureRead::Empty);
            assert_eq!(
                pipes.signals.monitor_dropped_frames(),
                MONITOR_FRAMES as u64 + 32
            );

            capture.capture_manual(&[-0.5; 32], 1, 201_000_000);
            assert_eq!(
                block(monitor, &mut out).first_frame,
                MONITOR_FRAMES as u64 + 32
            );
            assert_eq!(&out[..32], &[-0.5; 32]);
            let record = pipes.record.as_mut().unwrap();
            for expected in (0..MONITOR_FRAMES).step_by(BLOCK_FRAMES) {
                assert_eq!(block(record, &mut out).first_frame, expected as u64);
                assert_eq!(out, [0.125; BLOCK_FRAMES]);
            }
            assert_eq!(block(record, &mut out).first_frame, MONITOR_FRAMES as u64);
            assert_eq!(&out[..32], &[0.25; 32]);
            assert_eq!(
                block(record, &mut out).first_frame,
                MONITOR_FRAMES as u64 + 32
            );
            assert_eq!(&out[..32], &[-0.5; 32]);
            assert_eq!(pipes.signals.fault(), None);
        }

        #[test]
        fn wrapped_samples_stay_paired_when_descriptor_space_runs_out() {
            let (mut producer, mut consumer) = Capacity {
                channels: 3,
                frames: 32,
            }
            .split(None);
            let block_at = |first_frame, frames| CaptureBlock {
                first_frame,
                capture_ns: 0,
                frames,
                estimated: false,
                callback_start: true,
            };

            assert!(producer.push(block_at(0, 31), 0, &[0.25; 93]));
            // Room for one sample frame, but no room for its descriptor.
            assert!(!producer.push(block_at(31, 1), 0, &[0.5; 3]));
            assert_eq!(consumer.queued_frames(), 31);
            let mut out = [0.0; 93];
            assert_eq!(block(&mut consumer, &mut out), block_at(0, 31));
            assert_eq!(out, [0.25; 93]);

            // One frame before wrap and one after.
            let wrapped = [0.5, -0.5, 0.25, -0.25, 0.75, -0.75];
            assert!(producer.push(block_at(31, 2), 0, &wrapped));
            assert_eq!(consumer.read(&mut out[..5]), CaptureRead::NeedsSamples(6));
            assert_eq!(block(&mut consumer, &mut out), block_at(31, 2));
            assert_eq!(&out[..6], &wrapped);
            assert_eq!(consumer.read(&mut out), CaptureRead::Empty);
        }

        #[test]
        fn monitor_discards_a_stale_block_published_during_an_input_error() {
            let signals = Arc::new(CaptureSignals::default());
            let (mut producer, mut consumer) = Capacity {
                channels: 1,
                frames: 64,
            }
            .split(Some(Arc::clone(&signals)));
            let mut out = [f32::NAN];
            let block = CaptureBlock {
                first_frame: 0,
                capture_ns: 0,
                frames: 1,
                estimated: false,
                callback_start: true,
            };
            signals.reset_monitor(0);
            assert_eq!(consumer.read(&mut out), CaptureRead::Reprime);
            assert!(producer.push(block, 0, &[0.75]));
            assert!(producer.push(
                CaptureBlock {
                    first_frame: 1,
                    ..block
                },
                1,
                &[0.25]
            ));
            assert_eq!(consumer.read(&mut out), CaptureRead::Reprime);
            assert_eq!(signals.monitor_dropped_frames(), 1);
            assert_eq!(
                consumer.read(&mut out),
                CaptureRead::Block(CaptureBlock {
                    first_frame: 1,
                    ..block
                })
            );
            assert_eq!(out, [0.25]);
        }

        #[test]
        fn capture_budget_rejects_before_allocating_large_rings() {
            let config = config(400);
            let channels: Arc<[u16]> = (0..400).collect();
            let result = Capture::with_channels(&config, channels, true, true, Instant::now());
            assert!(matches!(
                result,
                Err(AudioError::Plan("Reduce the number of input channels."))
            ));
        }
    }
}
