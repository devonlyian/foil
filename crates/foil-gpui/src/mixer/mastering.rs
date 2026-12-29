//! The Mastering panel: turns on the stage after Master, edits its chain and matches the song to a
//! loudness target. What the last match found belongs to the view, not to the project.

use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use foil_audio::{AnalysisError, MasteringJob, MasteringMatch};
use foil_project::{
    session::{
        Channel, ChannelId, Command, DeviceId, Param,
        effects::{BuiltInEffect, MASTERING_LIMITER},
        routing::RoutingOp,
    },
    time::Time,
};
use gpui_kit::{
    base::{InteractiveElementExt as _, TestSupportExt as _},
    component::{
        Disableable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        scroll::ScrollableElement as _,
    },
    prelude::*,
    *,
};

use super::{DeviceSite, DeviceSlot, keyed_focus};
use crate::{
    adjustment::Site,
    analysis::{analysis_failed, decimal, reveal_focused, status_line},
    arrange::{FoilApp, button, column, row},
    browser::EffectDestination,
    listening::{Job, Subject},
    messages::{Locale, Message, Notice, analysis, mastering as m, mixer, project, sentence},
    theme::{Palette, palette},
};

// Addresses of the limiter's parameters.
const GAIN: u64 = 0;
const CEILING: u64 = 1;
const INPUT: u64 = 4;

#[derive(Default)]
pub(crate) struct MasteringState {
    running: Option<MatchProgress>,
    result: Option<Matched>,
    error: Option<Notice>,
    scroll: ScrollHandle,
}

enum MatchProgress {
    /// Open plug-in editors have yet to hand over their state.
    Capturing,
    /// The progress from 0 to 1, and the search.
    Running(f32, Job),
}

impl MasteringState {
    pub(crate) fn interrupt_for_recording(&mut self) {
        if self.running.take().is_some() {
            self.error = Some(crate::messages::recording::STOP_FIRST.into());
        }
    }
}

struct Matched {
    origin: u64,
    /// After the gain was applied.
    revision: u64,
    value: MasteringMatch,
}

fn heading(text: Message, cx: &App) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(text.text(cx))
}

impl FoilApp {
    pub(crate) fn mastering_panel(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let on = Checkbox::new("mastering-on")
            .label(m::APPLY.text(cx))
            .checked(self.session.mastering_on())
            .on_click(cx.listener(|app, checked, window, cx| {
                app.routing_edit(RoutingOp::Mastering(*checked), window, cx);
            }));
        let mut content = column()
            .flex_none()
            .w_full()
            .min_w_0()
            .gap_4()
            .pl_3()
            // As wide as the scrollbar, so that it covers nothing below.
            .pr_4()
            .py_2()
            .child(self.mastering_section("mastering-on-section", on, window, cx));
        content = if let Some(channel) = self.session.mastering() {
            content
                .child(self.mastering_chain(channel, p, window, cx))
                .child(self.mastering_loudness(window, cx))
                .child(self.mastering_match(p, window, cx))
                .children(self.mastering_result(p, window, cx))
                .child(
                    self.mastering_section(
                        "mastering-listening",
                        column()
                            .gap_2()
                            .child(heading(m::BEFORE_AFTER, cx))
                            .child(self.listening_controls(Subject::Mastering, p, cx)),
                        window,
                        cx,
                    ),
                )
        } else {
            content.child(status_line(
                "mastering-intro",
                Role::Label,
                m::INTRO.text(cx).into(),
                p,
            ))
        };
        column()
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(
                column()
                    .id("mastering-scroll")
                    .lock_scroll_axis()
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .track_scroll(&self.mastering.scroll)
                    .overflow_y_scroll()
                    .child(content),
            )
            .vertical_scrollbar(&self.mastering.scroll)
            .into_any_element()
    }

    /// A part of the panel that scrolls into view when the keyboard moves the focus into it.
    fn mastering_section(
        &self,
        id: impl Into<SharedString>,
        content: impl IntoElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = window.use_keyed_state((id.into(), 1usize), cx, |_, cx| {
            (cx.focus_handle(), Rc::<Cell<bool>>::default())
        });
        let (focus, revealed) = state.read(cx);
        column()
            .flex_none()
            .relative()
            .min_w_0()
            .track_focus(focus)
            .child(reveal_focused(focus, revealed, &self.mastering.scroll))
            .child(content)
    }

    fn mastering_chain(
        &self,
        channel: &Channel,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let header = row()
            .gap_2()
            .child(heading(m::CHAIN, cx).flex_1().min_w_0())
            .child(self.rack_add(DeviceSite::Mastering, ChannelId::Mastering, false, cx));
        let mut chain = column().flex_none().gap_1().child(self.mastering_section(
            "mastering-add-section",
            header,
            window,
            cx,
        ));
        let limiter = DeviceId::Plugin(MASTERING_LIMITER);
        for device in channel.inserts().iter().copied() {
            if device == limiter {
                continue;
            }
            let insert =
                self.plugin_insert_row(DeviceSite::Mastering, channel, device, None, window, cx);
            chain = chain.child(self.mastering_section(
                format!("mastering-section-{device:?}"),
                insert,
                window,
                cx,
            ));
        }
        let name = self
            .session
            .device_name(limiter)
            .unwrap_or_else(|| mixer::MISSING_DEVICE.text(cx));
        let last = row()
            .id("mastering-limiter")
            .test_support()
            .role(Role::Group)
            .aria_label(SharedString::from(name.to_owned()))
            .min_w_0()
            .h_6()
            .gap_2()
            .child(self.device_button(
                DeviceSlot {
                    site: DeviceSite::Mastering,
                    channel,
                    device: limiter,
                    eq: None,
                    room_for_value: true,
                },
                None,
                window,
                cx,
            ))
            .child(
                div()
                    .flex_none()
                    .text_color(p.secondary)
                    .child(m::ALWAYS_LAST.text(cx)),
            );
        chain = chain.child(self.mastering_section("mastering-limiter-section", last, window, cx));
        self.effect_drop_region(chain, EffectDestination::Insert(ChannelId::Mastering), cx)
    }

    fn mastering_loudness(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let target = self.parameter_row(
            Site::Mastering,
            Param::MasteringTarget,
            m::TARGET.text(cx),
            cx,
        );
        let ceiling = BuiltInEffect::Limiter.parameter(CEILING).map(|parameter| {
            let param = Param::Effect {
                device: MASTERING_LIMITER,
                parameter,
            };
            self.parameter_row(Site::Mastering, param, m::CEILING.text(cx), cx)
        });
        column()
            .flex_none()
            .gap_1()
            .child(heading(m::LOUDNESS, cx))
            .child(self.mastering_section("mastering-target-section", target, window, cx))
            .children(ceiling.map(|ceiling| {
                self.mastering_section("mastering-ceiling-section", ceiling, window, cx)
            }))
    }

    fn mastering_match(&self, p: Palette, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let state = &self.mastering;
        let blocked = if !self.session.mastering_on() {
            Some(m::NEEDS_ON)
        } else if self.session.end_time() == Time::ZERO {
            Some(analysis::EMPTY)
        } else {
            None
        };
        // The two buttons replace each other, so they share the focus.
        let focus = keyed_focus("mastering-action".into(), true, window, cx);
        let action: Button = if state.running.is_some() {
            button("mastering-cancel", project::CANCEL.text(cx))
                .outline()
                .on_click(cx.listener(|app, _, _, cx| {
                    app.mastering.running = None;
                    cx.notify();
                }))
        } else {
            button("mastering-match", m::MATCH.text(cx))
                .primary()
                .disabled(blocked.is_some())
                .on_click(cx.listener(|app, _, window, cx| app.start_mastering(window, cx)))
        };
        let progress = state.running.as_ref().map(|running| {
            let done = match running {
                MatchProgress::Capturing => 0.,
                MatchProgress::Running(done, _) => *done,
            };
            let percent = format!("{:.0}", done * 100.);
            let text = sentence!(Locale::get(cx), m::MATCHING, percent);
            status_line("mastering-progress", Role::Status, text.into(), p)
        });
        let blocked = blocked.filter(|_| state.running.is_none()).map(|reason| {
            status_line("mastering-blocked", Role::Status, reason.text(cx).into(), p)
        });
        let error = state
            .error
            .as_ref()
            .map(|error| status_line("mastering-error", Role::Alert, error.render(cx), p));
        let controls = column()
            .gap_1()
            .child(row().child(action.px_2().track_focus(&focus)))
            .children(progress)
            .children(blocked)
            .children(error);
        self.mastering_section("mastering-match-section", controls, window, cx)
    }

    fn mastering_result(
        &self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let matched = self
            .mastering
            .result
            .as_ref()
            .filter(|matched| matched.origin == self.session.origin())?;
        let locale = Locale::get(cx);
        let value = &matched.value;
        let number = |value: f64| decimal(value).unwrap_or_else(|| "—".into());
        let lufs = value.output.integrated_lufs();
        let result = sentence!(
            locale,
            m::RESULT,
            loudness = lufs.map_or_else(|| "—".into(), number),
            peak = number(value.output.true_peak_dbtp()),
            reduction = number(-f64::from(value.reduction_db)),
        );
        let shortfall = lufs.filter(|_| !value.reached()).map(|lufs| {
            let below = f64::from(value.target_lufs) - lufs;
            let text = if below > 0. {
                sentence!(locale, m::SHORTFALL, distance = number(below))
            } else {
                sentence!(locale, m::OFF_TARGET_HIGH, distance = number(-below))
            };
            status_line("mastering-shortfall", Role::Status, text.into(), p)
        });
        let stale = (matched.revision != self.session.revision())
            .then(|| status_line("mastering-stale", Role::Status, m::STALE.text(cx).into(), p));
        let lines = column()
            .gap_1()
            .child(status_line(
                "mastering-result",
                Role::Status,
                result.into(),
                p,
            ))
            .children(shortfall)
            .children(stale);
        Some(self.mastering_section("mastering-result-section", lines, window, cx))
    }

    fn start_mastering(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mastering.running.is_some() || self.refuse_during_recording(cx) {
            return;
        }
        self.mastering.error = None;
        // Set before the flush, so that cancelling and replacing the song reach the request.
        self.mastering.running = Some(MatchProgress::Capturing);
        cx.notify();
        self.after_matching_flush(window, cx, |app, flushed, window, cx| {
            if !matches!(app.mastering.running, Some(MatchProgress::Capturing)) {
                return;
            }
            app.mastering.running = None;
            cx.notify();
            match flushed {
                // Recording may have started while the plug-ins answered.
                Ok(()) if app.recording_busy() || app.recording_permission_pending() => {
                    app.mastering.error = Some(crate::messages::recording::STOP_FIRST.into());
                }
                Ok(()) => app.run_mastering(window, cx),
                Err(error) => app.mastering.error = Some(error),
            }
        });
    }

    /// Searches for the gain of this revision in the background.
    fn run_mastering(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.session.mastering_on() || self.session.end_time() == Time::ZERO {
            return;
        }
        let origin = self.session.origin();
        let revision = self.session.revision();
        let song = self.session.song_snapshot();
        let rate_hz = self.render_rate();
        let cancelled = Arc::new(AtomicBool::new(false));
        let token = Arc::clone(&cancelled);
        let current = Arc::clone(&cancelled);
        let (sender, progress) = async_channel::unbounded();
        let work = cx.background_spawn(async move {
            let job = MasteringJob::prepare(&song.open(), rate_hz)?;
            let mut reported = 0;
            job.run(
                || token.load(Ordering::Relaxed),
                move |done| {
                    // Once per percent, not once per page.
                    let percent = (done * 100.) as u8;
                    if percent > reported {
                        reported = percent;
                        sender.try_send(done).ok();
                    }
                },
            )
        });
        let task = cx.spawn_in(window, async move |view, cx| {
            while let Ok(done) = progress.recv().await {
                let updated = view.update(cx, |app, cx| {
                    if let Some(MatchProgress::Running(shown, job)) = &mut app.mastering.running
                        && job.is(&current)
                    {
                        *shown = done;
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    return;
                }
            }
            let found = work.await;
            view.update_in(cx, |app, window, cx| {
                app.finish_mastering(&current, (origin, revision), found, window, cx);
            })
            .ok();
        });
        let job = Job {
            cancelled,
            _task: task,
        };
        self.mastering.running = Some(MatchProgress::Running(0., job));
    }

    /// Applies the gain as one edit, unless the song is no longer the one that was measured.
    fn finish_mastering(
        &mut self,
        token: &Arc<AtomicBool>,
        (origin, revision): (u64, u64),
        found: Result<MasteringMatch, AnalysisError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let running = &mut self.mastering.running;
        let Some(_running) = running
            .take_if(|running| matches!(running, MatchProgress::Running(_, job) if job.is(token)))
        else {
            return;
        };
        cx.notify();
        let found = match found {
            Ok(found) => found,
            Err(AnalysisError::Cancelled) => return,
            Err(error) => {
                self.mastering.error = Some(analysis_failed(error));
                return;
            }
        };
        let limiter = BuiltInEffect::Limiter;
        let (Some(gain), Some(input)) = (limiter.parameter(GAIN), limiter.parameter(INPUT)) else {
            return;
        };
        let command = Command::SetEffect {
            device: DeviceId::Plugin(MASTERING_LIMITER),
            values: vec![
                (gain, found.gain_db.max(0.)),
                (input, found.gain_db.min(0.)),
            ],
        };
        if self.recording_busy() || self.recording_permission_pending() {
            self.mastering.error = Some(crate::messages::recording::STOP_FIRST.into());
            return;
        }
        let unchanged = origin == self.session.origin() && revision == self.session.revision();
        if unchanged && self.apply_plugin_state(command, window, cx) {
            self.mastering.result = Some(Matched {
                origin,
                revision: self.session.revision(),
                value: found,
            });
        } else {
            self.mastering.error = Some(m::CHANGED.into());
        }
    }
}
