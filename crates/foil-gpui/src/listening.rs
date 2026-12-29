//! Hearing two sides in turn at the same loudness: the mix and the reference, or the song before
//! and after mastering. Both sides are rendered before they play, and only when the user asks to
//! listen.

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
    messages::{Message, Notice, mastering as m, project, reference as r, transport},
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
    Mastering,
}

#[derive(Clone, PartialEq)]
enum Source {
    Reference { id: ReferenceId, start: Time },
    Mastering,
}

impl Source {
    const fn subject(&self) -> Subject {
        match self {
            Self::Reference { .. } => Subject::Reference,
            Self::Mastering => Subject::Mastering,
        }
    }
}

/// The element ids of one subject's controls.
struct Ids {
    a: &'static str,
    b: &'static str,
    listen: &'static str,
    looping: &'static str,
    preparing: &'static str,
    blocked: &'static str,
    error: &'static str,
    matched: &'static str,
}

impl Subject {
    const fn ids(self) -> Ids {
        match self {
            Self::Reference => Ids {
                a: "reference-a",
                b: "reference-b",
                listen: "reference-listen",
                looping: "reference-loop",
                preparing: "reference-preparing",
                blocked: "reference-blocked",
                error: "reference-listen-error",
                matched: "reference-match",
            },
            Self::Mastering => Ids {
                a: "mastering-a",
                b: "mastering-b",
                listen: "mastering-listen",
                looping: "mastering-loop",
                preparing: "mastering-preparing",
                blocked: "mastering-listen-blocked",
                error: "mastering-listen-error",
                matched: "mastering-loudness-match",
            },
        }
    }

    const fn sides(self) -> (Message, Message) {
        match self {
            Self::Reference => (r::A_MIX, r::B_REFERENCE),
            Self::Mastering => (m::A_BEFORE, m::B_AFTER),
        }
    }
}

/// Without a loop, this much is heard from the playhead on.
const LISTEN_SECONDS: u64 = 30;

#[derive(Default)]
struct Choices {
    side: AuditionSide,
    looping: bool,
}

#[derive(Default)]
pub(crate) struct Listening {
    reference: Choices,
    mastering: Choices,
    capturing: Option<Subject>,
    /// The last render, to listen again.
    ready: Option<(ListenKey, AuditionPair)>,
    preparing: Option<(ListenKey, Job)>,
    playing: Option<(u64, Subject)>,
    /// Why the subject's passage of the key could not be heard.
    error: Option<(Subject, Option<ListenKey>, Notice)>,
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
    fn choices(&self, subject: Subject) -> &Choices {
        match subject {
            Subject::Reference => &self.reference,
            Subject::Mastering => &self.mastering,
        }
    }

    fn choices_mut(&mut self, subject: Subject) -> &mut Choices {
        match subject {
            Subject::Reference => &mut self.reference,
            Subject::Mastering => &mut self.mastering,
        }
    }

    fn pending(&self) -> Option<Subject> {
        self.capturing
            .or_else(|| self.preparing.as_ref().map(|(key, _)| key.source.subject()))
    }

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
    /// What Listen plays now: the loop, or a while from the playhead on. A reference takes the
    /// loop while the analysis does, mastering while the transport repeats it.
    fn listen_key(&self, subject: Subject) -> Option<ListenKey> {
        let (source, looped) = match subject {
            Subject::Reference => {
                let (id, start, _) = self.listening_reference()?;
                (Source::Reference { id, start }, self.analysis.loop_only)
            }
            Subject::Mastering => (Source::Mastering, self.transport.looping),
        };
        let mix = match self.loop_region().filter(|_| looped) {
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
            source,
            mix,
            rate_hz: self.comparison_rate().rate_hz,
        })
    }

    fn listening_blocked(&self, subject: Subject) -> Option<Message> {
        if subject == Subject::Mastering && !self.session.mastering_on() {
            return Some(m::NEEDS_ON);
        }
        self.output_busy().or_else(|| {
            self.comparison_rate()
                .analysis_only
                .then_some(copy::ANALYSIS_ONLY)
        })
    }

    fn listening_playback(&self) -> Option<&AuditionStatus> {
        let (generation, _) = self.listening.playing?;
        let status = self.audio.as_ref()?.status.audition.as_ref()?;
        (status.generation == generation).then_some(status)
    }

    /// What is heard now.
    fn heard(&self) -> Option<Subject> {
        let playing = self
            .listening_playback()
            .is_some_and(|status| matches!(status.state, Playback::Playing | Playback::Buffering));
        let (_, subject) = self.listening.playing?;
        playing.then_some(subject)
    }

    /// Whether a comparison is heard: of versions, with a reference or of mastering.
    pub(crate) fn audition_playing(&self) -> bool {
        self.music_audition_playing() || self.heard().is_some()
    }

    /// Whether the output still has to be watched for the end of what is heard.
    pub(crate) const fn listens(&self) -> bool {
        self.listening.playing.is_some()
    }

    fn toggle_listening(&mut self, subject: Subject, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if self.heard() == Some(subject) {
            self.stop_music_output(false);
            self.sync_audio_status(cx);
            return;
        }
        if self.listening.pending() == Some(subject) {
            self.cancel_listening_preparation();
            return;
        }
        if self.listening_blocked(subject).is_some() {
            return;
        }
        // The playhead has to stand still, as it says what to render.
        self.stop_playback(cx);
        let Some(chosen) = self.listen_key(subject) else {
            return;
        };
        self.listening.capturing = Some(subject);
        self.after_listening_flush(window, cx, move |app, flushed, _, cx| {
            if app.listening.capturing.take() != Some(subject) {
                return;
            }
            cx.notify();
            // The choice may have changed while the plug-ins answered.
            if app
                .listen_key(subject)
                .is_none_or(|key| !key.same_choice(&chosen))
            {
                return;
            }
            match flushed {
                Ok(()) => app.start_listening(subject, cx),
                Err(error) => app.listening_failed(subject, error),
            }
        });
    }

    fn listening_failed(&mut self, subject: Subject, error: Notice) {
        self.listening.error = Some((subject, self.listen_key(subject), error));
    }

    /// Plays the last render, or makes a new one if anything is different now.
    fn start_listening(&mut self, subject: Subject, cx: &mut Context<Self>) {
        if self.listening_blocked(subject).is_some() {
            return;
        }
        let Some(key) = self.listen_key(subject) else {
            return;
        };
        let reference = match key.source {
            Source::Reference { start, .. } => {
                let Some((_, _, audio)) = self.listening_reference() else {
                    return;
                };
                Some((Arc::clone(audio), start))
            }
            Source::Mastering => None,
        };
        let listening = &mut self.listening;
        listening.error = None;
        if listening
            .ready
            .as_ref()
            .is_some_and(|(ready, _)| *ready == key)
        {
            self.play_listening(cx);
            return;
        }
        discard(listening.ready.take(), cx);
        let cache = Arc::clone(&listening.cache);
        let song = self.session.song_snapshot();
        let cancelled = Arc::new(AtomicBool::new(false));
        let token = Arc::clone(&cancelled);
        let current = Arc::clone(&cancelled);
        let ListenKey { mix, rate_hz, .. } = key.clone();
        let work = cx.background_spawn(async move {
            let job = match reference {
                Some((audio, start)) => {
                    AuditionJob::against_reference(&song.open(), mix, audio, start, rate_hz)?
                }
                None => AuditionJob::mastering(&song.open(), mix, rate_hz)?,
            };
            let mut cache = cache.lock().unwrap_or_else(|error| error.into_inner());
            job.render(&mut cache, || token.load(Ordering::Relaxed), |_, _| {})
        });
        let task = cx.spawn(async move |view, cx| {
            let rendered = work.await;
            view.update(cx, |app, cx| app.prepared_listening(&current, rendered, cx))
                .ok();
        });
        let job = Job {
            cancelled,
            _task: task,
        };
        listening.preparing = Some((key, job));
    }

    fn prepared_listening(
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
        let subject = key.source.subject();
        let current = self.listen_key(subject).as_ref() == Some(&key);
        let listening = &mut self.listening;
        match rendered {
            // The playhead, the loop or the output may have changed during the render.
            Ok(pair) if !current => discard(pair, cx),
            Ok(pair) => {
                listening.ready = Some((key, pair));
                if self.listening_blocked(subject).is_none() {
                    self.play_listening(cx);
                }
            }
            Err(AuditionError::Cancelled) => {}
            Err(AuditionError::Reference(error)) => self.fail_reference(error, cx),
            Err(_) if !current => {}
            Err(error) => self.listening_failed(subject, listen_failed(error)),
        }
    }

    /// Without a match one side could be far louder than the other, so neither is heard.
    fn play_listening(&mut self, cx: &mut Context<Self>) {
        let ready = self.listening.ready.as_ref();
        if !ready.is_some_and(|(_, pair)| pair.report().matched) {
            return;
        }
        self.stop_piano_preview(cx);
        let listening = &mut self.listening;
        let Some((key, pair)) = &listening.ready else {
            return;
        };
        let subject = key.source.subject();
        let Some(engine) = self.audio.as_mut().and_then(|audio| audio.engine.as_mut()) else {
            return;
        };
        let choices = listening.choices(subject);
        match engine.start_audition(pair.clone(), choices.looping) {
            Ok(()) => {
                engine.select_audition(choices.side);
                self.sync_audio_status(cx);
                let audio = self.audio.as_ref();
                let status = audio.and_then(|audio| audio.status.audition.as_ref());
                self.listening.playing = status.map(|status| (status.generation, subject));
            }
            Err(error) => {
                self.listening_failed(subject, Notice::detail(copy::PLAY_FAILED, error));
            }
        }
        self.ensure_audio_clock(cx);
    }

    fn select_listening_side(
        &mut self,
        subject: Subject,
        side: AuditionSide,
        cx: &mut Context<Self>,
    ) {
        self.listening.choices_mut(subject).side = side;
        if self.heard() == Some(subject)
            && let Some(engine) = self.audio.as_ref().and_then(|audio| audio.engine.as_ref())
        {
            engine.select_audition(side);
        }
        cx.notify();
    }

    /// Follows the output, which something else may have taken over.
    pub(crate) fn observe_listening(&mut self) {
        let fault = self.listening_playback().map(|status| {
            (status.state == Playback::Fault).then(|| match &status.failure {
                Some(detail) => Notice::detail(copy::PLAY_FAILED, detail),
                None => copy::PLAY_FAILED.into(),
            })
        });
        let listening = &mut self.listening;
        match (fault, listening.playing) {
            (None, _) => listening.playing = None,
            (Some(Some(error)), Some((_, subject))) if listening.error.is_none() => {
                self.listening_failed(subject, error);
            }
            (Some(_), _) => {}
        }
    }

    /// Gives the output back once what was heard has ended.
    pub(crate) fn close_ended_listening(&mut self, cx: &mut Context<Self>) -> bool {
        let ended = self
            .listening_playback()
            .is_some_and(|status| matches!(status.state, Playback::Ended | Playback::Fault));
        if ended {
            self.stop_music_output(false);
            self.sync_audio_status(cx);
        }
        ended
    }

    /// Something else is about to be heard.
    pub(crate) fn cancel_listening_preparation(&mut self) -> bool {
        let pending = self.listening.pending().is_some();
        self.listening.capturing = None;
        self.listening.preparing = None;
        pending
    }

    /// Ends listening because the song, the reference or its start is about to be another.
    /// Mastering is part of the song.
    pub(crate) fn stop_listening(&mut self, cx: &App) {
        self.listening.capturing = None;
        self.invalidate_listening(cx);
    }

    /// A plug-in capture can itself edit the song. Its flush checks the revision before
    /// allowing the request to render the newly captured settings.
    pub(crate) fn invalidate_listening(&mut self, cx: &App) {
        let playing = self.listening_playback().is_some();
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
        let ids = subject.ids();
        let (a, b) = subject.sides();
        let playing = self.heard() == Some(subject);
        let preparing = listening.pending() == Some(subject);
        let choices = listening.choices(subject);
        let blocked = self.listening_blocked(subject).filter(|_| !playing);
        let action = if playing {
            transport::STOP
        } else if preparing {
            project::CANCEL
        } else {
            copy::LISTEN
        };
        // What was found out about another passage says nothing about this one.
        let key = self.listen_key(subject);
        let ready = listening.ready.as_ref();
        let ready = ready.filter(|(ready, _)| {
            ready.source.subject() == subject && (playing || key.as_ref() == Some(ready))
        });
        let matched = ready.map(|(_, pair)| {
            if pair.report().matched {
                (Role::Status, copy::MATCHED)
            } else {
                (Role::Alert, r::UNMATCHED)
            }
        });
        let error = listening.error.as_ref();
        let error = error.filter(|(failed, at, _)| *failed == subject && *at == key);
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
                        [(ids.a, a, AuditionSide::A), (ids.b, b, AuditionSide::B)].map(
                            |(id, label, side)| {
                                button(id, label.text(cx))
                                    .outline()
                                    .tab_stop(true)
                                    .selected(choices.side == side)
                                    .toggled(choices.side == side)
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        app.select_listening_side(subject, side, cx);
                                    }))
                            },
                        ),
                    )
                    .child(
                        button(ids.listen, action.text(cx))
                            .outline()
                            .tab_stop(true)
                            .disabled(blocked.is_some() && !preparing)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.toggle_listening(subject, window, cx);
                            })),
                    )
                    .child(
                        button(ids.looping, transport::LOOP.text(cx))
                            .outline()
                            .tab_stop(true)
                            .selected(choices.looping)
                            .toggled(choices.looping)
                            .disabled(playing)
                            .when(playing, |button| button.tooltip(copy::LOOP_HINT.text(cx)))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                let choices = app.listening.choices_mut(subject);
                                choices.looping = !choices.looping;
                                cx.notify();
                            })),
                    ),
            )
            .children(preparing.then(|| status(ids.preparing, r::PREPARING)))
            .children(blocked.map(|reason| status(ids.blocked, reason)))
            .children(
                error.map(|(_, _, error)| status_line(ids.error, Role::Alert, error.render(cx), p)),
            )
            .children(
                matched.map(|(role, text)| status_line(ids.matched, role, text.text(cx).into(), p)),
            )
    }
}

#[cfg(test)]
impl FoilApp {
    pub(crate) fn listening_range(&self) -> Option<Range<Time>> {
        Some(self.listen_key(Subject::Reference)?.mix)
    }

    pub(crate) fn mastering_listening_range(&self) -> Option<Range<Time>> {
        Some(self.listen_key(Subject::Mastering)?.mix)
    }
}
