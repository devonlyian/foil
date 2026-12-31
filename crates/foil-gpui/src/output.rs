use std::{
    collections::BTreeMap,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use foil_audio::{
    AudioEngine, AudioError, DeviceCatalog, EngineStatus, MeterBallistics, MonitoringMode,
    OutputChoice, PlaybackState,
};
use foil_project::{
    session::{ChannelId, DeviceId, Param, Session, effects::EffectParameter},
    time::Time,
};
use gpui_kit::{
    component::{
        Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    prelude::*,
    *,
};

use crate::{
    app_assets::StudioIcon,
    arrange::{FoilApp, button, chrome_group, column, row},
    messages::{Locale, Notice, output as m},
    preferences::{settings_choice, settings_group, settings_readout},
    theme::{palette, unit},
    transport::footer_value_caption,
};

actions!(foil_output, [OpenOutput]);

mod effects;
pub(crate) use effects::CATALOG as EFFECTS_CATALOG;
use effects::EffectEditors;

// Below the console scale and below the useful numeric display range. Setting
// only the sides to silence preserves the overload latch and its reset serial.
const METER_FLOOR_DB: f32 = -96.;

#[derive(Clone, Copy)]
enum CatalogRequest {
    Refresh,
    Apply { close: bool },
}

struct OutputDialog {
    draft: Option<OutputChoice>,
    edited: bool,
    details: bool,
    pending: Option<(Arc<DeviceCatalog>, CatalogRequest)>,
}

pub(crate) struct AudioWindow {
    pub(crate) engine: Option<AudioEngine>,
    pub(crate) status: EngineStatus,
    pub(crate) follow: bool,
    pub(crate) follow_enabled: bool,
    pub(crate) project_ready: bool,
    pub(crate) window: AnyWindowHandle,
    error: Option<Notice>,
    meters: BTreeMap<ChannelId, MeterBallistics>,
    effects: EffectEditors,
    last_poll: Instant,
    toolbar: FocusHandle,
    footer: FocusHandle,
    summary: FocusHandle,
    dialog: Option<OutputDialog>,
    notifications: Option<Task<()>>,
    _panic_key: Option<Subscription>,
    _release: Subscription,
    lease: Option<Rc<()>>,
    #[cfg(test)]
    retry_engine: Option<AudioEngine>,
}

impl AudioWindow {
    pub(crate) fn new(
        engine: Result<AudioEngine, AudioError>,
        lease: Rc<()>,
        session: &Session,
        window: &mut Window,
        cx: &mut Context<FoilApp>,
    ) -> Self {
        let view = cx.weak_entity();
        let panic_key = cx.intercept_keystrokes(move |event, window, cx| {
            let stroke = &event.keystroke;
            let mods = stroke.modifiers;
            // macOS folds Shift into punctuation before delivering the keystroke.
            if mods.control
                && !mods.alt
                && !mods.platform
                && !mods.function
                && matches!(
                    (stroke.key.as_str(), mods.shift),
                    (".", true) | (">", false)
                )
                && view
                    .update(cx, |app, cx| app.panic_audio(window, cx))
                    .is_ok()
            {
                cx.stop_propagation();
            }
        });
        let release = cx.on_release(|app, cx| app.release_audio(cx));
        let mut audio = Self {
            engine: None,
            status: EngineStatus::default(),
            follow: false,
            follow_enabled: true,
            project_ready: false,
            window: window.window_handle(),
            error: None,
            meters: BTreeMap::new(),
            effects: EffectEditors::default(),
            last_poll: cx.background_executor().now(),
            toolbar: cx.focus_handle().tab_stop(true),
            footer: cx.focus_handle().tab_stop(true),
            summary: cx.focus_handle().tab_stop(true),
            dialog: None,
            notifications: None,
            _panic_key: Some(panic_key),
            _release: release,
            lease: Some(lease),
            #[cfg(test)]
            retry_engine: None,
        };
        audio.install(engine, session, window, cx);
        audio
    }

    #[cfg(test)]
    pub(crate) fn with_retry_engine(mut self, engine: AudioEngine) -> Self {
        self.retry_engine = Some(engine);
        self
    }

    fn create_engine(&mut self) -> Result<AudioEngine, AudioError> {
        #[cfg(test)]
        if let Some(engine) = self.retry_engine.take() {
            return Ok(engine);
        }
        AudioEngine::new()
    }

    fn install(
        &mut self,
        engine: Result<AudioEngine, AudioError>,
        session: &Session,
        window: &mut Window,
        cx: &mut Context<FoilApp>,
    ) {
        match engine {
            Ok(mut engine) => {
                if self.status.panic_latched {
                    engine.panic_output();
                }
                let result = engine.set_project(session);
                self.project_ready = result.is_ok();
                self.record(result);
                let wake = engine.notifications();
                self.status = engine.poll();
                self.engine = Some(engine);
                self.notifications = Some(cx.spawn_in(window, async move |view, cx| {
                    loop {
                        let disconnected = wake.recv().await.is_err();
                        if view
                            .update_in(cx, |app, window, cx| {
                                if disconnected
                                    && let Some(audio) = &mut app.audio
                                    && let Some(dialog) = &mut audio.dialog
                                {
                                    dialog.pending = None;
                                    cx.notify();
                                }
                                app.audio_update(window, cx);
                            })
                            .is_err()
                            || disconnected
                        {
                            break;
                        }
                    }
                }));
            }
            Err(error) => self.record(Err(error)),
        }
    }

    pub(crate) fn record(&mut self, result: Result<(), AudioError>) {
        self.error = result.err().map(m::audio_error);
    }

    fn has_error(&self) -> bool {
        self.error.is_some()
            || self.status.last_error.is_some()
            || self.status.catalog.enumeration_error.is_some()
            || self.status.effects_error.is_some()
    }

    fn error(&self, cx: &App) -> Option<SharedString> {
        self.error
            .as_ref()
            .map(|error| error.render(cx))
            .or_else(|| {
                let detail = self
                    .status
                    .effects_error
                    .as_deref()
                    .or(self.status.last_error.as_deref())
                    .or(self.status.catalog.enumeration_error.as_deref())?;
                Some(format!("{}\n{detail}", m::FAULT.text(cx)).into())
            })
    }

    pub(crate) fn modal(&self) -> bool {
        self.dialog.is_some()
    }

    pub(crate) fn meter(&self, id: ChannelId) -> MeterBallistics {
        self.meters.get(&id).copied().unwrap_or_default()
    }

    pub(crate) fn decay_pending(&self) -> bool {
        self.meters.values().any(|meter| {
            meter
                .sides
                .iter()
                .any(|side| side.level_db.is_finite() || side.hold_db.is_finite())
        })
    }

    pub(crate) fn task_pending(&self) -> bool {
        self.dialog
            .as_ref()
            .is_some_and(|dialog| dialog.pending.is_some())
    }

    fn poll(&mut self, now: Instant) -> (bool, bool, Option<Arc<str>>) {
        let elapsed = now.saturating_duration_since(self.last_poll);
        self.last_poll = now;
        let mut changed = false;
        let mut input_invalidated = false;
        let mut input_error = None;
        if let Some(engine) = &mut self.engine {
            let mut status = engine.poll();
            changed |= self.effects.poll(engine, &status.effect_slots, now);
            if self.status.input_error_serial != status.input_error_serial {
                input_error = status.input_last_error.clone();
            }
            input_invalidated = input_error.is_some()
                || (self.status.selected.is_some() && self.status.selected != status.selected)
                || (self.status.state != status.state && status.state == PlaybackState::Fault);
            for meter in self.meters.values_mut() {
                let before = *meter;
                meter.advance(None, elapsed);
                for side in &mut meter.sides {
                    if side.level_db < METER_FLOOR_DB && side.hold_db < METER_FLOOR_DB {
                        *side = Default::default();
                    }
                }
                changed |= before != *meter;
            }
            if let Some(frame) = status
                .meters
                .take()
                .filter(|frame| frame.epoch == status.epoch)
            {
                for (&id, &reading) in status.track_ids.iter().zip(frame.tracks()) {
                    self.meters
                        .entry(ChannelId::Track(id))
                        .or_default()
                        .advance(Some(reading), Duration::ZERO);
                }
                for (&id, &reading) in status.bus_ids.iter().zip(frame.buses()) {
                    self.meters
                        .entry(id)
                        .or_default()
                        .advance(Some(reading), Duration::ZERO);
                }
                self.meters
                    .entry(ChannelId::Master)
                    .or_default()
                    .advance(Some(frame.master()), Duration::ZERO);
                changed = true;
            }
            self.meters.retain(|id, _| match id {
                ChannelId::Fx(_) | ChannelId::Group(_) => status.bus_ids.contains(id),
                _ => true,
            });
            changed |= self.status != status;
            self.status = status;
        }
        (changed, input_invalidated, input_error)
    }

    pub(crate) fn set_project(&mut self, session: &Session) {
        self.follow = false;
        self.effects.reset();
        self.install_plan(session, |engine| engine.set_project(session));
    }

    pub(crate) fn reset_transport(&mut self) {
        if let Some(engine) = &mut self.engine {
            engine.seek(Time::ZERO);
            let result = engine.set_loop(None);
            if result.is_err() {
                self.record(result);
            }
        }
    }

    pub(crate) fn apply_clip_edit(
        &mut self,
        session: &Session,
        range: Option<std::ops::Range<foil_project::time::Time>>,
    ) {
        self.follow = false;
        self.install_plan(session, |engine| engine.apply_clip_edit(session, range));
    }

    pub(crate) fn apply_arrangement(
        &mut self,
        session: &Session,
        range: Option<std::ops::Range<Time>>,
    ) {
        self.effects.retain_devices(session);
        self.install_plan(session, |engine| engine.apply_arrangement(session, range));
    }

    fn install_plan(
        &mut self,
        session: &Session,
        install: impl FnOnce(&mut AudioEngine) -> Result<(), AudioError>,
    ) {
        self.meters.retain(|id, _| session.channel(*id).is_some());
        if let Some(engine) = &mut self.engine {
            let result = install(engine);
            self.project_ready = result.is_ok();
            if !self.project_ready {
                self.follow = false;
                engine.stop();
            }
            self.record(result);
        }
    }

    fn refresh(&mut self, request: CatalogRequest) {
        if let Some(engine) = &mut self.engine {
            engine.refresh_outputs();
            self.wait_for_catalog(request);
        }
    }

    fn wait_for_catalog(&mut self, request: CatalogRequest) {
        if let Some(dialog) = &mut self.dialog {
            dialog.pending = Some((Arc::clone(&self.status.catalog), request));
        }
    }
}

impl FoilApp {
    pub(crate) fn audio_modal(&self) -> bool {
        self.audio.as_ref().is_some_and(AudioWindow::modal)
    }

    pub(crate) fn release_audio(&mut self, cx: &mut App) {
        self.release_live_document();
        self.clear_music_comparison(cx);
        self.stop_listening(cx);
        self.recording = crate::recording::RecordingState::new(cx);
        let Some(audio) = &mut self.audio else { return };
        audio.notifications = None;
        audio._panic_key = None;
        audio.lease = None;
        audio.project_ready = false;
        self.clock = None;
        if let Some(engine) = audio.engine.take() {
            engine.shutdown();
            cx.background_executor()
                .spawn(async move {
                    if let Err(error) = engine.join() {
                        eprintln!("Foil could not shut down audio output: {error}");
                    }
                })
                .detach();
        }
    }

    pub(crate) fn preview_effect(
        &mut self,
        device: DeviceId,
        values: Option<&[(EffectParameter, f32)]>,
        cx: &mut Context<Self>,
    ) {
        if let Some(audio) = &mut self.audio
            && audio.project_ready
            && let Some(engine) = &mut audio.engine
            && let Err(error) = engine.preview_effect(&self.session, device, values)
        {
            audio.record(Err(error));
            cx.notify();
        }
    }

    pub(crate) fn sync_audio_mix(&mut self, live: Option<(Param, f32)>) {
        if let Some(audio) = &mut self.audio
            && audio.project_ready
            && let Some(engine) = &mut audio.engine
        {
            // A built-in effect setting is not a mix control; the engine previews it per device.
            let result = match live {
                Some((Param::Effect { device, parameter }, value)) => engine.preview_effect(
                    &self.session,
                    DeviceId::Plugin(device),
                    Some(&[(parameter, value)]),
                ),
                _ => engine.sync_mix(&self.session, live),
            };
            if result.is_err() {
                audio.record(result);
            }
        }
    }

    pub(crate) fn sync_audio_status(&mut self, cx: &mut Context<Self>) -> bool {
        if self.live.port.is_some() {
            return false;
        }
        let Some(audio) = &mut self.audio else {
            return false;
        };
        let previous_midi_error = audio.status.midi_last_error.clone();
        let previous_effects_error = audio.status.effects_error.clone();
        let previous_slots = Arc::clone(&audio.status.effect_slots);
        let (changed, clear_monitors, input_error) = audio.poll(cx.background_executor().now());
        let editor_open_error = audio.effects.take_open_error();
        let instrument_error = (!Arc::ptr_eq(&previous_slots, &audio.status.effect_slots))
            .then(|| {
                effects::instrument_failure(
                    &self.session,
                    &previous_slots,
                    &audio.status.effect_slots,
                )
            })
            .flatten();
        // Editor and graph preparation fail on the engine thread after the request returned.
        let effects_error = audio
            .status
            .effects_error
            .clone()
            .filter(|error| previous_effects_error.as_ref() != Some(error));
        let midi_error = audio.status.midi_last_error.as_ref().is_some_and(|error| {
            previous_midi_error.as_ref().is_none_or(|previous| {
                previous != error
                    // A port retry can fail with the same diagnostic without publishing
                    // an intermediate successful connection.
                    || audio.status.midi_input.is_none() && !Arc::ptr_eq(previous, error)
            })
        });
        if audio.project_ready {
            self.transport.beat = self.session.tempo().beat_at(audio.status.position());
        }
        self.transport.playing = matches!(
            audio.status.state,
            PlaybackState::Opening | PlaybackState::Buffering | PlaybackState::Playing
        );
        let buffering = matches!(
            audio.status.state,
            PlaybackState::Opening | PlaybackState::Buffering
        ) || self.recording_busy();
        if midi_error {
            self.observe_midi_fault(cx);
        }
        if clear_monitors {
            if self
                .audio
                .as_ref()
                .and_then(|audio| audio.status.preview.as_ref())
                .is_some_and(foil_audio::PreviewStatus::is_active)
            {
                self.stop_piano_preview(cx);
            }
            self.release_performance_notes(cx);
            self.clear_input_monitors();
        }
        if let Some(error) = input_error {
            self.recording_error(
                Notice::detail(crate::messages::recording::INPUT_ERROR, error),
                cx,
            );
        }
        if let Some(error) = instrument_error {
            self.show_plugin_error(error, cx);
        } else if let Some(error) = editor_open_error {
            self.show_plugin_error(
                Notice::detail(crate::messages::mixer::EDITOR_FAILED, error),
                cx,
            );
        } else if let Some(error) = effects_error {
            self.show_plugin_error(
                Notice::detail(crate::messages::mixer::EFFECT_FAILED, error),
                cx,
            );
        }
        self.observe_piano_preview(cx);
        self.observe_music_comparison();
        self.observe_listening();
        self.update_recording_elapsed();
        self.sync_recording_timeline();
        if let Some(waves) = &mut self.waveforms {
            waves.set_buffering(buffering);
        }
        changed
    }

    pub(crate) fn audio_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Reports belong to whoever holds the output, not to the screen that is showing.
        if self.live.port.is_some() {
            if let Some(audio) = &mut self.audio
                && let Some(engine) = &mut audio.engine
            {
                audio.status = engine.poll();
                let status = audio.status.live.take();
                self.sync_live_status(status, window, cx);
                cx.notify();
            }
            return;
        }
        let mut changed = self.sync_audio_status(cx);
        self.update_plugin_editors(window, cx);
        self.receive_plugin_parameters(window, cx);
        self.update_browser_preview_position(window, cx);
        changed |= self.refresh_music_comparison(cx);
        changed |= self.close_ended_listening(cx);
        if let Some(result) = self
            .audio
            .as_mut()
            .and_then(|audio| audio.engine.as_mut())
            .and_then(AudioEngine::take_recording_result)
        {
            self.receive_recording_result(result, window, cx);
            changed = true;
        }
        let mut finish_apply = None;
        if let Some(audio) = &mut self.audio {
            let finished = audio
                .dialog
                .as_ref()
                .and_then(|dialog| dialog.pending.as_ref())
                .and_then(|(old_catalog, request)| {
                    (!Arc::ptr_eq(old_catalog, &audio.status.catalog)).then_some(*request)
                });
            if let Some(request) = finished {
                let failed = audio.has_error();
                if let Some(dialog) = &mut audio.dialog {
                    dialog.pending = None;
                    if let CatalogRequest::Apply { close } = request {
                        finish_apply = Some((close, failed));
                        dialog.edited = failed;
                        dialog.details |= failed;
                    }
                }
                changed = true;
            }
            if let Some(dialog) = &mut audio.dialog
                && !dialog.edited
                && dialog.draft != audio.status.selected
            {
                dialog.draft.clone_from(&audio.status.selected);
                changed = true;
            }
        }
        if let Some((close, failed)) = finish_apply {
            if failed {
                self.select_audio_device_preferences(window, cx);
            } else {
                self.finish_output_preferences(close, window, cx);
            }
        }
        let follows = self.audio.as_ref().is_some_and(|audio| {
            audio.follow
                && (self.recording_busy()
                    || matches!(
                        audio.status.state,
                        PlaybackState::Playing | PlaybackState::Ended
                    ))
        });
        let paged = follows && !self.time.gesturing() && self.time.follow(self.transport.beat);
        if paged {
            self.refresh_waveforms(window);
        }
        if changed || paged || self.music_comparison_rendering() {
            cx.notify();
        }
        self.ensure_audio_clock(cx);
    }

    pub(crate) fn panic_audio(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(audio) = &mut self.audio {
            if let Some(engine) = &audio.engine {
                engine.panic_output();
            }
            audio.status.panic_latched = true;
            audio.status.state = PlaybackState::Stopped;
            let same_window = audio.window.window_id() == window.window_handle().window_id();
            // Both screens stop. Live lets go of the output and its pending work first, so the
            // arrangement cleanup below reaches an engine that accepts it.
            self.live_panic(cx);
            self.transport.playing = false;
            if same_window {
                self.dismiss_monitor_confirmation(window, cx);
            }
            self.clear_input_monitors();
            if same_window {
                self.cancel_replace(window, cx);
            } else if let Some(edit) = &mut self.clip_edit {
                edit.pending = None;
            }
            self.cancel_clip_gesture(cx);
            self.cancel_piano_gesture(cx);
            self.stop_piano_preview(cx);
            self.release_performance_notes(cx);
            self.panic_music_comparison(cx);
            if self
                .extensions
                .review
                .as_ref()
                .is_some_and(|review| self.extension_owns_comparison(review.call.request_id))
            {
                self.clear_music_comparison(cx);
            }
            self.end_extension_work(window, cx);
            self.stop_listening(cx);
            self.stop_print(cx);
            self.close_tempo_analysis(window, cx);
            self.cancel_global_drag(cx);
            cx.notify();
        }
    }

    fn resume_audio(&mut self, cx: &mut Context<Self>) {
        if let Some(audio) = &mut self.audio {
            if let Some(engine) = &mut audio.engine {
                engine.resume_output();
            }
            audio.status.panic_latched = false;
            self.sync_audio_status(cx);
            cx.notify();
        }
    }

    pub(crate) fn reset_meter(&mut self, id: ChannelId, cx: &mut Context<Self>) {
        if let Some(audio) = &mut self.audio
            && let Some(engine) = &audio.engine
        {
            audio
                .meters
                .entry(id)
                .or_default()
                .reset_clip(engine.meter_serial());
            cx.notify();
        }
    }

    pub(crate) fn allows_audio_output(&self) -> bool {
        self.audio.is_some() && !self.settings.is_open() && self.may_configure_output()
    }

    pub(crate) fn may_configure_output(&self) -> bool {
        !self.version_pending()
            && !self.version_dialog_open()
            && !self.recording_busy()
            && !self.recording_modal()
            && !self.replacing()
            && !self.document.modal()
            && !self.import.busy()
            && !self.import.modal()
            && !self.mixer.overlay_open()
            && !self.adjustments.editing()
    }

    pub(crate) fn open_audio_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.refuse_during_recording(cx) && self.allows_audio_output() {
            self.open_audio_preferences(window, cx);
        }
    }

    pub(crate) fn begin_output_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_clip_gesture(cx);
        self.cancel_adjustment(window, cx);
        self.time.clear_drop_preview();
        self.sync_audio_status(cx);
        if let Some(audio) = &mut self.audio {
            audio.dialog = Some(OutputDialog {
                draft: audio.status.selected.clone(),
                edited: false,
                details: false,
                pending: None,
            });
            audio.refresh(CatalogRequest::Refresh);
        }
        self.ensure_audio_clock(cx);
        cx.notify();
    }

    pub(crate) fn discard_output_draft(&mut self) {
        if let Some(audio) = &mut self.audio {
            audio.dialog = None;
        }
    }

    pub(crate) fn output_applying(&self) -> bool {
        matches!(self.output_request(), Some(CatalogRequest::Apply { .. }))
    }

    fn output_request(&self) -> Option<CatalogRequest> {
        self.audio
            .as_ref()?
            .dialog
            .as_ref()?
            .pending
            .as_ref()
            .map(|(_, request)| *request)
    }

    pub(crate) fn output_draft_changed(&self) -> bool {
        self.audio
            .as_ref()
            .and_then(|audio| audio.dialog.as_ref())
            .is_some_and(|dialog| dialog.edited)
    }

    pub(crate) fn output_commit_ready(&self, audio_page: bool) -> bool {
        let Some(audio) = &self.audio else {
            return true;
        };
        let Some(dialog) = &audio.dialog else {
            return true;
        };
        if dialog.pending.is_some() && (audio_page || dialog.edited) {
            return false;
        }
        !dialog.edited
            || (audio.engine.is_some()
                && dialog.draft.as_ref().is_some_and(|choice| {
                    foil_audio::resolve_output(&audio.status.catalog, choice).is_ok()
                }))
    }

    fn retry_audio_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let looping = self.audio_loop();
        let Ok(at) = self.session.tempo().time_at(self.transport.beat) else {
            return;
        };
        let Some(audio) = &mut self.audio else { return };
        if audio.task_pending() {
            return;
        }
        if audio.project_ready {
            if let Some(engine) = &mut audio.engine {
                let result = engine.retry();
                audio.record(result);
                if audio.error.is_none() {
                    audio.wait_for_catalog(CatalogRequest::Refresh);
                }
            }
        } else {
            if audio.engine.is_some() {
                audio.set_project(&self.session);
            } else {
                let engine = audio.create_engine();
                audio.install(engine, &self.session, window, cx);
            }
            if audio.project_ready
                && let Some(engine) = &mut audio.engine
            {
                engine.seek(at);
                let result = engine.set_loop(looping);
                audio.record(result);
                audio.refresh(CatalogRequest::Refresh);
            }
        }
        self.audio_update(window, cx);
        cx.notify();
    }

    pub(crate) fn commit_output_draft(
        &mut self,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(audio) = &mut self.audio else { return };
        let Some(dialog) = &audio.dialog else { return };
        if dialog.pending.is_some() {
            return;
        }
        let Some(draft) = dialog.draft.clone() else {
            return;
        };
        let Some(engine) = &mut audio.engine else {
            return;
        };
        let changed = audio.status.selected.as_ref() != Some(&draft);
        let result = engine.select_output(draft);
        let accepted = result.is_ok();
        audio.record(result);
        if accepted {
            audio.refresh(CatalogRequest::Apply { close });
        } else {
            if let Some(dialog) = &mut audio.dialog {
                dialog.details = true;
            }
            self.select_audio_device_preferences(window, cx);
        }
        if accepted && changed {
            self.stop_piano_preview(cx);
            self.clear_input_monitors();
        }
        self.audio_update(window, cx);
        cx.notify();
    }

    pub(crate) fn output_button(&self, footer: bool, cx: &mut Context<Self>) -> Option<Button> {
        let audio = self.audio.as_ref()?;
        let (id, focus) = if footer {
            ("footer-audio-output", &audio.footer)
        } else {
            ("toolbar-audio-output", &audio.toolbar)
        };
        let focus = focus.clone();
        let trigger = if footer {
            let label = m::OPEN.text(cx);
            Button::new(id)
                .ghost()
                .small()
                .size_6()
                .p_0()
                .child(StudioIcon::Speaker.icon().size(unit(16.)))
                .when(self.audio_modal() || self.allows_audio_output(), |b| {
                    b.text_color(palette(cx).toolbar_icon)
                })
                .accessibility_label(label)
                .tooltip(label)
        } else {
            button(id, m::OPEN.text(cx))
        };
        Some(
            trigger
                .disabled(!self.audio_modal() && !self.allows_audio_output())
                .track_focus(&focus)
                .on_click(cx.listener(move |app, _, window, cx| {
                    focus.focus(window, cx);
                    app.open_audio_output(window, cx);
                })),
        )
    }

    pub(crate) fn output_summary(&self, expanded: bool, cx: &mut Context<Self>) -> Option<Button> {
        let audio = self.audio.as_ref()?;
        let fault = audio.has_error();
        if !expanded && !fault {
            return None;
        }
        let locale = Locale::get(cx);
        let p = palette(cx);
        let label = m::summary(locale, &audio.status, fault);
        let warning = m::summary_warning(&audio.status, fault);
        let focus = audio.summary.clone();
        let actual = audio.status.actual.as_ref();
        let frames = audio
            .status
            .observed_block_frames
            .filter(|_| warning.is_none() && actual.is_some());
        Some(
            Button::new("output-summary")
                .ghost()
                .small()
                .when(fault, |b| {
                    b.child(
                        StudioIcon::Alert
                            .icon()
                            .size(unit(16.))
                            .text_color(p.danger),
                    )
                    .when(!expanded, |b| b.size_6().p_0())
                })
                .when(expanded, |b| {
                    b.h(unit(37.))
                        .child(if let Some(message) = warning {
                            footer_value_caption(message.text(cx), m::TITLE.text(cx), p)
                        } else if let Some(actual) = actual {
                            footer_value_caption(
                                m::rate(actual.choice.rate_hz),
                                m::latency(locale, audio.status.estimated_latency, None),
                                p,
                            )
                        } else {
                            footer_value_caption(m::UNCONNECTED.text(cx), m::TITLE.text(cx), p)
                        })
                        .when_some(frames, |b, frames| {
                            b.child(footer_value_caption(
                                m::buffer(locale, foil_audio::BufferChoice::Fixed(frames)),
                                m::BUFFER.text(cx),
                                p,
                            ))
                        })
                })
                .disabled(!self.audio_modal() && !self.allows_audio_output())
                .track_focus(&focus)
                .accessibility_label(format!("{}: {label}", m::TITLE.text(cx)))
                .tooltip(label)
                .on_click(cx.listener(move |app, _, window, cx| {
                    focus.focus(window, cx);
                    app.open_audio_output(window, cx);
                })),
        )
    }

    pub(crate) fn resume_output_control(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.audio.as_ref()?.status.panic_latched {
            return None;
        }
        let p = palette(cx);
        let label = format!("{} · {}", m::MUTED.text(cx), m::RESUME.text(cx));
        Some(
            chrome_group(p).child(
                button("resume-output", m::RESUME.text(cx))
                    .h_7()
                    .px_2()
                    .tab_stop(true)
                    .outline()
                    .border_color(p.danger)
                    .accessibility_label(label.clone())
                    .tooltip(label)
                    .on_click(cx.listener(|app, _, _, cx| app.resume_audio(cx))),
            ),
        )
    }

    pub(crate) fn set_monitor_processing(
        &mut self,
        mode: MonitoringMode,
        frames: u32,
        instruments: bool,
        cx: &mut Context<Self>,
    ) {
        if self.recording_busy() {
            return;
        }
        if let Some(audio) = &mut self.audio
            && let Some(engine) = &mut audio.engine
        {
            let result = engine.set_monitoring_mode(mode, frames, instruments);
            audio.record(result);
            cx.notify();
        }
    }

    fn processing_settings(
        &self,
        status: &EngineStatus,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = crate::messages::Locale::get(cx);
        let block = monitor_device_block(status);
        let process = status.processing_block_frames;
        let mode = status.monitoring_mode;
        let instruments = status.low_latency_instruments;
        let blocks = block
            .into_iter()
            .flat_map(|block| [1, 2, 4, 8].map(|multiple| block.saturating_mul(multiple)))
            .filter(|&frames| frames <= 4096)
            .map(|frames| {
                (
                    m::buffer(locale, foil_audio::BufferChoice::Fixed(frames)),
                    process == Some(frames),
                    Some(frames),
                )
            })
            .collect();
        let modes = [MonitoringMode::Standard, MonitoringMode::NativeDirect]
            .into_iter()
            .map(|option| {
                let available = option == MonitoringMode::Standard
                    || process.zip(block).is_some_and(|(p, d)| p > d);
                (
                    m::monitor_mode(locale, option).into(),
                    mode == option,
                    available.then_some(option),
                )
            })
            .collect();
        let disabled = disabled || self.recording_busy();
        settings_group(palette(cx))
            .child(settings_choice(
                "output-process-block",
                m::PROCESS_BLOCK.text(cx),
                m::buffer(
                    locale,
                    process.map_or(
                        foil_audio::BufferChoice::Default,
                        foil_audio::BufferChoice::Fixed,
                    ),
                ),
                blocks,
                disabled,
                set_process_block,
                cx,
            ))
            .child(settings_choice(
                "output-monitor-mode",
                m::MONITOR_MODE.text(cx),
                m::monitor_mode(locale, mode).into(),
                modes,
                disabled || block.is_none(),
                set_monitor_mode,
                cx,
            ))
            .child(
                button(
                    "output-low-latency-instruments",
                    m::NATIVE_INSTRUMENTS.text(cx),
                )
                .tab_stop(true)
                .toggled(instruments)
                .disabled(disabled || mode != MonitoringMode::NativeDirect || process.is_none())
                .on_click(cx.listener(move |app, _, _, cx| {
                    if let Some(frames) = process {
                        app.set_monitor_processing(mode, frames, !instruments, cx);
                    }
                })),
            )
            .when_some(
                status.hardware_monitoring_unavailable.as_deref(),
                |d, reason| {
                    d.child(
                        div()
                            .text_color(palette(cx).secondary)
                            .child(m::HARDWARE_UNAVAILABLE.text(cx))
                            .child(format!(": {reason}")),
                    )
                },
            )
            .when(status.effects_latency_frames != 0, |d| {
                d.child(m::effect_delay(locale, status.effects_latency_frames))
            })
            .when(
                status
                    .effects
                    .iter()
                    .any(|effect| effect.error.is_some() || effect.dropouts != 0),
                |d| {
                    d.child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(m::EFFECTS.text(cx)),
                    )
                    .children(
                        status
                            .effects
                            .iter()
                            .filter(|effect| effect.error.is_some() || effect.dropouts != 0)
                            .map(|effect| {
                                let detail =
                                    effect.error.as_deref().map(str::to_owned).unwrap_or_else(
                                        || {
                                            crate::messages::sentence!(
                                                locale,
                                                m::EFFECT_DROPOUTS,
                                                count = effect.dropouts
                                            )
                                        },
                                    );
                                div()
                                    .when(effect.standard_monitoring, |d| {
                                        d.child(m::STANDARD_MONITORING.text(cx)).child(" · ")
                                    })
                                    .child(format!("{}: {detail}", effect.units))
                            }),
                    )
                },
            )
    }

    fn device_settings(
        &self,
        audio: &AudioWindow,
        dialog: &OutputDialog,
        saving: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = palette(cx);
        let catalog = &audio.status.catalog;
        let draft = dialog.draft.as_ref();
        let record =
            draft.and_then(|draft| catalog.devices.iter().find(|record| record.id == draft.id));
        let disabled = saving || dialog.pending.is_some();
        let recording_blocked = self.recording_setup_blocked(cx);
        let device_items = catalog
            .devices
            .iter()
            .filter_map(|record| {
                let name = catalog.label(&record.id)?;
                let rate = record.rates_hz().next();
                let label = if rate.is_some() {
                    name
                } else {
                    format!(
                        "{name} · {}",
                        record
                            .unavailable_reason
                            .as_deref()
                            .unwrap_or(m::UNSUPPORTED_DEVICE.text(cx))
                    )
                };
                let choice = rate.map(|rate_hz| {
                    draft
                        .filter(|choice| {
                            choice.id == record.id
                                && foil_audio::resolve_output(catalog, choice).is_ok()
                        })
                        .cloned()
                        .unwrap_or_else(|| OutputChoice {
                            id: record.id.clone(),
                            rate_hz,
                            buffer: Default::default(),
                        })
                });
                Some((
                    label,
                    draft.is_some_and(|draft| draft.id == record.id),
                    choice,
                ))
            })
            .collect::<Vec<_>>();
        let rate_items = draft
            .zip(record)
            .into_iter()
            .flat_map(|(draft, record)| {
                record.rates_hz().map(move |rate_hz| {
                    let mut choice = draft.clone();
                    choice.rate_hz = rate_hz;
                    if !record
                        .buffers(rate_hz)
                        .any(|buffer| buffer == choice.buffer)
                    {
                        choice.buffer = Default::default();
                    }
                    (m::rate(rate_hz), rate_hz == draft.rate_hz, Some(choice))
                })
            })
            .collect::<Vec<_>>();
        let locale = crate::messages::Locale::get(cx);
        let buffer_items = draft
            .zip(record)
            .into_iter()
            .flat_map(|(draft, record)| {
                record.buffers(draft.rate_hz).map(move |buffer| {
                    let mut choice = draft.clone();
                    choice.buffer = buffer;
                    (
                        m::buffer(locale, buffer),
                        buffer == draft.buffer,
                        Some(choice),
                    )
                })
            })
            .collect::<Vec<_>>();
        let device_label = draft
            .and_then(|choice| catalog.label(&choice.id))
            .unwrap_or_else(|| m::SELECT_DEVICE.text(cx).into());
        let rate_label = draft.map_or_else(
            || m::UNAVAILABLE.text(cx).into(),
            |choice| m::rate(choice.rate_hz),
        );
        let buffer_label = draft.map_or_else(
            || m::UNAVAILABLE.text(cx).into(),
            |choice| m::buffer(crate::messages::Locale::get(cx), choice.buffer),
        );
        column()
            .gap_3()
            .child(
                settings_group(p)
                    .child(settings_choice(
                        "output-device",
                        m::DEVICE.text(cx),
                        device_label,
                        device_items,
                        disabled,
                        set_output_draft,
                        cx,
                    ))
                    .child(settings_readout(
                        "recording-device",
                        m::RECORDING_DEVICE.text(cx),
                        m::recording_device(locale, &audio.status),
                        p,
                    ))
                    .child(
                        row().child(
                            button("settings-recording-setup", m::OPEN_RECORDING_SETUP.text(cx))
                                .outline()
                                .tab_stop(true)
                                .disabled(recording_blocked.is_some())
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.open_recording_from_preferences(window, cx)
                                })),
                        ),
                    )
                    .when_some(recording_blocked, |group, reason| {
                        let reason = reason.text(cx);
                        group.child(
                            div()
                                .id("settings-recording-reason")
                                .role(Role::Status)
                                .test_support()
                                .aria_label(reason)
                                .text_color(p.secondary)
                                .child(reason),
                        )
                    })
                    .child(settings_choice(
                        "output-rate",
                        m::RATE.text(cx),
                        rate_label,
                        rate_items,
                        disabled,
                        set_output_draft,
                        cx,
                    ))
                    .child(settings_choice(
                        "output-buffer",
                        m::BUFFER.text(cx),
                        buffer_label,
                        buffer_items,
                        disabled,
                        set_output_draft,
                        cx,
                    )),
            )
            .child(
                settings_group(p).children(
                    m::telemetry(locale, &audio.status)
                        .into_iter()
                        .map(|(id, label, value)| settings_readout(id, label.text(cx), value, p)),
                ),
            )
    }

    pub(crate) fn audio_preferences_refresh(
        &self,
        blocked: bool,
        cx: &Context<Self>,
    ) -> Option<Button> {
        let audio = self.audio.as_ref()?;
        Some(
            button("output-refresh", m::REFRESH.text(cx))
                .outline()
                .tab_stop(true)
                .disabled(blocked || audio.engine.is_none() || audio.task_pending())
                .on_click(cx.listener(|app, _, _, cx| {
                    if let Some(audio) = &mut app.audio {
                        audio.refresh(CatalogRequest::Refresh);
                    }
                    app.ensure_audio_clock(cx);
                    cx.notify();
                })),
        )
    }

    pub(crate) fn audio_preferences_content(
        &self,
        processing: bool,
        saving: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let audio = self.audio.as_ref()?;
        let dialog = audio.dialog.as_ref()?;
        let p = palette(cx);
        let pending = self.output_request();
        let error = audio
            .error(cx)
            .or_else(|| {
                (pending.is_none() && audio.status.catalog.devices.is_empty())
                    .then(|| m::NO_DEVICES.text(cx).into())
            })
            .or_else(|| {
                dialog
                    .draft
                    .as_ref()
                    .filter(|draft| {
                        foil_audio::resolve_output(&audio.status.catalog, draft).is_err()
                    })
                    .map(|_| m::INVALID_DRAFT.text(cx).into())
            });
        let content = if processing {
            self.processing_settings(
                &audio.status,
                saving || pending.is_some() || dialog.edited,
                cx,
            )
        } else {
            self.device_settings(audio, dialog, saving, cx)
        };
        Some(
            column()
                .gap_3()
                .when(audio.status.realtime_denied, |d| {
                    d.child(m::REALTIME_DENIED.text(cx))
                })
                .when(audio.status.non_finite_samples != 0, |d| {
                    d.child(m::non_finite(
                        Locale::get(cx),
                        audio.status.non_finite_samples,
                    ))
                })
                .when_some(error, |d, error| {
                    d.child(
                        settings_group(p)
                            .child(
                                row()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(m::FAULT.text(cx))
                                    .child(
                                        button(
                                            "output-details",
                                            if dialog.details {
                                                m::HIDE_DETAILS.text(cx)
                                            } else {
                                                m::DETAILS.text(cx)
                                            },
                                        )
                                        .tab_stop(true)
                                        .aria_expanded(dialog.details)
                                        .on_click(
                                            cx.listener(|app, _, _, cx| {
                                                if let Some(dialog) = app
                                                    .audio
                                                    .as_mut()
                                                    .and_then(|audio| audio.dialog.as_mut())
                                                {
                                                    dialog.details = !dialog.details;
                                                    cx.notify();
                                                }
                                            }),
                                        ),
                                    )
                                    .child(
                                        button("output-retry", m::RETRY.text(cx))
                                            .tab_stop(true)
                                            .disabled(saving || pending.is_some())
                                            .on_click(cx.listener(|app, _, window, cx| {
                                                app.retry_audio_output(window, cx)
                                            })),
                                    ),
                            )
                            .when(dialog.details, |d| {
                                d.child(
                                    div()
                                        .id("output-error-detail")
                                        .text_color(p.secondary)
                                        .child(error),
                                )
                            }),
                    )
                })
                .child(content),
        )
    }

    pub(crate) fn audio_preferences_notice(&self, cx: &App) -> &'static str {
        match self.output_request() {
            Some(CatalogRequest::Apply { .. }) => m::APPLYING,
            Some(CatalogRequest::Refresh) => m::REFRESHING,
            None => m::APPLY_STOPS,
        }
        .text(cx)
    }
}

pub(crate) fn monitor_device_block(status: &EngineStatus) -> Option<u32> {
    status
        .observed_block_frames
        .or(status.estimated_block_frames)
        .or_else(|| match status.selected.as_ref()?.buffer {
            foil_audio::BufferChoice::Fixed(frames) => Some(frames),
            foil_audio::BufferChoice::Default => None,
        })
}

fn set_process_block(app: &mut FoilApp, frames: u32, _: &mut Window, cx: &mut Context<FoilApp>) {
    if let Some(audio) = &app.audio {
        let status = &audio.status;
        let mode = if monitor_device_block(status).is_some_and(|device| frames <= device) {
            MonitoringMode::Standard
        } else {
            status.monitoring_mode
        };
        app.set_monitor_processing(mode, frames, status.low_latency_instruments, cx);
    }
}

fn set_monitor_mode(
    app: &mut FoilApp,
    mode: MonitoringMode,
    _: &mut Window,
    cx: &mut Context<FoilApp>,
) {
    if let Some(audio) = &app.audio
        && let Some(frames) = audio.status.processing_block_frames
    {
        app.set_monitor_processing(mode, frames, audio.status.low_latency_instruments, cx);
    }
}

fn set_output_draft(
    app: &mut FoilApp,
    choice: OutputChoice,
    _: &mut Window,
    cx: &mut Context<FoilApp>,
) {
    if let Some(audio) = &mut app.audio
        && let Some(dialog) = &mut audio.dialog
    {
        dialog.edited = audio.status.selected.as_ref() != Some(&choice);
        dialog.draft = Some(choice);
        cx.notify();
    }
}

/// A labeled dropdown row. Items without a value are shown disabled.
pub(crate) fn choice_row<T: Clone + 'static>(
    id: &'static str,
    label: &'static str,
    value: String,
    choices: Vec<(String, bool, Option<T>)>,
    disabled: bool,
    pick: fn(&mut FoilApp, T, &mut Window, &mut Context<FoilApp>),
    cx: &mut Context<FoilApp>,
) -> Div {
    let accessible = format!("{label}: {value}");
    row()
        .gap_2()
        .child(div().w_24().child(label))
        .child(choice_button(
            button(id, value).min_w_0().flex_1(),
            accessible,
            choices,
            disabled,
            pick,
            cx,
        ))
}

pub(crate) fn choice_button<T: Clone + 'static>(
    trigger: Button,
    accessible: String,
    choices: Vec<(String, bool, Option<T>)>,
    disabled: bool,
    pick: fn(&mut FoilApp, T, &mut Window, &mut Context<FoilApp>),
    cx: &Context<FoilApp>,
) -> impl IntoElement {
    let view = cx.weak_entity();
    trigger
        .outline()
        .tab_stop(true)
        .accessibility_label(accessible)
        .disabled(disabled || choices.is_empty())
        .dropdown_menu(move |mut menu, _, _| {
            for (name, checked, choice) in &choices {
                let choice = choice.clone();
                let view = view.clone();
                menu = menu.item(
                    PopupMenuItem::new(name.clone())
                        .checked(*checked)
                        .disabled(choice.is_none())
                        .on_click(move |_, window, cx| {
                            if let Some(choice) = choice.clone() {
                                view.update(cx, |app, cx| pick(app, choice, window, cx))
                                    .ok();
                            }
                        }),
                );
            }
            menu
        })
}
