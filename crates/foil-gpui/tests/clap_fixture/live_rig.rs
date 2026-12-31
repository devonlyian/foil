//! A Live set on the manual output, with a steady voice at its microphone.

use foil_audio::{
    AudioEngine, BufferChoice, InputChoice, InputRoute, ManualOutput,
    live::{LiveCommand, LiveHandle, LiveStatus, PreparedSong, PreparedTalk, prepare_backing},
    plugin::Cancellation,
};
use foil_dsp::wav::{SampleFormat, WavSpec, WavWriter};
use foil_project::session::{
    live::{
        Analysis, LiveMedia, LiveSet, LiveSong, MediaDigest, MediaKind, RackSlot, SlotId,
        SongPreset,
    },
    routing::PluginState,
};

pub const RATE: u32 = 48_000;
pub const QUANTUM: usize = 128;

/// A song whose rack holds these inserts in order.
pub fn song(inserts: Vec<PluginState>) -> LiveSong {
    let media = LiveMedia::new(
        MediaDigest([1; 32]),
        MediaKind::Wav,
        RATE,
        u64::from(RATE),
        Analysis::default(),
    )
    .unwrap();
    let inserts = inserts
        .into_iter()
        .map(|plugin| RackSlot {
            id: SlotId::new(),
            plugin,
        })
        .collect();
    let preset = SongPreset::default();
    let preset = SongPreset::new(
        inserts,
        preset.reverb().clone(),
        preset.delay().clone(),
        preset.initial_scene(),
        preset.scenes().to_vec(),
    )
    .unwrap();
    LiveSong::new("A", media).unwrap().with_preset(preset)
}

pub struct Rig {
    pub engine: AudioEngine,
    pub handle: LiveHandle,
    device: ManualOutput,
    frame: u64,
}

impl Rig {
    /// Enters Live with a dry Talk rack, cues `song` and turns the microphone on.
    pub fn new(song: &LiveSong) -> Self {
        Self::with(song, true)
    }

    /// With `manual` off, the plug-ins of the song run on their own thread, as on a real device.
    pub fn with(song: &LiveSong, manual: bool) -> Self {
        let (mut engine, device) = AudioEngine::with_manual_output(RATE).unwrap();
        let mut output = engine.poll().selected.unwrap();
        output.buffer = BufferChoice::Fixed(QUANTUM as u32);
        let cancel = Cancellation::default();
        let set = LiveSet::new("Set").unwrap();
        let talk = PreparedTalk::prepare(set.talk(), RATE, QUANTUM, true, &cancel).unwrap();
        let handle = engine.enter_live(output, talk).unwrap();
        let input = engine.poll().input_catalog.devices[0].id.clone();
        let mut rig = Self {
            engine,
            handle,
            device,
            frame: 0,
        };
        rig.cue(song, 1, manual);
        let input = InputChoice::new(input, 1, BufferChoice::Default);
        rig.submit(LiveCommand::SetMic(Some((input, InputRoute::Mono(0)))));
        rig
    }

    pub fn submit(&mut self, command: LiveCommand) {
        self.handle.submit(command).unwrap();
    }

    pub fn cue(&mut self, song: &LiveSong, generation: u64, manual: bool) {
        let cancel = Cancellation::default();
        let rack =
            PreparedSong::prepare(song, generation, RATE, QUANTUM, manual, &[], &cancel).unwrap();
        self.submit(LiveCommand::Cue(Box::new(rack)));
    }

    /// Attaches a one-second backing that holds `level` to the cue `generation`.
    pub fn attach(&mut self, song: &LiveSong, generation: u64, level: f32) {
        let mut file = tempfile::tempfile().unwrap();
        let spec = WavSpec {
            sample_rate_hz: RATE,
            sample_format: SampleFormat::Float32,
            frame_count: u64::from(RATE),
        };
        let mut writer = WavWriter::new(&mut file, spec).unwrap();
        writer
            .write_frames(&vec![[level; 2]; RATE as usize])
            .unwrap();
        writer.finish().unwrap();
        std::io::Seek::rewind(&mut file).unwrap();
        let backing = prepare_backing(file, song, RATE, &|| false).unwrap();
        self.submit(LiveCommand::AttachBacking {
            generation,
            backing: Box::new(backing),
        });
    }

    /// Plays `blocks` callbacks and returns the loudest sample of the last one.
    pub fn level(&mut self, blocks: usize) -> f32 {
        let mut output = [0.; QUANTUM * 2];
        for _ in 0..blocks {
            self.device.pump();
            let capture_ns = self.frame * 1_000_000_000 / u64::from(RATE);
            self.device.capture_at(&[0.25; QUANTUM], 1, capture_ns);
            self.device.render(&mut output, 2);
            self.device.pump_effects();
            self.device.pump();
            self.frame += QUANTUM as u64;
        }
        output
            .iter()
            .fold(0., |peak, sample| sample.abs().max(peak))
    }

    pub fn status(&mut self) -> LiveStatus {
        self.engine.poll().live.expect("Live owns the output")
    }
}
