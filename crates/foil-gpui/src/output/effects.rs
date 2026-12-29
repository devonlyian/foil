use super::{AudioWindow, FoilApp};
use crate::messages::{Message, Notice, catalog, mixer as m, notice, timeline};
use foil_audio::{
    AudioEngine, EffectFailureKind, EffectSlotState, EffectSlotStatus, ParameterList,
    PluginEditorState,
};
use foil_project::session::{
    ChannelId, Command, DeviceId, Session,
    routing::{RoutingEdit, RoutingOp},
};
use gpui_kit::{Context, Window};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        mpsc::{Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

type Completion =
    Box<dyn FnOnce(&mut FoilApp, Result<(), Notice>, &mut Window, &mut Context<FoilApp>)>;

const EDITOR_TIMEOUT: Duration = Duration::from_secs(11);

catalog! { "effects":
    const RECOVER_INSTRUMENT_HINT =
        "Open the track’s instrument menu to retry or replace it.",
        "트랙의 악기 메뉴에서 다시 시도하거나 악기를 교체하세요.";
    const REPLACE_INSTRUMENT_HINT =
        "Open the track’s instrument menu to replace it.",
        "트랙의 악기 메뉴에서 악기를 교체하세요.";
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RenderRequest {
    Listen,
    Match,
    Print,
}

struct Flush {
    serial: Option<u64>,
    deadline: Instant,
    origin: u64,
    revision: u64,
    closing: Option<DeviceId>,
    render: Option<RenderRequest>,
    result: Option<Result<(), Notice>>,
    completion: Completion,
}

enum Editor {
    Opening(Receiver<Result<(), Arc<str>>>),
    Open,
    // The panel closed cleanly, but its final state has not been applied yet.
    Closed,
    CaptureFailed,
}

#[derive(Default)]
pub(super) struct EffectEditors {
    opened: BTreeMap<DeviceId, Editor>,
    events: Vec<PluginEditorState>,
    flush: Option<Flush>,
    open_error: Option<Arc<str>>,
    asked: Vec<(DeviceId, Receiver<ParameterList>)>,
    answered: Vec<(DeviceId, ParameterList)>,
}

impl EffectEditors {
    pub(super) fn poll(
        &mut self,
        engine: &mut AudioEngine,
        slots: &[EffectSlotStatus],
        now: Instant,
    ) -> bool {
        let before = self.opened.len();
        self.opened.retain(|device, editor| {
            let Editor::Opening(receipt) = editor else {
                return true;
            };
            match receipt.try_recv() {
                Ok(Err(reason)) => {
                    self.open_error = Some(reason);
                    return false;
                }
                Ok(Ok(())) => *editor = Editor::Closed,
                Err(_) => {
                    if slots
                        .iter()
                        .any(|slot| slot.device == *device && slot.editor_open)
                    {
                        *editor = Editor::Open;
                    }
                }
            }
            true
        });
        if let Some(flush) = self.flush.as_mut().filter(|flush| flush.result.is_none()) {
            let failure = flush.failure();
            flush.result = if now >= flush.deadline {
                Some(Err(failure.into()))
            } else if let Some(serial) = flush.serial {
                match engine.poll_plugin_editor_flush(serial) {
                    Ok(true) => Some(Ok(())),
                    Err(error) => Some(Err(Notice::detail(failure, error))),
                    Ok(false) => None,
                }
            } else if self
                .opened
                .values()
                .any(|editor| matches!(editor, Editor::Opening(_)))
            {
                // A flush taken before the native panel opens cannot capture its edits.
                None
            } else if self
                .opened
                .values()
                .all(|editor| matches!(editor, Editor::Closed))
            {
                Some(Ok(()))
            } else {
                flush.submit(engine, now).err().map(Err)
            };
        }
        self.asked.retain(|(device, answer)| {
            let list = match answer.try_recv() {
                Ok(list) => list,
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => {
                    Err("The plug-in restarted before it answered. Try again.".into())
                }
            };
            self.answered.push((*device, list));
            false
        });
        // A clean close or completed flush queues state before acknowledging.
        self.events.extend(engine.drain_plugin_state_events());
        for event in &self.events {
            if let Some(editor @ Editor::Opening(_)) = self.opened.get_mut(&event.device) {
                *editor = Editor::Open;
            }
        }
        before != self.opened.len()
            || !self.events.is_empty()
            || self
                .flush
                .as_ref()
                .is_some_and(|flush| flush.result.is_some())
    }

    pub(super) fn take_open_error(&mut self) -> Option<Arc<str>> {
        self.open_error.take()
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(super) fn retain_devices(&mut self, session: &Session) {
        self.opened
            .retain(|device, _| session.plugin_state(*device).is_some());
        self.events
            .retain(|event| self.opened.contains_key(&event.device));
    }

    fn reconcile_open(&mut self, slots: &[EffectSlotStatus]) -> bool {
        let before = self.opened.len();
        self.opened.retain(|device, editor| {
            if self.flush.is_some() || self.events.iter().any(|event| event.device == *device) {
                return true;
            }
            match editor {
                Editor::Opening(_) | Editor::CaptureFailed => true,
                Editor::Closed => false,
                Editor::Open => {
                    slots
                        .iter()
                        .find(|slot| slot.device == *device)
                        .is_none_or(|slot| {
                            slot.editor_open
                                || slot.state == EffectSlotState::Preparing
                                || slot.failure.is_some()
                        })
                }
            }
        });
        before != self.opened.len()
    }
}

impl Flush {
    fn submit(&mut self, engine: &mut AudioEngine, now: Instant) -> Result<(), Notice> {
        self.serial = Some(
            match self.closing {
                Some(device) => engine.request_plugin_editor_close(device),
                None => engine.request_plugin_editor_flush(),
            }
            .map_err(|error| Notice::detail(self.failure(), error))?,
        );
        self.deadline = now + EDITOR_TIMEOUT;
        Ok(())
    }

    fn failure(&self) -> Message {
        if self.closing.is_some() {
            m::EDITOR_FAILED
        } else {
            m::FLUSH_FAILED
        }
    }
}

impl AudioWindow {
    pub(crate) fn has_plugin_editors(&self) -> bool {
        !self.effects.opened.is_empty()
    }

    pub(crate) fn plugin_polling(&self) -> bool {
        self.has_plugin_editors() || self.plugin_flush_pending() || !self.effects.asked.is_empty()
    }

    pub(crate) fn plugin_flush_pending(&self) -> bool {
        self.effects.flush.is_some()
    }

    pub(crate) fn plugin_probe_format(&self) -> (u32, u32) {
        let rate_hz = self
            .status
            .actual
            .as_ref()
            .map(|actual| &actual.choice)
            .or(self.status.selected.as_ref())
            .map_or(48_000, |choice| choice.rate_hz);
        (rate_hz, self.status.processing_block_frames.unwrap_or(512))
    }

    pub(crate) fn plugin_slot(&self, device: DeviceId) -> Option<&EffectSlotStatus> {
        self.status
            .effect_slots
            .iter()
            .find(|slot| slot.device == device)
    }

    fn parameter_failure(&self, device: DeviceId) -> Option<Notice> {
        let slot = self.plugin_slot(device).filter(|slot| {
            matches!(
                slot.state,
                EffectSlotState::Failed | EffectSlotState::AutoBypassed
            )
        })?;
        let failure = slot.failure;
        Some(notice!(
            timeline::parameters_unavailable,
            reason = failure.map_or(m::EFFECT_FAILED, m::effect_failure) => copy
        ))
    }

    pub(crate) fn plugin_editor_open(&self, device: DeviceId) -> bool {
        self.effects.opened.contains_key(&device)
    }

    #[cfg(test)]
    pub(crate) fn receive_test_plugin_event(&mut self, event: PluginEditorState) {
        self.effects
            .opened
            .entry(event.device)
            .or_insert(Editor::Open);
        self.effects.events.push(event);
    }
}

impl FoilApp {
    /// Asks the running plug-in. `list_parameters` gets the answer.
    pub(crate) fn request_plugin_parameters(
        &mut self,
        channel: ChannelId,
        device: DeviceId,
        cx: &mut Context<Self>,
    ) -> Result<(), Notice> {
        if self.session.bypassed(channel, device) {
            return Err(timeline::PARAMETERS_BYPASSED.into());
        }
        let failure = self
            .audio
            .as_ref()
            .and_then(|audio| audio.parameter_failure(device));
        let Some((audio, engine)) = self
            .audio
            .as_mut()
            .filter(|audio| audio.status.selected.is_some())
            .and_then(|audio| Some((&mut audio.effects, audio.engine.as_mut()?)))
        else {
            return Err(timeline::PARAMETERS_OFFLINE.into());
        };
        if let Some(failure) = failure {
            return Err(failure);
        }
        let list = engine
            .plugin_parameters(device)
            .map_err(|error| Notice::detail(timeline::PARAMETERS_FAILED, error))?;
        audio.asked.push((device, list));
        self.ensure_audio_clock(cx);
        Ok(())
    }

    pub(super) fn receive_plugin_parameters(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(audio) = &mut self.audio else {
            return;
        };
        for (device, list) in std::mem::take(&mut audio.effects.answered) {
            let list = list.map_err(|reason| {
                self.audio
                    .as_ref()
                    .and_then(|audio| audio.parameter_failure(device))
                    .unwrap_or_else(|| Notice::detail(timeline::PARAMETERS_FAILED, reason))
            });
            self.list_parameters(device, list, window, cx);
        }
    }

    pub(crate) fn open_plugin_editor(&mut self, device: DeviceId, cx: &mut Context<Self>) {
        if self.session.plugin_state(device).is_none()
            || self.replacing()
            || self.refuse_during_recording(cx)
        {
            return;
        }
        // Foil draws a built-in effect's editor itself; no host or output is needed.
        if self
            .session
            .plugin_state(device)
            .is_some_and(|unit| unit.key().built_in().is_some())
        {
            self.open_effect_window(device, cx);
            return;
        }
        let Some(audio) = &mut self.audio else {
            self.show_plugin_error(m::NO_EDITOR.into(), cx);
            return;
        };
        if audio.plugin_flush_pending()
            || matches!(audio.effects.opened.get(&device), Some(Editor::Opening(_)))
        {
            return;
        }
        // The engine prepares the editor instance on the selected output's rate and block.
        if audio.status.selected.is_none() {
            self.show_plugin_error(m::EDITOR_NEEDS_OUTPUT.into(), cx);
            return;
        }
        let Some(engine) = &mut audio.engine else {
            self.show_plugin_error(m::NO_EDITOR.into(), cx);
            return;
        };
        match engine.open_plugin_editor(device, self.session.revision()) {
            Ok(receipt) => {
                audio
                    .effects
                    .opened
                    .entry(device)
                    .or_insert(Editor::Opening(receipt));
                self.error = None;
                self.ensure_audio_clock(cx);
                cx.notify();
            }
            Err(error) => self.show_plugin_error(Notice::detail(m::EDITOR_FAILED, error), cx),
        }
    }

    pub(crate) fn close_plugin_editor(
        &mut self,
        device: DeviceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A built-in effect has no host state to capture first.
        if self.effect_windows.iter().any(|open| open.device == device) {
            self.close_effect_window(device, cx);
            return;
        }
        self.after_plugin_close(device, window, cx, |app, result, _, cx| {
            if let Err(error) = result {
                app.show_plugin_error(error, cx);
            }
        });
    }

    pub(crate) fn after_plugin_close(
        &mut self,
        device: DeviceId,
        window: &mut Window,
        cx: &mut Context<Self>,
        completion: impl FnOnce(&mut Self, Result<(), Notice>, &mut Window, &mut Context<Self>)
        + 'static,
    ) {
        if self
            .audio
            .as_ref()
            .is_some_and(AudioWindow::plugin_flush_pending)
        {
            completion(self, Err(m::FLUSHING.into()), window, cx);
            return;
        }
        self.after_plugin_flush(window, cx, move |app, result, window, cx| {
            if result.is_err()
                || !app
                    .audio
                    .as_ref()
                    .is_some_and(|audio| audio.plugin_editor_open(device))
            {
                completion(app, result, window, cx);
                return;
            }
            app.await_plugin_editor(Some(device), None, window, cx, Box::new(completion));
        });
    }

    pub(crate) fn retry_plugin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refuse_during_recording(cx) {
            return;
        }
        if let Some(audio) = &mut self.audio
            && let Some(engine) = &mut audio.engine
        {
            let result = engine.retry();
            audio.record(result);
            self.sync_audio_status(cx);
            self.ensure_audio_clock(cx);
            cx.notify();
        } else {
            self.retry_audio_output(window, cx);
        }
    }

    pub(crate) fn show_plugin_error(&mut self, notice: Notice, cx: &mut Context<Self>) {
        self.error = Some(notice);
        cx.notify();
    }

    pub(crate) fn after_plugin_flush(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        completion: impl FnOnce(&mut Self, Result<(), Notice>, &mut Window, &mut Context<Self>)
        + 'static,
    ) {
        if self
            .audio
            .as_ref()
            .is_some_and(AudioWindow::plugin_flush_pending)
        {
            return;
        }
        if !self
            .audio
            .as_ref()
            .is_some_and(AudioWindow::has_plugin_editors)
        {
            completion(self, Ok(()), window, cx);
            return;
        }
        self.await_plugin_editor(None, None, window, cx, Box::new(completion));
    }

    pub(crate) fn after_listening_flush(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        completion: impl FnOnce(&mut Self, Result<(), Notice>, &mut Window, &mut Context<Self>)
        + 'static,
    ) {
        self.after_render_flush(RenderRequest::Listen, window, cx, completion);
    }

    pub(crate) fn after_matching_flush(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        completion: impl FnOnce(&mut Self, Result<(), Notice>, &mut Window, &mut Context<Self>)
        + 'static,
    ) {
        self.after_render_flush(RenderRequest::Match, window, cx, completion);
    }

    pub(crate) fn after_print_flush(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        completion: impl FnOnce(&mut Self, Result<(), Notice>, &mut Window, &mut Context<Self>)
        + 'static,
    ) {
        self.after_render_flush(RenderRequest::Print, window, cx, completion);
    }

    fn after_render_flush(
        &mut self,
        request: RenderRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
        completion: impl FnOnce(&mut Self, Result<(), Notice>, &mut Window, &mut Context<Self>)
        + 'static,
    ) {
        if let Some(flush) = self
            .audio
            .as_mut()
            .and_then(|audio| audio.effects.flush.as_mut())
        {
            if flush.render != Some(request) || flush.origin != self.session.origin() {
                completion(self, Err(m::FLUSHING.into()), window, cx);
                return;
            }
            // The old request was cancelled, not the host's capture. Drain its reply,
            // then capture again so the replacement hears edits made in between.
            flush.revision = self.session.revision();
            flush.completion = Box::new(move |app, result, window, cx| match result {
                Ok(()) => app.after_render_flush(request, window, cx, completion),
                Err(error) => completion(app, Err(error), window, cx),
            });
        } else if self
            .audio
            .as_ref()
            .is_some_and(AudioWindow::has_plugin_editors)
        {
            self.await_plugin_editor(None, Some(request), window, cx, Box::new(completion));
        } else {
            completion(self, Ok(()), window, cx);
        }
    }

    fn await_plugin_editor(
        &mut self,
        closing: Option<DeviceId>,
        render: Option<RenderRequest>,
        window: &mut Window,
        cx: &mut Context<Self>,
        completion: Completion,
    ) {
        let audio = self
            .audio
            .as_mut()
            .expect("tracked AU editor has an audio window");
        let now = cx.background_executor().now();
        let mut flush = Flush {
            serial: None,
            deadline: now + EDITOR_TIMEOUT,
            origin: self.session.origin(),
            revision: self.session.revision(),
            closing,
            render,
            result: None,
            completion,
        };
        let result = match audio.engine.as_mut() {
            None => Err(flush.failure().into()),
            Some(_)
                if audio
                    .effects
                    .opened
                    .values()
                    .any(|editor| matches!(editor, Editor::Opening(_))) =>
            {
                Ok(())
            }
            Some(engine) => flush.submit(engine, now),
        };
        if let Err(error) = result {
            (flush.completion)(self, Err(error), window, cx);
            return;
        }
        audio.effects.flush = Some(flush);
        self.ensure_audio_clock(cx);
        cx.notify();
    }

    pub(super) fn update_plugin_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if (self.recording_busy() || self.replacing() || self.version_pending())
            && !self
                .audio
                .as_ref()
                .is_some_and(AudioWindow::plugin_flush_pending)
        {
            return;
        }
        let Some(audio) = &mut self.audio else {
            return;
        };
        let origin = self.session.origin();
        let revision = self.session.revision();
        let mut flush = audio.effects.flush.take();
        let mut events = std::mem::take(&mut audio.effects.events);
        for event in events.drain(..) {
            if event.origin != origin
                || !self
                    .audio
                    .as_ref()
                    .is_some_and(|audio| audio.plugin_editor_open(event.device))
            {
                continue;
            }
            let mut channels = self
                .session
                .channels()
                .iter()
                .chain(self.session.mastering());
            let Some(channel) = channels.find(|channel| {
                channel.instrument_device() == Some(event.device)
                    || channel.inserts().contains(&event.device)
            }) else {
                continue;
            };
            if event.revision != revision {
                if let Some(flush) = &mut flush
                    && self.session.plugin_state(event.device).is_some_and(|unit| {
                        (unit.state(), unit.own()) != (&event.state, &event.own)
                    })
                {
                    flush.result = Some(Err(m::FLUSH_STALE.into()));
                    if let Some(audio) = &mut self.audio
                        && let Some(editor) = audio.effects.opened.get_mut(&event.device)
                    {
                        *editor = Editor::CaptureFailed;
                    }
                }
                continue;
            }
            let operation = RoutingOp::State {
                channel: channel.id(),
                device: event.device,
                state: event.state,
                own: event.own,
                version: event.version,
            };
            if !self.apply_plugin_state(
                Command::Routing(RoutingEdit::new(&self.session, operation)),
                window,
                cx,
            ) {
                if let Some(audio) = &mut self.audio
                    && let Some(editor) = audio.effects.opened.get_mut(&event.device)
                {
                    *editor = Editor::CaptureFailed;
                }
                if let Some(flush) = flush {
                    (flush.completion)(self, Err(m::FLUSH_FAILED.into()), window, cx);
                }
                return;
            }
        }
        let Some(audio) = &mut self.audio else {
            return;
        };
        if audio.effects.events.is_empty() {
            audio.effects.events = events;
        }
        let completed = flush.and_then(|mut flush| {
            if flush.origin != origin || flush.revision != revision {
                flush.result = Some(Err(m::FLUSH_STALE.into()));
            }
            flush.revision = self.session.revision();
            if let Some(result) = flush.result.take() {
                if result.is_ok() {
                    if let Some(device) = flush.closing {
                        audio.effects.opened.remove(&device);
                    } else {
                        for editor in audio.effects.opened.values_mut() {
                            if matches!(editor, Editor::CaptureFailed) {
                                *editor = Editor::Open;
                            }
                        }
                    }
                } else if flush.serial.is_some() {
                    for (device, editor) in &mut audio.effects.opened {
                        if flush.closing.is_none_or(|closing| closing == *device)
                            && !matches!(editor, Editor::Opening(_))
                        {
                            *editor = Editor::CaptureFailed;
                        }
                    }
                }
                Some((flush.completion, result))
            } else {
                audio.effects.flush = Some(flush);
                None
            }
        });
        if audio.effects.reconcile_open(&audio.status.effect_slots) {
            cx.notify();
        }
        if let Some((completion, result)) = completed {
            completion(self, result, window, cx);
        }
    }
}

pub(super) fn instrument_failure(
    session: &Session,
    previous: &[EffectSlotStatus],
    slots: &[EffectSlotStatus],
) -> Option<Notice> {
    slots.iter().find_map(|slot| {
        if slot.state != EffectSlotState::Failed
            || previous.iter().any(|old| {
                old.device == slot.device
                    && old.state == slot.state
                    && old.failure == slot.failure
                    && old.reason == slot.reason
            })
        {
            return None;
        }
        let channel = session
            .channels()
            .iter()
            .find(|channel| channel.instrument_device() == Some(slot.device))?;
        let name = channel.name().to_owned();
        let failure = slot.failure;
        let reason = slot.reason.clone();
        Some(Notice::formatted(move |locale| {
            let mut text = format!("{}: {name}", m::INSTRUMENT_FAILED.in_locale(locale));
            if let Some(kind) = failure
                && kind != EffectFailureKind::Render
            {
                text.push('\n');
                let reason = if kind == EffectFailureKind::Unavailable {
                    m::INSTRUMENT_UNSUPPORTED
                } else {
                    m::effect_failure(kind)
                };
                text.push_str(reason.in_locale(locale));
            }
            if let Some(reason) = &reason
                && !matches!(
                    failure,
                    Some(EffectFailureKind::Unavailable | EffectFailureKind::InstrumentOverflow)
                )
            {
                text.push('\n');
                text.push_str(reason);
            }
            text.push('\n');
            text.push_str(if failure == Some(EffectFailureKind::Unavailable) {
                REPLACE_INSTRUMENT_HINT.in_locale(locale)
            } else {
                RECOVER_INSTRUMENT_HINT.in_locale(locale)
            });
            text
        }))
    })
}
