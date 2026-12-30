use std::{
    ops::Range,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, BoxShadow, Context, Div, FontWeight, KeyBinding, NoAction, ParentElement, Role,
    SharedString, Styled, TestSupportExt, TextRun, Window, actions,
    base::TestTextExt as _,
    component::{
        Disableable as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        tooltip::Tooltip,
    },
    div, point,
    prelude::{FluentBuilder as _, InteractiveElement as _, StatefulInteractiveElement as _},
    px,
};

use crate::{
    app_assets::StudioIcon,
    arrange::{FoilApp, chrome_group, column, row},
    layout::{
        Layout, TOOLBAR_CONTROL_HEIGHT, TRANSPORT_BUTTON_WIDTH, TRANSPORT_COMPACT_BUTTON_WIDTH,
        TRANSPORT_NARROW_BUTTON_WIDTH, TRANSPORT_PANEL_HEIGHT, TRANSPORT_PANEL_WIDTH,
        TRANSPORT_POSITION_WIDTH,
    },
    messages::{Locale, output, recording as rec, transport as m},
    theme::{
        BAR_CAPTION_SIZE, CAPTION_SIZE, DISPLAY_SIZE, Palette, VALUE_SIZE, numeric_font, palette,
        unit,
    },
};

use foil_project::{
    session::RANGE,
    time::{TICKS_PER_SECOND, Time},
};

const TICK: Duration = Duration::from_millis(33);
const BEATS_PER_BAR: usize = 4;
const DETAIL_END: f64 = (16 * BEATS_PER_BAR) as f64;

actions!(
    foil_loop,
    [
        SetLoopStart,
        SetLoopEnd,
        LoopWholeSong,
        ReturnToZero,
        ToggleLoop
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(",", ReturnToZero, Some("Foil")),
        KeyBinding::new("/", ToggleLoop, Some("Foil")),
        KeyBinding::new(",", NoAction, Some("Input")),
        KeyBinding::new("/", NoAction, Some("Input")),
        KeyBinding::new("[", SetLoopStart, Some("FoilRuler")),
        KeyBinding::new("]", SetLoopEnd, Some("FoilRuler")),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "}"
            } else {
                "shift-]"
            },
            LoopWholeSong,
            Some("FoilRuler"),
        ),
    ]);
}

pub(crate) struct Transport {
    pub(crate) beat: f64,
    pub(crate) playing: bool,
    pub(crate) looping: bool,
    loop_range: Option<Range<Time>>,
    /// A timing change made the range impossible to loop. Its ends are kept for
    /// the user to adjust.
    loop_unfit: bool,
    last_tick: Option<Instant>,
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            beat: RANGE.start + 2.,
            playing: false,
            looping: true,
            loop_range: None,
            loop_unfit: false,
            last_tick: None,
        }
    }
}

impl Transport {
    pub(crate) fn audio() -> Self {
        Self {
            beat: 0.,
            playing: false,
            looping: false,
            loop_range: None,
            loop_unfit: false,
            last_tick: None,
        }
    }

    pub(crate) fn restore_loop(&mut self, looping: bool, range: Option<Range<Time>>) {
        self.looping = looping;
        self.loop_range = range;
        self.loop_unfit = false;
    }

    fn advance(&mut self, elapsed: Duration, bpm: f64) {
        if !self.playing {
            return;
        }
        let next = self.beat + elapsed.as_secs_f64() * bpm / 60.;
        // Only crossing the boundary wraps. Seeking to or past it explicitly
        // allows the user to inspect the rest of the detail with the loop on.
        if self.looping && self.beat < RANGE.end && next >= RANGE.end {
            self.beat = RANGE.start + (next - RANGE.end) % (RANGE.end - RANGE.start);
        } else {
            self.beat = next.min(DETAIL_END);
            self.playing = self.beat < DETAIL_END;
        }
    }

    fn seek(&mut self, beat: f64) {
        self.beat = beat.clamp(0., DETAIL_END);
        self.playing &= self.beat < DETAIL_END;
    }
}

impl FoilApp {
    pub(crate) fn seek(&mut self, beat: f64, cx: &mut Context<Self>) {
        if self.refuse_during_recording(cx) || self.recording_modal() {
            return;
        }
        if !self.session.is_demo() {
            let tempo = self.session.tempo();
            let Ok(at) = tempo.time_at(self.cursor_beat(beat)) else {
                return;
            };
            // A collapsed anchor only supports reversing direction without a seek.
            if let Some(editing) = &mut self.clip_edit
                && editing.selection.is_none()
            {
                editing.range = None;
            }
            if let Some(engine) = self
                .audio
                .as_mut()
                .filter(|audio| audio.project_ready)
                .and_then(|audio| audio.engine.as_mut())
            {
                engine.seek(at);
                self.sync_audio_status(cx);
                self.ensure_audio_clock(cx);
            } else {
                self.transport.beat = tempo.beat_at(at);
            }
            cx.notify();
            return;
        }
        self.transport.seek(beat);
        if self.clock.is_some() {
            if self.transport.playing {
                self.transport.last_tick = Some(cx.background_executor().now());
            } else {
                self.release_clock();
            }
        }
        cx.notify();
    }

    pub(crate) fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if self.stop_live_recording(cx) {
            return;
        }
        if self.transport.playing || self.audition_playing() {
            self.stop_playback(cx);
            return;
        }
        self.cancel_listening_preparation();
        if let Some(audio) = &mut self.audio {
            if self.session.end_time() != Time::ZERO
                && audio.project_ready
                && !audio.status.panic_latched
                && let Some(engine) = &mut audio.engine
            {
                let result = engine.play();
                audio.follow = result.is_ok() && audio.follow_enabled;
                audio.record(result);
                self.sync_audio_status(cx);
                self.ensure_audio_clock(cx);
                cx.notify();
            }
            return;
        }
        if self.transport.beat == DETAIL_END {
            return;
        }

        let executor = cx.background_executor().clone();
        self.transport.last_tick = Some(executor.now());
        self.transport.playing = true;
        self.clock = Some(cx.spawn(async move |view, cx| {
            loop {
                executor.timer(TICK).await;
                let now = executor.now();
                let playing = view
                    .update(cx, |app, cx| {
                        let last = app
                            .transport
                            .last_tick
                            .replace(now)
                            .expect("a running transport has a clock baseline");
                        // Only the demo, at a single tempo, runs on this clock.
                        let bpm = app.session.tempo().initial_rate().bpm();
                        app.transport.advance(now.duration_since(last), bpm);
                        if !app.transport.playing {
                            app.release_clock();
                        }
                        cx.notify();
                        app.transport.playing
                    })
                    .unwrap_or(false);
                if !playing {
                    break;
                }
            }
        }));
        cx.notify();
    }

    pub(crate) fn stop_playback(&mut self, cx: &mut Context<Self>) {
        if self.cancel_listening_preparation() {
            cx.notify();
        }
        if self.stop_live_recording(cx) {
            return;
        }
        self.release_performance_notes(cx);
        let audition = self
            .audio
            .as_ref()
            .is_some_and(|audio| audio.status.audition.is_some());
        if let Some(engine) = self.audio.as_mut().and_then(|audio| audio.engine.as_mut()) {
            if self.transport.playing || audition {
                engine.stop();
                self.sync_audio_status(cx);
                self.ensure_audio_clock(cx);
                cx.notify();
            }
            return;
        }
        if self.transport.playing {
            self.release_clock();
            cx.notify();
        }
    }

    fn release_clock(&mut self) {
        self.transport.playing = false;
        self.transport.last_tick = None;
        self.clock = None;
    }

    fn audio_clock_active(&self) -> bool {
        self.audio.as_ref().is_some_and(|audio| {
            self.transport.playing
                || self.has_music_comparison()
                || self.listens()
                || audio.decay_pending()
                || self.effect_windows.iter().any(|open| open.falling())
                || audio.task_pending()
                || audio.plugin_polling()
                || self.recording_busy()
                || audio.status.monitoring
                || audio
                    .status
                    .preview
                    .as_ref()
                    .is_some_and(foil_audio::PreviewStatus::is_active)
        })
    }

    pub(crate) fn ensure_audio_clock(&mut self, cx: &mut Context<Self>) {
        if self.clock.is_some() || !self.audio_clock_active() {
            return;
        }
        let Some(window) = self.audio.as_ref().map(|audio| audio.window) else {
            return;
        };
        let executor = cx.background_executor().clone();
        self.clock = Some(cx.spawn(async move |view, cx| {
            loop {
                executor.timer(TICK).await;
                let updated = window.update(cx, |_, window, cx| {
                    view.update(cx, |app, cx| {
                        app.audio_update(window, cx);
                        app.update_effect_displays(cx);
                        let active = app.audio_clock_active();
                        if !active {
                            app.clock = None;
                        }
                        active
                    })
                });
                if !matches!(updated, Ok(Ok(true))) {
                    break;
                }
            }
        }));
    }

    fn effective_audio_loop(&self) -> Range<Time> {
        self.transport
            .loop_range
            .clone()
            .unwrap_or(Time::ZERO..self.session.end_time())
    }

    pub(crate) fn audio_loop(&self) -> Option<Range<Time>> {
        if self.transport.looping && self.session.end_time() != Time::ZERO {
            Some(self.effective_audio_loop())
        } else {
            None
        }
    }

    /// The set loop range, even while Loop is off.
    pub(crate) fn loop_region(&self) -> Option<Range<Time>> {
        self.transport.loop_range.clone()
    }

    pub(crate) fn audio_loop_beats(&self) -> Range<f64> {
        let range = self.effective_audio_loop();
        let tempo = self.session.tempo();
        tempo.beat_at(range.start)..tempo.beat_at(range.end)
    }

    /// Where the cursor is in song time: the engine's clock while it has the song.
    pub(crate) fn cursor_time(&self) -> Time {
        match &self.audio {
            Some(audio) if audio.project_ready => audio.status.position(),
            _ => self
                .session
                .tempo()
                .time_at(self.transport.beat)
                .unwrap_or(Time::ZERO),
        }
    }

    /// Whether the range can be looped under the current song timing.
    fn loop_fits(&self, range: &Range<Time>) -> bool {
        let end = self.session.end_time();
        !range.is_empty()
            && range.end <= end
            && (range.start == Time::ZERO && range.end == end
                || self
                    .session
                    .tempo()
                    .minimum_loop_end(range.start)
                    .is_ok_and(|minimum| range.end >= minimum))
    }

    /// Call after a timing change: turns Loop off instead of widening the range.
    pub(crate) fn disable_unfit_loop(&mut self) {
        if self
            .transport
            .loop_range
            .as_ref()
            .is_some_and(|range| !self.loop_fits(range))
        {
            self.transport.loop_unfit = true;
            if self.transport.looping {
                self.transport.looping = false;
                self.error = Some(m::LOOP_DISABLED.into());
            }
        }
    }

    fn publish_audio_loop(&mut self, cx: &mut Context<Self>) {
        self.stop_music_output(false);
        let range = self.audio_loop();
        if let Some(audio) = &mut self.audio
            && audio.project_ready
            && let Some(engine) = &mut audio.engine
        {
            let result = engine.set_loop(range);
            if result.is_err() {
                audio.record(result);
            }
            self.sync_audio_status(cx);
            self.ensure_audio_clock(cx);
        }
        self.refresh_music_comparison(cx);
    }

    pub(crate) fn reconcile_audio_loop(&mut self, cx: &mut Context<Self>) {
        self.normalize_audio_loop();
        self.publish_audio_loop(cx);
    }

    pub(crate) fn normalize_audio_loop(&mut self) {
        let end = self.session.end_time();
        if end == Time::ZERO {
            self.transport.looping = false;
        }
        if let Some(range) = &self.transport.loop_range {
            if self.loop_fits(range) {
                self.transport.loop_unfit = false;
            } else if !self.transport.loop_unfit {
                self.transport.loop_range = None;
            }
        }
    }

    fn transport_edit_allowed(&self, window: &Window, cx: &App) -> bool {
        !(window.last_input_was_keyboard() && self.typing(window, cx))
            && !self.composing(cx)
            && !self.recording_modal()
            && !self.replacing()
            && !self.audio_modal()
            && !self.import.modal()
            && !self.document.modal()
            && !self.mixer.overlay_open()
    }

    pub(crate) fn return_to_zero(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.transport_edit_allowed(window, cx) {
            self.seek(0., cx);
        }
    }

    pub(crate) fn toggle_loop_control(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.transport_edit_allowed(window, cx) {
            self.toggle_loop(cx);
        }
    }

    fn toggle_loop(&mut self, cx: &mut Context<Self>) {
        if self.refuse_during_recording(cx) || self.recording_modal() {
            return;
        }
        if !self.transport.looping && self.transport.loop_unfit {
            self.error = Some(m::LOOP_DISABLED.into());
            cx.notify();
            return;
        }
        if self.session.is_demo() || self.session.end_time() != Time::ZERO {
            self.transport.looping = !self.transport.looping;
            if !self.session.is_demo() {
                self.publish_audio_loop(cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn snapped_loop_time(&self, beat: f64) -> Option<Time> {
        let end = self.session.end_time();
        let tempo = self.session.tempo();
        if beat >= tempo.beat_at(end) {
            Some(end)
        } else {
            tempo
                .time_at(self.time.viewport().snap_beat(beat, false, tempo).max(0.))
                .ok()
                .map(|time| time.min(end))
        }
    }

    pub(crate) fn set_audio_loop_beats(&mut self, start: f64, end: f64, cx: &mut Context<Self>) {
        if self.refuse_during_recording(cx) || self.recording_modal() {
            return;
        }
        if let (Some(start), Some(end)) =
            (self.snapped_loop_time(start), self.snapped_loop_time(end))
        {
            self.set_audio_loop_range(start, end, cx);
        }
    }

    fn set_audio_loop_range(&mut self, start: Time, end: Time, cx: &mut Context<Self>) {
        if self.session.is_demo() || self.session.end_time() == Time::ZERO {
            return;
        }
        let Ok(minimum) = self.session.tempo().minimum_loop_end(start) else {
            return;
        };
        if end <= start || end < minimum {
            self.error = Some(m::LOOP_MINIMUM.into());
        } else {
            self.error = None;
            self.transport.loop_range = Some(start..end);
            self.transport.loop_unfit = false;
            self.publish_audio_loop(cx);
        }
        cx.notify();
    }

    pub(crate) fn set_loop_edge(&mut self, end: bool, window: &Window, cx: &mut Context<Self>) {
        if self.refuse_during_recording(cx)
            || self.recording_modal()
            || self.typing(window, cx)
            || self.composing(cx)
            || self.replacing()
            || self.audio_modal()
            || self.import.modal()
            || self.mixer.overlay_open()
        {
            return;
        }
        let range = self.effective_audio_loop();
        if let Some(at) = self.snapped_loop_time(self.transport.beat) {
            let (start, end) = if end {
                (range.start, at)
            } else {
                // A range kept after a timing change can reach past the song.
                (at, range.end.min(self.session.end_time()))
            };
            self.set_audio_loop_range(start, end, cx);
        }
    }

    pub(crate) fn set_whole_loop(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.refuse_during_recording(cx)
            || self.recording_modal()
            || self.session.is_demo()
            || self.typing(window, cx)
            || self.composing(cx)
            || self.replacing()
            || self.audio_modal()
            || self.import.modal()
            || self.mixer.overlay_open()
            || self.session.end_time() == Time::ZERO
        {
            return;
        }
        self.error = None;
        self.transport.loop_range = None;
        self.transport.loop_unfit = false;
        self.publish_audio_loop(cx);
        cx.notify();
    }

    pub(crate) fn transport_controls(
        &self,
        l: Layout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let demo = self.session.is_demo();
        let empty = !demo && self.play_end_beat() == 0.;
        let p = palette(cx);
        let locale = Locale::get(cx);
        let tempo = self.session.tempo();
        let cursor_time = self.cursor_time();
        let playing = self.transport.playing || self.audition_playing();
        let recording = self.recording_busy();
        let compact = l.compact_transport();
        let hide_secondary = recording && !l.transport_click();
        let width = if !l.transport_click() {
            TRANSPORT_NARROW_BUTTON_WIDTH
        } else if compact {
            TRANSPORT_COMPACT_BUTTON_WIDTH
        } else {
            TRANSPORT_BUTTON_WIDTH
        };
        let midi_mode = self.midi_recording_mode();
        let midi_summary = midi_mode
            .zip(self.midi_route())
            .map(|(mode, route)| rec::midi_summary(locale, &route.source, mode));
        let midi_monitor = self
            .midi_route()
            .is_some_and(|route| self.midi_monitored(route.track));
        let recording_status = self
            .recording_status(cx)
            .filter(|_| recording || !compact || !midi_monitor);
        let looping = self.transport.looping;
        let at_end = demo && self.transport.beat == DETAIL_END;
        let audio_unavailable = self
            .audio
            .as_ref()
            .is_some_and(|audio| !audio.project_ready || audio.status.panic_latched);
        let range = if demo { RANGE } else { self.audio_loop_beats() };
        let loop_tooltip = if empty {
            m::EMPTY_PLAY.text(cx).into()
        } else if demo {
            m::LOOP_RANGE.text(cx).into()
        } else {
            m::loop_bounds(locale, tempo, range.start, range.end)
        };
        let position = m::musical_position(tempo, self.transport.beat)
            .map_or_else(|| "—".into(), SharedString::from);
        let position_size = fit_position(&position, window);
        let elapsed = SharedString::from(m::elapsed_time(Duration::from_millis(
            cursor_time.ticks() / (TICKS_PER_SECOND / 1000),
        )));
        let playback_status = if let Some(audio) = &self.audio {
            if audio.status.panic_latched {
                output::MUTED.text(cx)
            } else {
                output::state(locale, audio.status.state)
            }
        } else {
            output::state(
                locale,
                if playing {
                    foil_audio::PlaybackState::Playing
                } else {
                    foil_audio::PlaybackState::Stopped
                },
            )
        };
        let (play_icon, play_label) = if playing {
            (StudioIcon::Pause, m::PAUSE.text(cx))
        } else {
            (StudioIcon::Play, m::PLAY.text(cx))
        };
        let play_disabled = recording || empty || audio_unavailable || at_end && !playing;
        let loop_disabled = empty || recording;
        let play_tooltip = if empty {
            m::EMPTY_PLAY.text(cx)
        } else if audio_unavailable {
            m::AUDIO_UNAVAILABLE.text(cx)
        } else if at_end && !playing {
            m::PLAY_AT_END.text(cx)
        } else {
            play_label
        };
        let record_tooltip = midi_summary.clone().unwrap_or_else(|| {
            if demo {
                m::RECORD_UNAVAILABLE
            } else if self.selected_instrument() {
                m::RECORD
            } else {
                rec::RECORD_SHORTCUT
            }
            .text(cx)
            .to_owned()
        });
        let (inline_status, panel_status) = if compact && !recording {
            (recording_status, None)
        } else {
            (None, recording_status)
        };
        let show_locators = l.inline_audio_output() && panel_status.is_none();

        row()
            .self_start()
            .h(unit(TRANSPORT_PANEL_HEIGHT))
            .when(!compact, |d| d.min_w(unit(TRANSPORT_PANEL_WIDTH)))
            .px_2()
            .gap_2()
            .justify_between()
            .rounded(unit(8.))
            .border_1()
            .border_color(p.transport)
            .bg(p.transport_gradient)
            .shadow(vec![BoxShadow {
                color: p.transport_highlight,
                offset: point(px(0.), px(1.)),
                blur_radius: px(0.),
                spread_radius: px(0.),
                inset: false,
            }])
            .child(
                column()
                    .id("position")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(position.clone())
                    .aria_value(position.clone())
                    .aria_description(playback_status)
                    .tooltip({
                        let title = position.clone();
                        move |w, cx| Tooltip::new(title.clone()).build(w, cx)
                    })
                    .w(unit(TRANSPORT_POSITION_WIDTH))
                    .flex_none()
                    .items_center()
                    .font(numeric_font())
                    .when_some(position_size, |d, size| {
                        d.child(
                            div()
                                .whitespace_nowrap()
                                .text_size(size)
                                .line_height(unit(27.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.toolbar_icon)
                                .child(position.clone().test_text(position)),
                        )
                    })
                    .child(
                        row()
                            .max_w_full()
                            .gap_1()
                            .child(
                                footer_caption(elapsed.clone(), p)
                                    .flex_none()
                                    .id("elapsed-time")
                                    .test_support()
                                    .role(Role::Label)
                                    .aria_label(elapsed),
                            )
                            .when_some(inline_status, |d, (status, _)| {
                                d.child(
                                    footer_caption(status.clone(), p)
                                        .min_w_0()
                                        .id("recording-status")
                                        .test_support()
                                        .role(Role::Status)
                                        .aria_label(status),
                                )
                            }),
                    ),
            )
            .child(
                row()
                    .when(!hide_secondary, |d| {
                        d.child(
                            transport_button("return", m::RETURN_TO_START.text(cx), width)
                                .child(StudioIcon::ReturnToZero.icon().size(unit(16.)))
                                .when(!recording, |b| b.text_color(p.toolbar_icon))
                                .tooltip(m::RETURN_TO_START.text(cx))
                                .disabled(recording)
                                .on_click(cx.listener(|app, _, w, cx| app.return_to_zero(w, cx))),
                        )
                    })
                    .child(
                        transport_button("stop", m::STOP.text(cx), width)
                            .child(StudioIcon::Stop.icon().size(unit(24.)))
                            .text_color(if !playing && !recording && !midi_monitor {
                                p.stopped
                            } else {
                                p.toolbar_icon
                            })
                            .tooltip(m::STOP.text(cx))
                            .on_click(cx.listener(|app, _, _, cx| app.stop_playback(cx))),
                    )
                    .child(
                        transport_button("play", play_label, width)
                            .child(play_icon.icon().size(unit(20.)))
                            .when(!play_disabled, |b| b.text_color(p.toolbar_icon))
                            .selected(playing)
                            .tooltip(play_tooltip)
                            .disabled(play_disabled)
                            .on_click(cx.listener(|app, _, _, cx| app.toggle_play(cx))),
                    )
                    .child(
                        column()
                            .items_center()
                            .child(
                                transport_button("record", m::RECORD.text(cx), width)
                                    .when(midi_summary.is_some(), |b| b.h_6())
                                    .child(StudioIcon::Record.icon().size(unit(24.)))
                                    .when(!demo || recording, |b| {
                                        b.text_color(if recording {
                                            p.danger
                                        } else {
                                            p.toolbar_icon
                                        })
                                    })
                                    .toggled(recording)
                                    .selected(recording)
                                    .disabled(demo || recording)
                                    .tooltip(record_tooltip)
                                    .on_click(cx.listener(|app, _, window, cx| {
                                        app.request_recording(window, cx)
                                    })),
                            )
                            .when_some(midi_mode.zip(midi_summary), |d, (mode, summary)| {
                                d.child(
                                    div()
                                        .id("midi-recording-mode")
                                        .test_support()
                                        .role(Role::Label)
                                        .aria_label(summary)
                                        .text_size(BAR_CAPTION_SIZE)
                                        .text_color(p.caption)
                                        .child(rec::midi_mode(mode).text(cx)),
                                )
                            }),
                    )
                    .when(!hide_secondary, |d| {
                        d.child(
                            transport_button("loop", m::LOOP.text(cx), width)
                                .child(StudioIcon::Loop.icon().size(unit(width.min(32.))))
                                .when(!loop_disabled, |b| {
                                    b.text_color(if looping {
                                        p.tool_selected_icon
                                    } else {
                                        p.toolbar_icon
                                    })
                                })
                                .selected(looping)
                                .toggled(looping)
                                .when(looping, |b| b.bg(p.tool_selected))
                                .disabled(loop_disabled)
                                .tooltip(loop_tooltip)
                                .on_click(
                                    cx.listener(|app, _, w, cx| app.toggle_loop_control(w, cx)),
                                ),
                        )
                    }),
            )
            .when(show_locators, |d| {
                let locator = |id: &'static str, letter, label, beat| {
                    let position = m::musical_position(tempo, beat)
                        .map_or_else(|| "—".into(), SharedString::from);
                    let tooltip = m::subgrid_time(tempo, beat).map_or_else(
                        || position.clone(),
                        |time| format!("{position} ({time})").into(),
                    );
                    row()
                        .id(id)
                        .test_support()
                        .gap_2()
                        .role(Role::Label)
                        .aria_label(label)
                        .aria_value(position.clone())
                        .tooltip(move |w, cx| Tooltip::new(tooltip.clone()).build(w, cx))
                        .child(
                            div()
                                .flex_none()
                                .text_size(CAPTION_SIZE)
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.caption)
                                .child(letter),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .text_ellipsis()
                                .font(numeric_font())
                                .text_size(VALUE_SIZE)
                                .text_color(p.value)
                                .child(position),
                        )
                };
                d.child(
                    column()
                        .max_w(unit(TRANSPORT_POSITION_WIDTH))
                        .line_height(unit(15.))
                        .child(locator(
                            "loop-start-position",
                            "L",
                            m::LOOP_START.text(cx),
                            range.start,
                        ))
                        .child(locator(
                            "loop-end-position",
                            "R",
                            m::LOOP_END.text(cx),
                            range.end,
                        )),
                )
            })
            .when_some(panel_status, |d, (status, elapsed)| {
                let label = if elapsed.is_empty() {
                    status.clone()
                } else {
                    format!("{status} · {elapsed}")
                };
                d.child(
                    footer_value_caption(status, elapsed, p)
                        .id("recording-status")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(label)
                        .w(unit(128.)),
                )
            })
    }

    pub(crate) fn transport_settings(&self, l: Layout, cx: &mut Context<Self>) -> Option<Div> {
        if self.recording_busy() {
            return None;
        }
        let p = palette(cx);
        let click = self.recording.click();
        let tempo = self.session.tempo();
        let meter = tempo.meter_at(
            tempo
                .pulse_at(self.cursor_time())
                .expect("a song position has a pulse"),
        );
        let bar = meter.bar();
        let meter = format!("{}/{}", meter.numerator(), meter.denominator());
        Some(
            chrome_group(p)
                .gap_2()
                .when(l.transport_click(), |d| {
                    if self.session.is_demo() {
                        return d.child(footer_value_caption(meter, m::METER.text(cx), p).px_1());
                    }
                    let label = SharedString::from(m::edit_meter(Locale::get(cx), &meter));
                    d.child(
                        column()
                            .items_center()
                            .justify_center()
                            .child(
                                Button::new("meter")
                                    .ghost()
                                    .small()
                                    .h_6()
                                    .px_1()
                                    .child(
                                        div()
                                            .text_size(VALUE_SIZE)
                                            .text_color(p.value)
                                            .child(meter),
                                    )
                                    .font(numeric_font())
                                    .track_focus(self.meter_focus())
                                    .accessibility_label(label.clone())
                                    .tooltip(label)
                                    .on_click(
                                        cx.listener(move |app, _, w, cx| {
                                            app.edit_meter(bar, w, cx)
                                        }),
                                    ),
                            )
                            .child(footer_caption(m::METER.text(cx), p)),
                    )
                })
                .child(
                    column()
                        .items_center()
                        .justify_center()
                        .child(self.tempo_field(cx))
                        .child(footer_caption(self.tempo_caption(cx), p)),
                )
                .when(l.transport_click() && !self.session.is_demo(), |d| {
                    d.child(
                        transport_button("click", m::CLICK.text(cx), TRANSPORT_BUTTON_WIDTH)
                            .child(StudioIcon::Metronome.icon().size(unit(22.)))
                            .text_color(p.toolbar_icon)
                            .selected(click)
                            .toggled(click)
                            .when(click, |b| {
                                b.bg(p.tool_selected).text_color(p.tool_selected_icon)
                            })
                            .tooltip(m::CLICK.text(cx))
                            .on_click(cx.listener(|app, _, _, cx| app.toggle_click(cx))),
                    )
                }),
        )
    }
}

fn fit_position(position: &SharedString, window: &Window) -> Option<gpui_kit::Pixels> {
    let rem = window.rem_size();
    let width = unit(TRANSPORT_POSITION_WIDTH).to_pixels(rem);
    let size = DISPLAY_SIZE.to_pixels(rem);
    let run = TextRun {
        len: position.len(),
        font: gpui_kit::Font {
            weight: FontWeight::BOLD,
            ..numeric_font()
        },
        ..TextRun::default()
    };
    let measured = window
        .text_system()
        .layout_line(position.clone(), size, &[run], None)
        .width;
    if measured <= width {
        return Some(size);
    }
    // Keep all five bar digits and up to three pulse digits even with a wider
    // fallback face. Larger bar numbers have already exhausted zero padding.
    (position.len() <= "00001.01.01.239".len()).then(|| size * (width / measured))
}

// Studio Pro centres values 15.75 pt above their captions inside the 39 pt group.
pub(crate) const FOOTER_VALUE_LINE: f32 = 16.;
const FOOTER_CAPTION_LINE: f32 = 15.5;

pub(crate) fn footer_caption(text: impl Into<SharedString>, p: Palette) -> Div {
    div()
        .max_w_full()
        .text_ellipsis()
        .text_size(BAR_CAPTION_SIZE)
        .line_height(unit(FOOTER_CAPTION_LINE))
        .text_color(p.caption)
        .child(text.into())
}

pub(crate) fn footer_value_caption(
    value: impl Into<SharedString>,
    caption: impl Into<SharedString>,
    p: Palette,
) -> Div {
    column()
        .items_center()
        .child(
            div()
                .max_w_full()
                .text_ellipsis()
                .text_size(VALUE_SIZE)
                .line_height(unit(FOOTER_VALUE_LINE))
                .text_color(p.value)
                .child(value.into()),
        )
        .child(footer_caption(caption, p))
}

fn transport_button(id: &'static str, label: &'static str, width: f32) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .size(unit(width))
        .h(unit(TOOLBAR_CONTROL_HEIGHT))
        .px_0()
        .rounded_md()
        .tab_stop(true)
        .accessibility_label(label)
}

#[cfg(test)]
mod tests {
    use super::{Transport, m::musical_position};
    use foil_project::time::TempoMap;
    use std::time::Duration;

    const DEMO_BPM: f64 = 92.;

    #[test]
    fn opening_position_is_frozen_until_play() {
        let mut transport = Transport::default();
        transport.advance(Duration::from_secs(3), DEMO_BPM);
        assert_eq!(
            musical_position(&TempoMap::demo(), transport.beat).as_deref(),
            Some("00005.03.01.00")
        );
        transport.playing = true;
        transport.advance(Duration::from_secs(3), DEMO_BPM);
        assert!((transport.beat - 22.6).abs() < 1e-9);
    }

    #[test]
    fn crossing_loop_end_carries_overshoot_across_multiple_wraps() {
        let mut transport = Transport {
            playing: true,
            ..Transport::default()
        };
        transport.seek(31.25);
        transport.advance(Duration::from_secs(30), DEMO_BPM);
        assert!((transport.beat - 29.25).abs() < 1e-9);
        assert!(transport.playing);
    }

    #[test]
    fn landing_on_loop_end_wraps_to_the_first_loop_beat() {
        let mut transport = Transport {
            playing: true,
            ..Transport::default()
        };
        transport.seek(9.);
        transport.advance(Duration::from_secs(15), DEMO_BPM);
        assert_eq!(
            musical_position(&TempoMap::demo(), transport.beat).as_deref(),
            Some("00005.01.01.00")
        );
        assert!(transport.playing);
    }

    #[test]
    fn seeking_to_the_loop_end_does_not_force_a_rewind() {
        let mut transport = Transport {
            playing: true,
            ..Transport::default()
        };
        transport.seek(32.);
        assert_eq!(
            musical_position(&TempoMap::demo(), transport.beat).as_deref(),
            Some("00009.01.01.00")
        );
        transport.advance(Duration::from_secs(3), DEMO_BPM);
        assert!((transport.beat - 36.6).abs() < 1e-9);
    }

    #[test]
    fn unlooped_playback_crosses_the_review_end_and_stops_at_detail_end() {
        let mut transport = Transport {
            playing: true,
            looping: false,
            ..Transport::default()
        };
        transport.seek(31.75);
        transport.advance(Duration::from_secs(1), DEMO_BPM);
        assert!(transport.beat > 32. && transport.playing);
        transport.seek(63.75);
        transport.advance(Duration::from_secs(1), DEMO_BPM);
        assert_eq!(
            musical_position(&TempoMap::demo(), transport.beat).as_deref(),
            Some("00017.01.01.00")
        );
        assert!(!transport.playing);
        transport.advance(Duration::from_secs(1), DEMO_BPM);
        assert_eq!(transport.beat, 64.);
    }
}
