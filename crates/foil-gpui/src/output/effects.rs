use super::{AudioWindow, FoilApp};
use crate::messages::{Notice, mixer as m};
use foil_audio::{AuEditorState, AudioEngine, EffectSlotStatus};
use foil_project::session::{
    Command, DeviceId, Session,
    routing::{RoutingEdit, RoutingOp},
};
use gpui_kit::{Context, Window};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

type Completion =
    Box<dyn FnOnce(&mut FoilApp, Result<(), Notice>, &mut Window, &mut Context<FoilApp>)>;

struct Flush {
    serial: u64,
    deadline: Instant,
    origin: u64,
    revision: u64,
    result: Option<Result<(), Notice>>,
    completion: Completion,
}

#[derive(Default)]
pub(super) struct EffectEditors {
    opened: BTreeSet<DeviceId>,
    events: Vec<AuEditorState>,
    flush: Option<Flush>,
}

impl EffectEditors {
    pub(super) fn poll(&mut self, engine: &mut AudioEngine, now: Instant) -> bool {
        if let Some(flush) = self.flush.as_mut().filter(|flush| flush.result.is_none()) {
            flush.result = match engine.poll_au_editor_flush(flush.serial) {
                Ok(true) => Some(Ok(())),
                Err(error) => Some(Err(Notice::detail(m::FLUSH_FAILED, error))),
                Ok(false) if now >= flush.deadline => Some(Err(m::FLUSH_FAILED.into())),
                Ok(false) => None,
            };
        }
        // A completed flush publishes its events before the command may proceed.
        let events = engine.drain_au_state_events();
        self.events.extend(events);
        !self.events.is_empty()
            || self
                .flush
                .as_ref()
                .is_some_and(|flush| flush.result.is_some())
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(super) fn retain_devices(&mut self, session: &Session) {
        self.opened
            .retain(|device| session.au_state(*device).is_some());
    }
}

impl AudioWindow {
    pub(crate) fn has_au_editors(&self) -> bool {
        !self.effects.opened.is_empty()
    }

    pub(crate) fn au_polling(&self) -> bool {
        self.has_au_editors() || self.au_flush_pending()
    }

    pub(crate) fn au_flush_pending(&self) -> bool {
        self.effects.flush.is_some()
    }

    pub(crate) fn au_probe_format(&self) -> (u32, u32) {
        let rate_hz = self
            .status
            .actual
            .as_ref()
            .map(|actual| &actual.choice)
            .or(self.status.selected.as_ref())
            .map_or(48_000, |choice| choice.rate_hz);
        (rate_hz, self.status.processing_block_frames.unwrap_or(512))
    }

    pub(crate) fn au_slot(&self, device: DeviceId) -> Option<&EffectSlotStatus> {
        self.status
            .effect_slots
            .iter()
            .find(|slot| slot.device == device)
    }

    pub(crate) fn au_editor_open(&self, device: DeviceId) -> bool {
        self.effects.opened.contains(&device)
    }

    #[cfg(test)]
    pub(crate) fn receive_test_au_event(&mut self, event: AuEditorState) {
        self.effects.opened.insert(event.device);
        self.effects.events.push(event);
    }
}

impl FoilApp {
    pub(crate) fn open_au_editor(&mut self, device: DeviceId, cx: &mut Context<Self>) {
        if self.session.au_state(device).is_none()
            || self.replacing()
            || self.refuse_during_recording(cx)
        {
            return;
        }
        let Some(audio) = &mut self.audio else {
            self.show_au_error(m::NO_EDITOR.into(), cx);
            return;
        };
        // The engine prepares the editor instance on the selected output's rate and block.
        if audio.status.selected.is_none() {
            self.show_au_error(m::EDITOR_NEEDS_OUTPUT.into(), cx);
            return;
        }
        let Some(engine) = &mut audio.engine else {
            self.show_au_error(m::NO_EDITOR.into(), cx);
            return;
        };
        match engine.open_au_editor(device, self.session.revision()) {
            Ok(()) => {
                audio.effects.opened.insert(device);
                self.error = None;
                self.ensure_audio_clock(cx);
                cx.notify();
            }
            Err(error) => self.show_au_error(Notice::detail(m::EDITOR_FAILED, error), cx),
        }
    }

    pub(crate) fn close_au_editor(
        &mut self,
        device: DeviceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.after_au_flush(window, cx, move |app, window_result, _, cx| {
            if let Err(error) = window_result {
                app.show_au_error(error, cx);
                return;
            }
            if let Some(audio) = &mut app.audio
                && let Some(engine) = &mut audio.engine
            {
                match engine.close_au_editor(device) {
                    Ok(()) => {
                        audio.effects.opened.remove(&device);
                    }
                    Err(error) => {
                        app.show_au_error(Notice::detail(m::EDITOR_FAILED, error), cx);
                    }
                }
                cx.notify();
            }
        });
    }

    pub(crate) fn retry_au(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(crate) fn show_au_error(&mut self, notice: Notice, cx: &mut Context<Self>) {
        self.error = Some(notice);
        cx.notify();
    }

    pub(crate) fn after_au_flush(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        completion: impl FnOnce(&mut Self, Result<(), Notice>, &mut Window, &mut Context<Self>)
        + 'static,
    ) {
        let Some(audio) = self.audio.as_mut().filter(|audio| audio.has_au_editors()) else {
            completion(self, Ok(()), window, cx);
            return;
        };
        if audio.effects.flush.is_some() {
            return;
        }
        let result = audio.engine.as_mut().map_or_else(
            || Err(m::FLUSH_FAILED.into()),
            |engine| {
                engine
                    .request_au_editor_flush()
                    .map_err(|error| Notice::detail(m::FLUSH_FAILED, error))
            },
        );
        match result {
            Ok(serial) => {
                audio.effects.flush = Some(Flush {
                    serial,
                    deadline: cx.background_executor().now() + Duration::from_secs(11),
                    origin: self.session.origin(),
                    revision: self.session.revision(),
                    result: None,
                    completion: Box::new(completion),
                });
                self.ensure_audio_clock(cx);
                cx.notify();
            }
            Err(error) => completion(self, Err(error), window, cx),
        }
    }

    pub(super) fn update_au_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if (self.recording_busy() || self.replacing() || self.version_pending())
            && !self
                .audio
                .as_ref()
                .is_some_and(AudioWindow::au_flush_pending)
        {
            return;
        }
        let Some(audio) = &mut self.audio else {
            return;
        };
        let origin = self.session.origin();
        let revision = self.session.revision();
        let flush = audio.effects.flush.take();
        let events = std::mem::take(&mut audio.effects.events);
        for event in events {
            let Some(audio) = &self.audio else {
                break;
            };
            if event.origin != origin
                || event.revision != revision
                || !audio.au_editor_open(event.device)
            {
                continue;
            }
            let Some(channel) = self
                .session
                .channels()
                .iter()
                .find(|channel| channel.inserts().contains(&event.device))
            else {
                continue;
            };
            let operation = RoutingOp::State {
                channel: channel.id(),
                device: event.device,
                state: event.state,
            };
            if !self.apply_au_state(
                Command::Routing(RoutingEdit::new(&self.session, operation)),
                window,
                cx,
            ) {
                if let Some(flush) = flush {
                    (flush.completion)(self, Err(m::FLUSH_FAILED.into()), window, cx);
                }
                return;
            }
        }
        if let Some(mut flush) = flush {
            if flush.origin != origin || flush.revision != revision {
                flush.result = Some(Err(m::FLUSH_STALE.into()));
            }
            flush.revision = self.session.revision();
            if let Some(result) = flush.result.take() {
                (flush.completion)(self, result, window, cx);
            } else if let Some(audio) = &mut self.audio {
                audio.effects.flush = Some(flush);
            }
        }
    }
}
