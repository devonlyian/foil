//! The CLAP plug-ins that `clap_host.rs` loads: an effect, an instrument, an effect with a
//! second input and a clock that plays back the transport it is told. A file named `crash-on-load` or `hang-on-load` misbehaves before listing them.
//!
//! The gain has a view that turns the gain to 0.5 by itself. If the gain is 0.25 it changes the
//! delay instead, and if it is 0.75, the trim. The gain also echoes every value it is sent, and
//! its process dies if the trim is set to 1.625 while it plays.
//! The instrument opens a window of its own, which goes away by itself.

use std::{
    cell::Cell,
    collections::VecDeque,
    ffi::CStr,
    fmt::Write as _,
    io::{Read as _, Write as _},
    sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed},
    time::{Duration, Instant},
};

use clack_extensions::{
    audio_ports::{
        AudioPortFlags, AudioPortInfo, AudioPortInfoWriter, AudioPortType, PluginAudioPorts,
        PluginAudioPortsImpl,
    },
    gui::{GuiConfiguration, GuiSize, HostGui, PluginGui, PluginGuiImpl, Window},
    latency::{HostLatency, PluginLatency, PluginLatencyImpl},
    note_ports::{
        NoteDialect, NoteDialects, NotePortInfo, NotePortInfoWriter, PluginNotePorts,
        PluginNotePortsImpl,
    },
    params::{
        HostParams, ParamDisplayWriter, ParamInfo, ParamInfoFlags, ParamInfoWriter,
        ParamRescanFlags, PluginAudioProcessorParams, PluginMainThreadParams, PluginParams,
    },
    state::{PluginState, PluginStateImpl},
    timer::{HostTimer, PluginTimer, PluginTimerImpl, TimerId},
};
use clack_plugin::{
    entry::prelude::*,
    events::{
        event_types::{TransportEvent, TransportFlags},
        spaces::CoreEventSpace,
    },
    prelude::*,
    stream::{InputStream, OutputStream},
    utils::Cookie,
};

const GAIN: ClapId = ClapId::new(1);
const LATENCY: ClapId = ClapId::new(2);
const TRIM: ClapId = ClapId::new(3);
const MAX_LATENCY: f64 = 4096.;
const CRASH_TRIM: f64 = 1.625;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Gain,
    Tone,
    Sidechain,
    Clock,
}

const KINDS: [(Kind, &str, &str, &CStr); 4] = [
    (
        Kind::Gain,
        "org.foil.fixture.gain",
        "Fixture Gain",
        c"audio-effect",
    ),
    (
        Kind::Tone,
        "org.foil.fixture.tone",
        "Fixture Tone",
        c"instrument",
    ),
    (
        Kind::Sidechain,
        "org.foil.fixture.sidechain",
        "Fixture Sidechain",
        c"audio-effect",
    ),
    (
        Kind::Clock,
        "org.foil.fixture.clock",
        "Fixture Clock",
        c"audio-effect",
    ),
];

struct Fixture;

struct Shared<'a> {
    kind: Kind,
    host: HostSharedHandle<'a>,
    gain: AtomicU64,
    trim: AtomicU64,
    latency: AtomicU32,
    active_latency: AtomicU32,
}

impl Shared<'_> {
    fn gain(&self) -> f64 {
        f64::from_bits(self.gain.load(Relaxed))
    }

    fn trim(&self) -> f64 {
        f64::from_bits(self.trim.load(Relaxed))
    }

    fn set(&self, id: ClapId, value: f64) {
        if id == GAIN {
            self.gain.store(value.to_bits(), Relaxed);
        } else if id == TRIM {
            self.trim.store(value.to_bits(), Relaxed);
        } else if id == LATENCY {
            self.latency.store(value as u32, Relaxed);
            if self.latency.load(Relaxed) != self.active_latency.load(Relaxed) {
                self.host.request_restart();
            }
        }
    }

    fn read(&self, events: &InputEvents) {
        events.iter().for_each(|event| self.receive(event));
    }

    fn receive(&self, event: &UnknownEvent) {
        if let Some(CoreEventSpace::ParamValue(event)) = event.as_core_event()
            && let Some(id) = event.param_id()
        {
            self.set(id, event.value());
        }
    }
}

impl<'a> PluginShared<'a> for Shared<'a> {}

struct Main<'a> {
    host: HostMainThreadHandle<'a>,
    shared: &'a Shared<'a>,
    timer: Cell<Option<TimerId>>,
}

impl<'a> PluginMainThread<'a, Shared<'a>> for Main<'a> {}

impl Plugin for Fixture {
    type AudioProcessor<'a> = Processor<'a>;
    type Shared<'a> = Shared<'a>;
    type MainThread<'a> = Main<'a>;

    fn declare_extensions(builder: &mut PluginExtensions<Self>, shared: Option<&Shared<'_>>) {
        builder.register::<PluginAudioPorts>();
        match shared.map(|shared| shared.kind) {
            Some(Kind::Gain) => {
                builder
                    .register::<PluginParams>()
                    .register::<PluginState>()
                    .register::<PluginLatency>()
                    .register::<PluginGui>()
                    .register::<PluginTimer>();
            }
            Some(Kind::Tone) => {
                builder
                    .register::<PluginNotePorts>()
                    .register::<PluginGui>()
                    .register::<PluginTimer>();
            }
            _ => {}
        }
    }
}

impl PluginAudioPortsImpl for Main<'_> {
    fn count(&self, is_input: bool) -> u32 {
        match (self.shared.kind, is_input) {
            (Kind::Tone, true) => 0,
            (Kind::Sidechain, true) => 2,
            _ => 1,
        }
    }

    fn get(&self, index: u32, _: bool, writer: &mut AudioPortInfoWriter) {
        writer.set(&AudioPortInfo {
            id: ClapId::new(index),
            name: b"Audio",
            channel_count: 2,
            flags: if index == 0 {
                AudioPortFlags::IS_MAIN
            } else {
                AudioPortFlags::empty()
            },
            port_type: Some(AudioPortType::STEREO),
            in_place_pair: None,
        });
    }
}

impl PluginNotePortsImpl for Main<'_> {
    fn count(&self, is_input: bool) -> u32 {
        is_input.into()
    }

    fn get(&self, _: u32, _: bool, writer: &mut NotePortInfoWriter) {
        writer.set(&NotePortInfo {
            id: ClapId::new(0),
            name: b"Notes",
            supported_dialects: NoteDialects::MIDI,
            preferred_dialect: Some(NoteDialect::Midi),
        });
    }
}

impl Main<'_> {
    fn stop_timer(&self) {
        if let Some(id) = self.timer.take()
            && let Some(timer) = self.host.get_extension::<HostTimer>()
        {
            timer.unregister_timer(&self.host, id).unwrap();
        }
    }
}

impl PluginGuiImpl for Main<'_> {
    fn is_api_supported(&self, configuration: GuiConfiguration) -> bool {
        configuration.is_floating == (self.shared.kind == Kind::Tone)
    }

    fn get_preferred_api(&self) -> Option<GuiConfiguration<'_>> {
        None
    }

    fn create(&self, _: GuiConfiguration) -> Result<(), PluginError> {
        Ok(())
    }

    fn destroy(&self) {
        self.stop_timer();
    }

    fn set_scale(&self, _: f64) -> Result<(), PluginError> {
        Ok(())
    }

    fn get_size(&self) -> Option<GuiSize> {
        Some(GuiSize {
            width: 320,
            height: 160,
        })
    }

    fn set_size(&self, _: GuiSize) -> Result<(), PluginError> {
        Ok(())
    }

    fn set_parent(&self, _: Window) -> Result<(), PluginError> {
        Ok(())
    }

    fn set_transient(&self, _: Window) -> Result<(), PluginError> {
        Ok(())
    }

    fn show(&self) -> Result<(), PluginError> {
        let timer = self
            .host
            .get_extension::<HostTimer>()
            .ok_or(PluginError::Message("no timers"))?;
        self.timer.set(Some(timer.register_timer(&self.host, 100)?));
        Ok(())
    }

    fn hide(&self) -> Result<(), PluginError> {
        Ok(())
    }
}

impl PluginTimerImpl for Main<'_> {
    fn on_timer(&self, _: TimerId) {
        self.stop_timer();
        if self.shared.kind == Kind::Tone {
            if let Some(gui) = self.host.get_extension::<HostGui>() {
                gui.closed(&self.host.shared(), true);
            }
        } else if self.shared.gain() != 0.5 {
            if self.shared.gain() == 0.25 {
                self.shared.set(LATENCY, 480.);
            } else if self.shared.gain() == 0.75 {
                self.shared.set(TRIM, 0.5);
            } else {
                self.shared.set(GAIN, 0.5);
            }
            if let Some(params) = self.host.get_extension::<HostParams>() {
                params.rescan(&self.host, ParamRescanFlags::VALUES);
            }
        }
    }
}

impl PluginLatencyImpl for Main<'_> {
    fn get(&self) -> u32 {
        self.shared.active_latency.load(Relaxed)
    }
}

impl PluginMainThreadParams for Main<'_> {
    fn count(&self) -> u32 {
        3
    }

    fn get_info(&self, index: u32, writer: &mut ParamInfoWriter) {
        let (id, name, max_value, default_value, flags): (_, &[u8], _, _, _) = match index {
            0 => (GAIN, b"gain", 2., 1., ParamInfoFlags::IS_AUTOMATABLE),
            2 => (TRIM, b"trim", 2., 1., ParamInfoFlags::IS_AUTOMATABLE),
            _ => (
                LATENCY,
                b"latency",
                MAX_LATENCY,
                0.,
                ParamInfoFlags::IS_STEPPED,
            ),
        };
        writer.set(&ParamInfo {
            id,
            flags,
            cookie: Cookie::empty(),
            name,
            module: if id == TRIM { b"Output/Level" } else { b"" },
            min_value: 0.,
            max_value,
            default_value,
        });
    }

    fn get_value(&self, id: ClapId) -> Option<f64> {
        if id == GAIN {
            Some(self.shared.gain())
        } else if id == TRIM {
            Some(self.shared.trim())
        } else {
            (id == LATENCY).then(|| self.shared.latency.load(Relaxed).into())
        }
    }

    fn value_to_text(
        &self,
        _: ClapId,
        value: f64,
        writer: &mut ParamDisplayWriter,
    ) -> std::fmt::Result {
        write!(writer, "{value}")
    }

    fn text_to_value(&self, _: ClapId, text: &CStr) -> Option<f64> {
        text.to_str().ok()?.parse().ok()
    }

    fn flush(&self, input: &InputEvents, _: &mut OutputEvents) {
        self.shared.read(input);
    }
}

impl PluginStateImpl for Main<'_> {
    fn save(&self, output: &mut OutputStream) -> Result<(), PluginError> {
        output.write_all(&self.shared.gain().to_le_bytes())?;
        output.write_all(&self.shared.latency.load(Relaxed).to_le_bytes())?;
        output.write_all(&self.shared.trim().to_le_bytes())?;
        Ok(())
    }

    fn load(&self, input: &mut InputStream) -> Result<(), PluginError> {
        let mut gain = [0; 8];
        let mut latency = [0; 4];
        let mut trim = [0; 8];
        input.read_exact(&mut gain)?;
        input.read_exact(&mut latency)?;
        input.read_exact(&mut trim)?;
        self.shared.set(TRIM, f64::from_le_bytes(trim));
        self.shared.set(GAIN, f64::from_le_bytes(gain));
        self.shared.set(LATENCY, u32::from_le_bytes(latency).into());
        Ok(())
    }
}

struct Processor<'a> {
    shared: &'a Shared<'a>,
    delay: VecDeque<[f32; 2]>,
    rate_hz: f64,
    /// Frames since each sounding note began.
    notes: [Option<u32>; 128],
    volume: f32,
    /// What the second input brought in this block.
    side: Vec<[f32; 2]>,
}

impl<'a> PluginAudioProcessor<'a, Shared<'a>, Main<'a>> for Processor<'a> {
    fn activate(
        _: HostAudioProcessorHandle<'a>,
        main: &Main<'a>,
        shared: &'a Shared<'a>,
        config: PluginAudioConfiguration,
    ) -> Result<Self, PluginError> {
        let latency = shared.latency.load(Relaxed);
        if shared.active_latency.swap(latency, Relaxed) != latency
            && let Some(host) = main.host.get_extension::<HostLatency>()
        {
            host.changed(&main.host);
        }
        Ok(Self {
            shared,
            delay: vec![[0.; 2]; latency as usize].into(),
            rate_hz: config.sample_rate,
            notes: [None; 128],
            volume: 1.,
            side: Vec::with_capacity(config.max_frames_count as usize),
        })
    }

    fn process(
        &mut self,
        process: Process,
        mut audio: Audio,
        events: Events,
    ) -> Result<ProcessStatus, PluginError> {
        const LAYOUT: PluginError = PluginError::Message("unexpected audio layout");
        self.side.clear();
        if self.shared.kind == Kind::Sidechain {
            let side = audio.input_port(1).ok_or(LAYOUT)?.channels()?;
            let side = side.into_f32().ok_or(LAYOUT)?;
            let (Some(left), Some(right)) = (side.channel(0), side.channel(1)) else {
                return Err(LAYOUT);
            };
            self.side
                .extend(left.iter().zip(right).map(|(&left, &right)| [left, right]));
        }
        if self.shared.kind == Kind::Clock {
            let mut port = audio.output_port(0).ok_or(LAYOUT)?;
            let mut channels = port.channels()?.into_f32().ok_or(LAYOUT)?;
            let heard = process
                .transport
                .map(|transport| observed(transport, self.rate_hz));
            for channel in channels.iter_mut() {
                channel.fill(0.);
                for (sample, value) in channel.iter_mut().zip(heard.iter().flatten()) {
                    *sample = *value as f32;
                }
            }
            return Ok(ProcessStatus::Continue);
        }
        if self.shared.kind == Kind::Tone {
            let mut port = audio.output_port(0).ok_or(LAYOUT)?;
            let mut channels = port.channels()?.into_f32().ok_or(LAYOUT)?;
            let (mut left, mut right) = channels.split_at_mut(1);
            let left = left.channel_mut(0).ok_or(LAYOUT)?;
            let right = right.channel_mut(0).ok_or(LAYOUT)?;
            let mut queued = events.input.iter().peekable();
            for (frame, (left, right)) in left.iter_mut().zip(right).enumerate() {
                while let Some(event) =
                    queued.next_if(|event| event.header().time() as usize <= frame)
                {
                    self.play(event);
                }
                *left = self.tone();
                *right = *left;
            }
            return Ok(ProcessStatus::Continue);
        }
        let mut port = audio.port_pair(0).ok_or(LAYOUT)?;
        let mut channels = port.channels()?.into_f32().ok_or(LAYOUT)?;
        let (
            Some(ChannelPair::InputOutput(in_left, left)),
            Some(ChannelPair::InputOutput(in_right, right)),
        ) = (channels.channel_pair(0), channels.channel_pair(1))
        else {
            return Err(LAYOUT);
        };
        let mut queued = events.input.iter().peekable();
        for (frame, (((left, right), in_left), in_right)) in left
            .iter_mut()
            .zip(right)
            .zip(in_left)
            .zip(in_right)
            .enumerate()
        {
            while let Some(event) = queued.next_if(|event| event.header().time() as usize <= frame)
            {
                self.shared.receive(event);
                events.output.try_push(event)?;
            }
            if self.shared.trim() == CRASH_TRIM {
                std::process::abort();
            }
            let gain = (self.shared.gain() * self.shared.trim()) as f32;
            self.delay.push_back([*in_left, *in_right]);
            [*left, *right] = self.delay.pop_front().unwrap_or_default();
            *left *= gain;
            *right *= gain;
            let [side_left, side_right] = self.side.get(frame).copied().unwrap_or_default();
            *left += side_left;
            *right += side_right;
        }
        Ok(ProcessStatus::Continue)
    }

    fn reset(&mut self) {
        self.delay.iter_mut().for_each(|frame| *frame = [0.; 2]);
        self.notes = [None; 128];
    }
}

impl PluginAudioProcessorParams for Processor<'_> {
    fn flush(&mut self, input: &InputEvents, _: &mut OutputEvents) {
        self.shared.read(input);
    }
}

impl Processor<'_> {
    fn play(&mut self, event: &UnknownEvent) {
        let Some(CoreEventSpace::Midi(event)) = event.as_core_event() else {
            return;
        };
        match event.data() {
            [status, key, velocity] if status & 0xf0 == 0x90 && velocity != 0 => {
                self.notes[usize::from(key)] = Some(0);
            }
            [status, key, _] if matches!(status & 0xf0, 0x80 | 0x90) => {
                self.notes[usize::from(key)] = None;
            }
            [status, 7, value] if status & 0xf0 == 0xb0 => self.volume = f32::from(value) / 127.,
            _ => {}
        }
    }

    /// A cosine, so that a note is audible from its very first frame.
    fn tone(&mut self) -> f32 {
        let mut sum = 0.;
        for (key, age) in self.notes.iter_mut().enumerate() {
            let Some(age) = age else {
                continue;
            };
            let frequency = 440. * 2_f64.powf((key as f64 - 69.) / 12.);
            let phase = std::f64::consts::TAU * frequency * f64::from(*age) / self.rate_hz;
            sum += 0.25 * phase.cos() as f32;
            *age += 1;
        }
        sum * self.volume
    }
}

/// What a clock was told about its block, one value per frame: the sample position, beat, bar
/// start, tempo, meter, loop beats, flags, bar number and loop samples.
fn observed(transport: &TransportEvent, rate_hz: f64) -> [f64; 12] {
    let flags = [
        TransportFlags::IS_PLAYING,
        TransportFlags::IS_RECORDING,
        TransportFlags::IS_LOOP_ACTIVE,
    ];
    let flags = flags
        .iter()
        .enumerate()
        .filter(|&(_, &flag)| transport.flags.contains(flag))
        .map(|(bit, _)| f64::from(1_u8 << bit))
        .sum();
    [
        (transport.song_pos_seconds.to_float() * rate_hz).round(),
        transport.song_pos_beats.to_float(),
        transport.bar_start.to_float(),
        transport.tempo,
        transport.time_signature_numerator.into(),
        transport.time_signature_denominator.into(),
        transport.loop_start_beats.to_float(),
        transport.loop_end_beats.to_float(),
        flags,
        transport.bar_number.into(),
        (transport.loop_start_seconds.to_float() * rate_hz).round(),
        (transport.loop_end_seconds.to_float() * rate_hz).round(),
    ]
}

struct Factory([PluginDescriptor; 4]);

impl PluginFactoryImpl for Factory {
    fn plugin_count(&self) -> u32 {
        self.0.len() as u32
    }

    fn plugin_descriptor(&self, index: u32) -> Option<&PluginDescriptor> {
        self.0.get(index as usize)
    }

    fn create_plugin<'a>(&'a self, host: HostInfo<'a>, id: &CStr) -> Option<PluginInstance<'a>> {
        let index = self.0.iter().position(|plugin| plugin.id() == Some(id))?;
        let kind = KINDS[index].0;
        Some(PluginInstance::new::<Fixture>(
            host,
            &self.0[index],
            move |host| {
                Ok(Shared {
                    kind,
                    host,
                    gain: AtomicU64::new(1_f64.to_bits()),
                    trim: AtomicU64::new(1_f64.to_bits()),
                    latency: AtomicU32::new(0),
                    active_latency: AtomicU32::new(0),
                })
            },
            |host, shared| {
                Ok(Main {
                    host,
                    shared,
                    timer: Cell::new(None),
                })
            },
        ))
    }
}

struct FixtureEntry(PluginFactoryWrapper<Factory>);

impl Entry for FixtureEntry {
    fn new(path: Option<&CStr>) -> Result<Self, EntryLoadError> {
        let path = path.unwrap_or_default().to_string_lossy();
        if path.contains("crash-on-load") {
            std::process::abort();
        }
        if path.contains("hang-on-load") {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(60) {
                std::thread::park_timeout(Duration::from_secs(1));
            }
        }
        let plugins = KINDS.map(|(_, id, name, feature)| {
            PluginDescriptor::new(id, name)
                .with_vendor("Foil Fixtures")
                .with_version("1.2.3")
                .with_features([feature, c"stereo"])
        });
        Ok(Self(PluginFactoryWrapper::new(Factory(plugins))))
    }

    fn declare_factories<'a>(&'a self, builder: &mut EntryFactories<'a>) {
        builder.register_factory(&self.0);
    }
}

// `clack_export_entry!` relaxes lints that this workspace forbids relaxing.
#[unsafe(export_name = "clap_entry")]
pub static CLAP_ENTRY: EntryDescriptor = clack_plugin::clack_entry!(FixtureEntry);
