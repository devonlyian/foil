//! Which song is cued: one request at a time, rack first and backing second, and the document
//! changes that need the current song prepared again.

use std::sync::{
    PoisonError,
    atomic::{AtomicBool, Ordering},
};

use foil_audio::plugin::Cancellation;

use super::*;
use crate::messages::Message;

const PREPARE_FAILED: Message =
    Message::new("Could not prepare the song", "곡을 준비하지 못했습니다");
const BACKING_FAILED: Message = Message::new(
    "The preset is ready, but the backing track is not",
    "프리셋은 준비됐지만 반주를 준비하지 못했습니다",
);
const NEEDS_APPROVAL: Message = Message::new(
    "Approve this song’s plug-ins before it can be prepared",
    "이 곡의 플러그인을 승인해야 준비할 수 있습니다",
);
pub(crate) const NO_OUTPUT: Message = Message::new(
    "Choose an audio output to prepare and play",
    "준비와 재생에 사용할 출력 장치를 선택하세요",
);
const STOP_TO_EDIT: Message = Message::new(
    "Stop the backing track before changing this",
    "바꾸려면 먼저 반주를 정지하세요",
);

/// Stops the workers of one cue request. Never cancel `host` once its rack has arrived: that
/// would disconnect the prepared chains.
#[derive(Default)]
struct Cancel {
    host: Option<Cancellation>,
    backing: Arc<AtomicBool>,
}

impl Cancel {
    fn cancel(&self) {
        if let Some(host) = &self.host {
            host.cancel();
        }
        self.backing.store(true, Ordering::Relaxed);
    }
}

pub(crate) struct CueRequest {
    pub(crate) id: SongId,
    generation: u64,
    /// The backing has finished; only the engine's acknowledgement is missing.
    finished: bool,
    cancel: Cancel,
    _task: Task<()>,
}

#[derive(Clone)]
pub(crate) enum Backing {
    Loading,
    Ready,
    Failed(SharedString),
    /// Not prepared, or given back with the engine that held it.
    Unloaded,
}

#[derive(Clone)]
pub(crate) struct ActiveSong {
    pub(crate) id: SongId,
    /// The transient scene; the document only changes when it is saved.
    pub(crate) scene: Scene,
    /// The preset the rack was prepared from, without excluded slots.
    pub(crate) preset: SongPreset,
    pub(crate) backing: Backing,
    pub(crate) generation: u64,
}

fn scene_for(preset: &SongPreset, kept: Option<Scene>) -> Scene {
    kept.filter(|scene| preset.scene(scene.id).is_some())
        .or_else(|| preset.scene(preset.initial_scene()).cloned())
        .expect("a preset holds its initial scene")
}

impl FoilApp {
    /// The one entry point for rows, Enter and previous/next.
    pub(crate) fn cue_live_song(
        &mut self,
        id: SongId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.live.files.busy() {
            return;
        }
        let Some(song) = self.live.set().and_then(|set| set.song(id)).cloned() else {
            return;
        };
        self.live.focused = Some(id);
        cx.notify();
        if self
            .live
            .pending
            .as_ref()
            .is_some_and(|pending| pending.id == id)
        {
            return;
        }
        if self.live.playback.incoming.is_none()
            && self
                .live
                .active
                .as_ref()
                .is_some_and(|active| active.id == id)
        {
            self.abandon_live_cue();
            self.live.playback.blocked = None;
            return;
        }
        self.live.rack.cancel_editor();
        self.prepare_live_song(song, None, None, window, cx);
    }

    pub(crate) fn live_neighbor(
        &mut self,
        next: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(set) = self.live.set() else { return };
        let songs = set.songs();
        let current = self
            .live
            .pending
            .as_ref()
            .map(|pending| pending.id)
            .or_else(|| self.live.active.as_ref().map(|active| active.id))
            .and_then(|id| songs.iter().position(|song| song.id() == id));
        let target = match current {
            None => next.then_some(0),
            Some(at) if next => Some(at + 1),
            Some(at) => at.checked_sub(1),
        };
        if let Some(id) = target.and_then(|at| songs.get(at)).map(LiveSong::id) {
            self.cue_live_song(id, window, cx);
        }
    }

    /// Prepares the blocked or current song again, keeping its scene.
    pub(crate) fn live_reprepare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.live.active.as_ref();
        let Some(id) = self
            .live
            .playback
            .blocked
            .or(active.map(|active| active.id))
        else {
            return;
        };
        let scene = active
            .filter(|active| active.id == id)
            .map(|active| active.scene.clone());
        if let Some(song) = self.live.set().and_then(|set| set.song(id)).cloned() {
            self.prepare_live_song(song, scene, None, window, cx);
        }
    }

    /// Cancels the request in flight. What was already handed to the engine stays.
    pub(crate) fn abandon_live_cue(&mut self) {
        let Some(pending) = self.live.pending.take() else {
            return;
        };
        if !pending.finished {
            pending.cancel.cancel();
            let generation = pending.generation;
            for song in [&mut self.live.active, &mut self.live.playback.incoming]
                .into_iter()
                .flatten()
            {
                if song.generation == generation && matches!(song.backing, Backing::Loading) {
                    song.backing = Backing::Unloaded;
                }
            }
        }
    }

    /// Prepares `song`, which `change` turns the document into. The change is applied only once
    /// the new rack exists, or at once when there is nothing to prepare.
    fn prepare_live_song(
        &mut self,
        song: LiveSong,
        scene: Option<Scene>,
        change: Option<LiveChange>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = song.id();
        self.abandon_live_cue();
        self.stop_live_backing(cx);
        self.live.playback.generation += 1;
        let generation = self.live.playback.generation;
        self.live.playback.blocked = None;
        self.live.notice.clear();
        self.live.playback.problems.remove(&id);
        cx.notify();

        let preset = match self.live.rack.preset_to_load(song.preset()) {
            Ok(preset) => preset,
            Err(_) => {
                self.live.playback.blocked = Some(id);
                if let Some(change) = change {
                    self.commit_live_change(change, window, cx);
                    self.unload_live_backing();
                }
                self.live_notice(NEEDS_APPROVAL.text(cx), cx);
                return;
            }
        };
        let next = ActiveSong {
            id,
            scene: scene_for(&preset, scene),
            preset: preset.clone(),
            backing: Backing::Loading,
            generation,
        };
        let file = self
            .live
            .document
            .as_ref()
            .map(|document| document.file.clone());
        let (Some(file), Some((rate_hz, quantum))) = (file, self.live_output_format()) else {
            // Nothing can sound without an output, so the song may be current unprepared.
            if let Some(change) = change {
                self.commit_live_change(change, window, cx);
            }
            self.live.playback.held = None;
            self.live.playback.incoming = None;
            self.live.active = Some(ActiveSong {
                backing: Backing::Unloaded,
                ..next
            });
            self.live_notice(NO_OUTPUT.text(cx), cx);
            return;
        };

        let host = Cancellation::default();
        let backing_cancel = Arc::new(AtomicBool::new(false));
        let manual = self.live.playback.manual;
        let song = song.with_preset(preset);
        let original = change
            .is_none()
            .then(|| self.live.set().and_then(|set| set.song(id)).cloned())
            .flatten();
        let document = self.live.generation;
        let rack =
            cx.background_spawn({
                let song = song.clone();
                let host = host.clone();
                async move {
                    PreparedSong::prepare(&song, generation, rate_hz, quantum, manual, &[], &host)
                }
            });
        let backing = cx.background_spawn({
            let cancel = backing_cancel.clone();
            async move {
                let media = song.media();
                let source = file
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .open_media(media.digest(), media.kind())
                    .map_err(|error| error.to_string())?;
                prepare_backing(source, &song, rate_hz, &|| cancel.load(Ordering::Relaxed))
                    .map_err(|error| error.to_string())
            }
        });
        let task = cx.spawn_in(window, async move |view, cx| {
            let rack = rack.await;
            let go_on = view.update_in(cx, |app, window, cx| {
                if !app.live_cue_current(generation, document) {
                    return false;
                }
                let prepared = match rack {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        app.live.pending = None;
                        let problem: SharedString =
                            format!("{}\n{error}", PREPARE_FAILED.text(cx)).into();
                        app.live.playback.problems.insert(id, problem.clone());
                        app.live_notice(problem, cx);
                        return false;
                    }
                };
                // The document moved on under the request: prepare what it says now.
                if let Some(original) = &original
                    && app.live.set().and_then(|set| set.song(id)) != Some(original)
                {
                    let current = app.live.set().and_then(|set| set.song(id)).cloned();
                    app.live.pending = None;
                    if let Some(current) = current {
                        app.prepare_live_song(current, Some(next.scene.clone()), None, window, cx);
                    }
                    return false;
                }
                if let Some(pending) = &mut app.live.pending {
                    pending.cancel.host = None;
                }
                if !app.hand_over_live_song(Box::new(prepared), next, cx) {
                    app.abandon_live_cue();
                    return false;
                }
                if let Some(change) = change {
                    app.commit_live_change(change, window, cx);
                }
                true
            });
            if !matches!(go_on, Ok(true)) {
                return;
            }
            let backing = backing.await;
            view.update_in(cx, |app, window, cx| {
                if app.live_cue_current(generation, document) {
                    app.attach_live_backing(generation, backing, window, cx);
                }
            })
            .ok();
        });
        self.live.pending = Some(CueRequest {
            id,
            generation,
            finished: false,
            cancel: Cancel {
                host: Some(host),
                backing: backing_cancel,
            },
            _task: task,
        });
    }

    fn live_cue_current(&self, generation: u64, document: u64) -> bool {
        self.live.generation == document
            && self
                .live
                .pending
                .as_ref()
                .is_some_and(|pending| pending.generation == generation)
    }

    /// Gives the new rack to a running engine, or keeps it until Play or the microphone.
    fn hand_over_live_song(
        &mut self,
        prepared: Box<PreparedSong>,
        next: ActiveSong,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.live.playback.stream {
            if !self.live_send(LiveCommand::Cue(prepared), cx) {
                return false;
            }
            let mix = self.live_mix_of(&next);
            self.live.playback.incoming = Some(next);
            self.live_send(LiveCommand::Mix(mix), cx);
        } else {
            self.live.playback.held = Some(prepared);
            self.live.playback.incoming = None;
            self.live.active = Some(next);
        }
        let playback = &mut self.live.playback;
        playback.cursor = Time::default();
        playback.looping = false;
        playback.ended = false;
        cx.notify();
        true
    }

    fn attach_live_backing(
        &mut self,
        generation: u64,
        backing: Result<PreparedBacking, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = match backing {
            Ok(backing) => {
                self.live.playback.peaks = Some((backing.digest(), backing.peaks.clone()));
                let attached = if let Some(held) = &mut self.live.playback.held {
                    held.set_backing(backing).map_err(|error| error.to_string())
                } else if self.live_send(
                    LiveCommand::AttachBacking {
                        generation,
                        backing: Box::new(backing),
                    },
                    cx,
                ) {
                    Ok(())
                } else {
                    Err(String::new())
                };
                match attached {
                    Ok(()) => Backing::Ready,
                    Err(error) => {
                        Backing::Failed(format!("{}\n{error}", BACKING_FAILED.text(cx)).into())
                    }
                }
            }
            Err(error) => Backing::Failed(format!("{}\n{error}", BACKING_FAILED.text(cx)).into()),
        };
        let playback = &mut self.live.playback;
        let song = match &mut playback.incoming {
            Some(song) if song.generation == generation => Some(song),
            _ => self
                .live
                .active
                .as_mut()
                .filter(|song| song.generation == generation),
        };
        if let Some(song) = song {
            if let Backing::Failed(problem) = &state {
                playback.problems.insert(song.id, problem.clone());
            }
            song.backing = state.clone();
        }
        let waiting = playback.incoming.is_some();
        if waiting {
            if let Some(pending) = &mut self.live.pending {
                pending.finished = true;
            }
        } else {
            self.live.pending = None;
        }
        cx.notify();
        match state {
            Backing::Failed(problem) => {
                self.live.playback.want_play = None;
                self.live_notice(problem, cx);
            }
            _ if self.live.playback.want_play == Some(generation) => {
                self.live_connect(window, cx);
            }
            _ => {}
        }
    }

    /// The engine confirmed the cued song at a block boundary.
    pub(crate) fn acknowledge_live_song(&mut self, song: SongId, generation: u64) {
        if self
            .live
            .playback
            .incoming
            .as_ref()
            .is_some_and(|next| next.id == song && next.generation == generation)
        {
            self.live.active = self.live.playback.incoming.take();
            if self
                .live
                .pending
                .as_ref()
                .is_some_and(|pending| pending.finished && pending.generation == generation)
            {
                self.live.pending = None;
            }
        }
    }

    /// Replaces the current scene without touching the document.
    pub(crate) fn live_set_scene(
        &mut self,
        scene: Scene,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = &mut self.live.active else {
            return;
        };
        active.scene = scene;
        self.send_live_mix(cx);
        cx.notify();
    }

    /// Applies a document change, preparing the current song or the talk rack first if it
    /// depends on the change. A failed preparation leaves both as they were.
    pub(crate) fn apply_live_change(
        &mut self,
        change: LiveChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(set) = self.live.set() else { return };
        // Rejects a bad change before anything is stopped or prepared.
        let mut next = set.clone();
        if let Err(error) = next.execute(change.clone()) {
            self.live_notice(error, cx);
            return;
        }
        if next.revision() == set.revision() {
            return;
        }
        let active = self.live.active.as_ref().map(|active| active.id);
        match &change {
            LiveChange::Remove(id) => {
                let id = *id;
                if self
                    .live
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.id == id)
                {
                    self.abandon_live_cue();
                }
                if self
                    .live
                    .playback
                    .incoming
                    .as_ref()
                    .is_some_and(|song| song.id == id)
                    || active == Some(id)
                {
                    self.clear_live_song(cx);
                }
                if self.live.playback.blocked == Some(id) {
                    self.live.playback.blocked = None;
                }
                self.live.playback.problems.remove(&id);
            }
            LiveChange::ReplaceSong(_) | LiveChange::SetAnalysis { .. } => {
                let changed = active.and_then(|id| {
                    let (old, new) = (set.song(id)?, next.song(id)?);
                    (old.semitones() != new.semitones()
                        || old.media().analysis() != new.media().analysis()
                        || old.preset().inserts() != new.preset().inserts()
                        || old.preset().reverb() != new.preset().reverb()
                        || old.preset().delay() != new.preset().delay())
                    .then(|| new.clone())
                });
                if let Some(song) = changed {
                    if !self.live.editable() {
                        self.live_notice(STOP_TO_EDIT.text(cx), cx);
                        return;
                    }
                    let scene = self.live.active.as_ref().map(|active| active.scene.clone());
                    self.prepare_live_song(song, scene, Some(change), window, cx);
                    return;
                }
                if let LiveChange::ReplaceSong(song) = &change {
                    self.live.playback.problems.remove(&song.id());
                    if active == Some(song.id()) {
                        self.refresh_live_active(song, cx);
                    }
                }
            }
            LiveChange::SetTalk(talk) => {
                if self.live.port.is_some()
                    && let Some((rate_hz, quantum)) = self.live_output_format()
                {
                    let talk = talk.clone();
                    self.replace_live_talk(talk, change, rate_hz, quantum, window, cx);
                    return;
                }
            }
            LiveChange::Rename(_) | LiveChange::Add(_) | LiveChange::Move { .. } => {}
        }
        self.commit_live_change(change, window, cx);
    }

    fn replace_live_talk(
        &mut self,
        talk: VocalPreset,
        change: LiveChange,
        rate_hz: u32,
        quantum: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let manual = self.live.playback.manual;
        let prepared = cx.background_spawn(async move {
            PreparedTalk::prepare(&talk, rate_hz, quantum, manual, &Cancellation::default())
        });
        let document = self.live.generation;
        self.live.playback.talk_task = Some(cx.spawn_in(window, async move |view, cx| {
            let prepared = prepared.await;
            view.update_in(cx, |app, window, cx| {
                if app.live.generation != document {
                    return;
                }
                match prepared {
                    Ok(prepared) => {
                        if app.live_send(LiveCommand::ReplaceTalk(Box::new(prepared)), cx) {
                            app.commit_live_change(change, window, cx);
                        }
                    }
                    Err(error) => app.live_notice(error, cx),
                }
            })
            .ok();
        }));
    }

    fn commit_live_change(
        &mut self,
        change: LiveChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(document) = &mut self.live.document else {
            return;
        };
        match document.set.execute(change) {
            Ok(()) => self.live_changed(window, cx),
            Err(error) => self.live_notice(error, cx),
        }
    }

    /// Takes up a saved scene list or new A–B points without preparing anything.
    fn refresh_live_active(&mut self, song: &LiveSong, cx: &mut Context<Self>) {
        let preset = match self.live.rack.preset_to_load(song.preset()) {
            Ok(preset) => preset,
            Err(_) => return,
        };
        let Some(active) = &mut self.live.active else {
            return;
        };
        active.scene = scene_for(&preset, Some(active.scene.clone()));
        active.preset = preset;
        self.send_live_mix(cx);
        if self.live.playback.looping {
            let range = song.loop_range();
            self.live.playback.looping = range.is_some();
            self.live_send_if_streaming(LiveCommand::Loop(range), cx);
        }
    }

    /// Removes the current song: the backing stops and the microphone goes off first.
    fn clear_live_song(&mut self, cx: &mut Context<Self>) {
        self.stop_live_backing(cx);
        self.live_mic_off(cx);
        self.live_send_if_streaming(LiveCommand::ClearSong, cx);
        self.live.active = None;
        self.live.playback.held = None;
        self.live.playback.incoming = None;
        self.live.playback.looping = false;
    }

    pub(crate) fn unload_live_backing(&mut self) {
        self.live.playback.held = None;
        self.live.playback.incoming = None;
        if let Some(active) = &mut self.live.active {
            active.backing = Backing::Unloaded;
        }
    }
}
