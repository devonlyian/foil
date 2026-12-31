//! A Live set on the manual output, with a steady voice at its microphone.

use std::time::{Duration, Instant};

use foil_audio::{
    AudioEngine, BufferChoice, EffectSlotState, InputChoice, InputRoute, ManualOutput,
    live::{
        LiveCommand, LiveHandle, LiveMix, LiveStatus, PreparedSong, PreparedTalk, prepare_backing,
    },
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
/// What the microphone holds unless a test changes it.
pub const VOICE: f32 = 0.25;
/// Blocks in a second, rounded up.
pub const SECOND: usize = (RATE as usize).div_ceil(QUANTUM);
/// Blocks in which a change ramps in and passes through every host of a rack.
const SETTLE: usize = 20;

pub fn close(sample: f32, level: f32) -> bool {
    (sample - level).abs() < 1e-4
}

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
    /// The level the microphone holds.
    pub voice: f32,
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
            voice: VOICE,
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

    /// Runs one device callback between its control and worker turns, and returns what it
    /// played and how long the callback itself took.
    pub fn callback(&mut self) -> ([f32; QUANTUM * 2], Duration) {
        let mut output = [0.; QUANTUM * 2];
        self.device.pump();
        let capture_ns = self.frame * 1_000_000_000 / u64::from(RATE);
        self.device
            .capture_at(&[self.voice; QUANTUM], 1, capture_ns);
        let started = Instant::now();
        self.device
            .render_at(&mut output, 2, capture_ns + 3_000_000);
        let took = started.elapsed();
        self.device.pump_effects();
        self.device.pump();
        self.frame += QUANTUM as u64;
        (output, took)
    }

    /// Plays `blocks` callbacks and returns the loudest sample of the last one.
    pub fn level(&mut self, blocks: usize) -> f32 {
        let mut output = [0.; QUANTUM * 2];
        for _ in 0..blocks {
            output = self.callback().0;
        }
        output
            .iter()
            .fold(0., |peak, sample| sample.abs().max(peak))
    }

    /// Plays `blocks` callbacks in which every sample must be `level`, so that a missed block or
    /// a skipped insert anywhere fails.
    pub fn assert_holds(&mut self, blocks: usize, level: f32) {
        for block in 0..blocks {
            let output = self.callback().0;
            let wrong = output.iter().find(|&&sample| !close(sample, level));
            assert!(
                wrong.is_none(),
                "block {block}: {wrong:?} instead of {level}"
            );
        }
    }

    /// Plays `blocks` callbacks in which no sample may be louder than `level`.
    pub fn assert_at_most(&mut self, blocks: usize, level: f32) {
        for block in 0..blocks {
            let output = self.callback().0;
            let loud = output.iter().find(|sample| sample.abs() > level + 1e-4);
            assert!(loud.is_none(), "block {block}: {loud:?} is above {level}");
        }
    }

    /// Every insert of `song` is loaded in order, and none has failed or missed a block.
    pub fn assert_healthy(&mut self, song: &LiveSong) {
        let status = self.status();
        let loaded: Vec<_> = status.slots.iter().map(|(id, _)| *id).collect();
        let saved: Vec<_> = song.preset().inserts().iter().map(|slot| slot.id).collect();
        assert_eq!(loaded, saved);
        for (index, (_, slot)) in status.slots.iter().enumerate() {
            assert_eq!(
                (slot.state, slot.failure, slot.dropouts),
                (EffectSlotState::Prepared, None, 0),
                "insert {index}: {:?}",
                slot.reason
            );
        }
        assert!(!status.vocal_failed);
    }

    pub fn status(&mut self) -> LiveStatus {
        self.engine.poll().live.expect("Live owns the output")
    }
}

/// Plays five external inserts in series, `gains[i]` being the gain of insert `i`, and checks the
/// level of every sample with all of them, with each one bypassed in turn, and around Talk.
pub fn check_series(inserts: Vec<PluginState>, gains: [f32; 5]) {
    let song = song(inserts);
    let product = VOICE * gains.iter().product::<f32>();
    let mut rig = Rig::new(&song);
    rig.level(SECOND);
    rig.assert_holds(SECOND, product);
    rig.assert_healthy(&song);
    // Two blocks through each of five hosts and 107 frames in the limiter: 28.9 of the 30 ms.
    assert_eq!(rig.status().latency_frames, 1_387);
    let measured = rig.status().measured_latency.unwrap();
    assert!(
        (0.031..0.041).contains(&measured.as_secs_f64()),
        "{measured:?}"
    );

    // Bypassing one insert takes away its gain and no other, so every one of them processes.
    let preset = song.preset();
    let scene = preset.scene(preset.initial_scene()).unwrap();
    for (index, gain) in gains.iter().enumerate() {
        let mut mix = LiveMix::scene(1, preset, scene);
        mix.bypass = 1 << index;
        rig.submit(LiveCommand::Mix(mix));
        rig.level(SETTLE);
        rig.assert_holds(SETTLE, product / gain);
    }
    rig.submit(LiveCommand::Mix(LiveMix::scene(1, preset, scene)));
    rig.level(SETTLE);
    rig.assert_holds(SETTLE, product);

    rig.handle.set_talk(true);
    rig.assert_at_most(SETTLE, VOICE);
    rig.assert_holds(SECOND, VOICE);
    assert!(rig.status().talk);
    rig.handle.set_talk(false);
    // The long chain must be carrying the voice when Talk fades out, not ten blocks later.
    for _ in 0..2 * SETTLE {
        for sample in rig.callback().0 {
            assert!(
                (product - 1e-4..=VOICE + 1e-4).contains(&sample),
                "{sample}"
            );
        }
    }
    rig.assert_holds(SECOND, product);
    rig.assert_healthy(&song);
}
