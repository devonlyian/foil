//! Live owns the monitored output exclusively: the arrangement stays stopped where it was while
//! one [`LiveRender`] plays through the same device path and takes a single microphone route.

use std::{
    collections::VecDeque,
    ops::Range,
    sync::{
        Arc, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicBool, AtomicU64, fence},
    },
};

use foil_project::{
    session::{
        ChannelId,
        live::{MAX_GAIN_DB, MAX_SEND_DB, MIN_GAIN_DB},
        routing::SEND_SILENCE_DB,
    },
    time::Time,
};
use rtrb::RingBuffer;

use super::*;
#[path = "performance/load.rs"]
mod load;
#[path = "performance/pitch_words.rs"]
mod pitch_words;
use crate::live::{CheckLength, LiveHealth, Observation};
use crate::recording::CaptureSignals;
use crate::{
    BufferChoice, InputChoice, InputRoute, InputSetup, TrackInput,
    live::{
        LiveAudioError, LiveMix, LiveRender, LiveStatus, LiveSwitches, PreparedBacking,
        PreparedSong, PreparedTalk, RenderCommand, RenderPort,
    },
    recording::{DenseRoute, Monitor, MonitorMask},
};

/// Commands the control thread has not taken yet. Stop, Mic off and Talk never wait here.
const LIVE_COMMANDS: usize = 16;

pub enum LiveCommand {
    Cue(Box<PreparedSong>),
    AttachBacking {
        generation: u64,
        backing: Box<PreparedBacking>,
    },
    ClearSong,
    Play,
    Pause,
    Stop,
    Seek(Time),
    Loop(Option<Range<Time>>),
    Mix(LiveMix),
    SetMic(Option<(InputChoice, InputRoute)>),
    ReplaceTalk(Box<PreparedTalk>),
    /// Observe the active monitor path without changing transport or opening devices.
    Soundcheck(Option<CheckLength>),
}

/// A command with the Stop and Mic off counts at the time it was submitted, so a later
/// Stop or Mic off cannot be undone by a request still in the queue.
struct Queued {
    stops: u64,
    mics: u64,
    command: LiveCommand,
}

/// What one Live session shares between its handle, the control thread and the callback.
/// Once dead it never plays again, whatever happens to the Panic latch.
pub(super) struct LivePort {
    output: OutputChoice,
    quantum: usize,
    switches: Arc<LiveSwitches>,
    queue: Mutex<VecDeque<Queued>>,
    /// Replaced rather than queued, so a full queue cannot leave a cue at other levels than
    /// asked.
    mix: MixCell,
    talk: Mutex<Option<PreparedTalk>>,
    mics: AtomicU64,
    mask: Arc<MonitorMask>,
    underruns: Arc<AtomicU64>,
    load: load::Load,
    /// A result is valid only for the mix, mic gain and voice path that were checked.
    setup_revision: AtomicU64,
    dead: AtomicBool,
}

impl LivePort {
    pub(super) fn kill(&self) {
        self.dead.store(true, SeqCst);
        self.mask.set([0; 2]);
        self.switches.stop();
    }

    fn is_dead(&self) -> bool {
        self.dead.load(SeqCst)
    }

    /// The queue, unless the other side holds it this instant.
    fn queue(&self) -> Option<MutexGuard<'_, VecDeque<Queued>>> {
        match self.queue.try_lock() {
            Ok(queue) => Some(queue),
            Err(TryLockError::Poisoned(err)) => Some(err.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    fn take(&self) -> Option<Queued> {
        self.queue()?.pop_front()
    }
}

/// The newest levels, from the one sender to the control thread. Neither side ever waits.
#[derive(Default)]
struct MixCell {
    /// Odd while being written; zero before the first write.
    version: AtomicU64,
    words: [AtomicU64; 4],
    /// Published under the same version, so a scene never arrives in halves.
    pitch: [AtomicU64; pitch_words::PITCH_WORDS],
}

impl MixCell {
    /// Only [`LiveHandle`] writes.
    fn write(&self, mix: &LiveMix) {
        let pair = |low: f32, high: f32| u64::from(low.to_bits()) | u64::from(high.to_bits()) << 32;
        let switches = u64::from(mix.mic_muted)
            | u64::from(mix.backing_muted) << 1
            | u64::from(mix.fx) << 2
            | u64::from(mix.click) << 3
            | u64::from(mix.bypass) << 8;
        let words = [
            mix.generation,
            pair(mix.mic_db, mix.backing_db),
            pair(mix.reverb_send_db, mix.delay_send_db),
            switches,
        ];
        let pitch = pitch_words::encode(&mix.pitch);
        let version = self.version.load(Relaxed);
        self.version.store(version + 1, Relaxed);
        fence(Release);
        for (slot, word) in self.words.iter().zip(words) {
            slot.store(word, Relaxed);
        }
        for (slot, word) in self.pitch.iter().zip(pitch) {
            slot.store(word, Relaxed);
        }
        self.version.store(version + 2, Release);
    }

    /// Levels newer than `seen`. None during a write; the writer wakes the reader afterwards.
    fn read(&self, seen: &mut u64) -> Option<LiveMix> {
        let version = self.version.load(Acquire);
        if version == *seen || version % 2 != 0 {
            return None;
        }
        let [generation, gains, sends, switches] =
            std::array::from_fn(|index| self.words[index].load(Relaxed));
        let pitch = std::array::from_fn(|index| self.pitch[index].load(Relaxed));
        fence(Acquire);
        if self.version.load(Relaxed) != version {
            return None;
        }
        *seen = version;
        let low = |word: u64| f32::from_bits(word as u32);
        let high = |word: u64| f32::from_bits((word >> 32) as u32);
        let on = |bit: u32| switches & 1 << bit != 0;
        Some(LiveMix {
            generation,
            mic_db: low(gains),
            mic_muted: on(0),
            backing_db: high(gains),
            backing_muted: on(1),
            reverb_send_db: low(sends),
            delay_send_db: high(sends),
            bypass: (switches >> 8) as u8,
            fx: on(2),
            click: on(3),
            pitch: pitch_words::decode(pitch)?,
        })
    }
}

/// The only command sender of one Live session. No method blocks on audio.
pub struct LiveHandle {
    port: Arc<LivePort>,
    mailbox: Arc<Mailbox<Request>>,
    /// The generation of the newest Cue taken.
    cued: Option<u64>,
}

impl LiveHandle {
    /// False forever after Panic, output loss or leaving Live. Enter Live again.
    pub fn is_alive(&self) -> bool {
        !self.port.is_dead()
    }

    /// A Cue must have a newer generation than every Cue taken before it. Stop, Mic off and
    /// Mix are never refused for a busy queue.
    pub fn submit(&mut self, command: LiveCommand) -> Result<(), LiveAudioError> {
        let port = &self.port;
        if port.is_dead() {
            return Err(LiveAudioError::Message(
                "The Live output closed. Start it again.".into(),
            ));
        }
        let mut cue = None;
        match &command {
            LiveCommand::Cue(song) => {
                if song.rate_hz() != port.output.rate_hz
                    || song.quantum() != port.quantum
                    || self.cued.is_some_and(|cued| song.generation() <= cued)
                {
                    return Err(LiveAudioError::Invalid);
                }
                cue = Some(song.generation());
            }
            LiveCommand::ReplaceTalk(talk)
                if talk.rate_hz() != port.output.rate_hz || talk.quantum() != port.quantum =>
            {
                return Err(LiveAudioError::Invalid);
            }
            LiveCommand::Mix(mix) => {
                if !valid_mix(mix) {
                    return Err(LiveAudioError::Invalid);
                }
                // Levels of a superseded cue must not replace those still waiting for a newer one.
                if self.cued.is_none_or(|cued| mix.generation >= cued) {
                    port.mix.write(mix);
                    port.setup_revision.fetch_add(1, Release);
                    self.mailbox.wake();
                }
                return Ok(());
            }
            LiveCommand::Stop => {
                port.switches.stop();
                self.mailbox.wake();
                return Ok(());
            }
            LiveCommand::SetMic(None) => {
                port.mics.fetch_add(1, SeqCst);
                port.mask.set([0; 2]);
                self.mailbox.wake();
                return Ok(());
            }
            _ => {}
        }
        let Some(mut queue) = port.queue().filter(|queue| queue.len() < LIVE_COMMANDS) else {
            return Err(LiveAudioError::Message(
                "Live audio is busy. Try again.".into(),
            ));
        };
        queue.push_back(Queued {
            stops: port.switches.stops(),
            mics: port.mics.load(SeqCst),
            command,
        });
        drop(queue);
        self.cued = cue.or(self.cued);
        self.mailbox.wake();
        Ok(())
    }

    pub fn set_talk(&self, on: bool) {
        self.port.switches.set_talk(on);
        self.port.setup_revision.fetch_add(1, Release);
        self.mailbox.wake();
    }

    /// Microphone gain before the racks. It belongs to the session, not to a song.
    pub fn set_mic_gain(&self, db: f32) {
        self.port.switches.set_mic_gain(db);
        self.port.setup_revision.fetch_add(1, Release);
    }
}

/// The same bounds a saved scene has; NaN is outside every range.
fn valid_mix(mix: &LiveMix) -> bool {
    let gain = |db: f32| (MIN_GAIN_DB..=MAX_GAIN_DB).contains(&db);
    let send = |db: f32| db == SEND_SILENCE_DB || (MIN_GAIN_DB..=MAX_SEND_DB).contains(&db);
    gain(mix.mic_db)
        && gain(mix.backing_db)
        && send(mix.reverb_send_db)
        && send(mix.delay_send_db)
        && mix.pitch.validate().is_ok()
}

/// The callback's half. It lives inside the output stream's [`Renderer`].
pub(crate) struct LiveSink {
    render: Box<LiveRender>,
    port: Arc<LivePort>,
    origin: Instant,
    average: load::Average,
}

impl LiveSink {
    pub(crate) fn clock_origin(&self) -> Instant {
        self.origin
    }

    /// `out` already holds `silence`.
    pub(crate) fn render_into<T: Copy>(
        &mut self,
        out: &mut [T],
        channels: usize,
        silence: T,
        convert: impl Fn(f32) -> T,
        signals: &Signals,
        timestamp: Option<(i64, bool)>,
    ) {
        let start = Instant::now();
        let port = &self.port;
        let halted =
            || signals.panic.load(Acquire) || signals.shutdown.load(Acquire) || port.is_dead();
        self.render
            .render_into(out, channels, convert, &halted, timestamp);
        port.load.record(
            &mut self.average,
            out.len() / channels,
            port.quantum,
            port.output.rate_hz,
            start.elapsed(),
        );
        if halted() {
            out.fill(silence);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn pump_effects(&mut self) -> bool {
        self.render.pump_effects()
    }
}

/// The control thread's half.
pub(super) struct LiveControl {
    port: Arc<LivePort>,
    /// Until the first Play or Mic on opens the output.
    render: Option<Box<LiveRender>>,
    link: RenderPort,
    /// Commands the callback queue had no room for, in order.
    outbox: VecDeque<RenderCommand>,
    song: Option<u64>,
    /// Levels read for a cue that has not been processed yet.
    mix: Option<LiveMix>,
    mix_seen: u64,
    mics: u64,
    mic: Option<InputRoute>,
    warn_until_frame: u64,
    closed: bool,
    origin: Instant,
    capture: Option<Arc<CaptureSignals>>,
    discarded: u64,
    input_xruns_at_entry: u64,
    health: LiveHealth,
    check: Option<Observation>,
}

impl LiveControl {
    /// The latest callback state with what only the control thread knows.
    fn status(&mut self) -> LiveStatus {
        let mut status = self.link.poll();
        status.input_route = self.mic;
        status.mic_on = self.mic.is_some();
        if !status.mic_on {
            status.pitch = status.pitch.without_input();
        }
        if self.mic.is_none() {
            status.measured_latency = None;
            status.max_measured_latency = None;
        }
        status
    }

    /// A new selection supersedes everything still waiting for the previous one.
    fn supersede(&mut self) {
        self.outbox
            .retain(|command| matches!(command, RenderCommand::Talk(_) | RenderCommand::Mic(_)));
    }

    fn flush(&mut self) {
        while let Some(command) = self.outbox.pop_front() {
            if let Err(command) = self.link.send(command) {
                self.outbox.push_front(command);
                break;
            }
            self.idle();
        }
    }

    /// Until the output opens, commands are applied here, so the status shows them.
    fn idle(&mut self) {
        if let Some(render) = &mut self.render {
            render.idle();
            self.link.poll();
        }
    }

    /// Sends the levels waiting for the current cue. Call only with an empty outbox, so a slow
    /// callback cannot pile them up.
    fn send_mix(&mut self) {
        if let Some(mix) = self.port.mix.read(&mut self.mix_seen) {
            self.mix = Some(mix);
        }
        let song = self.song;
        if let Some(mix) = self.mix.take_if(|mix| Some(mix.generation) == song) {
            self.outbox.push_back(RenderCommand::Mix(mix));
            self.flush();
        }
    }

    fn drop_mic(&mut self) {
        self.port.mask.set([0; 2]);
        if let Some(capture) = self.capture.take() {
            self.discarded += capture.monitor_dropped_frames();
        }
        if self.mic.take().is_some() {
            // A close/reopen (including changing channels) can finish within one poll.
            self.port.setup_revision.fetch_add(1, Release);
            self.outbox
                .retain(|command| !matches!(command, RenderCommand::Mic(_)));
            self.outbox.push_back(RenderCommand::Mic(None));
        }
    }
}

impl AudioEngine {
    /// Takes the output for Live. No device is opened until Play or Mic on.
    pub fn enter_live(
        &mut self,
        output: OutputChoice,
        talk: PreparedTalk,
    ) -> Result<LiveHandle, LiveAudioError> {
        let refuse = |reason: &str| Err(LiveAudioError::Message(reason.into()));
        let signals = &self.client.signals;
        let request = &self.client.request;
        if request.live.as_ref().is_some_and(|port| !port.is_dead()) {
            return refuse("Live is already active.");
        }
        if signals.shutdown.load(Acquire) {
            return refuse("The audio output is closing.");
        }
        if signals.panic.load(Acquire) {
            return refuse("Resume the output after Panic first.");
        }
        if self.client.is_playing() {
            return refuse("Stop playback before starting Live.");
        }
        if request.recording.is_some() {
            return refuse("Finish recording before starting Live.");
        }
        if request.audition.is_some() {
            return refuse("Close the comparison before starting Live.");
        }
        if request.effective_midi().is_some_and(|route| route.monitor) {
            return refuse("Turn off live MIDI input before starting Live.");
        }
        let latest = self
            .client
            .latest
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if signals.monitor_mask.load() != [0; 2] || latest.monitoring {
            return refuse("Turn off input monitoring before starting Live.");
        }
        if request.preview.as_ref().is_some_and(|preview| {
            preview.playing && preview.generation == signals.preview.generation()
        }) && latest.preview.as_ref().is_none_or(PreviewStatus::is_active)
        {
            return refuse("Stop the preview before starting Live.");
        }
        if latest.effect_slots.iter().any(|slot| slot.editor_open)
            || request.plan.as_ref().is_some_and(|plan| {
                !plan
                    .editor
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .pending
                    .is_empty()
            })
        {
            return refuse("Close the plug-in windows before starting Live.");
        }
        let config = resolve_output(&latest.catalog, &output)
            .map_err(|error| LiveAudioError::Message(error.to_string()))?;
        drop(latest);
        let BufferChoice::Fixed(quantum @ (32 | 64 | 128 | 256)) = config.choice.buffer else {
            return refuse("Choose a 32, 64, 128 or 256 frame output buffer for Live.");
        };
        let rate_hz = config.choice.rate_hz;
        let quantum = quantum as usize;
        if !matches!(rate_hz, 44_100 | 48_000)
            || talk.rate_hz() != rate_hz
            || talk.quantum() != quantum
        {
            return Err(LiveAudioError::Invalid);
        }
        let port = Arc::new(LivePort {
            output: config.choice,
            quantum,
            switches: Arc::default(),
            queue: Mutex::new(VecDeque::with_capacity(LIVE_COMMANDS)),
            mix: MixCell::default(),
            talk: Mutex::new(Some(talk)),
            mics: AtomicU64::new(0),
            mask: Arc::default(),
            underruns: Arc::default(),
            load: load::Load::default(),
            setup_revision: AtomicU64::new(0),
            dead: AtomicBool::new(false),
        });
        self.client.cancel_preview();
        let anchor = self.client.close_at_position();
        self.client.request.live = Some(Arc::clone(&port));
        self.client.change(anchor, false);
        self.publish();
        Ok(LiveHandle {
            port,
            mailbox: Arc::clone(&self.mailbox),
            cued: None,
        })
    }

    /// Closes the Live streams and returns the arrangement stopped where it was.
    pub fn leave_live(&mut self) {
        let Some(port) = self.client.request.live.take() else {
            return;
        };
        port.kill();
        let anchor = self.client.close_at_position();
        self.client.change(anchor, false);
        self.publish();
    }

    /// Arrangement, preview, recording and device entry points are closed while Live owns output.
    pub(super) fn require_no_live(&self) -> Result<(), AudioError> {
        if self.client.request.live.is_some() {
            return Err(AudioError::Plan(
                "Leave Live before changing the project audio.",
            ));
        }
        Ok(())
    }
}

impl<B: OutputBackend + InputBackend> Control<B> {
    pub(super) fn start_device(
        &mut self,
        config: &OutputConfig,
        renderer: Renderer,
    ) -> Result<DeviceStream<B::Stream>, String> {
        self.backend.start(config, renderer).map_err(|error| {
            self.midi.close_output();
            format!("Could not start the selected audio output: {error}. Retry or select another output.")
        })
    }

    pub(super) fn apply_live(&mut self, request: &Request, port: &Arc<LivePort>) {
        if self
            .live
            .as_ref()
            .is_none_or(|live| !Arc::ptr_eq(&live.port, port))
        {
            self.begin_live(port);
        }
        self.epoch = Some(request.epoch);
        self.status.epoch = request.epoch;
        self.apply_input_refresh(request);
        let Some(mut live) = self.live.take() else {
            return;
        };
        if port.is_dead() || self.signals.panic.load(Acquire) {
            self.close_live(&mut live, None);
        } else {
            self.run_live(request, &mut live);
        }
        self.live = Some(live);
    }

    fn begin_live(&mut self, port: &Arc<LivePort>) {
        self.end_live();
        self.preparing = None;
        self.pending_effects = None;
        self.idle_effects = None;
        self.loaded = None;
        self.close_stream();
        self.close_input();
        self.status.state = PlaybackState::Stopped;
        self.status.last_error = None;
        self.status.input_last_error = None;
        self.status.selected_input = None;
        self.status.preview = None;
        let Some(talk) = port
            .talk
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take()
        else {
            return;
        };
        let (render, link) = LiveRender::new(port.output.rate_hz, talk, Arc::clone(&port.switches));
        self.live = Some(LiveControl {
            port: Arc::clone(port),
            render: Some(Box::new(render)),
            link,
            outbox: VecDeque::new(),
            song: None,
            mix: None,
            mix_seen: 0,
            mics: 0,
            mic: None,
            warn_until_frame: 0,
            closed: false,
            origin: self.backend.now(),
            capture: None,
            discarded: 0,
            input_xruns_at_entry: self.input_xruns_closed,
            health: LiveHealth::default(),
            check: None,
        });
    }

    /// Returns the engine to the arrangement. Nothing restarts or reconnects by itself.
    pub(super) fn end_live(&mut self) {
        let Some(mut live) = self.live.take() else {
            return;
        };
        self.close_live(&mut live, None);
        self.status.live = None;
        self.status.last_error = None;
        self.status.input_last_error = None;
        self.status.selected_input = None;
        self.epoch = None;
    }

    /// Ends the session for good. The handle stays invalid and the app enters Live again.
    fn close_live(&mut self, live: &mut LiveControl, error: Option<Arc<str>>) {
        if std::mem::replace(&mut live.closed, true) {
            return;
        }
        live.port.kill();
        self.close_input();
        self.close_stream();
        live.render = None;
        live.mic = None;
        live.outbox.clear();
        while live.port.take().is_some() {}
        let mut status = live.status();
        // Nothing plays any more, whatever the last rendered block reported.
        status.state = Default::default();
        status.error = error.clone();
        self.status.last_error = error;
        self.status.live = Some(status);
    }

    fn run_live(&mut self, request: &Request, live: &mut LiveControl) {
        let mics = live.port.mics.load(SeqCst);
        if std::mem::replace(&mut live.mics, mics) != mics {
            self.close_input();
            live.drop_mic();
        }
        let rate_hz = live.port.output.rate_hz;
        let frame = |at: Time| frame_at(at.ticks(), rate_hz);
        live.flush();
        // While the callback queue is full, commands stay in the bounded port queue.
        while !live.closed && live.outbox.is_empty() {
            let queued = live.port.take();
            // Read after taking, so levels submitted before the command go ahead of it.
            live.send_mix();
            let Some(queued) = queued else {
                break;
            };
            let command = match queued.command {
                LiveCommand::Cue(song) => {
                    live.song = Some(song.generation());
                    live.supersede();
                    Some(RenderCommand::Cue(song))
                }
                LiveCommand::AttachBacking {
                    generation,
                    backing,
                } => Some(RenderCommand::Attach {
                    generation,
                    backing,
                }),
                LiveCommand::ClearSong => {
                    live.song = None;
                    live.supersede();
                    Some(RenderCommand::ClearSong)
                }
                LiveCommand::Play => live
                    .song
                    // A cancelled Play opens no device.
                    .filter(|_| queued.stops == live.port.switches.stops())
                    .filter(|_| self.open_live_output(request, live))
                    .map(|generation| RenderCommand::Play {
                        generation,
                        stops: queued.stops,
                    }),
                LiveCommand::Pause => live
                    .song
                    .map(|generation| RenderCommand::Pause { generation }),
                LiveCommand::Seek(at) => live.song.map(|generation| RenderCommand::Seek {
                    generation,
                    frame: frame(at),
                    stops: queued.stops,
                }),
                LiveCommand::Loop(range) => live.song.map(|generation| RenderCommand::Loop {
                    generation,
                    frames: range.map(|range| frame(range.start)..frame(range.end)),
                }),
                LiveCommand::ReplaceTalk(talk) => Some(RenderCommand::Talk(talk)),
                LiveCommand::Soundcheck(length) => {
                    live.check = length
                        .zip(self.status.live.as_ref())
                        .map(|(length, status)| {
                            Observation::start(
                                length,
                                status,
                                live.port.setup_revision.load(Acquire),
                            )
                        });
                    None
                }
                LiveCommand::SetMic(Some((choice, route))) => {
                    if queued.mics == live.port.mics.load(SeqCst) {
                        self.open_live_mic(request, live, choice, route, queued.mics);
                    }
                    None
                }
                // Applied by the handle, without waiting in the queue.
                LiveCommand::Mix(_) | LiveCommand::Stop | LiveCommand::SetMic(None) => None,
            };
            if let Some(command) = command {
                live.outbox.push_back(command);
                live.flush();
            }
        }
    }

    /// Opens the chosen output once. Live never falls back to another device.
    fn open_live_output(&mut self, request: &Request, live: &mut LiveControl) -> bool {
        if self.active.is_some() {
            return true;
        }
        let Some(render) = live.render.take() else {
            return false;
        };
        let opened = resolve_output(&self.status.catalog, &live.port.output)
            .map_err(|error| error.to_string())
            .and_then(|config| {
                let (_, render_pipe) = pipes();
                let (meter_tx, meters) = RingBuffer::new(METER_CAPACITY);
                let mut renderer = Renderer::new(
                    render_pipe,
                    meter_tx,
                    Arc::clone(&self.signals),
                    config.choice.rate_hz,
                );
                renderer.set_live(LiveSink {
                    render,
                    port: Arc::clone(&live.port),
                    origin: live.origin,
                    average: load::Average::default(),
                });
                let (preview, _) = PreviewDisk::new(self.backend.manual_recording());
                let device = self.start_device(&config, renderer)?;
                self.status.selected = Some(config.choice.clone());
                self.active = Some(ActiveStream {
                    device,
                    arrangement: None,
                    config,
                    meters,
                    heartbeat: Heartbeat::new(self.backend.now()),
                    preview,
                    monitoring: request.monitoring,
                });
                Ok(())
            });
        match opened {
            Ok(()) => true,
            Err(error) => {
                self.close_live(live, Some(error.into()));
                false
            }
        }
    }

    /// One local monitoring route with no recording queue. A failure leaves the backing alone.
    fn open_live_mic(
        &mut self,
        request: &Request,
        live: &mut LiveControl,
        choice: InputChoice,
        route: InputRoute,
        mics: u64,
    ) {
        self.close_input();
        live.drop_mic();
        self.status.input_last_error = None;
        self.status.selected_input = Some(choice.clone());
        if !self.open_live_output(request, live) {
            return;
        }
        let rate_hz = live.port.output.rate_hz;
        let opened = (|| -> Result<Monitor, AudioError> {
            let config = crate::resolve_input(&self.status.input_catalog, &choice, rate_hz)?;
            route.validate(config.choice().channels())?;
            let setup = InputSetup::new(
                choice,
                vec![TrackInput::new(ChannelId::Vocal, route, false, true)],
                0,
            );
            let (capture, mut pipes) = Capture::new(&config, &setup, false, live.origin)?;
            let telemetry = Arc::clone(capture.telemetry());
            let mut routes = [None; MAX_TRACKS];
            routes[0] = DenseRoute::resolve(route, &pipes);
            let monitor = Monitor::new(
                pipes
                    .monitor
                    .take()
                    .expect("a monitored route creates a queue"),
                telemetry,
                Arc::clone(&live.port.underruns),
                Arc::clone(&live.port.mask),
                routes,
                (pipes.channels.len(), config.rate_hz()),
            );
            self.start_input(&config, capture)?;
            live.capture = Some(pipes.signals);
            Ok(monitor)
        })();
        match opened {
            Ok(monitor) => {
                live.mic = Some(route);
                live.port.mask.set([1, 0]);
                // Mic off may have arrived while the device was opening.
                if live.port.mics.load(SeqCst) != mics {
                    self.close_input();
                    live.drop_mic();
                } else {
                    live.outbox
                        .push_back(RenderCommand::Mic(Some(Box::new(monitor))));
                }
            }
            Err(error) => self.report_input_error(&error.to_string()),
        }
    }

    pub(super) fn observe_live(&mut self) {
        let Some(mut live) = self.live.take() else {
            return;
        };
        self.status.panic_latched = self.signals.panic.load(Acquire);
        if self.status.panic_latched || live.port.is_dead() {
            self.close_live(&mut live, None);
        }
        if !live.closed {
            self.observe_input();
            if live.mic.is_some() && self.active_input.is_none() {
                // The input was lost. It reconnects only when the user turns it on again.
                live.drop_mic();
            }
            if let Some(active) = &mut self.active {
                let telemetry = &active.device.telemetry;
                let timeout = self.backend.watches_heartbeat()
                    && active
                        .heartbeat
                        .timed_out(self.backend.now(), telemetry, true);
                // Only the running stream can report its device gone. A device list may fail,
                // come up short or omit a device that is still playing.
                let fault = telemetry.fault().or(timeout.then_some(
                    "The audio output stopped responding. Retry or select another output.",
                ));
                if let Some(fault) = fault {
                    self.close_live(&mut live, Some(fault.into()));
                }
            }
        }
        if !live.closed {
            live.flush();
            // Talk may have been switched while no output runs.
            live.idle();
            let mut status = live.status();
            if let Some(active) = &self.active {
                let telemetry = &active.device.telemetry;
                status.output = Some(active.config.clone());
                status.output_block_frames = telemetry.frames();
                status.output_latency = telemetry
                    .latency()
                    .filter(|_| !telemetry.timing_estimated());
                status.xruns = telemetry.xruns.load(Relaxed);
            }
            status.input = self.status.actual_input.clone();
            status.input_block_frames = self.status.observed_input_block_frames;
            status.input_latency = self
                .status
                .input_latency
                .filter(|_| !self.status.input_timing_estimated);
            status.input_xruns = self
                .status
                .input_xruns
                .saturating_sub(live.input_xruns_at_entry);
            status.input_error = self.status.input_last_error.clone();
            let peak = live
                .port
                .load
                .read(live.port.output.rate_hz, &mut live.health);
            live.health.monitor_underruns = live.port.underruns.load(Relaxed);
            live.health.discarded_input_frames = live.discarded
                + live
                    .capture
                    .as_ref()
                    .map_or(0, |c| c.monitor_dropped_frames());
            status.health = live.health;
            if let Some(previous) = &self.status.live {
                status.note_interruptions(previous, &mut live.warn_until_frame);
            }
            status.health.check = live
                .check
                .as_mut()
                .map(|check| check.observe(&status, peak, live.port.setup_revision.load(Acquire)));
            self.status.live = Some(status);
        }
        // An unmonitored MIDI route stays selected; keep its queue drained.
        self.midi.forward(&self.signals);
        self.live = Some(live);
        self.emit(None);
    }
}

#[cfg(test)]
#[path = "performance/reconnect_tests.rs"]
mod reconnect_tests;
#[cfg(test)]
#[path = "performance/tests.rs"]
mod tests;
#[cfg(test)]
#[path = "performance/timing_tests.rs"]
mod timing_tests;
