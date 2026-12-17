use std::{
    ops::Range,
    time::{Duration, Instant},
};

use gpui_kit::{
    AnyElement, App, Context, IntoElement, KeyBinding, NoAction, ParentElement, Role, SharedString,
    Styled, TestSupportExt, Window, actions,
    assets::IconName,
    base::TestTextExt as _,
    component::{
        Disableable as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        label::Label,
    },
    prelude::{FluentBuilder as _, InteractiveElement as _, StatefulInteractiveElement as _},
};

use crate::{
    arrange::{FoilApp, button, column, row},
    layout::Layout,
    messages::{recording as rec, transport as m},
    theme::{MONO, palette, unit},
};

use foil_project::{session::RANGE, time::Time};

const TICK: Duration = Duration::from_millis(33);
const BEATS_PER_BAR: usize = 4;
const SIXTEENTHS_PER_BEAT: usize = 4;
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
    last_tick: Option<Instant>,
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            beat: RANGE.start + 2.,
            playing: false,
            looping: true,
            loop_range: None,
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
            last_tick: None,
        }
    }

    pub(crate) fn restore_loop(&mut self, looping: bool, range: Option<Range<Time>>) {
        self.looping = looping;
        self.loop_range = range;
    }

    fn advance(&mut self, elapsed: Duration, bpm: u16) {
        if !self.playing {
            return;
        }
        let next = self.beat + elapsed.as_secs_f64() * f64::from(bpm) / 60.;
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

    fn position(&self) -> String {
        let step_ix = (self.beat * SIXTEENTHS_PER_BEAT as f64) as usize;
        let beat_ix = step_ix / SIXTEENTHS_PER_BEAT;
        m::bar_position(
            beat_ix / BEATS_PER_BAR + 1,
            beat_ix % BEATS_PER_BAR + 1,
            step_ix % SIXTEENTHS_PER_BEAT + 1,
        )
    }

    fn elapsed_time(&self, bpm: u16) -> String {
        m::elapsed_time(Duration::from_secs_f64(self.beat * 60. / f64::from(bpm)))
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
        if self.transport.playing || self.music_audition_playing() {
            self.stop_playback(cx);
            return;
        }
        if let Some(audio) = &mut self.audio {
            if self.session.end_time() != Time::ZERO
                && audio.project_ready
                && !audio.status.panic_latched
                && let Some(engine) = &mut audio.engine
            {
                let result = engine.play();
                audio.follow = result.is_ok();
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
                        app.transport
                            .advance(now.duration_since(last), app.session.tempo().bpm());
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
                || audio.decay_pending()
                || audio.task_pending()
                || audio.au_polling()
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
            let whole = range.start == Time::ZERO && range.end == end;
            let valid =
                !range.is_empty()
                    && range.end <= end
                    && (whole
                        || self.session.tempo().time_at(1.).is_ok_and(|beat| {
                            range.end.ticks() - range.start.ticks() >= beat.ticks()
                        }));
            if !valid {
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
                .time_at(self.time.viewport().snap_beat(beat, false).max(0.))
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
        let Ok(minimum) = self.session.tempo().time_at(1.) else {
            return;
        };
        if end <= start || end.ticks() - start.ticks() < minimum.ticks() {
            self.error = Some(m::LOOP_MINIMUM.into());
        } else {
            self.error = None;
            self.transport.loop_range = Some(start..end);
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
                (at, range.end)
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
        self.publish_audio_loop(cx);
        cx.notify();
    }

    pub(crate) fn transport_controls(&self, l: Layout, cx: &mut Context<Self>) -> AnyElement {
        let demo = self.session.is_demo();
        let empty = !demo && self.play_end_beat() == 0.;
        let p = palette(cx);
        let playing = self.transport.playing || self.music_audition_playing();
        let recording = self.recording_busy();
        let compact = l.compact_transport();
        let hide_secondary = recording && !l.transport_click();
        let midi_mode = self.midi_recording_mode();
        let midi_summary = midi_mode.zip(self.midi_route()).map(|(mode, route)| {
            rec::midi_summary(crate::messages::Locale::get(cx), &route.source, mode)
        });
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
        let loop_tooltip = if empty {
            m::EMPTY_PLAY.text(cx).into()
        } else if demo {
            m::LOOP_RANGE.text(cx).into()
        } else {
            let range = self.audio_loop_beats();
            m::loop_bounds(
                crate::messages::Locale::get(cx),
                *self.session.tempo(),
                range.start,
                range.end,
            )
        };
        let position = SharedString::from(self.transport.position());
        let elapsed = SharedString::from(self.transport.elapsed_time(self.session.tempo().bpm()));
        let (play_icon, play_label) = if playing {
            (IconName::Pause, m::PAUSE.text(cx))
        } else {
            (IconName::Play, m::PLAY.text(cx))
        };

        row()
            .flex_none()
            .gap_2()
            .child(
                column()
                    .id("position")
                    .test_support()
                    .role(Role::Label)
                    .aria_value(position.clone())
                    .w(unit(92.))
                    .h_10()
                    .justify_center()
                    .items_center()
                    .rounded_sm()
                    .bg(p.transport)
                    .font_family(MONO)
                    .line_height(unit(16.))
                    .child(position.clone().test_text(position))
                    .child(
                        gpui_kit::div()
                            .id("elapsed-time")
                            .test_support()
                            .role(Role::Label)
                            .aria_label(elapsed.clone())
                            .line_height(unit(16.))
                            .text_color(p.secondary)
                            .child(elapsed),
                    ),
            )
            .child(
                row()
                    .gap_1()
                    .px_1()
                    .rounded_sm()
                    .bg(p.transport)
                    .when(!hide_secondary, |controls| {
                        controls.child(
                            (if compact {
                                transport_icon(
                                    "return",
                                    IconName::SkipBack,
                                    m::RETURN_TO_START.text(cx),
                                )
                            } else {
                                button("return", m::RETURN.text(cx))
                                    .accessibility_label(m::RETURN_TO_START.text(cx))
                                    .tab_stop(true)
                            })
                            .tooltip(m::RETURN_TO_START.text(cx))
                            .disabled(recording)
                            .on_click(cx.listener(|app, _, w, cx| app.return_to_zero(w, cx))),
                        )
                    })
                    .child(
                        transport_icon("stop", IconName::Square, m::STOP.text(cx))
                            .tooltip(m::STOP.text(cx))
                            .when(!playing && !recording && !midi_monitor, |b| {
                                b.text_color(p.stopped)
                            })
                            .on_click(cx.listener(|app, _, _, cx| app.stop_playback(cx))),
                    )
                    .child(
                        transport_icon("play", play_icon, play_label)
                            .selected(playing)
                            .tooltip(if empty {
                                m::EMPTY_PLAY.text(cx)
                            } else if audio_unavailable {
                                m::AUDIO_UNAVAILABLE.text(cx)
                            } else if at_end && !playing {
                                m::PLAY_AT_END.text(cx)
                            } else {
                                play_label
                            })
                            .disabled(recording || empty || audio_unavailable || at_end && !playing)
                            .on_click(cx.listener(|app, _, _, cx| app.toggle_play(cx))),
                    )
                    .child(
                        column()
                            .items_center()
                            .child(
                                (if compact {
                                    transport_icon("record", IconName::Circle, m::RECORD.text(cx))
                                } else {
                                    button("record", m::RECORD.text(cx)).tab_stop(true)
                                })
                                .toggled(recording)
                                .selected(recording)
                                .disabled(demo || recording)
                                .tooltip(midi_summary.clone().unwrap_or_else(|| {
                                    if demo {
                                        m::RECORD_UNAVAILABLE
                                    } else if self.selected_instrument() {
                                        m::RECORD
                                    } else {
                                        rec::RECORD_SHORTCUT
                                    }
                                    .text(cx)
                                    .to_owned()
                                }))
                                .on_click(cx.listener(
                                    |app, _, window, cx| app.request_recording(window, cx),
                                )),
                            )
                            .when_some(midi_mode.zip(midi_summary), |column, (mode, summary)| {
                                column.child(
                                    gpui_kit::div()
                                        .id("midi-recording-mode")
                                        .test_support()
                                        .role(Role::Label)
                                        .aria_label(summary)
                                        .text_color(p.secondary)
                                        .child(rec::midi_mode(mode).text(cx)),
                                )
                            }),
                    )
                    .when(!hide_secondary, |controls| {
                        controls.child(
                            (if compact {
                                transport_icon("loop", IconName::Repeat, m::LOOP.text(cx))
                            } else {
                                button(
                                    "loop",
                                    if looping {
                                        m::LOOP_ON.text(cx)
                                    } else {
                                        m::LOOP_OFF.text(cx)
                                    },
                                )
                                .accessibility_label(m::LOOP.text(cx))
                                .tab_stop(true)
                            })
                            .selected(looping)
                            .toggled(looping)
                            .disabled(empty || recording)
                            .tooltip(loop_tooltip)
                            .on_click(cx.listener(|app, _, w, cx| app.toggle_loop_control(w, cx))),
                        )
                    }),
            )
            .when_some(recording_status, |d, (status, elapsed)| {
                let label = if elapsed.is_empty() {
                    status.clone()
                } else {
                    format!("{status} · {elapsed}")
                };
                d.child(
                    column()
                        .id("recording-status")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(label)
                        .w(unit(136.))
                        .flex_none()
                        .child(status)
                        .child(
                            gpui_kit::div()
                                .font_family(MONO)
                                .text_color(p.secondary)
                                .child(elapsed),
                        ),
                )
            })
            .when(!recording, |d| {
                d.child(
                    row()
                        .gap_2()
                        .font_family(MONO)
                        .when(!compact, |r| {
                            r.child(Label::new(m::METER.text(cx)).text_color(p.secondary))
                        })
                        .when(demo && l.transport_key(), |r| {
                            r.child(Label::new(m::KEY.text(cx)).text_color(p.secondary))
                        })
                        .child(self.tempo_field(cx))
                        .when(l.transport_click() && !demo, |r| {
                            r.child(
                                button("click", m::CLICK.text(cx))
                                    .tab_stop(true)
                                    .selected(self.recording.click())
                                    .toggled(self.recording.click())
                                    .tooltip(m::CLICK.text(cx))
                                    .on_click(cx.listener(|app, _, _, cx| app.toggle_click(cx))),
                            )
                        }),
                )
            })
            .into_any_element()
    }
}

fn transport_icon(id: &'static str, icon: IconName, label: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .compact()
        .size(unit(28.))
        .tab_stop(true)
        .icon(icon)
        .accessibility_label(label)
}

#[cfg(test)]
mod tests {
    use super::Transport;
    use foil_project::time::TempoMap;
    use std::time::Duration;

    const DEMO_BPM: u16 = TempoMap::demo().bpm();

    #[test]
    fn opening_position_is_frozen_until_play() {
        let mut transport = Transport::default();
        transport.advance(Duration::from_secs(3), DEMO_BPM);
        assert_eq!(transport.position(), "005.03.01");
        assert_eq!(transport.elapsed_time(DEMO_BPM), "00:11.739");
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
        assert_eq!(transport.position(), "005.01.01");
        assert!(transport.playing);
    }

    #[test]
    fn seeking_to_the_loop_end_does_not_force_a_rewind() {
        let mut transport = Transport {
            playing: true,
            ..Transport::default()
        };
        transport.seek(32.);
        assert_eq!(transport.position(), "009.01.01");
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
        assert_eq!(transport.position(), "017.01.01");
        assert!(!transport.playing);
        transport.advance(Duration::from_secs(1), DEMO_BPM);
        assert_eq!(transport.beat, 64.);
    }
}
