//! What a live session plays: the prepared song and talk racks, the backing deck, the microphone
//! and the master limiter.
//!
//! [`LiveRender`] belongs to the output callback. It never reads, allocates, frees or waits.
//! [`RenderPort`] is its control-thread half: it hands over prepared replacements, takes back
//! the retired ones and turns snapshots into a [`LiveStatus`].

use std::{
    any::Any,
    collections::VecDeque,
    ops::Range,
    sync::{
        Arc, LazyLock,
        atomic::{
            AtomicBool, AtomicU32, AtomicU64,
            Ordering::{Acquire, Relaxed, Release, SeqCst},
        },
        mpsc,
    },
    thread,
    time::Duration,
};

use foil_dsp::dynamics::Limiter;
use foil_project::{
    session::{
        DeviceId,
        live::{LiveSong, PitchSettings, Scene, SlotId, SongId, SongPreset, VocalPreset},
    },
    time::TempoMap,
};
use rtrb::{Consumer, Producer, RingBuffer};

#[cfg(any(test, feature = "test-support"))]
use super::deck::DeckReader;
use super::{
    LiveAudioError, PitchStatus, PreparedBacking,
    deck::{DeckFault, DeckRender, DeckState, deck},
    grid::LiveGrid,
};
use crate::{
    EffectSlotStatus, InputConfig, InputRoute, OutputConfig,
    plugin::Cancellation,
    recording::{BeatGrid, Monitor, audio_offset_ns},
    render::BLOCK_FRAMES,
    routing::{
        Fault, Processing, TransportClock,
        vocal::{Tuning, VocalMix, VocalRack},
    },
};
#[cfg(any(test, feature = "test-support"))]
use std::fs::File;

const COMMANDS: usize = 16;
const RETIRED: usize = 32;
/// Free retirement places needed before anything that may replace an object.
const RETIRE_MARGIN: usize = 8;
/// Snapshots held until the control thread drains them; most of a second at common block sizes.
const SNAPSHOTS: usize = 256;
const DISK_WAIT: Duration = Duration::from_millis(2);
const RAMP_PER_SECOND: u32 = 100;
const CEILING_DBTP: f32 = -0.5;
const RELEASE_MS: f32 = 100.0;
const MIC_GAIN_DB: Range<f32> = -24.0..12.0;
/// A longer time from capture to playback means the two clocks do not belong together.
const MAX_MIC_PATH_NS: i64 = 2_000_000_000;
/// Input frames that can be inside the racks and limiter and still be timed: one per block, so
/// enough for the whole latency budget in 8-frame blocks. Further blocks go untimed.
const TIMED: usize = 256;

type Frames = [[f32; 2]; BLOCK_FRAMES];

/// The controls that reach the callback without queuing, so a full queue never delays them.
#[derive(Default)]
pub(crate) struct LiveSwitches {
    talk: AtomicBool,
    stops: AtomicU64,
    /// `f32` bits; zero is unity.
    mic_gain_db: AtomicU32,
}

impl LiveSwitches {
    pub(crate) fn set_talk(&self, on: bool) {
        self.talk.store(on, Release);
    }

    /// Stops the backing, and any Play or Seek sent before this call.
    pub(crate) fn stop(&self) {
        self.stops.fetch_add(1, SeqCst);
    }

    /// Stops asked for so far. A Play or Seek carries the count from when it was asked for.
    pub(crate) fn stops(&self) -> u64 {
        self.stops.load(SeqCst)
    }

    pub(crate) fn set_mic_gain(&self, db: f32) {
        self.mic_gain_db.store(db.to_bits(), Relaxed);
    }
}

/// The performance values of one cued song. Scene recall and knob moves are transient.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveMix {
    pub pitch: PitchSettings,
    /// The cue these values belong to; values for another cue are dropped.
    pub generation: u64,
    pub mic_db: f32,
    pub mic_muted: bool,
    pub backing_db: f32,
    pub backing_muted: bool,
    pub reverb_send_db: f32,
    pub delay_send_db: f32,
    /// Bit `i` bypasses insert `i`.
    pub bypass: u8,
    /// Off bypasses the song's inserts and spatial effects.
    pub fx: bool,
    pub click: bool,
}

impl LiveMix {
    /// A scene as recalled: effects on, click off.
    pub fn scene(generation: u64, preset: &SongPreset, scene: &Scene) -> Self {
        let bypass = preset
            .inserts()
            .iter()
            .enumerate()
            .filter(|(_, slot)| scene.bypassed.contains(&slot.id))
            .fold(0, |bits, (index, _)| bits | 1 << index);
        Self {
            generation,
            pitch: scene.pitch,
            mic_db: scene.mic_db,
            mic_muted: scene.mic_muted,
            backing_db: scene.backing_db,
            backing_muted: scene.backing_muted,
            reverb_send_db: scene.reverb_send_db,
            delay_send_db: scene.delay_send_db,
            bypass,
            fx: true,
            click: false,
        }
    }

    fn vocal(&self) -> VocalMix {
        VocalMix {
            pitch: self.pitch,
            mic_db: self.mic_db,
            mic_mute: self.mic_muted,
            reverb_db: self.reverb_send_db,
            delay_db: self.delay_send_db,
            bypass: self.bypass,
            fx: self.fx,
        }
    }

    fn backing_gain(&self) -> f32 {
        if self.backing_muted {
            0.0
        } else {
            linear(self.backing_db)
        }
    }
}

struct Song {
    id: SongId,
    generation: u64,
    rate_hz: u32,
    quantum: usize,
    manual: bool,
    rack: VocalRack,
    grid: LiveGrid,
    mix: LiveMix,
    backing: Option<PreparedBacking>,
}

/// A song's vocal rack, beat grid and starting scene, ready for the callback. Dropping it hands
/// the plug-in hosts to a worker, so it never blocks.
pub struct PreparedSong(Option<Box<Song>>);

impl PreparedSong {
    /// Loads the song's rack. Blocks, so only a preparation worker calls it.
    pub fn prepare(
        song: &LiveSong,
        generation: u64,
        rate_hz: u32,
        quantum: usize,
        manual: bool,
        excluded: &[SlotId],
        cancel: &Cancellation,
    ) -> Result<Self, LiveAudioError> {
        let grid = LiveGrid::new(song, rate_hz)?;
        let preset = song.preset();
        let scene = preset
            .scene(preset.initial_scene())
            .ok_or(LiveAudioError::Invalid)?;
        let mix = LiveMix::scene(generation, preset, scene);
        let rack = VocalRack::prepare(
            &song.vocal_preset(),
            grid.grid.clone(),
            grid.is_synced(),
            processing(rate_hz, quantum, manual)?,
            excluded,
            Tuning::from(song),
            cancel,
        )?;
        Ok(Self(Some(Box::new(Song {
            id: song.id(),
            generation,
            rate_hz,
            quantum,
            manual,
            rack,
            grid,
            mix,
            backing: None,
        }))))
    }

    /// Bundles a backing prepared for this song, to arrive with the cue.
    pub fn set_backing(&mut self, backing: PreparedBacking) -> Result<(), LiveAudioError> {
        let song = self.song_mut();
        if backing.song() != song.id || backing.rate_hz != song.rate_hz {
            return Err(LiveAudioError::Invalid);
        }
        song.backing = Some(backing);
        Ok(())
    }

    pub fn song_id(&self) -> SongId {
        self.song().id
    }

    pub fn generation(&self) -> u64 {
        self.song().generation
    }

    pub fn rate_hz(&self) -> u32 {
        self.song().rate_hz
    }

    pub fn quantum(&self) -> usize {
        self.song().quantum
    }

    pub fn mix(&self) -> LiveMix {
        self.song().mix
    }

    /// Frames the rack delays the voice by, without the master limiter.
    pub fn latency_frames(&self) -> usize {
        self.song().rack.latency_frames()
    }

    fn song(&self) -> &Song {
        self.0.as_ref().expect("present until dropped")
    }

    fn song_mut(&mut self) -> &mut Song {
        self.0.as_mut().expect("present until dropped")
    }
}

impl Drop for PreparedSong {
    fn drop(&mut self) {
        if let Some(song) = self.0.take() {
            reap(song);
        }
    }
}

struct Talk {
    rate_hz: u32,
    quantum: usize,
    manual: bool,
    rack: VocalRack,
}

/// The set's shared talk rack. Dropping it never blocks.
pub struct PreparedTalk(Option<Box<Talk>>);

impl PreparedTalk {
    pub fn prepare(
        preset: &VocalPreset,
        rate_hz: u32,
        quantum: usize,
        manual: bool,
        cancel: &Cancellation,
    ) -> Result<Self, LiveAudioError> {
        if !matches!(preset, VocalPreset::Talk(_)) {
            return Err(LiveAudioError::Invalid);
        }
        // Talk has no tempo; the rack only needs some grid.
        let rack = VocalRack::prepare(
            preset,
            BeatGrid::new(rate_hz, &TempoMap::audio()),
            false,
            processing(rate_hz, quantum, manual)?,
            &[],
            Tuning::default(),
            cancel,
        )?;
        Ok(Self(Some(Box::new(Talk {
            rate_hz,
            quantum,
            manual,
            rack,
        }))))
    }

    pub fn rate_hz(&self) -> u32 {
        self.talk().rate_hz
    }

    pub fn quantum(&self) -> usize {
        self.talk().quantum
    }

    fn talk(&self) -> &Talk {
        self.0.as_ref().expect("present until dropped")
    }

    fn talk_mut(&mut self) -> &mut Talk {
        self.0.as_mut().expect("present until dropped")
    }
}

impl Drop for PreparedTalk {
    fn drop(&mut self) {
        if let Some(talk) = self.0.take() {
            reap(talk);
        }
    }
}

fn processing(rate_hz: u32, quantum: usize, manual: bool) -> Result<Processing, LiveAudioError> {
    if !matches!(rate_hz, 44_100 | 48_000) || !matches!(quantum, 32 | 64 | 128 | 256) {
        return Err(LiveAudioError::Message(
            "Live needs 44.1 or 48 kHz and blocks of 32, 64, 128 or 256 frames.".into(),
        ));
    }
    Ok(Processing::live(rate_hz, quantum as u32, manual))
}

/// Drops plug-in hosts and temporary audio on a thread that may block.
fn reap(item: Box<dyn Any + Send>) {
    static REAPER: LazyLock<Option<mpsc::Sender<Box<dyn Any + Send>>>> = LazyLock::new(|| {
        let (sender, retired) = mpsc::channel::<Box<dyn Any + Send>>();
        thread::Builder::new()
            .name("foil-live-reaper".into())
            .spawn(move || retired.into_iter().for_each(drop))
            .ok()
            .map(|_| sender)
    });
    // Without a worker the item is dropped here, which only control threads reach.
    if let Some(reaper) = &*REAPER {
        // Sending fails only if the worker died; the item is then dropped here.
        reaper.send(item).ok();
    }
}

/// A callback half of a deck and whatever reads its pages.
struct Deck {
    render: DeckRender,
    /// Pumped by hand under a manual output.
    #[cfg(any(test, feature = "test-support"))]
    manual: Option<DeckReader<File>>,
    stop: Arc<AtomicBool>,
}

impl Deck {
    fn open(
        generation: u64,
        backing: &PreparedBacking,
        manual: bool,
    ) -> Result<Box<Self>, LiveAudioError> {
        let (mut reader, render) = deck(generation, backing.file()?, backing.rate_hz)?;
        // Preroll here, so a Play queued with this deck finds it ready. A read error also
        // reaches the callback.
        while matches!(reader.pump(), Ok(true)) {}
        let stop = Arc::new(AtomicBool::new(false));
        #[cfg(any(test, feature = "test-support"))]
        let mut pumped = None;
        // Only test builds can be stepped by hand.
        if !manual || cfg!(not(any(test, feature = "test-support"))) {
            let stopped = Arc::clone(&stop);
            thread::Builder::new()
                .name("foil-live-disk".into())
                .spawn(move || {
                    while !stopped.load(Acquire) {
                        // A read error also reaches the callback, which faults the deck.
                        if !matches!(reader.pump(), Ok(true)) {
                            thread::park_timeout(DISK_WAIT);
                        }
                    }
                })?;
        } else {
            #[cfg(any(test, feature = "test-support"))]
            {
                pumped = Some(reader);
            }
        }
        Ok(Box::new(Self {
            render,
            #[cfg(any(test, feature = "test-support"))]
            manual: pumped,
            stop,
        }))
    }
}

impl Drop for Deck {
    fn drop(&mut self) {
        self.stop.store(true, Release);
    }
}

/// Applied in order at the start of a block. A command for another cue than its `generation` is
/// dropped.
pub(crate) enum RenderCommand {
    Cue(Box<PreparedSong>),
    /// A backing that finished after its song was cued. It never starts playing by itself.
    Attach {
        generation: u64,
        backing: Box<PreparedBacking>,
    },
    ClearSong,
    /// Dropped if a Stop was asked for since `stops`, however long it waited in a queue.
    Play {
        generation: u64,
        stops: u64,
    },
    Pause {
        generation: u64,
    },
    Seek {
        generation: u64,
        frame: u64,
        stops: u64,
    },
    Loop {
        generation: u64,
        frames: Option<Range<u64>>,
    },
    Mix(LiveMix),
    /// The capture routed into dense slot 0, or none.
    Mic(Option<Box<Monitor>>),
    Talk(Box<PreparedTalk>),
}

/// A command with its blocking preparation already done.
enum Op {
    Command(RenderCommand),
    Cue(Box<PreparedSong>, Option<Box<Deck>>),
    Attach(Box<Deck>),
}

/// Objects on their way back to the control thread to be dropped.
enum Retired {
    Song(#[expect(dead_code, reason = "held to be dropped")] Box<PreparedSong>),
    Deck(#[expect(dead_code, reason = "held to be dropped")] Box<Deck>),
    Talk(#[expect(dead_code, reason = "held to be dropped")] Box<PreparedTalk>),
    Monitor(#[expect(dead_code, reason = "held to be dropped")] Box<Monitor>),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LivePlayback {
    /// No backing is ready.
    #[default]
    Empty,
    Ready,
    Playing,
    Paused,
    Stopping,
    Fault(LiveDeckFault),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LiveDeckFault {
    Underrun,
    Read,
}

/// The last state the callback confirmed. The device fields are filled in by the engine.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveStatus {
    pub pitch: PitchStatus,
    /// The song whose rack is in use.
    pub song: Option<SongId>,
    pub generation: u64,
    pub state: LivePlayback,
    pub position_frames: u64,
    pub duration_frames: u64,
    pub rate_hz: u32,
    pub loop_frames: Option<Range<u64>>,
    pub talk: bool,
    /// Talk was released but the song's voice path is not usable yet.
    pub talk_held: bool,
    pub fx: bool,
    /// The scene mutes the voice now heard; never set while Talk is.
    pub mic_muted: bool,
    /// The song's voice is muted because a plug-in failed.
    pub vocal_failed: bool,
    /// Linear sample peaks since the previous status.
    pub mic_peak: f32,
    /// The song vocal after inserts and the return fader, before adding the backing.
    pub voice_peak: f32,
    pub backing_peak: f32,
    pub out_peak: f32,
    pub limiter_reduction_db: f32,
    /// Voice delay through the rack and limiter, without device latency.
    pub latency_frames: usize,
    /// Time from the microphone converter to the output converter of the newest input frame
    /// that has left the rack now heard (talk or song) and the limiter, by the timestamps of
    /// its capture and of the output block that played it. None until such a frame has played
    /// while the microphone stays steadily heard and both devices time their callbacks without
    /// a gap.
    pub measured_latency: Option<Duration>,
    /// A later valid timestamp must not hide a spike or a gap between control polls.
    pub max_measured_latency: Option<Duration>,
    pub missing_timing: bool,
    /// The bypassed inserts of the song in use; bit `i` is insert `i`.
    pub bypass: u8,
    pub underruns: u64,
    pub non_finite: u64,
    pub slots: Vec<(SlotId, EffectSlotStatus)>,
    /// Why the latest backing could not be opened.
    pub backing_error: Option<Arc<str>>,

    pub mic_on: bool,
    pub output: Option<OutputConfig>,
    pub input: Option<InputConfig>,
    pub input_route: Option<InputRoute>,
    pub output_block_frames: Option<u32>,
    pub input_block_frames: Option<u32>,
    pub output_latency: Option<Duration>,
    pub input_latency: Option<Duration>,
    pub xruns: u64,
    pub input_xruns: u64,
    pub error: Option<Arc<str>>,
    pub input_error: Option<Arc<str>>,
    pub health: super::LiveHealth,
}

#[derive(Clone, Copy, Default)]
struct Peaks {
    mic: f32,
    voice: f32,
    latency: Option<Duration>,
    missing_timing: bool,
    backing: f32,
    out: f32,
    reduction_db: f32,
}

#[derive(Clone, Copy)]
struct Snapshot {
    pitch: PitchStatus,
    song: Option<SongId>,
    generation: u64,
    state: LivePlayback,
    position: u64,
    duration: u64,
    looping: Option<[u64; 2]>,
    talk: bool,
    talk_held: bool,
    fx: bool,
    mic_muted: bool,
    vocal_failed: bool,
    peaks: Peaks,
    latency: usize,
    measured: Option<Duration>,
    bypass: u8,
    underruns: u64,
    non_finite: u64,
}

/// A linear change over a fixed number of frames.
#[derive(Clone, Copy, Default)]
struct Ramp {
    value: f32,
    target: f32,
    step: f32,
    left: u32,
}

impl Ramp {
    fn at(value: f32) -> Self {
        Self {
            value,
            target: value,
            step: 0.0,
            left: 0,
        }
    }

    fn to(&mut self, target: f32, frames: u32) {
        if target != self.target {
            self.target = target;
            self.left = frames;
            self.step = (target - self.value) / frames as f32;
        }
    }

    fn silent(&self) -> bool {
        self.value == 0.0 && self.target == 0.0
    }

    fn next(&mut self) -> f32 {
        if self.left != 0 {
            self.left -= 1;
            self.value = if self.left == 0 {
                self.target
            } else {
                self.value + self.step
            };
        }
        self.value
    }

    fn apply(&mut self, block: &mut [[f32; 2]]) {
        for frame in block {
            let gain = self.next();
            *frame = frame.map(|sample| sample * gain);
        }
    }
}

enum Incoming {
    Song(Box<PreparedSong>),
    Clear,
}

struct Buffers {
    mic: Frames,
    voice: Frames,
    talk: Frames,
}

pub(crate) struct LiveRender {
    switches: Arc<LiveSwitches>,
    rate_hz: u32,
    stops_seen: u64,
    commands: Consumer<Op>,
    retired: Producer<Retired>,
    snapshots: Producer<Snapshot>,
    ramp: u32,

    song: Option<Box<PreparedSong>>,
    /// Replaces `song` once its voice has faded out.
    incoming: Option<Incoming>,
    deck: Option<Box<Deck>>,
    /// The deck is fading out and then retires.
    leaving: bool,
    next_deck: Option<Box<Deck>>,
    talk: Box<PreparedTalk>,
    next_talk: Option<Box<PreparedTalk>>,
    monitor: Option<Box<Monitor>>,

    /// Silent frames the song rack still needs before it may hear the microphone.
    warm: usize,
    /// On leaving Talk, keep its output up until the first new voice reaches the last insert.
    return_delay: usize,
    talking: bool,
    talk_held: bool,
    /// The song rack holds nothing from before the current talk.
    flushed: bool,
    mic_live: bool,

    pre_gain: Ramp,
    mic_open: Ramp,
    song_in: Ramp,
    song_out: Ramp,
    talk_out: Ramp,
    talk_swap: Ramp,
    backing_gain: Ramp,

    limiter: Limiter,
    buffers: Box<Buffers>,
    sample: u64,
    /// Input frames on their way through the racks and limiter: the output sample each plays
    /// at and when it was captured. Never grows past `TIMED`.
    timed: VecDeque<(u64, i64)>,
    /// What `heard_path` gave for the last block.
    heard: Option<(bool, usize)>,
    /// When the next block plays if the output has no gap.
    next_playback_ns: Option<i64>,
    measured: Option<Duration>,
    peaks: Peaks,
    underruns: u64,
    non_finite: u64,
    faulted: bool,
    #[cfg(test)]
    test_mic: Option<f32>,
}

impl LiveRender {
    /// Creates both halves of one live output session.
    pub(crate) fn new(
        rate_hz: u32,
        talk: PreparedTalk,
        switches: Arc<LiveSwitches>,
    ) -> (Self, RenderPort) {
        let (commands, received) = RingBuffer::new(COMMANDS);
        let (retired, returned) = RingBuffer::new(RETIRED);
        let (snapshots, published) = RingBuffer::new(SNAPSHOTS);
        let mut limiter = Limiter::new(rate_hz);
        limiter.set(0.0, CEILING_DBTP, RELEASE_MS);
        let port = RenderPort {
            status: LiveStatus::default(),
            commands,
            returned,
            published,
            rate_hz,
            manual: talk.talk().manual,
            faults: Vec::new(),
            cued: None,
            backing_error: None,
        };
        let render = LiveRender {
            stops_seen: switches.stops(),
            switches,
            rate_hz,
            commands: received,
            retired,
            snapshots,
            ramp: rate_hz / RAMP_PER_SECOND,
            song: None,
            incoming: None,
            deck: None,
            leaving: false,
            next_deck: None,
            talk: Box::new(talk),
            next_talk: None,
            monitor: None,
            warm: 0,
            return_delay: 0,
            talking: false,
            talk_held: false,
            flushed: true,
            mic_live: false,
            pre_gain: Ramp::at(1.0),
            mic_open: Ramp::at(0.0),
            song_in: Ramp::at(0.0),
            song_out: Ramp::at(0.0),
            talk_out: Ramp::at(0.0),
            talk_swap: Ramp::at(1.0),
            backing_gain: Ramp::at(0.0),
            limiter,
            buffers: Box::new(Buffers {
                mic: [[0.0; 2]; BLOCK_FRAMES],
                voice: [[0.0; 2]; BLOCK_FRAMES],
                talk: [[0.0; 2]; BLOCK_FRAMES],
            }),
            sample: 0,
            timed: VecDeque::with_capacity(TIMED),
            heard: None,
            next_playback_ns: None,
            measured: None,
            peaks: Peaks::default(),
            underruns: 0,
            non_finite: 0,
            faulted: false,
            #[cfg(test)]
            test_mic: None,
        };
        (render, port)
    }
}

/// Each external slot of a rack with the state of its host.
type SlotFaults = Vec<(SlotId, Arc<Fault>)>;

/// The newest cue sent to the callback.
struct Cued {
    generation: u64,
    song: SongId,
    /// Its backing was sent, with the cue or after it.
    backed: bool,
}

pub(crate) struct RenderPort {
    status: LiveStatus,
    commands: Producer<Op>,
    returned: Consumer<Retired>,
    published: Consumer<Snapshot>,
    rate_hz: u32,
    manual: bool,
    /// The plug-in slots of every cue not yet superseded.
    faults: Vec<(u64, SlotFaults)>,
    cued: Option<Cued>,
    /// Why the backing of a cue could not be used, with that cue's generation.
    backing_error: Option<(u64, Arc<str>)>,
}

impl RenderPort {
    /// Queues a command, returning it while the queue is full.
    pub(crate) fn send(&mut self, command: RenderCommand) -> Result<(), RenderCommand> {
        if self.commands.is_full() {
            return Err(command);
        }
        let op = match command {
            RenderCommand::Cue(mut song) => {
                let body = song.song_mut();
                let (generation, manual) = (body.generation, body.manual);
                let faults = body.rack.faults().collect();
                self.faults.push((generation, faults));
                let backing = body.backing.take();
                self.backing_error = None;
                let deck = backing.and_then(|backing| self.open(generation, &backing, manual));
                self.cued = Some(Cued {
                    generation,
                    song: body.id,
                    backed: deck.is_some(),
                });
                Op::Cue(song, deck)
            }
            RenderCommand::ClearSong => {
                self.cued = None;
                Op::Command(RenderCommand::ClearSong)
            }
            RenderCommand::Attach {
                generation,
                backing,
            } => match self.attach(generation, &backing) {
                Some(deck) => Op::Attach(deck),
                None => return Ok(()),
            },
            command => Op::Command(command),
        };
        // Checked above, and this is the only producer.
        self.commands.push(op).ok();
        Ok(())
    }

    /// A deck for a late backing, only for the current cue while it has none: a late or
    /// repeated result must not replace, stop or blame what is there.
    fn attach(&mut self, generation: u64, backing: &PreparedBacking) -> Option<Box<Deck>> {
        let song = self
            .cued
            .as_ref()
            .filter(|cued| cued.generation == generation && !cued.backed)?
            .song;
        if backing.song() != song {
            let reason = LiveAudioError::Invalid.to_string();
            self.backing_error = Some((generation, reason.into()));
            return None;
        }
        self.backing_error = None;
        let deck = self.open(generation, backing, self.manual);
        if let Some(cued) = &mut self.cued {
            cued.backed = deck.is_some();
        }
        deck
    }

    fn open(
        &mut self,
        generation: u64,
        backing: &PreparedBacking,
        manual: bool,
    ) -> Option<Box<Deck>> {
        let opened = if backing.rate_hz == self.rate_hz {
            Deck::open(generation, backing, manual)
        } else {
            Err(LiveAudioError::Invalid)
        };
        opened
            .map_err(|error| {
                self.backing_error = Some((generation, error.to_string().into()));
            })
            .ok()
    }

    /// The failure of the cue `generation`, never one of a cue still on its way.
    fn backing_error(&self, generation: u64) -> Option<Arc<str>> {
        self.backing_error
            .as_ref()
            .filter(|(failed, _)| *failed == generation)
            .map(|(_, reason)| Arc::clone(reason))
    }

    /// Drops what the callback retired and returns the newest state. Peaks cover every block
    /// since the previous call that rendered any.
    pub(crate) fn poll(&mut self) -> LiveStatus {
        while self.returned.pop().is_ok() {}
        let Ok(mut latest) = self.published.pop() else {
            let mut status = self.status.clone();
            status.backing_error = self.backing_error(status.generation);
            return status;
        };
        while let Ok(mut next) = self.published.pop() {
            next.peaks.mic = next.peaks.mic.max(latest.peaks.mic);
            next.peaks.voice = next.peaks.voice.max(latest.peaks.voice);
            next.peaks.latency = next.peaks.latency.max(latest.peaks.latency);
            next.peaks.missing_timing |= latest.peaks.missing_timing;
            next.peaks.backing = next.peaks.backing.max(latest.peaks.backing);
            next.peaks.out = next.peaks.out.max(latest.peaks.out);
            next.peaks.reduction_db = next.peaks.reduction_db.max(latest.peaks.reduction_db);
            latest = next;
        }
        self.faults
            .retain(|(generation, _)| *generation >= latest.generation);
        let slots = self
            .faults
            .iter()
            .find(|(generation, _)| latest.song.is_some() && *generation == latest.generation)
            .map(|(_, faults)| {
                faults
                    .iter()
                    .filter_map(|(slot, fault)| {
                        Some((*slot, fault.slot(DeviceId::Plugin(slot.0))?))
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.status = LiveStatus {
            pitch: latest.pitch,
            song: latest.song,
            generation: latest.generation,
            state: latest.state,
            position_frames: latest.position,
            duration_frames: latest.duration,
            rate_hz: self.rate_hz,
            loop_frames: latest.looping.map(|[start, end]| start..end),
            talk: latest.talk,
            talk_held: latest.talk_held,
            fx: latest.fx,
            mic_muted: latest.mic_muted,
            vocal_failed: latest.vocal_failed,
            mic_peak: latest.peaks.mic,
            voice_peak: latest.peaks.voice,
            max_measured_latency: latest.peaks.latency,
            missing_timing: latest.peaks.missing_timing,
            backing_peak: latest.peaks.backing,
            out_peak: latest.peaks.out,
            limiter_reduction_db: latest.peaks.reduction_db,
            latency_frames: latest.latency,
            measured_latency: latest.measured,
            bypass: latest.bypass,
            underruns: latest.underruns,
            non_finite: latest.non_finite,
            slots,
            backing_error: self.backing_error(latest.generation),
            ..LiveStatus::default()
        };
        self.status.clone()
    }
}

impl LiveRender {
    /// Fills the first two channels of a device callback whose buffer already holds silence.
    /// `halted` is asked before every block. `timestamp` is when the first frame plays on the
    /// capture stream's clock, and whether that is only estimated.
    pub(crate) fn render_into<T: Copy>(
        &mut self,
        out: &mut [T],
        channels: usize,
        convert: impl Fn(f32) -> T,
        halted: &dyn Fn() -> bool,
        timestamp: Option<(i64, bool)>,
    ) {
        if channels < 2 {
            return;
        }
        let playback_ns = timestamp.and_then(|(ns, estimated)| (!estimated).then_some(ns));
        let callback_frames = out.len() / channels;
        for (chunk, samples) in out.chunks_mut(BLOCK_FRAMES * channels).enumerate() {
            if halted() {
                return;
            }
            let frames = samples.len() / channels;
            let mut block = [[0.0; 2]; BLOCK_FRAMES];
            let offset = audio_offset_ns((chunk * BLOCK_FRAMES) as u64, self.rate_hz);
            self.render(
                &mut block[..frames],
                callback_frames,
                chunk == 0,
                playback_ns.map(|ns| ns.saturating_add(offset)),
            );
            for (out, frame) in samples.chunks_exact_mut(channels).zip(&block[..frames]) {
                out[0] = convert(frame[0]);
                out[1] = convert(frame[1]);
            }
        }
    }

    /// Stands in for the callback while no output runs. Nothing is sounding, so what was sent
    /// is installed without waiting for any fade, and reported.
    pub(crate) fn idle(&mut self) {
        self.take_commands();
        if self.incoming.is_some() {
            self.song_out = Ramp::at(0.0);
        }
        self.swap();
        if let Some(deck) = &mut self.deck {
            deck.render.receive();
        }
        self.publish(self.switches.talk.load(Acquire), false, None);
    }

    /// Applies queued commands in order.
    fn take_commands(&mut self) {
        self.follow_stop();
        while self.retired.slots() >= RETIRE_MARGIN {
            let play = match self.commands.peek() {
                Ok(&Op::Command(RenderCommand::Play { generation, stops })) => {
                    Some((generation, stops))
                }
                _ => None,
            };
            if let Some((generation, stops)) = play
                && self.awaits_deck(generation, stops)
            {
                self.swap();
                if self.awaits_deck(generation, stops) {
                    // It stays queued until the song it replaces has faded out.
                    break;
                }
            }
            let Ok(op) = self.commands.pop() else {
                break;
            };
            self.apply(op);
        }
    }

    /// Fills at most `BLOCK_FRAMES`. `first` marks the start of a device callback of
    /// `callback_frames`; `playback_ns` is when the block's first frame plays, if the device
    /// said so.
    fn render(
        &mut self,
        out: &mut [[f32; 2]],
        callback_frames: usize,
        first: bool,
        playback_ns: Option<i64>,
    ) {
        out.fill([0.0; 2]);
        let frames = out.len();

        self.take_commands();
        if self.retired.slots() >= RETIRE_MARGIN {
            self.swap();
        }
        let captured_ns = self.hear(frames, callback_frames, first);
        self.route_talk();
        let clock = self.clock();
        self.play_backing(out);
        self.play_voice(out, clock);

        self.limiter.process(out);
        for frame in out.iter() {
            self.peaks.out = self.peaks.out.max(frame[0].abs()).max(frame[1].abs());
        }
        self.peaks.reduction_db = self
            .peaks
            .reduction_db
            .max(self.limiter.take_reduction_db());
        let measured = self.measure(frames, callback_frames, captured_ns, playback_ns);
        self.sample += frames as u64;
        self.publish(self.talking, self.talk_held, measured);
    }

    /// Times the block's first input frame until the output block that plays it, so the racks
    /// and limiter delay it by real output time. A block with unknown or broken timing, or a
    /// change in what is heard, discards every frame still on its way and the last reading.
    fn measure(
        &mut self,
        frames: usize,
        callback_frames: usize,
        captured_ns: Option<i64>,
        playback_ns: Option<i64>,
    ) -> Option<Duration> {
        let continues = self
            .next_playback_ns
            .zip(playback_ns)
            .is_some_and(|(expected, actual)| {
                Monitor::continues(expected, actual, callback_frames, self.rate_hz)
            });
        self.next_playback_ns =
            playback_ns.map(|ns| ns.saturating_add(audio_offset_ns(frames as u64, self.rate_hz)));
        let heard = self.heard_path();
        let steady = std::mem::replace(&mut self.heard, heard) == heard;
        let (Some(captured), Some(playback), Some((_, delay))) = (captured_ns, playback_ns, heard)
        else {
            return self.discard_timing();
        };
        if !continues || !steady {
            return self.discard_timing();
        }

        if self.timed.len() < TIMED {
            self.timed.push_back((self.sample + delay as u64, captured));
        }
        let mut newest = None;
        while let Some(&(due, captured)) = self.timed.front() {
            let offset = due - self.sample;
            if offset >= frames as u64 {
                break;
            }
            self.timed.pop_front();
            let path = playback
                .saturating_add(audio_offset_ns(offset, self.rate_hz))
                .saturating_sub(captured);
            if !(1..=MAX_MIC_PATH_NS).contains(&path) {
                return self.discard_timing();
            }
            newest = newest.max(Some(Duration::from_nanos(path as u64)));
        }
        self.measured = newest.or(self.measured);
        self.measured
    }

    fn discard_timing(&mut self) -> Option<Duration> {
        self.timed.clear();
        self.measured = None;
        None
    }

    /// Whether Talk is heard and the frames its rack and the limiter delay the voice by, only
    /// while that one rack steadily plays the microphone.
    fn heard_path(&self) -> Option<(bool, usize)> {
        let full = |ramp: &Ramp| ramp.value == 1.0 && ramp.left == 0;
        if !full(&self.mic_open) {
            return None;
        }
        let rack = if self.talking {
            (full(&self.talk_out) && full(&self.talk_swap) && self.song_out.silent())
                .then(|| self.talk.talk().rack.latency_frames())?
        } else {
            let song = self.song.as_ref()?.song();
            let heard = self.incoming.is_none()
                && full(&self.song_in)
                && full(&self.song_out)
                && self.talk_out.silent()
                && !song.mix.mic_muted
                && !song.rack.failed();
            heard.then(|| song.rack.latency_frames())?
        };
        Some((self.talking, rack + self.limiter.latency()))
    }

    /// Runs the workers a manual output drives itself.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn pump_effects(&mut self) -> bool {
        let mut worked = false;
        for deck in [&mut self.deck, &mut self.next_deck].into_iter().flatten() {
            if let Some(reader) = &mut deck.manual {
                while matches!(reader.pump(), Ok(true)) {
                    worked = true;
                }
            }
        }
        if let Some(song) = &mut self.song {
            worked |= song.song_mut().rack.pump();
        }
        worked |= self.talk.talk_mut().rack.pump();
        worked
    }

    fn follow_stop(&mut self) {
        let stops = self.switches.stops();
        if stops != self.stops_seen {
            self.stops_seen = stops;
            for deck in [&mut self.deck, &mut self.next_deck].into_iter().flatten() {
                deck.render.stop();
            }
        }
    }

    fn apply(&mut self, op: Op) {
        match op {
            Op::Cue(song, deck) => {
                self.leave_deck();
                if let Some(old) = self.next_deck.take() {
                    self.retire(Retired::Deck(old));
                }
                self.next_deck = deck;
                if let Some(Incoming::Song(old)) = self.incoming.replace(Incoming::Song(song)) {
                    self.retire(Retired::Song(old));
                }
            }
            // `RenderPort::attach` sends one only for the latest cue.
            Op::Attach(deck) => {
                if let Some(old) = self.next_deck.replace(deck) {
                    self.retire(Retired::Deck(old));
                }
            }
            Op::Command(command) => match command {
                RenderCommand::Play { generation, stops } => {
                    // A Stop may have arrived since this block began.
                    self.follow_stop();
                    if stops == self.stops_seen
                        && let Some(deck) = self.current_deck(generation)
                    {
                        deck.retry();
                        deck.play();
                    }
                }
                RenderCommand::ClearSong => {
                    self.leave_deck();
                    if let Some(old) = self.next_deck.take() {
                        self.retire(Retired::Deck(old));
                    }
                    if let Some(Incoming::Song(old)) = self.incoming.replace(Incoming::Clear) {
                        self.retire(Retired::Song(old));
                    }
                }
                RenderCommand::Pause { generation } => {
                    if let Some(deck) = self.current_deck(generation) {
                        deck.pause();
                    }
                }
                RenderCommand::Seek {
                    generation,
                    frame,
                    stops,
                } => {
                    self.follow_stop();
                    if stops == self.stops_seen
                        && let Some(deck) = self.current_deck(generation)
                    {
                        deck.seek(frame);
                    }
                }
                RenderCommand::Loop { generation, frames } => {
                    if let Some(deck) = self.current_deck(generation) {
                        deck.set_loop(frames);
                    }
                }
                RenderCommand::Mix(mix) => self.set_mix(mix),
                RenderCommand::Mic(monitor) => {
                    if let Some(old) = std::mem::replace(&mut self.monitor, monitor) {
                        self.retire(Retired::Monitor(old));
                        // Off and on may both be dequeued before the next input block.
                        self.reset_input();
                    }
                }
                RenderCommand::Talk(talk) => {
                    if let Some(old) = self.next_talk.replace(talk) {
                        self.retire(Retired::Talk(old));
                    }
                }
                // `RenderPort::send` turns these into the other operations.
                RenderCommand::Cue(song) => self.retire(Retired::Song(song)),
                RenderCommand::Attach { .. } => unreachable!("converted before queuing"),
            },
        }
    }

    /// Whether a Play is for a backing that arrived but is not installed yet.
    fn awaits_deck(&self, generation: u64, stops: u64) -> bool {
        stops == self.switches.stops()
            && self
                .next_deck
                .as_ref()
                .is_some_and(|deck| deck.render.generation() == generation)
    }

    /// The deck of cue `generation`, installed or still waiting for its song.
    fn current_deck(&mut self, generation: u64) -> Option<&mut DeckRender> {
        let installed = if self.leaving {
            None
        } else {
            self.deck.as_mut()
        };
        [self.next_deck.as_mut(), installed]
            .into_iter()
            .flatten()
            .map(|deck| &mut deck.render)
            .find(|deck| deck.generation() == generation)
    }

    fn leave_deck(&mut self) {
        if let Some(deck) = &mut self.deck {
            deck.render.stop();
            self.leaving = true;
        }
    }

    fn set_mix(&mut self, mix: LiveMix) {
        if let Some(Incoming::Song(song)) = &mut self.incoming {
            let song = song.song_mut();
            if song.generation == mix.generation {
                song.mix = mix;
                song.rack.set_mix(mix.vocal());
            }
        }
        if let Some(song) = &mut self.song {
            let song = song.song_mut();
            if song.generation == mix.generation {
                song.mix = mix;
                song.rack.set_mix(mix.vocal());
                if self
                    .deck
                    .as_ref()
                    .is_some_and(|deck| deck.render.generation() == mix.generation)
                {
                    self.backing_gain.to(mix.backing_gain(), self.ramp);
                }
            }
        }
    }

    fn retire(&mut self, item: Retired) {
        // `render` leaves room before anything can retire.
        if let Err(rtrb::PushError::Full(item)) = self.retired.push(item) {
            std::mem::forget(item);
        }
    }

    /// Installs replacements whose predecessors have faded out.
    fn swap(&mut self) {
        if self.incoming.is_some() && (self.song.is_none() || self.song_out.silent()) {
            let next = match self.incoming.take() {
                Some(Incoming::Song(song)) => Some(song),
                _ => None,
            };
            if let Some(old) = std::mem::replace(&mut self.song, next) {
                self.retire(Retired::Song(old));
            }
            self.warm = self.song.as_ref().map_or(0, |song| song.latency_frames());
            self.return_delay = 0;
            self.song_in = Ramp::at(0.0);
            self.song_out = Ramp::at(if self.talking { 0.0 } else { 1.0 });
            self.flushed = true;
        }

        if self.leaving
            && self
                .deck
                .as_ref()
                .is_none_or(|deck| deck.render.state() != DeckState::Stopping)
        {
            self.leaving = false;
            if let Some(old) = self.deck.take() {
                self.retire(Retired::Deck(old));
            }
        }
        // The next deck waits for its song, whose mix sets its level.
        if self.deck.is_none()
            && let (Some(next), Some(song)) = (&self.next_deck, &self.song)
            && next.render.generation() == song.generation()
        {
            self.backing_gain = Ramp::at(song.mix().backing_gain());
            self.faulted = false;
            self.deck = self.next_deck.take();
        }

        if self.next_talk.is_some() {
            self.talk_swap.to(0.0, self.ramp);
            if self.talk_swap.silent() || self.talk_out.silent() {
                if let Some(next) = self.next_talk.take() {
                    let old = std::mem::replace(&mut self.talk, next);
                    self.retire(Retired::Talk(old));
                }
                self.talk_swap.to(1.0, self.ramp);
            }
        }
    }

    fn reset_input(&mut self) {
        self.mic_live = false;
        self.mic_open = Ramp::at(0.);
        self.heard = None;
        self.discard_timing();
        self.return_delay = 0;
        self.flushed = true;
        self.talk.talk_mut().rack.reset();
        if let Some(song) = &mut self.song {
            let rack = &mut song.song_mut().rack;
            rack.reset();
            self.warm = rack.latency_frames();
            self.song_in = Ramp::at(0.);
        }
    }

    /// Reads the microphone into `buffers.mic`, silent while it is off. Returns when the input
    /// in the first frame was captured, if the device timed it.
    fn hear(&mut self, frames: usize, callback_frames: usize, first: bool) -> Option<i64> {
        let db = f32::from_bits(self.switches.mic_gain_db.load(Relaxed));
        let db = if db.is_finite() {
            db.clamp(MIC_GAIN_DB.start, MIC_GAIN_DB.end)
        } else {
            0.0
        };
        self.pre_gain.to(linear(db), self.ramp);

        let mic = &mut self.buffers.mic[..frames];
        mic.fill([0.0; 2]);
        let mut live = false;
        let mut captured_ns = None;
        if let Some(monitor) = &mut self.monitor
            && let Some(block) = monitor.render(frames, callback_frames, first)
            && let Some(track) = block.track(0)
        {
            live = true;
            captured_ns = block.captured_ns;
            for (index, frame) in mic.iter_mut().enumerate() {
                *frame = track.input(index).0;
            }
        }
        #[cfg(test)]
        if let Some(level) = self.test_mic {
            live = true;
            captured_ns = None;
            mic.fill([level; 2]);
        }
        if self.monitor.is_some() || live {
            self.mic_live = true;
            self.mic_open.to(1.0, self.ramp);
        } else if self.mic_live {
            self.reset_input();
        }
        for frame in &mut self.buffers.mic[..frames] {
            let gain = self.pre_gain.next() * self.mic_open.next();
            *frame = clean(*frame, &mut self.non_finite).map(|sample| sample * gain);
            self.peaks.mic = self.peaks.mic.max(frame[0].abs()).max(frame[1].abs());
        }
        captured_ns
    }

    fn route_talk(&mut self) {
        let asked = self.switches.talk.load(Acquire);
        let usable = self.incoming.is_none()
            && self
                .song
                .as_ref()
                .is_none_or(|song| self.warm == 0 && !song.song().rack.failed());
        if !asked
            && self.talking
            && usable
            && self.mic_live
            && let Some(song) = &self.song
            && !song.mix().mic_muted
        {
            if self.flushed && song.latency_frames() != 0 {
                self.return_delay = song.latency_frames();
                self.flushed = false;
                self.song_in = Ramp::at(1.);
            }
            if self.return_delay > 0 {
                self.talk_held = false;
                return;
            }
        }
        self.return_delay = 0;
        self.talking = asked || (self.talking && !usable);
        self.talk_held = self.talking && !asked;
        self.talk_out
            .to(if self.talking { 1.0 } else { 0.0 }, self.ramp);
        let replaced = self.incoming.is_some();
        self.song_out
            .to(if self.talking || replaced { 0.0 } else { 1.0 }, self.ramp);
        self.song_in.to(
            if self.talking || replaced || self.warm != 0 {
                0.0
            } else {
                1.0
            },
            self.ramp,
        );
        if !self.talking {
            self.flushed = false;
        } else if !self.flushed && self.song_out.silent() {
            // Delay lines and tails from before the talk must not return after it.
            if let Some(song) = &mut self.song {
                let rack = &mut song.song_mut().rack;
                rack.reset();
                self.warm = rack.latency_frames();
                self.song_in = Ramp::at(0.0);
            }
            self.flushed = true;
        }
    }

    /// The song position of this block, for effects that follow the beat.
    fn clock(&self) -> TransportClock {
        let mut clock = TransportClock {
            sample: self.sample,
            timeline: 0,
            rate_hz: self.rate_hz,
            moving: false,
            recording: false,
            cycle: None,
        };
        if let Some(song) = &self.song {
            let grid = &song.song().grid;
            clock.timeline = grid.timeline(0);
            if let Some(deck) = &self.deck
                && deck.render.generation() == song.generation()
            {
                clock.timeline = grid.timeline(deck.render.position());
                clock.moving = deck.render.state() == DeckState::Playing;
                clock.cycle = deck
                    .render
                    .loop_range()
                    .map(|range| [grid.timeline(range.start), grid.timeline(range.end)]);
            }
        }
        clock
    }

    fn play_backing(&mut self, out: &mut [[f32; 2]]) {
        let Some(deck) = &mut self.deck else {
            return;
        };
        // Contiguous runs of source frames as (output index, source frame, length); a block
        // holds at most one loop wrap.
        let mut runs = [(0, 0, 0); 2];
        let mut used = 0;
        deck.render.render(out, |index, frame| {
            if used != 0 {
                let (at, start, len) = &mut runs[used - 1];
                if *at + *len == index && *start + *len as u64 == frame {
                    *len += 1;
                    return;
                }
            }
            if used < runs.len() {
                runs[used] = (index, frame, 1);
                used += 1;
            }
        });
        deck.render.take_ended();
        let fault = matches!(deck.render.state(), DeckState::Fault(DeckFault::Underrun));
        if fault && !self.faulted {
            self.underruns += 1;
        }
        self.faulted = fault;
        for frame in out.iter_mut() {
            let gain = self.backing_gain.next();
            *frame = clean(*frame, &mut self.non_finite).map(|sample| sample * gain);
            self.peaks.backing = self.peaks.backing.max(frame[0].abs()).max(frame[1].abs());
        }

        let Some(song) = &mut self.song else {
            return;
        };
        let song = song.song_mut();
        if song.generation != deck.render.generation() {
            return;
        }
        let enabled = song.mix.click && song.grid.is_synced();
        if used == 0 {
            song.grid.click(deck.render.position(), out.len(), false);
        }
        for &(at, start, len) in &runs[..used] {
            if let Some(click) = song.grid.click(start, len, enabled) {
                for (frame, &sample) in out[at..at + len].iter_mut().zip(click) {
                    frame[0] += sample;
                    frame[1] += sample;
                }
            }
        }
    }

    fn play_voice(&mut self, out: &mut [[f32; 2]], clock: TransportClock) {
        let frames = out.len();
        let Buffers { mic, voice, talk } = &mut *self.buffers;
        let mic = &mic[..frames];

        if let Some(song) = &mut self.song {
            let voice = &mut voice[..frames];
            voice.copy_from_slice(mic);
            self.song_in.apply(voice);
            song.song_mut().rack.process(clock, voice);
            self.non_finite += song.song_mut().rack.take_non_finite();
            self.warm = self.warm.saturating_sub(frames);
            self.return_delay = self.return_delay.saturating_sub(frames);
            for (out, &frame) in out.iter_mut().zip(voice.iter()) {
                let gain = self.song_out.next();
                let [left, right] = clean(frame, &mut self.non_finite).map(|v| v * gain);
                self.peaks.voice = self.peaks.voice.max(left.abs()).max(right.abs());
                *out = [out[0] + left, out[1] + right];
            }
        }

        let talk = &mut talk[..frames];
        talk.copy_from_slice(mic);
        self.talk.talk_mut().rack.process(
            TransportClock {
                timeline: 0,
                moving: false,
                cycle: None,
                ..clock
            },
            talk,
        );
        for (out, &frame) in out.iter_mut().zip(talk.iter()) {
            let gain = self.talk_out.next() * self.talk_swap.next();
            let frame = clean(frame, &mut self.non_finite);
            *out = [out[0] + frame[0] * gain, out[1] + frame[1] * gain];
        }
    }

    fn publish(&mut self, talk: bool, talk_held: bool, measured: Option<Duration>) {
        self.peaks.latency = self.peaks.latency.max(measured);
        self.peaks.missing_timing |= measured.is_none();
        if self.snapshots.is_full() {
            return;
        }
        let song = self.song.as_ref().map(|song| song.song());
        let deck = self.deck.as_ref().map(|deck| &deck.render);
        let state = match deck {
            None => LivePlayback::Empty,
            Some(_) if self.leaving => LivePlayback::Stopping,
            Some(deck) => match deck.state() {
                DeckState::Ready if !deck.prepared() => LivePlayback::Empty,
                DeckState::Ready => LivePlayback::Ready,
                DeckState::Playing => LivePlayback::Playing,
                DeckState::Paused => LivePlayback::Paused,
                DeckState::Stopping => LivePlayback::Stopping,
                DeckState::Fault(DeckFault::Underrun) => {
                    LivePlayback::Fault(LiveDeckFault::Underrun)
                }
                DeckState::Fault(DeckFault::Read) => LivePlayback::Fault(LiveDeckFault::Read),
            },
        };
        // Checked above, and this is the only producer.
        self.snapshots
            .push(Snapshot {
                pitch: song.map_or(PitchStatus::Off, |song| {
                    let status = song.rack.pitch_status();
                    if song.rack.failed() {
                        PitchStatus::Unavailable
                    } else if talk
                        || !self.mic_live
                        || self.incoming.is_some()
                        || self.warm != 0
                        || song.mix.mic_muted
                        || !song.mix.fx
                    {
                        status.without_input()
                    } else {
                        status
                    }
                }),
                song: song.map(|song| song.id),
                generation: song.map_or(0, |song| song.generation),
                state,
                position: deck.map_or(0, DeckRender::position),
                duration: deck.map_or(0, DeckRender::frames),
                looping: deck
                    .and_then(DeckRender::loop_range)
                    .map(|range| [range.start, range.end]),
                talk,
                talk_held,
                fx: song.is_none_or(|song| song.mix.fx),
                // Talk replaces the song's voice path, scene mute included.
                mic_muted: !talk && song.is_some_and(|song| song.mix.mic_muted),
                vocal_failed: song.is_some_and(|song| song.rack.failed()),
                peaks: std::mem::take(&mut self.peaks),
                latency: self.limiter.latency()
                    + if talk {
                        self.talk.talk().rack.latency_frames()
                    } else {
                        song.map_or(0, |song| song.rack.latency_frames())
                    },
                measured,
                bypass: song.map_or(0, |song| song.mix.bypass),
                underruns: self.underruns,
                non_finite: self.non_finite,
            })
            .ok();
    }
}

fn clean(frame: [f32; 2], count: &mut u64) -> [f32; 2] {
    if frame[0].is_finite() && frame[1].is_finite() {
        frame
    } else {
        *count += 1;
        [0.0; 2]
    }
}

fn linear(db: f32) -> f32 {
    10.0f32.powf(db / 20.0)
}

#[cfg(test)]
mod tests;
