use std::{cell::Cell, collections::BTreeSet, ops::Range, rc::Rc};

use foil_audio::{
    BufferChoice, InputChoice, InputRoute, MidiInputRoute, MidiInputSource, MidiPort, TrackInput,
    resolve_input,
};
use foil_project::{
    session::{ChannelId, editing::Selection, midi::MidiRecordMode},
    time::{MIDI_PPQ, TempoMap, Time},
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

    fn set(&mut self, time: Time, tempo: &TempoMap, window: &mut Window, cx: &mut App) {
        let beat = tempo.beat_at(time);
        self.label = transport::loop_position(tempo, beat).into();
        self.exact = time;
        self.detail = transport::subgrid_time(tempo, beat).map(Into::into);
        self.input.update(cx, |input, cx| {
            input.set_value(self.label.clone(), window, cx)
        });
    }

    fn time(&self, tempo: &TempoMap, cx: &App) -> Result<Time, Message> {
        let text = self.input.read(cx).value();
        if text == self.label {
            return Ok(self.exact);
        }
        parse_position(&text, tempo).ok_or(m::INVALID_POSITION)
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

/// Reads `bar.beat.subdivision`, where a subdivision is a quarter of the meter's beat.
fn parse_position(text: &str, tempo: &TempoMap) -> Option<Time> {
    let mut parts = text.trim().split('.');
    let mut number = || parts.next()?.parse::<u64>().ok();
    let bar = number()?;
    let beat = u8::try_from(number()?).ok()?;
    let subdivision = number().filter(|n| (1..=4).contains(n))?;
    if parts.next().is_some() {
        return None;
    }
    let meter = tempo.meter_at(tempo.bar_start(bar).ok()?);
    // The longest beat is 3840 pulses, so the offset always fits.
    let offset = (subdivision - 1) * meter.beat_pulses() / 4;
    let pulse = tempo.pulse_for(bar, beat, offset as u16).ok()?;
    tempo.time_at_pulse(pulse).ok()
}

struct Boundaries([Boundary; 2]);

impl Boundaries {
    fn new(window: &mut Window, cx: &mut App) -> Self {
        Self([Boundary::new(window, cx), Boundary::new(window, cx)])
    }

    fn set(&mut self, range: Range<Time>, tempo: &TempoMap, window: &mut Window, cx: &mut App) {
        self.0[0].set(range.start, tempo, window, cx);
        self.0[1].set(range.end, tempo, window, cx);
    }

    fn range(&self, tempo: &TempoMap, cx: &App) -> Result<Range<Time>, Message> {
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
    Routing,
    Input,
    Timing,
    CountIn,
    Loop,
    Punch,
    Click,
}

const SETUP_SECTIONS: usize = SetupSection::Click as usize + 1;

#[derive(Clone, Default)]
struct MidiDraft {
    source: Option<MidiInputSource>,
    choose_port: bool,
    source_reselected: bool,
    channel: Option<u8>,
}

impl MidiDraft {
    fn from_route(route: Option<&MidiInputRoute>) -> Self {
        Self {
            source: route.map(|route| route.source.clone()),
            choose_port: route
                .is_some_and(|route| matches!(route.source, MidiInputSource::Port(_))),
            channel: route.and_then(|route| route.channel),
            source_reselected: false,
        }
    }
}

pub(super) struct SetupDraft {
    pub(super) settings: Settings,
    selected: Option<ChannelId>,
    midi: MidiDraft,
    velocity: Entity<InputState>,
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
        [&self.offset, &self.velocity]
            .into_iter()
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

    fn form(&self, tempo: &TempoMap, cx: &App) -> Result<Settings, Notice> {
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
            .into_iter()
            .chain([self.selected])
            .filter_map(|id| self.session.channel(id))
            .chain(self.session.channels())
            .find(|channel| self.can_record(channel))
            .map(foil_project::session::Channel::id);
        let midi = MidiDraft::from_route(
            self.midi_route()
                .filter(|route| Some(route.track) == selected),
        );
        let velocity = cx
            .new(|cx| InputState::new(window, cx).default_value(settings.key_velocity.to_string()));
        let offset = cx.new(|cx| {
            InputState::new(window, cx).default_value(settings.correction_frames.to_string())
        });
        let tempo = self.session.tempo();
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
            midi,
            velocity,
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
        match self.recording.restore.take() {
            Some(restore) if restore.is_rendered(window) => restore.focus(window, cx),
            Some(restore) => {
                // The output button is disabled while recording setup is open.
                self.focus.focus(window, cx);
                let fallback = self.focus.clone();
                window.on_next_frame(move |window, cx| {
                    if fallback.is_focused(window) && restore.is_rendered(window) {
                        restore.focus(window, cx);
                    }
                });
            }
            None => self.focus.focus(window, cx),
        }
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
            engine.refresh_midi_inputs();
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
        let tempo = self.session.tempo();
        let beat = self.transport.beat;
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
            let fallback = || default_range(tempo, beat, if punch { 1 } else { 4 });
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
        fields.set(range, self.session.tempo(), window, cx);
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
        let form = draft.form(self.session.tempo(), cx);
        let midi_track = draft.selected.filter(|&id| {
            self.session
                .channel(id)
                .is_some_and(|channel| channel.is_instrument())
        });
        let midi = midi_track.map(|track| {
            let velocity = draft
                .velocity
                .read(cx)
                .value()
                .trim()
                .parse::<u8>()
                .ok()
                .filter(|&velocity| (1..=127).contains(&velocity))
                .ok_or(m::MIDI_INVALID_VELOCITY);
            (track, draft.midi.clone(), velocity)
        });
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
            settings
                .schedule(audio.status.position())
                .compile(self.session.tempo(), output.rate_hz)
                .map_err(|error| Notice::detail(m::INPUT_ERROR, error))?;
            if let Some((track, midi, velocity)) = midi {
                settings.key_velocity = velocity?;
                let source = midi.source.ok_or(if midi.choose_port {
                    m::MIDI_SELECT_PORT
                } else {
                    m::MIDI_SELECT_INPUT
                })?;
                if let MidiInputSource::Port(port) = &source
                    && (!audio.status.midi_ports.contains(port)
                        || self.recording.midi_port_lost && !midi.source_reselected)
                {
                    return Err(m::MIDI_PORT_LOST.into());
                }
                let old = engine.midi_input().cloned();
                let monitor = !self.recording.midi_port_lost
                    && old.as_ref().is_some_and(|route| {
                        route.monitor
                            && route.track == track
                            && route.source == source
                            && route.channel == midi.channel
                    });
                let route = MidiInputRoute {
                    track,
                    source,
                    channel: midi.channel,
                    monitor,
                    mode: settings.midi_modes.get(settings.loop_range.is_some()),
                };
                if old.as_ref() != Some(&route) || midi.source_reselected {
                    engine
                        .set_midi_input(Some(route.clone()))
                        .map_err(|error| Notice::detail(m::MIDI_INPUT_ERROR, error))?;
                }
                self.recording.midi_reselected(old.as_ref(), &route);
            } else {
                let input = settings.input().ok_or(m::NO_INPUT)?;
                resolve_input(&audio.status.input_catalog, input.device(), output.rate_hz)
                    .map_err(|error| Notice::detail(m::INPUT_ERROR, error))?;
                input
                    .validate(&self.session, output.rate_hz)
                    .map_err(|error| Notice::detail(m::INPUT_ERROR, error))?;
                engine
                    .set_input(Some(input))
                    .map_err(|error| Notice::detail(m::INPUT_ERROR, error))?;
            }
            engine.set_click(settings.click);
            Ok::<_, Notice>(settings)
        })();
        match applied {
            Ok(settings) => {
                self.release_performance_notes(cx);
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
                                div()
                                    .text_color(p.secondary)
                                    .child(output_copy::monitor_mode(
                                        crate::messages::Locale::get(cx),
                                        audio.status.monitoring_mode,
                                    )),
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
        let instrument = track.is_some_and(|track| track.is_instrument());
        let tracks = self
            .session
            .channels()
            .iter()
            .filter(|track| self.can_record(track))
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
                    let midi =
                        MidiDraft::from_route(app.midi_route().filter(|route| route.track == id));
                    if let Some(draft) = &mut app.recording.draft
                        && draft.selected != Some(id)
                    {
                        draft.selected = Some(id);
                        draft.midi = midi;
                        draft.error = None;
                        cx.notify();
                    }
                },
                cx,
            ))
            .when(!instrument, |routing| {
                routing.child(choice_row(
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
                ))
            });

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
            .child(routing)
            .child(if instrument {
                self.midi_setup_input(draft, p, cx)
            } else {
                input
            })
            .child(if instrument {
                draft
                    .section(SetupSection::Timing)
                    .child(div().whitespace_normal().text_color(p.secondary).child(
                        path.as_deref().map_or_else(
                            || m::NO_RECOVERY_FOLDER.text(cx).to_owned(),
                            |path| m::destination(crate::messages::Locale::get(cx), path),
                        ),
                    ))
                    .when(status.midi_timing_estimated, |section| {
                        section.child(
                            div()
                                .text_color(p.secondary)
                                .child(m::MIDI_TIMING_ESTIMATED.text(cx)),
                        )
                    })
                    .when(status.midi_dropped_events > 0, |section| {
                        section.child(div().text_color(p.secondary).child(m::midi_dropped(
                            crate::messages::Locale::get(cx),
                            status.midi_dropped_events,
                        )))
                    })
                    .when(rate.is_none(), |section| {
                        section.child(
                            button("recording-audio-output", output_copy::OPEN.text(cx))
                                .tab_stop(true)
                                .on_click(cx.listener(|app, _, w, cx| {
                                    app.close_recording_overlay(w, cx);
                                    app.open_audio_output(w, cx);
                                })),
                        )
                    })
            } else {
                timing
            })
            .child(count_in)
            .child(setup_range(draft, false, selectable, cx))
            .child(setup_range(draft, true, selectable, cx))
            .child(click)
            .when(!instrument, |scroll| {
                scroll.child(
                    div()
                        .whitespace_normal()
                        .text_color(p.secondary)
                        .child(m::input_signal(crate::messages::Locale::get(cx), status)),
                )
            })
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

impl FoilApp {
    fn midi_setup_input(
        &self,
        draft: &SetupDraft,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let midi = &draft.midi;
        let keyboard = midi.source == Some(MidiInputSource::ComputerKeyboard);
        let ports = self
            .audio
            .as_ref()
            .map_or(&[][..], |audio| &*audio.status.midi_ports);
        let port = match &midi.source {
            Some(MidiInputSource::Port(port)) => Some(port),
            _ => None,
        };
        let channel_label = |channel: Option<u8>| {
            channel.map_or_else(|| m::MIDI_ALL.text(cx).to_owned(), |n| (n + 1).to_string())
        };
        let channel = channel_label(midi.channel);
        let channels = std::iter::once(None)
            .chain((0..16).map(Some))
            .map(|candidate| {
                (
                    channel_label(candidate),
                    candidate == midi.channel,
                    Some(candidate),
                )
            })
            .collect();
        let mode_row = |id, label: Message, looping, cx: &mut Context<Self>| {
            let mode = draft.settings.midi_modes.get(looping);
            let modes = [
                MidiRecordMode::Merge,
                MidiRecordMode::Takes,
                MidiRecordMode::Replace,
            ]
            .map(|candidate| {
                (
                    m::midi_mode(candidate).text(cx).to_owned(),
                    candidate == mode,
                    Some((looping, candidate)),
                )
            });
            choice_row(
                id,
                label.text(cx),
                m::midi_mode(mode).text(cx).to_owned(),
                Vec::from(modes),
                false,
                |app, (looping, mode), _, cx| {
                    if let Some(draft) = &mut app.recording.draft {
                        draft.settings.midi_modes.set(looping, mode);
                        draft.error = None;
                        cx.notify();
                    }
                },
                cx,
            )
        };
        draft
            .section(SetupSection::Input)
            .child(choice_row(
                "midi-source",
                m::MIDI_INPUT.text(cx),
                if midi.choose_port {
                    m::MIDI_PORT
                } else if keyboard {
                    m::MIDI_KEYBOARD
                } else {
                    m::MIDI_SELECT_INPUT
                }
                .text(cx)
                .to_owned(),
                vec![
                    (m::MIDI_KEYBOARD.text(cx).to_owned(), keyboard, Some(false)),
                    (
                        m::MIDI_PORT.text(cx).to_owned(),
                        midi.choose_port,
                        Some(true),
                    ),
                ],
                false,
                |app, choose_port, _, cx| {
                    if let Some(draft) = &mut app.recording.draft {
                        if draft.midi.choose_port != choose_port || !choose_port {
                            draft.midi.source =
                                (!choose_port).then_some(MidiInputSource::ComputerKeyboard);
                            draft.midi.source_reselected = !choose_port;
                        }
                        draft.midi.choose_port = choose_port;
                        draft.error = None;
                        cx.notify();
                    }
                },
                cx,
            ))
            .when(midi.choose_port, |section| {
                let label = port.map_or_else(
                    || {
                        if ports.is_empty() {
                            m::MIDI_NO_PORTS
                        } else {
                            m::MIDI_SELECT_PORT
                        }
                        .text(cx)
                        .to_owned()
                    },
                    |port| port.name.clone(),
                );
                section
                    .child(choice_row(
                        "midi-port",
                        m::MIDI_PORT.text(cx),
                        label,
                        ports
                            .iter()
                            .map(|candidate| {
                                (
                                    format!("{} ({})", candidate.name, candidate.id),
                                    Some(candidate) == port,
                                    Some(candidate.clone()),
                                )
                            })
                            .collect(),
                        false,
                        |app, port: MidiPort, _, cx| {
                            if let Some(draft) = &mut app.recording.draft {
                                draft.midi.source = Some(MidiInputSource::Port(port));
                                draft.midi.source_reselected = true;
                                draft.error = None;
                                cx.notify();
                            }
                        },
                        cx,
                    ))
                    .when(
                        port.is_some_and(|port| !ports.contains(port))
                            || self.recording.midi_port_lost
                                && port.is_some()
                                && !midi.source_reselected,
                        |section| {
                            section.child(
                                div()
                                    .text_color(p.secondary)
                                    .whitespace_normal()
                                    .child(m::MIDI_PORT_LOST.text(cx)),
                            )
                        },
                    )
            })
            .child(choice_row(
                "midi-channel",
                m::MIDI_CHANNEL.text(cx),
                channel,
                channels,
                false,
                |app, channel, _, cx| {
                    if let Some(draft) = &mut app.recording.draft {
                        draft.midi.channel = channel;
                        draft.error = None;
                        cx.notify();
                    }
                },
                cx,
            ))
            .when(keyboard, |section| {
                section.child(
                    row()
                        .gap_2()
                        .child(div().w_24().child(m::MIDI_VELOCITY.text(cx)))
                        .child(
                            text_input(&draft.velocity, cx)
                                .id("midi-key-velocity")
                                .aria_label(m::MIDI_VELOCITY.text(cx))
                                .flex_1(),
                        ),
                )
            })
            .child(mode_row("midi-normal-mode", m::MIDI_NORMAL_MODE, false, cx))
            .child(mode_row("midi-loop-mode", m::MIDI_LOOP_MODE, true, cx))
    }
}

/// A range from `beat` that is as long as the `bars` bars starting with its own.
fn default_range(tempo: &TempoMap, beat: f64, bars: u64) -> Option<Range<Time>> {
    let start = tempo.time_at(beat).ok()?;
    let bar = tempo.position(tempo.pulse_at(start).ok()?).bar();
    let length = tempo.bar_start(bar.checked_add(bars)?).ok()? - tempo.bar_start(bar).ok()?;
    Some(start..tempo.time_at(beat + length as f64 / MIDI_PPQ as f64).ok()?)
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

#[cfg(test)]
mod tests {
    use foil_project::time::{MeterChange, TempoPoint, TempoRate, Transition};

    use super::{TempoMap, default_range, parse_position, transport};

    /// 120 BPM with 4/4, 3/4 from bar 3 and 6/8 from bar 5.
    fn mixed_meters() -> TempoMap {
        let meter =
            |bar, numerator, denominator| MeterChange::new(bar, numerator, denominator).unwrap();
        TempoMap::new(
            vec![TempoPoint::new(
                0,
                TempoRate::from_bpm(120.).unwrap(),
                Transition::Hold,
            )],
            vec![meter(1, 4, 4), meter(3, 3, 4), meter(5, 6, 8)],
        )
        .unwrap()
    }

    #[test]
    fn tempo_map_recording_positions_follow_each_meter() {
        let tempo = mixed_meters();
        for (text, pulse) in [
            ("2.4.1", 6_720),
            ("3.1.1", 7_680),
            ("4.1.1", 10_560),
            ("5.2.1", 13_920),
            ("5.6.4", 16_200),
            ("6.1.1", 16_320),
        ] {
            let time = tempo.time_at_pulse(pulse).unwrap();
            assert_eq!(parse_position(text, &tempo), Some(time), "{text}");
            assert_eq!(
                parse_position(
                    &transport::loop_position(&tempo, tempo.beat_at(time)),
                    &tempo
                ),
                Some(time),
                "{text}"
            );
        }
        for text in [
            "0.1.1", "3.4.1", "5.7.1", "5.1.5", "5.1.0", "5.1", "5.1.1.1",
        ] {
            assert_eq!(parse_position(text, &tempo), None, "{text}");
        }
    }

    #[test]
    fn tempo_map_default_recording_range_spans_bars_across_meter_changes() {
        let tempo = mixed_meters();
        // Bars 2 to 5 hold 4 + 3 + 3 + 3 quarter notes.
        assert_eq!(
            default_range(&tempo, 4., 4),
            Some(tempo.time_at(4.).unwrap()..tempo.time_at(17.).unwrap())
        );
        assert_eq!(
            default_range(&tempo, 14., 1),
            Some(tempo.time_at(14.).unwrap()..tempo.time_at(17.).unwrap())
        );
    }
}
