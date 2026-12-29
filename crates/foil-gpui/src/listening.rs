//! Hearing the mix and the reference in turn at the same loudness. Both sides are rendered
//! before they play, and only when the user asks to listen.

use std::{
    ops::Range,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use foil_audio::{
    AuditionCache, AuditionError, AuditionJob, AuditionPair, AuditionSide,
    AuditionState as Playback, AuditionStatus,
};

use crate::{
    analysis::status_line,
    arrange::{FoilApp, button, column, row},
    comparison::music_copy as copy,
    messages::{Message, Notice, project, reference as r, transport},
    theme::Palette,
};
use foil_project::{
    session::references::ReferenceId,
    time::{TICKS_PER_SECOND, Time},
};
use gpui_kit::{
    component::{Disableable as _, Selectable as _},
    prelude::*,
    *,
};

/// Work in the background. Dropping it cancels it.
pub(crate) struct Job {
    pub(crate) cancelled: Arc<AtomicBool>,
    pub(crate) _task: Task<()>,
}

impl Job {
    pub(crate) fn is(&self, token: &Arc<AtomicBool>) -> bool {
        Arc::ptr_eq(&self.cancelled, token)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Subject {
    Reference,
}

#[derive(Clone, PartialEq)]
enum Source {
    Reference { id: ReferenceId, start: Time },
}

/// Without a loop, this much is heard from the playhead on.
const LISTEN_SECONDS: u64 = 30;

#[derive(Default)]
pub(crate) struct Listening {
    side: AuditionSide,
    looping: bool,
    /// The last render, to listen again.
    ready: Option<(ListenKey, AuditionPair)>,
    preparing: Option<(ListenKey, Job)>,
    playing: Option<(u64, Subject)>,
    /// Why the passage of the key could not be heard.
    error: Option<(Option<ListenKey>, Notice)>,
    cache: Arc<Mutex<AuditionCache>>,
}

/// What a render is of.
#[derive(Clone, PartialEq)]
struct ListenKey {
    origin: u64,
    revision: u64,
    source: Source,
    mix: Range<Time>,
    rate_hz: u32,
}

impl ListenKey {
    /// Whether both came from the same choice. Plug-in edits may have been stored in between.
    fn same_choice(&self, other: &Self) -> bool {
        *self
            == Self {
                revision: self.revision,
                ..other.clone()
            }
    }
}

/// Closes temporary audio files away from the foreground.
fn discard<T: Send + 'static>(files: T, cx: &App) {
    cx.background_executor()
        .spawn(async move { drop(files) })
        .detach();
}

impl Listening {
    pub(super) fn release(self, cx: &App) {
        discard((self.ready, self.cache), cx);
    }
}

fn listen_failed(error: AuditionError) -> Notice {
    match error {
        AuditionError::Empty => r::NO_CLIPS.into(),
        AuditionError::EmptyRange => copy::EMPTY_RANGE.into(),
        error => Notice::detail(copy::RENDER_FAILED, error),
    }
}

impl FoilApp {
    /// What Listen plays now: the analyzed loop, or a while from the playhead on.
    fn listen_key(&self) -> Option<ListenKey> {
        let (id, start, _) = self.listening_reference()?;
        let mix = match self.loop_region().filter(|_| self.analysis.loop_only) {
            Some(region) => region,
            None => {
                let end = self.session.end_time();
                let playhead = self.session.tempo().time_at(self.transport.beat).ok();
                let from = playhead.filter(|at| *at < end).unwrap_or(Time::ZERO);
                let length = Time::from_ticks(LISTEN_SECONDS * TICKS_PER_SECOND);
                from..from.checked_add(length).map_or(end, |until| until.min(end))
            }
        };
        Some(ListenKey {
            origin: self.session.origin(),
            revision: self.session.revision(),
            source: Source::Reference { id, start },
            mix,
            rate_hz: self.comparison_rate().rate_hz,
        })
    }

    fn reference_blocked(&self) -> Option<Message> {
        self.output_busy().or_else(|| {
            self.comparison_rate()
                .analysis_only
                .then_some(copy::ANALYSIS_ONLY)
        })
    }

    fn reference_playback(&self) -> Option<&AuditionStatus> {
        let (generation, _) = self.listening.playing?;
        let status = self.audio.as_ref()?.status.audition.as_ref()?;
        (status.generation == generation).then_some(status)
    }

    fn reference_playing(&self) -> bool {
        self.reference_playback()
            .is_some_and(|status| matches!(status.state, Playback::Playing | Playback::Buffering))
    }

    /// Whether a comparison is heard, of versions or with a reference.
    pub(crate) fn audition_playing(&self) -> bool {
        self.music_audition_playing() || self.reference_playing()
    }

    /// Whether the output still has to be watched for the end of the reference.
    pub(crate) const fn listens(&self) -> bool {
        self.listening.playing.is_some()
    }

    fn toggle_listening(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if self.reference_playing() {
            self.stop_music_output(false);
            self.sync_audio_status(cx);
            return;
        }
        if self.listening.preparing.take().is_some() {
            return;
        }
        if self.reference_blocked().is_some() {
            return;
        }
        // The playhead has to stand still, as it says what to render.
        self.stop_playback(cx);
        let Some(chosen) = self.listen_key() else {
            return;
        };
        self.after_plugin_flush(window, cx, move |app, flushed, _, cx| {
            cx.notify();
            // The choice may have changed while the plug-ins answered.
            if app.listen_key().is_none_or(|key| !key.same_choice(&chosen)) {
                return;
            }
            match flushed {
                Ok(()) => app.listen_to_reference(cx),
                Err(error) => app.listening_failed(error),
            }
        });
    }

    fn listening_failed(&mut self, error: Notice) {
        self.listening.error = Some((self.listen_key(), error));
    }

    /// Plays the last render, or makes a new one if anything is different now.
    fn listen_to_reference(&mut self, cx: &mut Context<Self>) {
        if self.reference_blocked().is_some() {
            return;
        }
        let Some(key) = self.listen_key() else {
            return;
        };
        let Some((_, _, audio)) = self.listening_reference() else {
            return;
        };
        let audio = Arc::clone(audio);
        let listening = &mut self.listening;
        listening.error = None;
        if listening
            .ready
            .as_ref()
            .is_some_and(|(ready, _)| *ready == key)
        {
            self.play_reference(cx);
            return;
        }
        discard(listening.ready.take(), cx);
        let cache = Arc::clone(&listening.cache);
        let song = self.session.song_snapshot();
        let cancelled = Arc::new(AtomicBool::new(false));
        let token = Arc::clone(&cancelled);
        let current = Arc::clone(&cancelled);
        let wanted = key.clone();
        let work = cx.background_spawn(async move {
            let ListenKey {
                mix,
                source: Source::Reference { start, .. },
                rate_hz,
                ..
            } = wanted;
            let job = AuditionJob::against_reference(&song.open(), mix, audio, start, rate_hz)?;
            let mut cache = cache.lock().unwrap_or_else(|error| error.into_inner());
            job.render(&mut cache, || token.load(Ordering::Relaxed), |_, _| {})
        });
        let task = cx.spawn(async move |view, cx| {
            let rendered = work.await;
            view.update(cx, |app, cx| app.prepared_reference(&current, rendered, cx))
                .ok();
        });
        let job = Job {
            cancelled,
            _task: task,
        };
        listening.preparing = Some((key, job));
    }

    fn prepared_reference(
        &mut self,
        token: &Arc<AtomicBool>,
        rendered: Result<AuditionPair, AuditionError>,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
        let preparing = &mut self.listening.preparing;
        let Some((key, _job)) = preparing.take_if(|(_, job)| job.is(token)) else {
            return;
        };
        let current = self.listen_key().as_ref() == Some(&key);
        let listening = &mut self.listening;
        match rendered {
            // The playhead, the loop or the output may have changed during the render.
            Ok(pair) if !current => discard(pair, cx),
            Ok(pair) => {
                listening.ready = Some((key, pair));
                if self.reference_blocked().is_none() {
                    self.play_reference(cx);
                }
            }
            Err(AuditionError::Cancelled) => {}
            Err(AuditionError::Reference(error)) => self.fail_reference(error, cx),
            Err(_) if !current => {}
            Err(error) => self.listening_failed(listen_failed(error)),
        }
    }

    /// Without a match one side could be far louder than the other, so neither is heard.
    fn play_reference(&mut self, cx: &mut Context<Self>) {
        let ready = self.listening.ready.as_ref();
        if !ready.is_some_and(|(_, pair)| pair.report().matched) {
            return;
        }
        self.stop_piano_preview(cx);
        let listening = &mut self.listening;
        let Some((_, pair)) = &listening.ready else {
            return;
        };
        let Some(engine) = self.audio.as_mut().and_then(|audio| audio.engine.as_mut()) else {
            return;
        };
        match engine.start_audition(pair.clone(), listening.looping) {
            Ok(()) => {
                engine.select_audition(listening.side);
                self.sync_audio_status(cx);
                let audio = self.audio.as_ref();
                let status = audio.and_then(|audio| audio.status.audition.as_ref());
                self.listening.playing =
                    status.map(|status| (status.generation, Subject::Reference));
            }
            Err(error) => {
                self.listening_failed(Notice::detail(copy::PLAY_FAILED, error));
            }
        }
        self.ensure_audio_clock(cx);
    }

    fn select_reference_side(&mut self, side: AuditionSide, cx: &mut Context<Self>) {
        self.listening.side = side;
        if self.reference_playback().is_some()
            && let Some(engine) = self.audio.as_ref().and_then(|audio| audio.engine.as_ref())
        {
            engine.select_audition(side);
        }
        cx.notify();
    }

    /// Follows the output, which something else may have taken over.
    pub(crate) fn observe_listening(&mut self) {
        let fault = self.reference_playback().map(|status| {
            (status.state == Playback::Fault).then(|| match &status.failure {
                Some(detail) => Notice::detail(copy::PLAY_FAILED, detail),
                None => copy::PLAY_FAILED.into(),
            })
        });
        let listening = &mut self.listening;
        match fault {
            None => listening.playing = None,
            Some(Some(error)) if listening.error.is_none() => self.listening_failed(error),
            Some(_) => {}
        }
    }

    /// Gives the output back once the reference has ended.
    pub(crate) fn close_ended_listening(&mut self, cx: &mut Context<Self>) -> bool {
        let ended = self
            .reference_playback()
            .is_some_and(|status| matches!(status.state, Playback::Ended | Playback::Fault));
        if ended {
            self.stop_music_output(false);
            self.sync_audio_status(cx);
        }
        ended
    }

    /// Something else is about to be heard.
    pub(crate) fn cancel_listening_preparation(&mut self) {
        self.listening.preparing = None;
    }

    /// Ends listening because the song, the reference or its start is about to be another.
    pub(crate) fn stop_listening(&mut self, cx: &App) {
        let playing = self.reference_playback().is_some();
        let listening = &mut self.listening;
        listening.preparing = None;
        listening.playing = None;
        listening.error = None;
        if let Some(ready) = listening.ready.take() {
            discard(ready, cx);
        }
        if playing {
            self.stop_music_output(false);
        }
    }

    pub(crate) fn listening_controls(
        &self,
        subject: Subject,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let listening = &self.listening;
        let playing = listening
            .playing
            .is_some_and(|(_, active)| active == subject)
            && self.reference_playing();
        let preparing = listening.preparing.is_some();
        let blocked = self.reference_blocked().filter(|_| !playing);
        let action = if playing {
            transport::STOP
        } else if preparing {
            project::CANCEL
        } else {
            copy::LISTEN
        };
        // What was found out about another passage says nothing about this one.
        let key = self.listen_key();
        let ready = listening.ready.as_ref();
        let ready = ready.filter(|(ready, _)| playing || key.as_ref() == Some(ready));
        let matched = ready.map(|(_, pair)| {
            if pair.report().matched {
                (Role::Status, copy::MATCHED)
            } else {
                (Role::Alert, r::UNMATCHED)
            }
        });
        let error = listening.error.as_ref();
        let error = error.filter(|(failed, _)| *failed == key);
        let status = |id: &'static str, text: Message| {
            status_line(id, Role::Status, text.text(cx).into(), p)
        };
        column()
            .flex_none()
            .relative()
            .gap_1()
            .child(
                row()
                    .gap_1()
                    .flex_wrap()
                    .children(
                        [
                            ("reference-a", r::A_MIX, AuditionSide::A),
                            ("reference-b", r::B_REFERENCE, AuditionSide::B),
                        ]
                        .map(|(id, label, side)| {
                            button(id, label.text(cx))
                                .outline()
                                .tab_stop(true)
                                .selected(listening.side == side)
                                .toggled(listening.side == side)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.select_reference_side(side, cx);
                                }))
                        }),
                    )
                    .child(
                        button("reference-listen", action.text(cx))
                            .outline()
                            .tab_stop(true)
                            .disabled(blocked.is_some() && !preparing)
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.toggle_listening(window, cx);
                            })),
                    )
                    .child(
                        button("reference-loop", transport::LOOP.text(cx))
                            .outline()
                            .tab_stop(true)
                            .selected(listening.looping)
                            .toggled(listening.looping)
                            .disabled(playing)
                            .when(playing, |button| button.tooltip(copy::LOOP_HINT.text(cx)))
                            .on_click(cx.listener(|app, _, _, cx| {
                                let listening = &mut app.listening;
                                listening.looping = !listening.looping;
                                cx.notify();
                            })),
                    ),
            )
            .children(preparing.then(|| status("reference-preparing", r::PREPARING)))
            .children(blocked.map(|reason| status("reference-blocked", reason)))
            .children(error.map(|(_, error)| {
                status_line("reference-listen-error", Role::Alert, error.render(cx), p)
            }))
            .children(
                matched.map(|(role, text)| {
                    status_line("reference-match", role, text.text(cx).into(), p)
                }),
            )
    }
}

#[cfg(test)]
impl FoilApp {
    pub(crate) fn listening_range(&self) -> Option<Range<Time>> {
        Some(self.listen_key()?.mix)
    }
}
