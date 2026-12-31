//! A Live set on the manual output, with a voice at its microphone.

use std::{
    f32::consts::TAU,
    time::{Duration, Instant},
};

use foil_audio::{
    AudioEngine, BufferChoice, EffectSlotState, InputChoice, InputRoute, ManualOutput,
    live::{
        LiveCommand, LiveHandle, LiveMix, LiveStatus, PreparedSong, PreparedTalk, prepare_backing,
    },
    plugin::Cancellation,
};
use foil_dsp::{
    dynamics::Limiter,
    wav::{SampleFormat, WavSpec, WavWriter},
};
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
/// How far a moving voice swings from its level.
pub const SWING: f32 = 0.2;
/// Frames of one swing. No delay in a rack is a multiple of it, so a sample that is late, early,
/// repeated or missing shows.
const CYCLE: u64 = 997;
/// Blocks in a second, rounded up.
pub const SECOND: usize = (RATE as usize).div_ceil(QUANTUM);
/// Blocks in which a change ramps in and passes through every host of a rack.
const SETTLE: usize = 20;

pub fn close(sample: f32, level: f32) -> bool {
    (sample - level).abs() < 1e-4
}

/// The microphone at capture frame `frame`, swinging `swing` around `level`.
pub fn voice_at(level: f32, swing: f32, frame: u64) -> f32 {
    level + swing * (TAU * (frame % CYCLE) as f32 / CYCLE as f32).sin()
}

/// Whether a sample of a moving voice is between `a` and `b`, which may be the same.
fn between(sample: f32, a: f32, b: f32) -> bool {
    // A sample one frame off differs by more than this.
    sample >= a.min(b) - 2e-5 && sample <= a.max(b) + 2e-5
}

/// The delay from capture frame to output frame at which the block that started at capture frame
/// `first` plays `expected`, between `shortest` and four blocks more.
pub fn delay_of(output: &[f32], first: u64, shortest: usize, expected: impl Fn(u64) -> f32) -> u64 {
    let shortest = shortest as u64;
    let matching: Vec<_> = (shortest..=shortest + 4 * QUANTUM as u64)
        .filter(|delay| {
            output.iter().enumerate().all(|(index, &sample)| {
                let level = expected(first + index as u64 / 2 - delay);
                between(sample, level, level)
            })
        })
        .collect();
    let [delay] = matching[..] else {
        panic!("the block is not the expected voice at one delay: {matching:?}, {output:?}")
    };
    delay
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
    /// How far the microphone swings around `voice`; 0 holds it still.
    pub swing: f32,
    /// Keeps every plug-in host from taking its turn.
    pub stalled: bool,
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
            swing: 0.,
            stalled: false,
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

    /// The capture frame that the next callback starts with.
    pub fn frame(&self) -> u64 {
        self.frame
    }

    /// Runs one device callback between its control and worker turns, and returns what it
    /// played.
    pub fn callback(&mut self) -> [f32; QUANTUM * 2] {
        self.callback_timed().0
    }

    /// [`Self::callback`], with when the audio callbacks of input and output began and how long
    /// they took together.
    pub fn callback_timed(&mut self) -> ([f32; QUANTUM * 2], Instant, Duration) {
        let mut output = [0.; QUANTUM * 2];
        if !self.stalled {
            self.device.pump();
        }
        let capture: [f32; QUANTUM] = std::array::from_fn(|index| {
            voice_at(self.voice, self.swing, self.frame + index as u64)
        });
        let capture_ns = self.frame * 1_000_000_000 / u64::from(RATE);
        let started = Instant::now();
        self.device.capture_at(&capture, 1, capture_ns);
        self.device
            .render_at(&mut output, 2, capture_ns + 3_000_000);
        let took = started.elapsed();
        if !self.stalled {
            self.device.pump_effects();
            self.device.pump();
        }
        self.frame += QUANTUM as u64;
        assert!(output.iter().all(|sample| sample.is_finite()), "{output:?}");
        (output, started, took)
    }

    /// Plays `blocks` callbacks and returns the loudest sample of the last one.
    pub fn level(&mut self, blocks: usize) -> f32 {
        let mut output = [0.; QUANTUM * 2];
        for _ in 0..blocks {
            output = self.callback();
        }
        output
            .iter()
            .fold(0., |peak, sample| sample.abs().max(peak))
    }

    /// Plays `blocks` callbacks in which every sample must be `level`, so that a missed block or
    /// a skipped insert anywhere fails.
    pub fn assert_holds(&mut self, blocks: usize, level: f32) {
        for block in 0..blocks {
            let output = self.callback();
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
            let output = self.callback();
            let loud = output.iter().find(|sample| sample.abs() > level + 1e-4);
            assert!(loud.is_none(), "block {block}: {loud:?} is above {level}");
        }
    }

    /// Plays `blocks` callbacks in which every sample, of the output frame that hears capture
    /// frame `n`, is between the two levels `bounds(n)`. A gap or a jump outside them fails.
    fn assert_within(&mut self, blocks: usize, bounds: impl Fn(u64) -> (f32, f32)) {
        for block in 0..blocks {
            let first = self.frame;
            for (index, sample) in self.callback().into_iter().enumerate() {
                let frame = first + index as u64 / 2;
                let (a, b) = bounds(frame);
                assert!(
                    between(sample, a, b),
                    "block {block}, frame {frame}: {sample} is not between {a} and {b}"
                );
            }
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
        assert_eq!(status.non_finite, 0);
    }

    pub fn status(&mut self) -> LiveStatus {
        self.engine.poll().live.expect("Live owns the output")
    }
}

/// Plays five external inserts in series, insert `i` turning `x` into `(x + bias) * gain` with
/// `stages[i] = (gain, bias)`, and checks every sample with all of them, with each one bypassed
/// in turn, and around Talk, first with a steady voice and then with a moving one.
pub fn check_series(inserts: Vec<PluginState>, stages: [(f32, f32); 5]) {
    let song = song(inserts);
    let chain = |input: f32, skipped: Option<usize>| {
        stages
            .iter()
            .enumerate()
            .filter(|&(index, _)| Some(index) != skipped)
            .fold(input, |level, (_, &(gain, bias))| (level + bias) * gain)
    };
    let product = chain(VOICE, None);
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

    // Bypassing one insert takes away what it does and nothing else, so every one of them
    // processes.
    let preset = song.preset();
    let scene = preset.scene(preset.initial_scene()).unwrap();
    for index in 0..stages.len() {
        let mut mix = LiveMix::scene(1, preset, scene);
        mix.bypass = 1 << index;
        rig.submit(LiveCommand::Mix(mix));
        rig.level(SETTLE);
        rig.assert_holds(SETTLE, chain(VOICE, Some(index)));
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
        for sample in rig.callback() {
            assert!(
                (product - 1e-4..=VOICE + 1e-4).contains(&sample),
                "{sample}"
            );
        }
    }
    rig.assert_holds(SECOND, product);
    rig.assert_healthy(&song);

    // A moving voice: every sample must be the voice from exactly the reported delay ago, through
    // the inserts in their saved order, and every change must blend from one such signal to the
    // next without a gap.
    rig.swing = SWING;
    rig.level(SECOND);
    let voice = |frame| voice_at(VOICE, SWING, frame);
    let latency = rig.status().latency_frames;
    let limiter = Limiter::new(RATE).latency();
    let delay = {
        let first = rig.frame();
        let output = rig.callback();
        delay_of(&output, first, latency, |frame| chain(voice(frame), None))
    };
    // Talk has no inserts, so only what the song's inserts delay separates the two paths.
    let talk_delay = delay - (latency - limiter) as u64;
    let full = |frame: u64| chain(voice(frame - delay), None);
    let dry = |frame: u64| voice(frame - talk_delay);
    rig.assert_within(SECOND, |frame| (full(frame), full(frame)));
    for index in 0..stages.len() {
        let without = |frame: u64| chain(voice(frame - delay), Some(index));
        let mut mix = LiveMix::scene(1, preset, scene);
        mix.bypass = 1 << index;
        rig.submit(LiveCommand::Mix(mix));
        rig.assert_within(SETTLE, |frame| (full(frame), without(frame)));
        rig.assert_within(SETTLE, |frame| (without(frame), without(frame)));
        rig.submit(LiveCommand::Mix(LiveMix::scene(1, preset, scene)));
        rig.assert_within(SETTLE, |frame| (without(frame), full(frame)));
        rig.assert_within(SETTLE, |frame| (full(frame), full(frame)));
    }
    rig.handle.set_talk(true);
    rig.assert_within(SETTLE, |frame| (full(frame), dry(frame)));
    rig.assert_within(SECOND, |frame| (dry(frame), dry(frame)));
    assert_eq!(rig.status().latency_frames, limiter);
    rig.handle.set_talk(false);
    rig.assert_within(2 * SETTLE, |frame| (dry(frame), full(frame)));
    rig.assert_within(SECOND, |frame| (full(frame), full(frame)));
    rig.assert_healthy(&song);
}
