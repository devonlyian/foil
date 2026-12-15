use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};

use gpui_kit::{
    AnyElement, Context, IntoElement, ParentElement, Role, SharedString, Styled, TestSupportExt,
    base::TestTextExt as _,
    component::{
        Disableable as _, IconName, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        label::Label,
    },
    prelude::{InteractiveElement as _, StatefulInteractiveElement as _},
};

use crate::{
    arrange::{FoilApp, button, column, row},
    layout::Layout,
    messages::transport as m,
    session::{BPM, RANGE},
    theme::{MONO, palette, unit},
};

const TICK: Duration = Duration::from_millis(33);
const BEATS_PER_BAR: usize = 4;
const SIXTEENTHS_PER_BEAT: usize = 4;
const DETAIL_END: f64 = (16 * BEATS_PER_BAR) as f64;

pub(crate) struct Transport {
    pub(crate) beat: f64,
    pub(crate) playing: bool,
    pub(crate) looping: bool,
    last_tick: Option<Instant>,
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            beat: RANGE.start + 2.,
            playing: false,
            looping: true,
            last_tick: None,
        }
    }
}

impl Transport {
    pub(crate) fn advance(&mut self, elapsed: Duration) {
        if !self.playing {
            return;
        }
        let next = self.beat + elapsed.as_secs_f64() * BPM / 60.;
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

    fn elapsed_time(&self) -> String {
        m::elapsed_time(Duration::from_secs_f64(self.beat * 60. / BPM))
    }
}

impl FoilApp {
    pub(crate) fn seek(&mut self, beat: f64, cx: &mut Context<Self>) {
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
        if self.transport.playing {
            self.stop_playback(cx);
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
                        app.transport.advance(now.duration_since(last));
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

    pub(crate) fn transport_controls(&self, l: Layout, cx: &mut Context<Self>) -> AnyElement {
        static TEMPO: LazyLock<String> = LazyLock::new(|| m::tempo(BPM));
        let p = palette(cx);
        let playing = self.transport.playing;
        let looping = self.transport.looping;
        let at_end = self.transport.beat == DETAIL_END;
        let position = SharedString::from(self.transport.position());
        let (play_icon, play_label) = if playing {
            (IconName::Pause, m::PAUSE)
        } else {
            (IconName::Play, m::PLAY)
        };

        row()
            .flex_none()
            .gap(if l.width < 768. { unit(8.) } else { unit(12.) })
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
                    .bg(p.well)
                    .font_family(MONO)
                    .line_height(unit(16.))
                    .child(position.clone().test_text(position))
                    .child(
                        Label::new(self.transport.elapsed_time())
                            .id("elapsed-time")
                            .line_height(unit(16.))
                            .text_color(p.secondary),
                    ),
            )
            .child(
                row()
                    .gap_1()
                    .child(
                        button("return", m::RETURN)
                            .accessibility_label(m::RETURN_TO_START)
                            .tooltip(m::RETURN_TO_START)
                            .tab_stop(true)
                            .on_click(cx.listener(|app, _, _, cx| app.seek(0., cx))),
                    )
                    .child(
                        transport_icon("stop", IconName::Square, m::STOP)
                            .tooltip(m::STOP)
                            .disabled(!playing)
                            .on_click(cx.listener(|app, _, _, cx| app.stop_playback(cx))),
                    )
                    .child(
                        transport_icon("play", play_icon, play_label)
                            .selected(playing)
                            .tooltip(if at_end && !playing {
                                m::PLAY_AT_END
                            } else {
                                play_label
                            })
                            .disabled(at_end && !playing)
                            .on_click(cx.listener(|app, _, _, cx| app.toggle_play(cx))),
                    )
                    .child(
                        button("record", m::RECORD)
                            .disabled(true)
                            .tooltip(m::RECORD_UNAVAILABLE),
                    )
                    .child(
                        button("loop", if looping { m::LOOP_ON } else { m::LOOP_OFF })
                            .accessibility_label(m::LOOP)
                            .tab_stop(true)
                            .selected(looping)
                            .toggled(looping)
                            .tooltip(m::LOOP_RANGE)
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.transport.looping = !app.transport.looping;
                                cx.notify();
                            })),
                    )
                    .child(
                        button("click", m::CLICK)
                            .disabled(true)
                            .tooltip(m::CLICK_UNAVAILABLE),
                    ),
            )
            .child(
                row()
                    .gap_2()
                    .font_family(MONO)
                    .child(Label::new(TEMPO.as_str()).text_color(p.secondary))
                    .child(Label::new(m::METER).text_color(p.secondary))
                    .child(Label::new(m::KEY).text_color(p.secondary)),
            )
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
    use std::time::Duration;

    #[test]
    fn opening_position_is_frozen_until_play() {
        let mut transport = Transport::default();
        transport.advance(Duration::from_secs(3));
        assert_eq!(transport.position(), "005.03.01");
        assert_eq!(transport.elapsed_time(), "00:11.739");
        transport.playing = true;
        transport.advance(Duration::from_secs(3));
        assert!((transport.beat - 22.6).abs() < 1e-9);
    }

    #[test]
    fn crossing_loop_end_carries_overshoot_across_multiple_wraps() {
        let mut transport = Transport {
            playing: true,
            ..Transport::default()
        };
        transport.seek(31.25);
        transport.advance(Duration::from_secs(30));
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
        transport.advance(Duration::from_secs(15));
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
        transport.advance(Duration::from_secs(3));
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
        transport.advance(Duration::from_secs(1));
        assert!(transport.beat > 32. && transport.playing);
        transport.seek(63.75);
        transport.advance(Duration::from_secs(1));
        assert_eq!(transport.position(), "017.01.01");
        assert!(!transport.playing);
        transport.advance(Duration::from_secs(1));
        assert_eq!(transport.beat, 64.);
    }
}
