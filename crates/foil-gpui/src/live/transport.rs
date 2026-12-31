//! Play, stop, Talk and the microphone, over the live port of the audio engine.

use std::collections::BTreeMap;

use foil_audio::{AudioEngine, BufferChoice, plugin::Cancellation};
use foil_dsp::peaks::Peak;

use super::selection::{NEEDS_APPROVAL, NO_OUTPUT, NOT_PREPARED, OUTPUT_LOST};
use super::*;
use crate::messages::Message;

const CHOOSE_SONG: Message = Message::new("Choose a song first", "먼저 곡을 선택하세요");
const PREPARING: Message = Message::new("Preparing the song…", "곡을 준비하는 중입니다…");
const FILE_BUSY: Message = Message::new(
    "Wait for the Live Set file task to finish",
    "라이브 세트 파일 작업이 끝날 때까지 기다리세요",
);
const PLUGIN_WINDOW: Message = Message::new(
    "Close the plug-in window first",
    "먼저 플러그인 창을 닫으세요",
);
const PANIC_LATCHED: Message = Message::new(
    "Resume the output after Panic first",
    "긴급 음소거 후에는 먼저 출력을 다시 켜세요",
);
const NO_INPUT: Message = Message::new("Choose a microphone first", "먼저 마이크를 선택하세요");
const NO_ENGINE: Message = Message::new(
    "Audio output is not available",
    "오디오 출력을 사용할 수 없습니다",
);
const NO_LOOP: Message = Message::new("Set the A and B points first", "먼저 A·B 구간을 지정하세요");
const DECK_FAULT: Message = Message::new(
    "The backing track stopped: it could not be read in time. Press Play to retry",
    "반주를 제때 읽지 못해 멈췄습니다. 다시 시도하려면 시작을 누르세요",
);
const MIC_LOST: Message = Message::new(
    "The microphone is off; the backing track is not affected. Check it, then turn the mic on again",
    "마이크가 꺼졌습니다. 반주에는 영향이 없습니다. 확인한 뒤 다시 켜세요",
);

const DEFAULT_RATE_HZ: u32 = 48_000;
const DEFAULT_QUANTUM: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LiveTransportAction {
    PlayPause,
    Stop,
    Seek(Time),
    ToggleLoop,
    ToggleClick,
    ToggleTalk,
    ToggleFx,
    SetMic(bool),
}

#[derive(Default)]
pub(crate) struct Playback {
    /// Numbers cue requests; commands for an older one are dropped by the engine.
    pub(super) generation: u64,
    /// Prepare for a manually driven output. Tests only.
    pub(crate) manual: bool,
    /// The position while the engine does not hold the song.
    pub(super) cursor: Time,
    pub(super) looping: bool,
    click: bool,
    pub(super) ended: bool,
    /// The next return to `Ready` was asked for, so it is not the end of the song.
    stop_requested: bool,
    /// Play or the microphone has been sent, so the engine has a stream.
    pub(super) stream: bool,
    /// The prepared current song, until there is a stream to give it to.
    pub(super) held: Option<Box<PreparedSong>>,
    /// Sent to the running engine and not yet confirmed.
    pub(super) incoming: Option<ActiveSong>,
    connect: Option<Task<()>>,
    /// The cue generation whose Play waits for the song or the device.
    pub(super) want_play: Option<u64>,
    want_mic: bool,
    /// A song that waits for plug-in approval.
    pub(super) blocked: Option<SongId>,
    pub(super) problems: BTreeMap<SongId, SharedString>,
    pub(super) talk_task: Option<Task<()>>,
    /// The waveform of the backing prepared last.
    pub(super) peaks: Option<(MediaDigest, Arc<[Peak]>)>,
}

impl Playback {
    pub(crate) fn blocked(&self) -> Option<SongId> {
        self.blocked
    }

    pub(crate) fn problem(&self, id: SongId) -> Option<&SharedString> {
        self.problems.get(&id)
    }
}

impl LiveState {
    /// The song whose preset is in use, or the first one on its way.
    pub(crate) fn current_song(&self) -> Option<SongId> {
        self.active
            .as_ref()
            .map(|active| active.id)
            .or_else(|| self.pending.as_ref().map(|pending| pending.id))
    }

    /// The engine's report, if it is about the current song.
    fn song_status(&self) -> Option<&LiveStatus> {
        let active = self.active.as_ref()?;
        self.status.as_ref().filter(|status| {
            status.song == Some(active.id) && status.generation == active.generation
        })
    }

    fn state(&self) -> Option<LivePlayback> {
        self.song_status().map(|status| status.state)
    }

    pub(crate) fn position(&self) -> Time {
        self.song_status()
            .and_then(|status| Time::from_frames(status.position_frames, status.rate_hz).ok())
            .unwrap_or(self.playback.cursor)
    }

    pub(crate) fn duration(&self) -> Time {
        self.current_song()
            .and_then(|id| self.set()?.song(id))
            .map_or_else(Time::default, |song| song.media().duration())
    }

    /// The waveform of the current song's file, once its backing has been prepared.
    pub(crate) fn peaks(&self) -> Option<(MediaDigest, Arc<[Peak]>)> {
        let song = self.set()?.song(self.current_song()?)?;
        self.playback
            .peaks
            .as_ref()
            .filter(|(digest, _)| *digest == song.media().digest())
            .cloned()
    }

    pub(crate) fn looping(&self) -> bool {
        self.playback.looping
    }

    pub(crate) fn click(&self) -> bool {
        self.playback.click
    }

    /// The backing is audibly running or fading out.
    pub(crate) fn running(&self) -> bool {
        matches!(
            self.state(),
            Some(LivePlayback::Playing | LivePlayback::Stopping)
        )
    }

    /// The backing is fading out after a Stop; Play and Pause wait until it has.
    pub(crate) fn stopping(&self) -> bool {
        match self.state() {
            Some(LivePlayback::Stopping) => true,
            Some(LivePlayback::Playing) => self.playback.stop_requested,
            _ => false,
        }
    }

    pub(crate) fn paused(&self) -> bool {
        self.state() == Some(LivePlayback::Paused)
    }

    /// Playing, paused or about to play.
    pub(crate) fn playing(&self) -> bool {
        self.running() || self.paused() || self.playback.want_play.is_some()
    }

    pub(crate) fn ended(&self) -> bool {
        self.playback.ended
    }

    /// Structural song edits are allowed.
    pub(crate) fn editable(&self) -> bool {
        !self.playing() && self.pending.is_none()
    }

    pub(crate) fn mic_on(&self) -> bool {
        self.playback.want_mic || self.status.as_ref().is_some_and(|status| status.mic_on)
    }
}

impl FoilApp {
    pub(crate) fn live_transport(
        &mut self,
        action: LiveTransportAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            LiveTransportAction::PlayPause => {
                if self.live.playback.want_play.take().is_some() {
                    cx.notify();
                    return;
                }
                if self.live.stopping() {
                    return;
                }
                if self.live.state() == Some(LivePlayback::Playing) {
                    self.live_send_if_streaming(LiveCommand::Pause, cx);
                } else {
                    self.play_live(window, cx);
                }
            }
            LiveTransportAction::Stop => self.stop_live_backing(cx),
            LiveTransportAction::Seek(time) => self.seek_live(time, cx),
            LiveTransportAction::ToggleLoop => self.toggle_live_loop(cx),
            LiveTransportAction::ToggleClick => {
                self.live.playback.click = !self.live.playback.click;
                self.send_live_mix(cx);
            }
            LiveTransportAction::ToggleTalk => {
                // Takes effect in the next block, whatever is being prepared.
                self.live.talk = !self.live.talk;
                if let Some(port) = &self.live.port {
                    port.set_talk(self.live.talk);
                }
            }
            LiveTransportAction::ToggleFx => {
                self.live.fx = !self.live.fx;
                self.send_live_mix(cx);
            }
            LiveTransportAction::SetMic(on) => {
                if on {
                    if let Some(reason) = self.live_start_blocked(cx) {
                        self.live_notice(reason, cx);
                    } else if self.live_input().is_none() {
                        self.live_notice(NO_INPUT.text(cx), cx);
                    } else {
                        self.live.playback.want_mic = true;
                        // The engine that held the current rack may be gone.
                        if self.live.pending.is_none()
                            && self.live.playback.incoming.is_none()
                            && self
                                .live
                                .active
                                .as_ref()
                                .is_some_and(|active| matches!(active.backing, Backing::Unloaded))
                        {
                            self.live_reload_current(window, cx);
                        }
                        self.live_connect(window, cx);
                    }
                } else {
                    self.live_mic_off(cx);
                }
            }
        }
        cx.notify();
    }

    /// Why neither Play nor the microphone may start now.
    fn live_start_blocked(&self, cx: &App) -> Option<SharedString> {
        let message = if self
            .audio
            .as_ref()
            .is_some_and(|audio| audio.status.panic_latched)
        {
            PANIC_LATCHED
        } else if self.live.rack.busy() {
            PLUGIN_WINDOW
        } else if self.live_output_choice().is_none() {
            self.live_no_output()
        } else {
            return None;
        };
        Some(message.text(cx).into())
    }

    pub(super) fn live_no_output(&self) -> Message {
        if self.live_needs_output() {
            OUTPUT_LOST
        } else {
            NO_OUTPUT
        }
    }

    /// Why Play is disabled, or `None` when it is enabled.
    pub(crate) fn live_play_blocked(&self, cx: &App) -> Option<SharedString> {
        if let Some(reason) = self.live_start_blocked(cx) {
            Some(reason)
        } else if self.live.pending.is_some() || self.live.playback.incoming.is_some() {
            Some(PREPARING.text(cx).into())
        } else if self.live.files.busy() {
            Some(FILE_BUSY.text(cx).into())
        } else if let Some(id) = self.live.playback.blocked {
            let unapproved = self
                .live
                .set()
                .and_then(|set| set.song(id))
                .is_some_and(|song| self.live.rack.preset_to_load(song.preset()).is_err());
            let reason = if unapproved {
                NEEDS_APPROVAL
            } else {
                NOT_PREPARED
            };
            Some(reason.text(cx).into())
        } else if self.live.active.is_none() {
            Some(CHOOSE_SONG.text(cx).into())
        } else {
            None
        }
    }

    fn play_live(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Preparing does not queue a Play.
        if let Some(reason) = self.live_play_blocked(cx) {
            self.live_notice(reason, cx);
            return;
        }
        let Some(active) = &self.live.active else {
            return;
        };
        let generation = active.generation;
        match active.backing {
            Backing::Ready => {
                self.live.playback.want_play = Some(generation);
                self.live_connect(window, cx);
            }
            // Given back with an earlier engine: this Play waits for it once.
            Backing::Unloaded => {
                self.live_reload_current(window, cx);
                self.live.playback.want_play = self
                    .live
                    .pending
                    .as_ref()
                    .map(|_| self.live.playback.generation);
            }
            // A retry. The user presses Play again once it is ready.
            Backing::Failed(_) => self.live_reload_current(window, cx),
            Backing::Loading => {}
        }
    }

    pub(crate) fn stop_live_backing(&mut self, cx: &mut Context<Self>) {
        let playback = &mut self.live.playback;
        playback.want_play = None;
        playback.cursor = Time::default();
        playback.ended = false;
        if self.live.running() || self.live.paused() || self.live.playback.stream {
            self.live.playback.stop_requested = self.live.running() || self.live.paused();
            self.live_send_if_streaming(LiveCommand::Stop, cx);
        }
    }

    fn seek_live(&mut self, time: Time, cx: &mut Context<Self>) {
        if self.live.active.is_none() {
            return;
        }
        let time = time.min(self.live.duration());
        if self.live.playback.looping
            && self
                .live_loop_range()
                .is_none_or(|range| !range.contains(&time))
        {
            self.live.playback.looping = false;
            self.live_send_if_streaming(LiveCommand::Loop(None), cx);
        }
        self.live.playback.cursor = time;
        self.live.playback.ended = false;
        self.live_send_if_streaming(LiveCommand::Seek(time), cx);
    }

    fn live_loop_range(&self) -> Option<std::ops::Range<Time>> {
        let id = self.live.active.as_ref()?.id;
        self.live.set()?.song(id)?.loop_range()
    }

    fn toggle_live_loop(&mut self, cx: &mut Context<Self>) {
        let Some(range) = self.live_loop_range() else {
            self.live_notice(NO_LOOP.text(cx), cx);
            return;
        };
        let looping = !self.live.playback.looping;
        let start = range.start;
        let outside = !range.contains(&self.live.position());
        if !self.live_send_if_streaming(LiveCommand::Loop(looping.then_some(range)), cx) {
            return;
        }
        self.live.playback.looping = looping;
        if looping && outside {
            self.live.playback.cursor = start;
            self.live_send_if_streaming(LiveCommand::Seek(start), cx);
        }
    }

    pub(crate) fn live_mic_off(&mut self, cx: &mut Context<Self>) {
        // Also cancels a request that still waits for the device.
        self.live.playback.want_mic = false;
        self.live_send_if_streaming(LiveCommand::SetMic(None), cx);
    }

    /// The output rate and block size songs are prepared for.
    pub(crate) fn live_output_format(&self) -> Option<(u32, usize)> {
        let choice = self.live_output_choice()?;
        let quantum = match choice.buffer {
            BufferChoice::Fixed(frames) => frames as usize,
            BufferChoice::Default => DEFAULT_QUANTUM,
        };
        Some((choice.rate_hz, quantum))
    }

    pub(crate) fn live_rate_quantum(&self) -> (u32, u32) {
        let (rate_hz, quantum) = self
            .live_output_format()
            .unwrap_or((DEFAULT_RATE_HZ, DEFAULT_QUANTUM));
        (rate_hz, quantum as u32)
    }

    pub(crate) fn live_can_edit(&self) -> bool {
        self.live.editable()
    }

    /// The backing is playing or paused, or the microphone is on.
    pub(crate) fn live_running(&self) -> bool {
        self.live.playing() || self.live.mic_on()
    }

    /// A missing or changed copy was found again.
    pub(crate) fn live_media_relinked(
        &mut self,
        digest: MediaDigest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(set) = self.live.document.as_ref().map(|document| &document.set) else {
            return;
        };
        let uses = |id: SongId| {
            set.song(id)
                .is_some_and(|song| song.media().digest() == digest)
        };
        let selected = self
            .live
            .pending
            .as_ref()
            .map(|pending| pending.id)
            .or(self.live.playback.blocked)
            .or_else(|| self.live.current_song())
            .filter(|id| uses(*id));
        self.live.playback.problems.retain(|id, _| !uses(*id));
        if let Some(id) = selected
            && !self.live.playing()
        {
            self.live_prepare_again(id, window, cx);
        }
        cx.notify();
    }

    pub(crate) fn live_can_edit_plugin(&self) -> bool {
        self.live.editable() && !self.live.mic_on()
    }

    pub(crate) fn live_mic_gain_changed(&mut self, _cx: &mut Context<Self>) {
        if let Some(port) = &self.live.port {
            port.set_mic_gain(self.live.devices.mic_gain_db);
        }
    }

    fn live_engine(&mut self) -> Option<&mut AudioEngine> {
        self.audio.as_mut()?.engine.as_mut()
    }

    /// Sends what waits for the device, opening the live port first if there is none.
    pub(crate) fn live_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.live.port.as_ref().is_some_and(LiveHandle::is_alive) {
            self.start_live(cx);
            return;
        }
        if self.live.playback.connect.is_some() {
            return;
        }
        let Some((choice, (rate_hz, quantum))) =
            self.live_output_choice().zip(self.live_output_format())
        else {
            self.fail_live_start(self.live_no_output().text(cx), cx);
            return;
        };
        let Some(talk) = self.live.set().map(|set| set.talk().clone()) else {
            return;
        };
        let manual = self.live.playback.manual;
        let prepared = cx.background_spawn({
            let talk = talk.clone();
            async move {
                PreparedTalk::prepare(&talk, rate_hz, quantum, manual, &Cancellation::default())
            }
        });
        let document = self.live.generation;
        self.live.playback.connect = Some(cx.spawn_in(window, async move |view, cx| {
            let prepared = prepared.await;
            view.update_in(cx, |app, window, cx| {
                app.live.playback.connect = None;
                let playback = &app.live.playback;
                // Stop, another song or Panic may have withdrawn the request meanwhile.
                if app.live.generation != document
                    || (playback.want_play.is_none() && !playback.want_mic)
                {
                    return;
                }
                // Nothing starts behind the arrangement.
                if !app.live.visible {
                    app.live.playback.want_play = None;
                    app.live.playback.want_mic = false;
                    return;
                }
                if app.live.set().is_some_and(|set| *set.talk() != talk) {
                    app.live_connect(window, cx);
                    return;
                }
                let port = prepared.and_then(|talk| match app.live_engine() {
                    Some(engine) => engine.enter_live(choice, talk).map(Some),
                    None => Ok(None),
                });
                match port {
                    Ok(Some(port)) => {
                        port.set_talk(app.live.talk);
                        port.set_mic_gain(app.live.devices.mic_gain_db);
                        app.live.port = Some(port);
                        app.start_live(cx);
                    }
                    Ok(None) => app.fail_live_start(NO_ENGINE.text(cx), cx),
                    Err(error) => app.fail_live_start(error, cx),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn fail_live_start(&mut self, reason: impl ToString, cx: &mut Context<Self>) {
        self.live.playback.want_play = None;
        self.live.playback.want_mic = false;
        self.live_notice(reason, cx);
    }

    /// The song goes first, then the microphone, then Play.
    fn start_live(&mut self, cx: &mut Context<Self>) {
        let play = self.live.active.as_ref().is_some_and(|active| {
            self.live.playback.want_play == Some(active.generation)
                && matches!(active.backing, Backing::Ready)
        });
        if !play && !self.live.playback.want_mic {
            return;
        }
        self.live.playback.stream = true;
        if let Some(held) = self.live.playback.held.take() {
            if !self.live_send(LiveCommand::Cue(held), cx) {
                self.release_live_port(cx);
                return;
            }
            self.send_live_mix(cx);
            if self.live.playback.looping {
                let range = self.live_loop_range();
                self.live.playback.looping = self.live_send(LiveCommand::Loop(range), cx);
            }
            if self.live.playback.cursor != Time::default() {
                self.live_send(LiveCommand::Seek(self.live.playback.cursor), cx);
            }
        }
        if std::mem::take(&mut self.live.playback.want_mic) {
            match self.live_input() {
                Some(input) => {
                    self.live_send(LiveCommand::SetMic(Some(input)), cx);
                }
                None => self.live_notice(NO_INPUT.text(cx), cx),
            }
        }
        if play {
            self.live.playback.want_play = None;
            self.live.playback.ended = false;
            self.live.playback.stop_requested = false;
            self.live_send(LiveCommand::Play, cx);
        }
    }

    pub(crate) fn live_send(&mut self, command: LiveCommand, cx: &mut Context<Self>) -> bool {
        let Some(port) = &mut self.live.port else {
            return false;
        };
        match port.submit(command) {
            Ok(()) => true,
            Err(error) => {
                self.live_notice(error, cx);
                false
            }
        }
    }

    /// False if a running engine did not take `command`.
    pub(crate) fn live_send_if_streaming(
        &mut self,
        command: LiveCommand,
        cx: &mut Context<Self>,
    ) -> bool {
        !self.live.playback.stream || self.live_send(command, cx)
    }

    /// The levels of `song`'s current scene with the live switches.
    pub(super) fn live_mix_of(&self, song: &ActiveSong) -> LiveMix {
        let mut mix = LiveMix::scene(song.generation, &song.preset, &song.scene);
        mix.fx = self.live.fx;
        mix.click = self.live.playback.click;
        mix
    }

    pub(crate) fn send_live_mix(&mut self, cx: &mut Context<Self>) {
        // A song on its way to the engine has already replaced the current one there.
        let song = self
            .live
            .playback
            .incoming
            .as_ref()
            .or(self.live.active.as_ref());
        if let Some(song) = song {
            let mix = self.live_mix_of(song);
            self.live_send_if_streaming(LiveCommand::Mix(mix), cx);
        }
    }

    /// Takes the engine's report. Call on every engine wakeup while a port is open.
    pub(crate) fn sync_live_status(
        &mut self,
        status: Option<LiveStatus>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.live.port.as_ref().is_some_and(|port| !port.is_alive()) {
            // Panic and leaving release the port themselves, so one that died under us lost its
            // output. Nothing reconnects, falls back or plays by itself.
            self.live_output_lost(cx);
            let mut notice = OUTPUT_LOST.text(cx).to_owned();
            if let Some(error) = status.and_then(|status| status.error) {
                notice.push('\n');
                notice.push_str(&error);
            }
            self.live_notice(notice, cx);
            self.release_live_port(cx);
            return;
        }
        let Some(status) = status.filter(|_| self.live.port.is_some()) else {
            return;
        };
        // Each engine failure is a new allocation, so a repeated loss is reported again.
        let previous = self
            .live
            .status
            .as_ref()
            .and_then(|status| status.input_error.as_ref());
        let error = status
            .input_error
            .as_ref()
            .filter(|error| previous.is_none_or(|previous| !Arc::ptr_eq(previous, error)))
            .map(|error| format!("{}\n{error}", MIC_LOST.text(cx)));
        let mut confirmed = false;
        if let Some(song) = status.song {
            confirmed = self.acknowledge_live_song(song, status.generation);
            if let Some(reason) = &status.backing_error
                && let Some(active) = self.live.active.as_mut()
                && active.generation == status.generation
                && !matches!(active.backing, Backing::Failed(_))
            {
                let problem = SharedString::from(reason.to_string());
                active.backing = Backing::Failed(problem.clone());
                if self.live.playback.want_play == Some(status.generation) {
                    self.live.playback.want_play = None;
                }
                self.live.playback.problems.insert(song, problem.clone());
                self.live_notice(problem, cx);
            }
        }
        // A song confirmed just now has no earlier state of its own.
        let before = self.live.state();
        self.live.status = Some(status);
        let after = self.live.state();
        match after {
            Some(LivePlayback::Ready)
                if before == Some(LivePlayback::Playing) && !self.live.playback.stop_requested =>
            {
                self.live.playback.ended = true;
                self.live.playback.cursor = Time::default();
            }
            Some(LivePlayback::Ready) => self.live.playback.stop_requested = false,
            Some(LivePlayback::Fault(_)) if before != after => {
                self.live_notice(DECK_FAULT.text(cx), cx);
            }
            _ => {}
        }
        if let Some(error) = error {
            self.live_notice(error, cx);
        }
        if confirmed {
            self.prepare_pitch_fields(window, cx);
        }
        // Play pressed before the engine confirmed the song.
        if confirmed && self.live.playback.want_play.is_some() {
            self.live_connect(window, cx);
        }
        cx.notify();
    }

    /// Leaves the engine. A song it held is unprepared afterwards.
    fn release_live_port(&mut self, cx: &mut Context<Self>) {
        let lost = self.live.playback.stream;
        if lost {
            self.drop_live_selection(cx);
        }
        if self.live.port.take().is_some()
            && let Some(engine) = self.live_engine()
        {
            engine.leave_live();
        }
        self.live.status = None;
        let playback = &mut self.live.playback;
        playback.connect = None;
        playback.want_play = None;
        playback.want_mic = false;
        playback.stream = false;
        playback.stop_requested = false;
        if lost {
            playback.cursor = Time::default();
            playback.looping = false;
            self.unload_live_backing();
        }
        cx.notify();
    }

    /// Stops and gives the output back, keeping the document and the current song.
    pub(crate) fn live_release_port(&mut self, cx: &mut Context<Self>) {
        self.live_devices_cancel(cx);
        self.release_live_port(cx);
    }

    /// Panic closed the output gate already; drop everything that could sound later. Nothing is
    /// prepared again until the user asks.
    pub(crate) fn live_panic(&mut self, cx: &mut Context<Self>) {
        self.drop_live_selection(cx);
        self.live_devices_cancel(cx);
        self.live.rack.cancel_editor();
        self.release_live_port(cx);
    }

    /// The output or the microphone choice changed while stopped with the microphone off.
    pub(crate) fn live_devices_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What is in flight was prepared for the old output.
        let selected = self
            .live
            .pending
            .as_ref()
            .map(|pending| pending.id)
            .or(self.live.playback.incoming.as_ref().map(|song| song.id))
            .or(self.live.playback.blocked)
            .or(self.live.active.as_ref().map(|active| active.id));
        self.abandon_live_cue();
        self.release_live_port(cx);
        self.unload_live_backing();
        if let Some(id) = selected {
            self.live_prepare_again(id, window, cx);
        }
    }

    /// Forgets everything about the open document.
    pub(crate) fn live_close_playback(&mut self, cx: &mut Context<Self>) {
        self.abandon_live_cue();
        self.live_devices_cancel(cx);
        self.release_live_port(cx);
        let manual = self.live.playback.manual;
        let generation = self.live.playback.generation;
        self.live.playback = Playback {
            manual,
            generation,
            ..Playback::default()
        };
        self.live.active = None;
        self.live.talk = false;
        self.live.fx = true;
    }
}
