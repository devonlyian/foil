//! Which song is cued: one request at a time, rack first and backing second, and the document
//! changes that need the current song prepared again.

use std::sync::{
    PoisonError,
    atomic::{AtomicBool, Ordering},
};

use foil_audio::{
    live::{LiveAudioError, VocalError},
    plugin::Cancellation,
};

use super::*;
use crate::messages::{self, Locale, Message};

const PREPARE_FAILED: Message =
    Message::new("Could not prepare the song", "곡을 준비하지 못했습니다");
const BACKING_FAILED: Message = Message::new(
    "The preset is ready, but the backing track is not",
    "프리셋은 준비됐지만 반주를 준비하지 못했습니다",
);
pub(super) const NEEDS_APPROVAL: Message = Message::new(
    "Approve this song’s plug-ins before it can be prepared",
    "이 곡의 플러그인을 승인해야 준비할 수 있습니다",
);
pub(crate) const NO_OUTPUT: Message = Message::new(
    "Choose an audio output to prepare and play",
    "준비와 재생에 사용할 출력 장치를 선택하세요",
);
pub(super) const OUTPUT_LOST: Message = Message::new(
    "The audio output was lost. Choose an output again, then press Play",
    "오디오 출력이 끊겼습니다. 출력을 다시 선택한 뒤 시작을 누르세요",
);
const STOP_TO_EDIT: Message = Message::new(
    "Stop the backing track before changing this",
    "바꾸려면 먼저 반주를 정지하세요",
);
pub(super) const NOT_PREPARED: Message = Message::new(
    "The selected song is not prepared. Choose it again, or choose another song",
    "선택한 곡이 준비되지 않았습니다. 다시 선택하거나 다른 곡을 선택하세요",
);
const WAIT_FOR_SONG: Message = Message::new(
    "Wait for the song to finish preparing before changing its sound",
    "곡 준비가 끝난 뒤에 소리 설정을 바꾸세요",
);
const WAIT_FOR_CHANGE: Message = Message::new(
    "Wait for the previous change to finish preparing",
    "이전 변경의 준비가 끝난 뒤에 다시 바꾸세요",
);
const CHANGE_NOT_SAVED: Message = Message::new(
    "The change was not saved",
    "변경 내용을 저장하지 않았습니다",
);
const SAVE_PITCH_FIRST: Message = Message::new(
    "Save the scene, or recall it to discard the changes, before replacing the pitch corrector",
    "보정기를 바꾸기 전에 씬을 저장하거나, 씬을 다시 불러와 바꾼 값을 버리세요",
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
    /// The edit that enters the document once its rack exists.
    change: Option<LiveChange>,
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

/// Whether the rack or backing prepared for `old` no longer fits `new`.
fn needs_prepare(old: &LiveSong, new: &LiveSong) -> bool {
    old.semitones() != new.semitones()
        || old.media().analysis() != new.media().analysis()
        || old.preset().inserts() != new.preset().inserts()
        || old.preset().reverb() != new.preset().reverb()
        || old.preset().delay() != new.preset().delay()
        || old.preset().pitch() != new.preset().pitch()
}

/// Whether `new` runs another pitch corrector than `old`, not just another mapping.
pub(super) fn replaces_pitch(old: &SongPreset, new: &SongPreset) -> bool {
    let (old, new) = (old.pitch(), new.pitch());
    std::mem::discriminant(old) != std::mem::discriminant(new) || old.slot() != new.slot()
}

/// Gives a temporary scene the pitch state saved for a new corrector, keeping its levels and
/// the bypass of every other insert.
pub(super) fn rebase_pitch(scene: &mut Scene, old: &SongPreset, new: &SongPreset) {
    if !replaces_pitch(old, new) {
        return;
    }
    let Some(stored) = new.scene(scene.id) else {
        return;
    };
    scene.pitch = stored.pitch;
    for slot in [old.pitch().slot(), new.pitch().slot()]
        .into_iter()
        .flatten()
    {
        if stored.bypassed.contains(&slot) {
            scene.bypassed.insert(slot);
        } else {
            scene.bypassed.remove(&slot);
        }
    }
}

/// Why a rack was not prepared; an exceeded delay budget lists where the delay comes from.
fn preparation_failure(error: LiveAudioError, inserts: &[RackSlot], cx: &App) -> String {
    let LiveAudioError::Vocal(VocalError::Budget {
        frames,
        limit,
        pitch,
        slots,
    }) = error
    else {
        return error.to_string();
    };
    let locale = Locale::get(cx);
    let mut text = messages::sentence!(
        locale,
        "The vocal rack delays the voice by {frames} frames, but the 30 ms limit is {limit}. Choose a smaller buffer or fewer effects.",
        "보컬 랙의 지연이 {frames}프레임으로 30 ms 한도인 {limit}프레임을 넘습니다. 버퍼를 줄이거나 효과를 줄이세요.",
    );
    let mut rest = frames.saturating_sub(pitch);
    if pitch > 0 {
        text.push('\n');
        text.push_str(&messages::sentence!(
            locale,
            "Built-in pitch correction: {pitch} frames",
            "내장 피치 보정: {pitch}프레임",
        ));
    }
    for (id, delay) in slots {
        rest = rest.saturating_sub(delay);
        let name = inserts
            .iter()
            .find(|slot| slot.id == id)
            .map_or("?", |slot| slot.plugin.name());
        text.push('\n');
        text.push_str(&messages::sentence!(
            locale,
            "{name}: {delay} frames",
            "{name}: {delay}프레임",
        ));
    }
    text.push('\n');
    text.push_str(&messages::sentence!(
        locale,
        "Limiter: {rest} frames",
        "리미터: {rest}프레임",
    ));
    text
}

impl LiveState {
    /// A preset change is still being prepared and has not reached the document.
    pub(crate) fn applying_edit(&self) -> bool {
        self.playback.talk_task.is_some()
            || self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.change.is_some())
    }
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
        if self.live.set().and_then(|set| set.song(id)).is_none() {
            return;
        }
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
            && let Some(active) = &self.live.active
            && active.id == id
        {
            // Choosing the song in use withdraws the other request. It is prepared again only
            // if its engine took the rack away.
            let unloaded = matches!(active.backing, Backing::Unloaded);
            self.abandon_live_cue();
            self.live.playback.blocked = None;
            self.live.notice.clear();
            if unloaded {
                self.live_reload_current(window, cx);
            }
            return;
        }
        self.live.rack.cancel_editor();
        if let Some(song) = self.live.set().and_then(|set| set.song(id)).cloned() {
            self.prepare_live_song(song, None, None, window, cx);
        }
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
        let target = self.live.playback.blocked.or(self
            .live
            .active
            .as_ref()
            .map(|active| active.id));
        if let Some(id) = target {
            self.live_prepare_again(id, window, cx);
        }
    }

    /// Prepares the song in use again, keeping its scene. A refused selection of another song
    /// still keeps Play off.
    pub(crate) fn live_reload_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active) = &self.live.active else {
            return;
        };
        let (id, scene) = (active.id, active.scene.clone());
        let blocked = self.live.playback.blocked.filter(|blocked| *blocked != id);
        if let Some(song) = self.live.set().and_then(|set| set.song(id)).cloned() {
            self.prepare_live_song(song, Some(scene), None, window, cx);
            self.live.playback.blocked = self.live.playback.blocked.or(blocked);
        }
    }

    pub(super) fn live_prepare_again(
        &mut self,
        id: SongId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .live
            .active
            .as_ref()
            .is_some_and(|active| active.id == id)
        {
            self.live_reload_current(window, cx);
            return;
        }
        if let Some(song) = self.live.set().and_then(|set| set.song(id)).cloned() {
            self.prepare_live_song(song, None, None, window, cx);
        }
    }

    /// Drops the preparation made for an engine that is going away. An edit still being
    /// prepared is not saved, and a selection that never took effect keeps Play off.
    pub(super) fn drop_live_selection(&mut self, cx: &mut Context<Self>) {
        let pending = self.live.pending.as_ref();
        let edit = pending.is_some_and(|pending| pending.change.is_some());
        let selected = pending.map(|pending| pending.id).or(self
            .live
            .playback
            .incoming
            .as_ref()
            .map(|song| song.id));
        self.abandon_live_cue();
        if edit {
            self.live_notice(CHANGE_NOT_SAVED.text(cx), cx);
        }
        if let Some(id) = selected
            && self
                .live
                .active
                .as_ref()
                .is_none_or(|active| active.id != id)
        {
            self.live.playback.blocked = Some(id);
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
        // An edit is saved only once its rack is prepared, so nothing replaces its request.
        if self
            .live
            .pending
            .as_ref()
            .is_some_and(|pending| pending.change.is_some())
        {
            self.live_notice(WAIT_FOR_CHANGE.text(cx), cx);
            return;
        }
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
        let mut scene = scene_for(&preset, scene);
        // A removed or left-out slot is not in the rack that is prepared.
        scene
            .bypassed
            .retain(|id| preset.inserts().iter().any(|slot| slot.id == *id));
        let next = ActiveSong {
            id,
            scene,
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
            self.prepare_pitch_fields(window, cx);
            self.live_notice(self.live_no_output().text(cx), cx);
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
                    .open_media(media.digest(), media.kind(), &|| {
                        cancel.load(Ordering::Relaxed)
                    })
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
                        let reason = preparation_failure(error, next.preset.inserts(), cx);
                        app.fail_live_preparation(id, reason, cx);
                        return false;
                    }
                };
                // The document moved on under the request: prepare what it says now.
                if let Some(original) = &original
                    && app.live.set().and_then(|set| set.song(id)) != Some(original)
                {
                    let current = app.live.set().and_then(|set| set.song(id)).cloned();
                    let wanted = app.live.playback.want_play.is_some();
                    app.live.pending = None;
                    if let Some(current) = current {
                        app.prepare_live_song(current, Some(next.scene.clone()), None, window, cx);
                        if wanted {
                            app.live.playback.want_play =
                                app.live.pending.as_ref().map(|pending| pending.generation);
                        }
                    }
                    return false;
                }
                if let Some(pending) = &mut app.live.pending {
                    pending.cancel.host = None;
                }
                if !app.hand_over_live_song(Box::new(prepared), next, cx) {
                    let reason = app.live.notice.clone();
                    app.fail_live_preparation(id, reason, cx);
                    return false;
                }
                app.prepare_pitch_fields(window, cx);
                let change = app
                    .live
                    .pending
                    .as_mut()
                    .and_then(|pending| pending.change.take());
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
            change,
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

    /// The request in flight gave no rack: an edit is not saved and the old rack stays, and a
    /// cued song keeps Play off so the previous one does not start in its place.
    fn fail_live_preparation(&mut self, id: SongId, reason: String, cx: &mut Context<Self>) {
        let edit = self
            .live
            .pending
            .as_ref()
            .is_some_and(|pending| pending.change.is_some());
        // Nothing is left to hand over; dropping the request must not cancel a live rack.
        self.live.pending = None;
        self.live.playback.want_play = None;
        let headline = if edit {
            CHANGE_NOT_SAVED
        } else {
            PREPARE_FAILED
        };
        let problem: SharedString = format!("{}\n{reason}", headline.text(cx)).into();
        if !edit {
            self.live.playback.blocked = Some(id);
            self.live.playback.problems.insert(id, problem.clone());
        }
        self.live_notice(problem, cx);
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
            self.live.playback.incoming = Some(next);
            self.send_live_mix(cx);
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
                    Err(self.live.notice.clone())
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

    /// The engine confirmed the cued song at a block boundary. Returns whether it became current.
    pub(crate) fn acknowledge_live_song(&mut self, song: SongId, generation: u64) -> bool {
        let confirmed = self
            .live
            .playback
            .incoming
            .as_ref()
            .is_some_and(|next| next.id == song && next.generation == generation);
        if confirmed {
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
        confirmed
    }

    /// Replaces the current scene without touching the document.
    pub(crate) fn live_set_scene(
        &mut self,
        scene: Scene,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = &mut self.live.active else {
            return;
        };
        active.scene = scene;
        self.send_live_mix(cx);
        self.prepare_pitch_fields(window, cx);
        cx.notify();
    }

    /// Applies a document change, preparing the current song or the talk rack first if it
    /// depends on the change. A failed preparation leaves both as they were.
    pub(crate) fn live_change(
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
        if let Some(reason) = self
            .live_change_wait(&change, set, &next)
            .or_else(|| self.live_pitch_refusal(&change, set))
        {
            self.live_notice(reason.text(cx), cx);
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
                    self.clear_live_song(id, cx);
                }
                if self.live.playback.blocked == Some(id) {
                    self.live.playback.blocked = None;
                }
                self.live.playback.problems.remove(&id);
            }
            LiveChange::ReplaceSong(_) | LiveChange::SetAnalysis { .. } => {
                let changed = active.and_then(|id| {
                    let (old, new) = (set.song(id)?, next.song(id)?);
                    needs_prepare(old, new).then(|| new.clone())
                });
                if let Some(song) = changed {
                    if !self.live.editable() {
                        self.live_notice(STOP_TO_EDIT.text(cx), cx);
                        return;
                    }
                    let mut scene = self.live.active.as_ref().map(|active| active.scene.clone());
                    if let Some(scene) = &mut scene
                        && let Some(old) = set.song(song.id())
                    {
                        rebase_pitch(scene, old.preset(), song.preset());
                    }
                    self.prepare_live_song(song, scene, Some(change), window, cx);
                    return;
                }
                if let LiveChange::ReplaceSong(song) = &change {
                    let old = set.song(song.id()).map(|old| old.preset().clone());
                    self.live.playback.problems.remove(&song.id());
                    if active == Some(song.id()) {
                        self.refresh_live_active(song, cx);
                    } else if let Some(old) = old {
                        self.rebase_live_draft(&old, song.preset());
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

    /// Why `change`, which turns `set` into `next`, has to wait for what is being prepared.
    fn live_change_wait(
        &self,
        change: &LiveChange,
        set: &LiveSet,
        next: &LiveSet,
    ) -> Option<Message> {
        let touches = |id: SongId| match change {
            LiveChange::ReplaceSong(song) => song.id() == id,
            LiveChange::SetAnalysis { media, .. } => set
                .song(id)
                .is_some_and(|song| song.media().digest() == *media),
            _ => false,
        };
        // An edit in flight replaces its whole song, and Talk is replaced as a whole too.
        if self
            .live
            .pending
            .as_ref()
            .is_some_and(|pending| pending.change.is_some() && touches(pending.id))
            || (matches!(change, LiveChange::SetTalk(_)) && self.live.playback.talk_task.is_some())
        {
            return Some(WAIT_FOR_CHANGE);
        }
        // Preparing the current song again would drop the selection in flight, and a rack
        // already on its way to the engine would be out of date.
        let stale = |id: SongId| {
            set.song(id)
                .zip(next.song(id))
                .is_some_and(|(old, new)| needs_prepare(old, new))
        };
        let incoming = self.live.playback.incoming.as_ref().map(|song| song.id);
        let selecting = self.live.pending.is_some() || incoming.is_some();
        let current = self.live.active.as_ref().map(|active| active.id);
        (selecting && current.is_some_and(stale) || incoming.is_some_and(stale))
            .then_some(WAIT_FOR_SONG)
    }

    /// Why the pitch corrector of a song can't be changed by `change` as things are.
    fn live_pitch_refusal(&self, change: &LiveChange, set: &LiveSet) -> Option<Message> {
        let LiveChange::ReplaceSong(song) = change else {
            return None;
        };
        let old = set.song(song.id())?.preset();
        if old.pitch() == song.preset().pitch() {
            return None;
        }
        if replaces_pitch(old, song.preset())
            && self.live_pitch_unsaved(song.id(), old, song.preset())
        {
            return Some(SAVE_PITCH_FIRST);
        }
        // The song in use keeps its corrector until the new one is proven to fit a rack.
        if self
            .live
            .active
            .as_ref()
            .is_some_and(|active| active.id == song.id())
        {
            if self.live_output_format().is_none() {
                return Some(self.live_no_output());
            }
            if self.live.rack.preset_to_load(song.preset()).is_err() {
                return Some(NEEDS_APPROVAL);
            }
        }
        None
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
                // This runs inside the task being dropped; it has no further await.
                app.live.playback.talk_task = None;
                // With the engine gone there is no rack to replace: the next one is built
                // from the document.
                let inserts = match &change {
                    LiveChange::SetTalk(VocalPreset::Talk(talk)) => talk.inserts(),
                    _ => &[],
                };
                let replaced = prepared
                    .map_err(|error| preparation_failure(error, inserts, cx))
                    .and_then(|prepared| {
                        let alive = app.live.port.as_ref().is_some_and(LiveHandle::is_alive);
                        let command = LiveCommand::ReplaceTalk(Box::new(prepared));
                        if alive && !app.live_send(command, cx) {
                            return Err(app.live.notice.clone());
                        }
                        Ok(())
                    });
                match replaced {
                    Ok(()) => app.commit_live_change(change, window, cx),
                    Err(reason) => {
                        app.live_notice(format!("{}\n{reason}", CHANGE_NOT_SAVED.text(cx)), cx)
                    }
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
            Ok(()) => {
                self.live_changed(window, cx);
                self.pitch_committed(window, cx);
            }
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

    /// Removes the current song: the backing stops and the microphone goes off first. Another
    /// song already on its way to the engine stays selected.
    fn clear_live_song(&mut self, removed: SongId, cx: &mut Context<Self>) {
        self.stop_live_backing(cx);
        self.live_mic_off(cx);
        if self
            .live
            .playback
            .incoming
            .as_ref()
            .is_none_or(|song| song.id == removed)
        {
            self.live_send_if_streaming(LiveCommand::ClearSong, cx);
            self.live.playback.incoming = None;
        }
        self.live.active = None;
        self.live.playback.held = None;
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
