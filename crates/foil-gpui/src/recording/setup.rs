use std::{cell::Cell, collections::BTreeSet, ops::Range, rc::Rc};

use foil_audio::{BufferChoice, InputChoice, InputRoute, TrackInput, resolve_input};
use foil_project::{
    session::{ChannelId, editing::Selection},
    time::{TempoMap, Time},
};
use gpui_kit::{
    base::FocusTrapElement as _,
    component::{
        Disableable,
        button::ButtonVariants,
        checkbox::Checkbox,
        input::{Escape as InputEscape, InputState},
        scroll::ScrollableElement as _,
    },
    prelude::*,
    *,
};

use crate::{
    arrange::{FoilApp, button, column, row, text_input},
    import::{import_backdrop, import_card},
    messages::{Message, Notice, output as output_copy, recording as m, transport},
    output::choice_row,
    theme::{Palette, palette},
};

use super::live::{ApplyRecordingSetup, CancelRecordingSetup, Settings};

struct Boundary {
    input: Entity<InputState>,
    exact: Time,
    label: SharedString,
    detail: Option<SharedString>,
}

impl Boundary {
    fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            input: cx.new(|cx| InputState::new(window, cx).placeholder("1.1.1")),
            exact: Time::ZERO,
            label: SharedString::default(),
            detail: None,
        }
    }

    fn set(&mut self, time: Time, tempo: TempoMap, window: &mut Window, cx: &mut App) {
        let beat = tempo.beat_at(time);
        let steps = (beat * 4.).round() as usize;
        let beats_per_bar = TempoMap::BEATS_PER_BAR as usize;
        let steps_per_bar = beats_per_bar * 4;
        let label = transport::bar_position(
            steps / steps_per_bar + 1,
            steps / 4 % beats_per_bar + 1,
            steps % 4 + 1,
        );
        self.label = label.into();
        self.exact = time;
        self.detail = transport::subgrid_time(tempo, beat).map(Into::into);
        self.input.update(cx, |input, cx| {
            input.set_value(self.label.clone(), window, cx)
        });
    }

    fn time(&self, tempo: TempoMap, cx: &App) -> Result<Time, Message> {
        let text = self.input.read(cx).value();
        if text == self.label {
            return Ok(self.exact);
        }
        let mut parts = text.trim().split('.');
        let mut number = || parts.next()?.parse::<u64>().ok();
        let bar = number().filter(|&n| n > 0).ok_or(m::INVALID_POSITION)?;
        let beat = number()
            .filter(|&n| (1..=u64::from(TempoMap::BEATS_PER_BAR)).contains(&n))
            .ok_or(m::INVALID_POSITION)?;
        let subdivision = number()
            .filter(|&n| (1..=4).contains(&n))
            .ok_or(m::INVALID_POSITION)?;
        if parts.next().is_some() {
            return Err(m::INVALID_POSITION);
        }
        let steps = (bar - 1)
            .checked_mul(u64::from(TempoMap::BEATS_PER_BAR) * 4)
            .and_then(|steps| steps.checked_add((beat - 1) * 4 + subdivision - 1))
            .ok_or(m::INVALID_POSITION)?;
        tempo
            .time_at(steps as f64 / 4.)
            .map_err(|_| m::INVALID_POSITION)
    }

    fn field(&self, id: &'static str, label: &'static str, cx: &App) -> Div {
        let exact = self
            .detail
            .as_ref()
            .filter(|_| self.input.read(cx).value() == self.label);
        column()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(label)
            .child(text_input(&self.input, cx).id(id).aria_label(label))
            .when_some(exact, |field, exact| field.child(exact.clone()))
    }
}

struct Boundaries([Boundary; 2]);

impl Boundaries {
    fn new(window: &mut Window, cx: &mut App) -> Self {
        Self([Boundary::new(window, cx), Boundary::new(window, cx)])
    }

    fn set(&mut self, range: Range<Time>, tempo: TempoMap, window: &mut Window, cx: &mut App) {
        self.0[0].set(range.start, tempo, window, cx);
        self.0[1].set(range.end, tempo, window, cx);
    }

    fn range(&self, tempo: TempoMap, cx: &App) -> Result<Range<Time>, Message> {
        Ok(self.0[0].time(tempo, cx)?..self.0[1].time(tempo, cx)?)
    }

    fn row(&self, from_id: &'static str, to_id: &'static str, cx: &App) -> Div {
        row()
            .items_start()
            .gap_2()
            .child(self.0[0].field(from_id, m::FROM.text(cx), cx))
            .child(self.0[1].field(to_id, m::TO.text(cx), cx))
    }
}

#[derive(Clone, Copy)]
enum SetupSection {
    Input,
    Routing,
    Timing,
    CountIn,
    Loop,
    Punch,
    Click,
}

const SETUP_SECTIONS: usize = SetupSection::Click as usize + 1;

pub(super) struct SetupDraft {
    pub(super) settings: Settings,
    selected: Option<ChannelId>,
    offset: Entity<InputState>,
    loop_enabled: bool,
    loop_fields: Boundaries,
    punch_enabled: bool,
    punch_fields: Boundaries,
    scroll: ScrollHandle,
    sections: [FocusHandle; SETUP_SECTIONS],
    visible_focus: Rc<Cell<Option<usize>>>,
    error: Option<Notice>,
}

impl SetupDraft {
    fn section(&self, section: SetupSection) -> Stateful<Div> {
        column()
            .id(("recording-section", section as u64))
            .gap_2()
            .track_focus(&self.sections[section as usize])
    }

    fn inputs(&self) -> impl Iterator<Item = &Entity<InputState>> {
        std::iter::once(&self.offset)
            .chain(self.loop_fields.0.iter().map(|field| &field.input))
            .chain(self.punch_fields.0.iter().map(|field| &field.input))
    }

    fn select_device(&mut self, choice: InputChoice, window: &mut Window, cx: &mut App) {
        if self
            .settings
            .device
            .as_ref()
            .is_none_or(|old| old.id() != choice.id())
        {
            self.settings.tracks.clear();
            self.settings.correction_frames = 0;
            self.offset
                .update(cx, |offset, cx| offset.set_value("0", window, cx));
        }
        self.settings.device = Some(choice);
        self.error = None;
    }

    fn form(&self, tempo: TempoMap, cx: &App) -> Result<Settings, Notice> {
        let mut settings = self.settings.clone();
        settings.correction_frames = self
            .offset
            .read(cx)
            .value()
            .trim()
            .parse()
            .map_err(|_| Notice::from(m::INVALID_OFFSET))?;
        settings.loop_range = self
            .loop_enabled
            .then(|| self.loop_fields.range(tempo, cx))
            .transpose()?;
        settings.punch = self
            .punch_enabled
            .then(|| self.punch_fields.range(tempo, cx))
            .transpose()?;
        Ok(settings)
    }
}

impl FoilApp {
    pub(crate) fn open_recording_setup(
        &mut self,
        track: Option<ChannelId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_demo()
            || self.composing(cx)
            || self.refuse_during_recording(cx)
            || self.recording_modal()
        {
            return;
        }
        if self.transport.playing {
            self.recording_error(m::STOP_SETUP, cx);
            return;
        }
        if self.recording_conflict(cx) {
            self.recording_error(m::BUSY, cx);
            return;
        }
        self.cancel_recording_permission();
        let settings = self.recording.draft_settings(self.audio_loop());
        let selected = track
            .or_else(|| matches!(self.selected, ChannelId::Audio(_)).then_some(self.selected))
            .or_else(|| {
                self.session
                    .channels()
                    .iter()
                    .map(|channel| channel.id())
                    .find(|id| matches!(id, ChannelId::Audio(_)))
            });
        let offset = cx.new(|cx| {
            InputState::new(window, cx).default_value(settings.correction_frames.to_string())
        });
        let tempo = *self.session.tempo();
        let mut loop_fields = Boundaries::new(window, cx);
        if let Some(range) = settings.loop_range.clone() {
            loop_fields.set(range, tempo, window, cx);
        }
        let mut punch_fields = Boundaries::new(window, cx);
        if let Some(range) = settings.punch.clone() {
            punch_fields.set(range, tempo, window, cx);
        }
        let scroll = ScrollHandle::new();
        let sections = std::array::from_fn(|_| cx.focus_handle());
        self.recording.restore = window.focused(cx);
        self.recording.draft = Some(SetupDraft {
            loop_enabled: settings.loop_range.is_some(),
            punch_enabled: settings.punch.is_some(),
            settings,
            selected,
            offset,
            loop_fields,
            punch_fields,
            scroll,
            sections,
            visible_focus: Rc::default(),
            error: None,
        });
        self.recording.trap.focus(window, cx);
        self.refresh_input_catalog(cx);
    }

    #[cfg(test)]
    pub(crate) fn recording_offset_input(&self) -> Option<Entity<InputState>> {
        self.recording
            .draft
            .as_ref()
            .map(|draft| draft.offset.clone())
    }

    pub(crate) fn recording_typing(&self, window: &Window, cx: &App) -> bool {
        self.recording.draft.as_ref().is_some_and(|draft| {
            draft
                .inputs()
                .any(|input| input.focus_handle(cx).is_focused(window))
        })
    }

    pub(crate) fn recording_composing(&self, cx: &App) -> bool {
        self.recording
            .draft
            .as_ref()
            .is_some_and(|draft| draft.inputs().any(|input| input.read(cx).is_composing()))
    }

    pub(crate) fn close_recording_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.recording_modal() {
            return false;
        }
        self.recording.draft = None;
        self.recording.monitor = None;
        self.recording.report_open = false;
        let restore = self
            .recording
            .restore
            .take()
            .filter(|focus| focus.is_rendered(window));
        restore.as_ref().unwrap_or(&self.focus).focus(window, cx);
        cx.notify();
        true
    }

    pub(crate) fn open_recording_report(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.recording.report.is_some() && self.allows_document() && !self.recording_modal() {
            self.recording.restore = window.focused(cx);
            self.recording.report_open = true;
            self.recording.trap.focus(window, cx);
            cx.notify();
        }
    }

    fn refresh_input_catalog(&mut self, cx: &mut Context<Self>) {
        if let Some(engine) = self.audio.as_mut().and_then(|audio| audio.engine.as_mut()) {
            engine.refresh_inputs();
        }
        cx.notify();
    }

    fn toggle_setup_range(
        &mut self,
        punch: bool,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tempo = *self.session.tempo();
        let beat = self.transport.beat;
        let meter = f64::from(TempoMap::BEATS_PER_BAR);
        let selection = self.edit_time_range();
        let Some(draft) = &mut self.recording.draft else {
            return;
        };
        let (active, fields) = if punch {
            (&mut draft.punch_enabled, &mut draft.punch_fields)
        } else {
            (&mut draft.loop_enabled, &mut draft.loop_fields)
        };
        *active = enabled;
        if enabled && fields.0[0].label.is_empty() {
            let fallback = || {
                Some(
                    tempo.time_at(beat).ok()?
                        ..tempo
                            .time_at(beat + meter * if punch { 1. } else { 4. })
                            .ok()?,
                )
            };
            let range = if punch {
                selection.or_else(|| {
                    draft
                        .loop_enabled
                        .then(|| draft.loop_fields.range(tempo, cx).ok())
                        .flatten()
                })
            } else {
                None
            };
            if let Some(range) = range.or_else(fallback) {
                let fields = if punch {
                    &mut draft.punch_fields
                } else {
                    &mut draft.loop_fields
                };
                fields.set(range, tempo, window, cx);
            }
        }
        draft.error = None;
        cx.notify();
    }

    fn edit_time_range(&self) -> Option<Range<Time>> {
        match self.clip_edit.as_ref()?.selection.as_ref()? {
            Selection::Range { time, .. } => Some(time.clone()),
            _ => None,
        }
    }

    fn setup_use_selection(&mut self, punch: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(range) = self.edit_time_range() else {
            return;
        };
        let Some(draft) = &mut self.recording.draft else {
            return;
        };
        let fields = if punch {
            &mut draft.punch_fields
        } else {
            &mut draft.loop_fields
        };
        fields.set(range, *self.session.tempo(), window, cx);
        draft.error = None;
        cx.notify();
    }

    fn apply_recording_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composing(cx) || self.refuse_during_recording(cx) {
            return;
        }
        let Some(draft) = &self.recording.draft else {
            return;
        };
        let form = draft.form(*self.session.tempo(), cx);
        let applied = (|| {
            let mut settings = form?;
            let output = self.recording_output().ok_or(m::OUTPUT_FIRST)?;
            let audio = self.audio.as_mut().ok_or(transport::AUDIO_UNAVAILABLE)?;
            let engine = audio.engine.as_mut().ok_or(transport::AUDIO_UNAVAILABLE)?;
            // Applying a draft never enables a monitor. Exact unchanged routes may keep
            // monitoring only if they remained enabled while the draft was open.
            let same_device = settings.device == self.recording.settings.device;
            for (&track, mapping) in &mut settings.tracks {
                let monitored = same_device
                    && self
                        .recording
                        .track(track)
                        .is_some_and(|old| old.is_monitored() && old.route() == mapping.route());
                *mapping = TrackInput::new(track, mapping.route(), mapping.is_armed(), monitored);
            }
            let input = settings.input().ok_or(m::NO_INPUT)?;
            resolve_input(&audio.status.input_catalog, input.device(), output.rate_hz)
                .map_err(|error| Notice::detail(m::INPUT_ERROR, error))?;
            input
                .validate(&self.session, output.rate_hz)
                .map_err(|error| Notice::detail(m::INPUT_ERROR, error))?;
            settings
                .schedule(audio.status.position())
                .compile(self.session.tempo(), output.rate_hz)
                .map_err(|error| Notice::detail(m::INPUT_ERROR, error))?;
            engine
                .set_input(Some(input))
                .map_err(|error| Notice::detail(m::INPUT_ERROR, error))?;
            engine.set_click(settings.click);
            Ok::<_, Notice>(settings)
        })();
        match applied {
            Ok(settings) => {
                self.recording.apply(settings, self.recording_parent(cx));
                self.close_recording_overlay(window, cx);
                self.error = None;
                self.sync_audio_status(cx);
                self.ensure_audio_clock(cx);
            }
            Err(error) => {
                if let Some(draft) = &mut self.recording.draft {
                    draft.error = Some(error);
                }
                cx.notify();
            }
        }
    }

    pub(crate) fn dismiss_monitor_confirmation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.recording.monitor.is_some() {
            self.close_recording_overlay(window, cx);
        }
    }

    pub(crate) fn recording_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = palette(cx);
        if let Some(draft) = &self.recording.draft {
            return Some(
                self.recording_setup_overlay(draft, p, cx)
                    .into_any_element(),
            );
        }
        if let Some(track) = self.recording.monitor {
            let route = self.recording.track(track)?;
            let audio = self.audio.as_ref()?;
            let output = self
                .recording_output()
                .and_then(|choice| audio.status.catalog.label(&choice.id))
                .unwrap_or_else(|| output_copy::UNAVAILABLE.text(cx).to_owned());
            let channel = self.session.channel(track)?;
            let detail = format!(
                "{} · {} → {output}",
                channel.name(),
                m::route(crate::messages::Locale::get(cx), route.route())
            );
            return Some(
                import_backdrop(p)
                    .child(
                        import_card(p)
                            .id("monitor-confirm")
                            .test_support()
                            .role(Role::AlertDialog)
                            .aria_label(m::PREVIEW.text(cx))
                            .focus_trap("monitor-confirm", &self.recording.trap)
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(m::ENABLE_MONITOR.text(cx)),
                            )
                            .child(m::PREVIEW.text(cx))
                            .child(
                                div()
                                    .id("monitor-route")
                                    .test_support()
                                    .role(Role::Label)
                                    .aria_label(detail.clone())
                                    .whitespace_normal()
                                    .child(detail),
                            )
                            .child(
                                row().justify_end().gap_2().child(cancel(cx)).child(
                                    button("enable-monitor", m::ENABLE_MONITOR.text(cx))
                                        .primary()
                                        .tab_stop(true)
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.confirm_monitor(window, cx)
                                        })),
                                ),
                            ),
                    )
                    .into_any_element(),
            );
        }
        let report = self
            .recording
            .report
            .as_ref()
            .filter(|_| self.recording.report_open)?;
        let recovery = report.recovery.clone();
        Some(
            import_backdrop(p)
                .child(
                    import_card(p)
                        .id("recording-stop-report")
                        .test_support()
                        .role(Role::AlertDialog)
                        .aria_label(m::STOPPED.text(cx))
                        .max_h(relative(0.9))
                        .focus_trap("recording-stop-report", &self.recording.trap)
                        .child(
                            div()
                                .flex_none()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(m::STOPPED.text(cx)),
                        )
                        .child(
                            div()
                                .id("recording-stop-detail")
                                .test_support()
                                .aria_label(report.detail.render(cx))
                                .min_h_0()
                                .overflow_y_scroll()
                                .whitespace_normal()
                                .child(report.detail.render(cx)),
                        )
                        .child(
                            row()
                                .flex_none()
                                .justify_end()
                                .gap_2()
                                .child(
                                    button("recording-stop-done", m::DONE.text(cx))
                                        .tab_stop(true)
                                        .on_click(cx.listener(|app, _, w, cx| {
                                            app.close_recording_overlay(w, cx);
                                        })),
                                )
                                .when_some(recovery, |row, directory| {
                                    row.child(
                                        button("recording-stop-recover", m::RECOVER.text(cx))
                                            .tab_stop(true)
                                            .on_click(cx.listener(move |app, _, w, cx| {
                                                app.close_recording_overlay(w, cx);
                                                app.recover_live_recording(
                                                    directory.clone(),
                                                    w,
                                                    cx,
                                                );
                                            })),
                                    )
                                }),
                        ),
                )
                .into_any_element(),
        )
    }

    fn recording_setup_overlay(
        &self,
        draft: &SetupDraft,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(audio) = &self.audio else {
            return div();
        };
        let status = &audio.status;
        let catalog = &status.input_catalog;
        let rate = self.recording_output().map(|choice| choice.rate_hz);
        let choice = draft.settings.device.as_ref();
        let valid_for_rate = |id: &foil_audio::DeviceId, channels, buffer| {
            rate.is_some_and(|rate| {
                resolve_input(
                    catalog,
                    &InputChoice::new(id.clone(), channels, buffer),
                    rate,
                )
                .is_ok()
            })
        };
        let devices: Vec<_> = catalog
            .devices
            .iter()
            .filter_map(|record| {
                let label = catalog.label(&record.id)?;
                let candidate = record
                    .configs
                    .iter()
                    .map(|config| config.channels)
                    .filter(|&channels| valid_for_rate(&record.id, channels, BufferChoice::Default))
                    .min();
                let selected = choice.is_some_and(|choice| choice.id() == &record.id);
                let candidate = if selected {
                    choice.cloned()
                } else {
                    candidate.map(|channels| {
                        InputChoice::new(record.id.clone(), channels, BufferChoice::Default)
                    })
                };
                let reason = record
                    .unavailable_reason
                    .as_deref()
                    .unwrap_or(m::UNSUPPORTED_INPUT_RATE.text(cx));
                let label = if candidate.is_none() {
                    format!("{label} · {reason}")
                } else {
                    label
                };
                Some((label, selected, candidate))
            })
            .collect();
        let needs_audio_output = rate.is_none()
            || choice.map_or_else(
                || !devices.iter().any(|(_, _, candidate)| candidate.is_some()),
                |choice| !valid_for_rate(choice.id(), choice.channels(), choice.buffer()),
            );
        let channels = choice
            .map(|choice| {
                catalog
                    .devices
                    .iter()
                    .find(|device| &device.id == choice.id())
                    .into_iter()
                    .flat_map(|device| device.configs.iter().map(|config| config.channels))
                    .filter(|&channels| {
                        valid_for_rate(choice.id(), channels, BufferChoice::Default)
                    })
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .map(|channels| {
                        let buffer = if valid_for_rate(choice.id(), channels, choice.buffer()) {
                            choice.buffer()
                        } else {
                            BufferChoice::Default
                        };
                        (
                            channels.to_string(),
                            channels == choice.channels(),
                            Some(InputChoice::new(choice.id().clone(), channels, buffer)),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let buffers = choice
            .zip(rate)
            .map(|(choice, rate)| {
                choice
                    .available_buffers(catalog, rate)
                    .map(|buffer| {
                        (
                            output_copy::buffer(crate::messages::Locale::get(cx), buffer),
                            choice.buffer() == buffer,
                            Some(InputChoice::new(
                                choice.id().clone(),
                                choice.channels(),
                                buffer,
                            )),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let track = draft.selected.and_then(|id| self.session.channel(id));
        let tracks = self
            .session
            .channels()
            .iter()
            .filter(|track| matches!(track.id(), ChannelId::Audio(_)))
            .map(|track| {
                (
                    track.name().to_owned(),
                    Some(track.id()) == draft.selected,
                    Some(track.id()),
                )
            })
            .collect();
        let mapping = draft
            .selected
            .and_then(|track| draft.settings.tracks.get(&track));
        let route = mapping.map(TrackInput::route);
        let routes = choice
            .map(|choice| {
                let channels = choice.channels();
                std::iter::once((m::NO_ROUTE.text(cx).to_owned(), route.is_none(), Some(None)))
                    .chain(
                        (0..channels)
                            .map(InputRoute::Mono)
                            .chain(
                                (0..channels.saturating_sub(1))
                                    .map(|n| InputRoute::Stereo(n, n + 1)),
                            )
                            .map(|candidate| {
                                (
                                    m::route(crate::messages::Locale::get(cx), candidate),
                                    Some(candidate) == route,
                                    Some(Some(candidate)),
                                )
                            }),
                    )
                    .collect()
            })
            .unwrap_or_default();
        let count_in = m::COUNT_IN_OPTIONS.map(|label| label.text(cx));
        let count_choices = count_in
            .into_iter()
            .enumerate()
            .map(|(ix, label)| {
                (
                    label.to_owned(),
                    ix == usize::from(draft.settings.count_in),
                    Some(ix as u8),
                )
            })
            .collect();
        let path = self.recording_parent(cx);
        let input = draft
            .section(SetupSection::Input)
            .child(choice_row(
                "input-device",
                m::INPUT_DEVICE.text(cx),
                choice
                    .and_then(|choice| catalog.label(choice.id()))
                    .unwrap_or_else(|| output_copy::SELECT_DEVICE.text(cx).to_owned()),
                devices,
                false,
                select_input_device,
                cx,
            ))
            .child(choice_row(
                "input-channels",
                m::CHANNELS.text(cx),
                choice.map_or_else(|| "—".to_owned(), |choice| choice.channels().to_string()),
                channels,
                false,
                set_input_shape,
                cx,
            ))
            .child(choice_row(
                "input-buffer",
                output_copy::BUFFER.text(cx),
                choice.map_or_else(
                    || "—".to_owned(),
                    |choice| output_copy::buffer(crate::messages::Locale::get(cx), choice.buffer()),
                ),
                buffers,
                false,
                set_input_shape,
                cx,
            ))
            .child(div().whitespace_normal().text_color(p.secondary).child(
                path.as_deref().map_or_else(
                    || m::NO_RECOVERY_FOLDER.text(cx).to_owned(),
                    |path| m::destination(crate::messages::Locale::get(cx), path),
                ),
            ))
            .when_some(catalog.enumeration_error.as_ref(), |body, error| {
                body.child(div().whitespace_normal().child(error.clone()))
            });

        let routing = draft
            .section(SetupSection::Routing)
            .child(choice_row(
                "input-track",
                m::TRACK.text(cx),
                track.map_or_else(
                    || m::NO_TRACKS.text(cx).to_owned(),
                    |track| track.name().to_owned(),
                ),
                tracks,
                false,
                |app, id, _, cx| {
                    if let Some(draft) = &mut app.recording.draft {
                        draft.selected = Some(id);
                        cx.notify();
                    }
                },
                cx,
            ))
            .child(choice_row(
                "input-route",
                m::INPUT_ROUTE.text(cx),
                route.map_or_else(
                    || m::NO_ROUTE.text(cx).to_owned(),
                    |route| m::route(crate::messages::Locale::get(cx), route),
                ),
                routes,
                draft.selected.is_none(),
                set_route,
                cx,
            ));

        let timing =
            draft
                .section(SetupSection::Timing)
                .child(
                    row()
                        .gap_2()
                        .child(div().flex_1().min_w_0().whitespace_normal().child(
                            rate.map_or_else(
                                || m::OUTPUT_FIRST.text(cx).to_owned(),
                                |rate| {
                                    m::input_latency(crate::messages::Locale::get(cx), status, rate)
                                },
                            ),
                        ))
                        .when(needs_audio_output, |row| {
                            row.child(
                                button("recording-audio-output", output_copy::OPEN.text(cx))
                                    .tab_stop(true)
                                    .on_click(cx.listener(|app, _, w, cx| {
                                        app.close_recording_overlay(w, cx);
                                        app.open_audio_output(w, cx);
                                    })),
                            )
                        }),
                )
                .child(
                    row()
                        .gap_2()
                        .child(div().w_24().child(m::OFFSET.text(cx)))
                        .child(
                            text_input(&draft.offset, cx)
                                .id("recording-offset")
                                .aria_label(m::OFFSET.text(cx))
                                .flex_1(),
                        ),
                )
                .child(
                    div()
                        .text_color(p.secondary)
                        .child(m::offset_hint(crate::messages::Locale::get(cx), rate)),
                )
                .when_some(status.input_last_error.as_ref(), |body, error| {
                    body.child(div().whitespace_normal().child(error.to_string()))
                });

        let count_in = draft.section(SetupSection::CountIn).child(choice_row(
            "recording-count-in",
            m::COUNT_IN.text(cx),
            count_in[usize::from(draft.settings.count_in)].to_owned(),
            count_choices,
            false,
            |app, count, _, cx| {
                if let Some(draft) = &mut app.recording.draft {
                    draft.settings.count_in = count;
                    cx.notify();
                }
            },
            cx,
        ));
        let click = draft.section(SetupSection::Click).child(
            Checkbox::new("recording-click")
                .label(transport::CLICK.text(cx))
                .checked(draft.settings.click)
                .on_click(cx.listener(|app, enabled, _, cx| {
                    if let Some(draft) = &mut app.recording.draft {
                        draft.settings.click = *enabled;
                        cx.notify();
                    }
                })),
        );
        let selectable = self.edit_time_range().is_some();
        let scroll = column()
            .id("recording-setup-scroll")
            .test_support()
            .track_scroll(&draft.scroll)
            .relative()
            .min_h_0()
            .overflow_y_scroll()
            .gap_3()
            // Leave room for the overlay scrollbar so it never covers the offset field.
            .pr_4()
            .child(input)
            .child(routing)
            .child(timing)
            .child(count_in)
            .child(setup_range(draft, false, selectable, cx))
            .child(setup_range(draft, true, selectable, cx))
            .child(click)
            .child(
                div()
                    .whitespace_normal()
                    .text_color(p.secondary)
                    .child(m::input_signal(crate::messages::Locale::get(cx), status)),
            )
            .vertical_scrollbar(&draft.scroll);

        import_backdrop(p).child(
            import_card(p)
                .id("recording-setup-card")
                .test_support()
                .role(Role::Dialog)
                .aria_label(m::SETUP_TITLE.text(cx))
                .max_h(relative(0.92))
                .key_context("FoilRecordingSetup")
                .focus_trap("recording-setup", &self.recording.trap)
                .on_action(cx.listener(|app, _: &CancelRecordingSetup, w, cx| {
                    if app.recording_composing(cx) {
                        w.dispatch_action(Box::new(InputEscape), cx);
                    } else {
                        app.close_recording_overlay(w, cx);
                    }
                    cx.stop_propagation();
                }))
                .on_action(cx.listener(|app, _: &ApplyRecordingSetup, w, cx| {
                    if app.recording.trap.is_focused(w) {
                        app.apply_recording_setup(w, cx);
                    } else {
                        cx.propagate();
                    }
                }))
                .child(
                    row()
                        .flex_none()
                        .justify_between()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(m::SETUP_TITLE.text(cx)),
                        )
                        .child(
                            button("refresh-inputs", m::REFRESH.text(cx))
                                .tab_stop(true)
                                .on_click(
                                    cx.listener(|app, _, _, cx| app.refresh_input_catalog(cx)),
                                ),
                        ),
                )
                .child(scroll)
                .child(reveal_focused_section(draft))
                .when_some(
                    draft.error.as_ref().map(|error| error.render(cx)),
                    |card, error| {
                        card.child(
                            div()
                                .id("recording-setup-error")
                                .test_support()
                                .role(Role::Alert)
                                .aria_label(error.clone())
                                .flex_none()
                                .whitespace_normal()
                                .child(error.clone()),
                        )
                    },
                )
                .child(
                    row()
                        .flex_none()
                        .justify_end()
                        .gap_2()
                        .child(cancel(cx))
                        .child(
                            button("apply-recording-setup", m::APPLY.text(cx))
                                .tab_stop(true)
                                .primary()
                                .on_click(
                                    cx.listener(|app, _, w, cx| app.apply_recording_setup(w, cx)),
                                ),
                        ),
                ),
        )
    }
}

fn reveal_focused_section(draft: &SetupDraft) -> impl IntoElement {
    let sections = draft.sections.clone();
    let scroll = draft.scroll.clone();
    let previous = draft.visible_focus.clone();
    canvas(
        |_, _, _| {},
        move |_, _, window, cx| {
            let current = sections
                .iter()
                .position(|focus| focus.contains_focused(window, cx));
            if previous.replace(current) != current
                && let Some(ix) = current
            {
                // The scroll area has measured its rows; reveal the newly focused group
                // outside paint so the next layout uses the resulting scroll offset.
                window.defer(cx, move |window, _| {
                    scroll.scroll_to_item(ix);
                    window.refresh();
                });
            }
        },
    )
    .absolute()
    .inset_0()
}

fn cancel(cx: &mut Context<FoilApp>) -> gpui_kit::component::button::Button {
    button("recording-cancel", m::CANCEL.text(cx))
        .tab_stop(true)
        .on_click(cx.listener(|app, _, w, cx| {
            app.close_recording_overlay(w, cx);
        }))
}

fn setup_range(
    draft: &SetupDraft,
    punch: bool,
    selectable: bool,
    cx: &mut Context<FoilApp>,
) -> Stateful<Div> {
    let (section, id, label, enabled, fields, from, to) = if punch {
        (
            SetupSection::Punch,
            "punch-in-out",
            m::PUNCH.text(cx),
            draft.punch_enabled,
            &draft.punch_fields,
            "record-punch-start",
            "record-punch-end",
        )
    } else {
        (
            SetupSection::Loop,
            "loop-takes",
            m::LOOP.text(cx),
            draft.loop_enabled,
            &draft.loop_fields,
            "record-loop-start",
            "record-loop-end",
        )
    };
    draft
        .section(section)
        .child(Checkbox::new(id).label(label).checked(enabled).on_click(
            cx.listener(move |app, enabled, w, cx| app.toggle_setup_range(punch, *enabled, w, cx)),
        ))
        .when(enabled, |body| {
            body.child(fields.row(from, to, cx))
                .child(use_selection(punch, selectable, cx))
        })
}

fn use_selection(
    punch: bool,
    selectable: bool,
    cx: &mut Context<FoilApp>,
) -> gpui_kit::component::button::Button {
    button(
        if punch {
            "punch-use-selection"
        } else {
            "loop-use-selection"
        },
        m::USE_SELECTION.text(cx),
    )
    .tab_stop(true)
    .disabled(!selectable)
    .on_click(cx.listener(move |app, _, w, cx| app.setup_use_selection(punch, w, cx)))
}

fn select_input_device(
    app: &mut FoilApp,
    choice: InputChoice,
    window: &mut Window,
    cx: &mut Context<FoilApp>,
) {
    if let Some(draft) = &mut app.recording.draft {
        draft.select_device(choice, window, cx);
        cx.notify();
    }
}

fn set_input_shape(
    app: &mut FoilApp,
    choice: InputChoice,
    _: &mut Window,
    cx: &mut Context<FoilApp>,
) {
    if let Some(draft) = &mut app.recording.draft {
        draft.settings.device = Some(choice);
        draft.error = None;
        cx.notify();
    }
}

fn set_route(
    app: &mut FoilApp,
    route: Option<InputRoute>,
    _: &mut Window,
    cx: &mut Context<FoilApp>,
) {
    if let Some(draft) = &mut app.recording.draft
        && let Some(track) = draft.selected
    {
        match route {
            Some(route) => {
                if !draft
                    .settings
                    .tracks
                    .get(&track)
                    .is_some_and(|old| old.route() == route)
                {
                    draft
                        .settings
                        .tracks
                        .insert(track, TrackInput::new(track, route, false, false));
                }
            }
            None => {
                draft.settings.tracks.remove(&track);
            }
        }
        draft.error = None;
        cx.notify();
    }
}
