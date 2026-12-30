//! The Analysis panel: measures the mix and every channel that is heard, and estimates how much
//! the channels cover each other. Results belong to the view. They are neither saved with the
//! project nor part of Undo.

use std::{
    cell::Cell,
    ops::Range,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};

use foil_audio::{AnalysisError, AnalysisJob, AnalysisReport, ChannelAnalysis, ExportRange};
use foil_dsp::analysis::{MixMeasurement, OCTAVES_HZ, STEPS_PER_SECOND, Spot, WINDOW_STEPS};
use foil_project::{
    session::ChannelId,
    time::{TempoMap, Time},
};
use gpui_kit::{
    base::{InteractiveElementExt as _, TestSupportExt as _},
    component::{
        Disableable as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        scroll::ScrollableElement as _,
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};

use crate::{
    arrange::{FoilApp, button, column, row},
    layout::Side,
    messages::{Locale, Message, Notice, analysis as m, effects::choice, project, transport},
    output::choice_button,
    theme::{BODY_SIZE, CAPTION_SIZE, MONO, Palette, palette, unit},
};

mod reference;
use reference::ReferenceState;
pub(crate) use reference::reveal_focused;

/// Audio per background step; the progress is updated between steps.
const STEP_SECONDS: u64 = 10;
const ROW_HEIGHT: f32 = 22.;
/// A table that scrolls cuts a row.
const VISIBLE_ROWS: f32 = 8.5;
const NUMBER_WIDTH: f32 = 44.;
const MASKED_WIDTH: f32 = 48.;
/// The channels that cover the most of another, and the least they cover to be named.
pub(crate) const MAX_MASKERS: usize = 3;
pub(crate) const MIN_MASKER_PERCENT: f64 = 1.;
/// Less rounds to 0 %.
const MIN_OCTAVE_PERCENT: f32 = 0.5;
const POSITION_WIDTH: f32 = 76.;
const GRAPH_HEIGHT: f32 = 96.;
const OCTAVES_HEIGHT: f32 = 64.;
/// The bottom of the graph in LUFS, and of the octaves in dB.
const FLOOR: f32 = -48.;
const GRAPH_MARKS: [&str; 5] = ["0", "−12", "−24", "−36", "−48"];
const OCTAVE_MARKS: [&str; OCTAVES_HZ.len()] = [
    "31", "63", "125", "250", "500", "1k", "2k", "4k", "8k", "16k",
];
/// Overs this close to the playhead count as reached.
const REACHED: Duration = Duration::from_millis(1);

const LIST: &str = "FoilAnalysisList";
actions!(foil_analysis, [Previous, Next, First, Last]);

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", Previous, Some(LIST)),
        KeyBinding::new("down", Next, Some(LIST)),
        KeyBinding::new("home", First, Some(LIST)),
        KeyBinding::new("end", Last, Some(LIST)),
    ]);
    reference::bind_keys(cx);
}

pub(crate) struct AnalysisState {
    pub(crate) loop_only: bool,
    running: Option<Running>,
    result: Option<Measured>,
    error: Option<Notice>,
    /// Shown as Master while the result does not have it.
    selected: ChannelId,
    list_focus: FocusHandle,
    list_revealed: Rc<Cell<bool>>,
    /// Shared by Analyze and Cancel, which replace each other.
    action_focus: FocusHandle,
    list: UniformListScrollHandle,
    scroll: ScrollHandle,
    graph_bounds: Rc<Cell<Bounds<Pixels>>>,
    reference: ReferenceState,
}

struct Running {
    done_frames: u64,
    total_frames: u64,
    /// Dropping it cancels the analysis.
    _task: Task<()>,
}

struct Measured {
    report: Arc<AnalysisReport>,
    /// The names at the start of the analysis, in the order of the report.
    names: Vec<SharedString>,
    revision: u64,
    /// Only the loop was measured.
    looped: bool,
}

impl AnalysisState {
    pub(crate) fn new(cx: &App) -> Self {
        Self {
            loop_only: false,
            running: None,
            result: None,
            error: None,
            selected: ChannelId::Mastering,
            list_focus: cx.focus_handle().tab_stop(true),
            list_revealed: Rc::default(),
            action_focus: cx.focus_handle().tab_stop(true),
            list: UniformListScrollHandle::new(),
            scroll: ScrollHandle::new(),
            graph_bounds: Rc::default(),
            reference: ReferenceState::new(cx),
        }
    }

    /// Another song took the place of the one that was measured.
    pub(crate) fn reset(&mut self) {
        self.loop_only = false;
        self.running = None;
        self.result = None;
        self.error = None;
        self.selected = ChannelId::Mastering;
        self.reference.reset();
    }

    /// Another project was opened. Its references are others.
    pub(crate) fn forget_reference(&mut self, cx: &App) {
        self.reference = ReferenceState::new(cx);
    }

    fn selected_ix(&self) -> usize {
        self.result
            .iter()
            .flat_map(|result| &result.report.channels)
            .position(|channel| channel.id == self.selected)
            .unwrap_or(0)
    }

    /// The channel whose values are shown.
    fn shown(&self) -> Option<&ChannelAnalysis> {
        let result = self.result.as_ref()?;
        result.report.channels.get(self.selected_ix())
    }
}

/// A row of the measured values.
struct Detail {
    id: &'static str,
    name: Message,
    value: Option<String>,
    help: Option<Message>,
    warning: bool,
    /// The button to where it is in the song, and its beat.
    go: Option<(&'static str, f64)>,
}

impl Detail {
    fn new(id: &'static str, name: Message, value: Option<String>) -> Self {
        Self {
            id,
            name,
            value,
            help: None,
            warning: false,
            go: None,
        }
    }

    fn at(self, id: &'static str, beat: Option<f64>) -> Self {
        Self {
            go: beat.map(|beat| (id, beat)),
            ..self
        }
    }
}

/// A finite number with a real minus sign.
pub(crate) fn decimal(value: f64) -> Option<String> {
    // Adding zero turns a rounded "-0.0" into "0.0".
    let value = (value * 10.).round() / 10. + 0.;
    value
        .is_finite()
        .then(|| format!("{value:.1}").replace('-', "−"))
}

fn with_unit(value: Option<f64>, unit: &str) -> Option<String> {
    Some(format!("{} {unit}", decimal(value?)?))
}

pub(crate) fn percent(value: f64) -> String {
    format!("{value:.0} %")
}

fn correlation(value: f64) -> String {
    let value = (value * 100.).round() / 100. + 0.;
    format!("{value:+.2}").replace('-', "−")
}

fn octave_name(hz: f32) -> String {
    if hz >= 1_000. {
        format!("{} kHz", hz / 1_000.)
    } else {
        format!("{} Hz", hz.round())
    }
}

/// The height of a level between the floor and 0.
fn level(db: f32) -> f32 {
    (1. - db / FLOOR).clamp(0., 1.)
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

/// Measures in background steps. Dropping the future stops the step in flight. `progress` gets the measured frames after each step, and stops
/// the analysis without a result by returning `false`.
pub(crate) async fn measure(
    job: AnalysisJob,
    cx: &mut AsyncApp,
    mut progress: impl FnMut(u64, &mut AsyncApp) -> bool,
) -> Result<Option<AnalysisReport>, AnalysisError> {
    let step_frames = u64::from(job.rate_hz()) * STEP_SECONDS;
    let mut run = cx.background_spawn(async move { job.start() }).await?;
    let dropped = CancelOnDrop(Arc::default());
    while !run.is_complete() {
        let cancel = Arc::clone(&dropped.0);
        run = cx
            .background_spawn(async move {
                run.advance_cancellable(step_frames, || cancel.load(Relaxed))
            })
            .await?;
        if !progress(run.done_frames(), cx) {
            return Ok(None);
        }
    }
    cx.background_spawn(async move { run.finish() })
        .await
        .map(Some)
}

fn pick_range(app: &mut FoilApp, loop_only: bool, _: &mut Window, cx: &mut Context<FoilApp>) {
    app.analysis.loop_only = loop_only;
    cx.notify();
}

impl FoilApp {
    fn start_analysis(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refuse_during_recording(cx) {
            return;
        }
        self.after_plugin_flush(window, cx, |app, result, _, cx| {
            if let Err(error) = result.and_then(|()| app.run_analysis(cx)) {
                app.analysis.error = Some(error);
            }
            cx.notify();
        });
    }

    /// Measures this revision in background steps while editing and playback continue.
    fn run_analysis(&mut self, cx: &mut Context<Self>) -> Result<(), Notice> {
        if self.analysis.running.is_some() {
            return Ok(());
        }
        // A loop range that has disappeared falls back to the song.
        let range = self
            .loop_region()
            .filter(|_| self.analysis.loop_only)
            .map_or(ExportRange::SONG, ExportRange::Span);
        let looped = matches!(range, ExportRange::Span(_));
        let job = AnalysisJob::prepare(&self.session, &range, self.render_rate(), true)
            .map_err(analysis_failed)?;
        let revision = self.session.revision();
        let names: Vec<(ChannelId, SharedString)> = self
            .session
            .channels()
            .iter()
            .chain(self.session.mastering())
            .map(|channel| (channel.id(), channel.shared_name().into()))
            .collect();
        let total_frames = job.frame_count();
        let task = cx.spawn(async move |view, cx| {
            let measured = measure(job, cx, |done_frames, cx| {
                view.update(cx, |app, cx| {
                    if let Some(running) = &mut app.analysis.running {
                        running.done_frames = done_frames;
                        cx.notify();
                    }
                })
                .is_ok()
            })
            .await;
            view.update(cx, |app, cx| {
                let analysis = &mut app.analysis;
                analysis.running = None;
                match measured {
                    Ok(None) => {}
                    Ok(Some(report)) => {
                        analysis.result = Some(Measured {
                            names: report
                                .channels
                                .iter()
                                .map(|channel| {
                                    let name = names.iter().find(|(id, _)| *id == channel.id);
                                    name.map(|(_, name)| name.clone()).unwrap_or_default()
                                })
                                .collect(),
                            report: Arc::new(report),
                            revision,
                            looped,
                        });
                        app.refresh_reference_passage(cx);
                    }
                    Err(error) => analysis.error = Some(analysis_failed(error)),
                }
                cx.notify();
            })
            .ok();
        });
        self.analysis.error = None;
        self.analysis.running = Some(Running {
            done_frames: 0,
            total_frames,
            _task: task,
        });
        Ok(())
    }

    fn select_analysis(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(result) = &self.analysis.result else {
            return;
        };
        if let Some(channel) = result.report.channels.get(ix) {
            self.analysis.selected = channel.id;
            self.analysis
                .list
                .scroll_to_item(ix, ScrollStrategy::Nearest);
            self.analysis.list_focus.focus(window, cx);
            cx.notify();
        }
    }

    fn move_analysis(
        &mut self,
        move_to: impl FnOnce(usize, usize) -> usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(result) = &self.analysis.result {
            let last = result.report.channels.len() - 1;
            let ix = move_to(self.analysis.selected_ix(), last).min(last);
            self.select_analysis(ix, window, cx);
        }
    }

    fn go_to_measured(&mut self, beat: f64, window: &Window, cx: &mut Context<Self>) {
        self.seek(beat, cx);
        self.reveal_beat(beat);
        if let Some(channel) = self.analysis.shown() {
            self.reveal_timeline_channel(channel.id, window);
        }
        self.refresh_waveforms(window);
    }

    /// Goes to the time under a pointer on the loudness graph.
    fn seek_measured(&mut self, x: Pixels, window: &Window, cx: &mut Context<Self>) {
        let bounds = self.analysis.graph_bounds.get();
        let Some(result) = &self.analysis.result else {
            return;
        };
        if bounds.size.width <= px(0.) {
            return;
        }
        let fraction = ((x - bounds.left()) / bounds.size.width).clamp(0., 1.);
        let frames = result.report.frames.end - result.report.frames.start;
        let time = result
            .report
            .time_at((f64::from(fraction) * frames as f64) as u64);
        self.go_to_measured(self.session.tempo().beat_at(time), window, cx);
    }

    /// Where the channel is mostly covered: the first frame, the beats, and what covers it. Only
    /// for the channel in the open panel, and only until an edit may have moved the places.
    pub(crate) fn masked_passages(
        &self,
        id: ChannelId,
    ) -> impl Iterator<Item = (u64, Range<f64>, &SharedString)> {
        let result = self.analysis.result.as_ref().filter(|result| {
            self.panels.side == Some(Side::Analysis) && result.revision == self.session.revision()
        });
        let channel = self.analysis.shown().filter(|channel| channel.id == id);
        let masking = channel.and_then(|channel| channel.masking.as_ref());
        result
            .zip(masking)
            .into_iter()
            .flat_map(|(result, masking)| {
                let report = &result.report;
                masking.passages.iter().filter_map(|passage| {
                    let mut channels = report.channels.iter();
                    let masker = channels.position(|channel| channel.id == passage.masker)?;
                    let beat = |frame| self.session.tempo().beat_at(report.time_at(frame));
                    let frames = &passage.frames;
                    let beats = beat(frames.start)..beat(frames.end);
                    Some((frames.start, beats, &result.names[masker]))
                })
            })
    }

    pub(crate) fn analysis_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let analysis = &self.analysis;
        column()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(
                column()
                    .flex_none()
                    .gap_2()
                    .pl_3()
                    // As wide as the scrollbar, so that it covers nothing below.
                    .pr_4()
                    .py_2()
                    .child(self.analysis_controls(cx))
                    .child(self.reference_controls(p, cx))
                    .children(self.analysis_status(p, cx)),
            )
            .when(
                analysis.result.is_some() || analysis.reference.is_open(),
                |panel| {
                    panel.child(
                        column()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(
                                column()
                                    .id("analysis-scroll")
                                    .lock_scroll_axis()
                                    .test_support()
                                    .flex_1()
                                    .min_h_0()
                                    .track_scroll(&analysis.scroll)
                                    .overflow_y_scroll()
                                    .child(
                                        column()
                                            .flex_none()
                                            .w_full()
                                            .min_w_0()
                                            .gap_4()
                                            .pl_3()
                                            .pr_4()
                                            .pb_3()
                                            .children(self.reference_comparison(p, cx))
                                            .when_some(
                                                analysis.result.as_ref(),
                                                |content, result| {
                                                    let ix = analysis.selected_ix();
                                                    let channel = &result.report.channels[ix];
                                                    content
                                                        .child(self.analysis_table(result, p, cx))
                                                        .child(
                                                            self.analysis_details(
                                                                result, ix, p, cx,
                                                            ),
                                                        )
                                                        .children(
                                                            self.analysis_masking(
                                                                result, ix, p, cx,
                                                            ),
                                                        )
                                                        .child(
                                                            self.analysis_graph(result, ix, p, cx),
                                                        )
                                                        .child(analysis_octaves(channel, p, cx))
                                                },
                                            ),
                                    ),
                            )
                            .vertical_scrollbar(&analysis.scroll),
                    )
                },
            )
            .into_any_element()
    }

    fn analysis_controls(&self, cx: &mut Context<Self>) -> Div {
        let running = self.analysis.running.is_some();
        let (range, ranges) = self.range_choices(self.analysis.loop_only, cx);
        let label = choice(Locale::get(cx), project::EXPORT_RANGE.text(cx), &range);
        let action = if running {
            button("analysis-cancel", project::CANCEL.text(cx))
                .outline()
                .accessibility_label(m::CANCEL_ANALYSIS.text(cx))
                .on_click(cx.listener(|app, _, _, cx| {
                    app.analysis.running = None;
                    cx.notify();
                }))
        } else {
            button("analysis-start", m::ANALYZE.text(cx))
                .primary()
                .disabled(self.session.end_time() == Time::ZERO)
                .on_click(cx.listener(|app, _, window, cx| app.start_analysis(window, cx)))
        };
        row()
            .gap_2()
            .child(
                div().flex_1().min_w_0().child(choice_button(
                    button("analysis-range", range)
                        .w_full()
                        .min_w_0()
                        .dropdown_caret(true),
                    label,
                    ranges,
                    running,
                    pick_range,
                    cx,
                )),
            )
            .child(
                action
                    .flex_none()
                    .px_2()
                    .track_focus(&self.analysis.action_focus),
            )
    }

    fn analysis_status(&self, p: Palette, cx: &App) -> Vec<AnyElement> {
        let analysis = &self.analysis;
        let line = |id, role, text| status_line(id, role, text, p);
        if let Some(running) = &analysis.running {
            let text = m::progress(Locale::get(cx), running.done_frames, running.total_frames);
            return vec![line("analysis-progress", Role::Status, text.into())];
        }
        let mut lines = Vec::new();
        if let Some(error) = &analysis.error {
            lines.push(line("analysis-error", Role::Alert, error.render(cx)));
        }
        if self.session.end_time() == Time::ZERO {
            lines.push(line(
                "analysis-empty",
                Role::Status,
                m::EMPTY.text(cx).into(),
            ));
        } else if analysis.result.is_none() && analysis.error.is_none() {
            lines.push(line(
                "analysis-intro",
                Role::Status,
                m::INTRO.text(cx).into(),
            ));
        }
        if let Some(result) = &analysis.result
            && result.revision != self.session.revision()
        {
            lines.push(line(
                "analysis-stale",
                Role::Status,
                m::STALE.text(cx).into(),
            ));
        }
        lines
    }

    fn analysis_table(&self, result: &Measured, p: Palette, cx: &mut Context<Self>) -> Div {
        let ui = &self.analysis;
        let count = result.names.len();
        let view = cx.weak_entity();
        let items = uniform_list("analysis-rows", count, move |range, _, cx| {
            let Some(app) = view.upgrade() else {
                return Vec::new();
            };
            let app = app.read(cx);
            range
                .filter_map(|ix| app.analysis_row(ix, &view, cx))
                .collect()
        })
        .track_scroll(&ui.list)
        .size_full();
        let scroll = ui.list.0.borrow().base_handle.clone();
        let heading = |width: f32, text: &'static str| {
            div().flex_none().w(unit(width)).text_right().child(text)
        };
        column()
            .flex_none()
            .child(
                row()
                    .h(unit(ROW_HEIGHT))
                    .gap_2()
                    .pl_2()
                    .pr_4()
                    .text_color(p.secondary)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(m::CHANNEL.text(cx)),
                    )
                    .child(heading(NUMBER_WIDTH, "LUFS"))
                    .child(heading(NUMBER_WIDTH, "dBTP"))
                    .child(heading(MASKED_WIDTH, m::MASKED.text(cx))),
            )
            .child(
                column()
                    .id("analysis-channels")
                    .role(Role::ListBox)
                    .aria_label(m::CHANNELS.text(cx))
                    .test_support()
                    .track_focus(&ui.list_focus)
                    .flex_none()
                    // The border is outside the rows.
                    .h(unit(ROW_HEIGHT * VISIBLE_ROWS.min(count as f32) + 2.))
                    .relative()
                    .border_1()
                    .border_color(p.hairline)
                    .focus_visible(|d| d.border_color(p.accent))
                    .key_context(LIST)
                    .on_action(cx.listener(|app, _: &Previous, w, cx| {
                        app.move_analysis(|ix, _| ix.saturating_sub(1), w, cx)
                    }))
                    .on_action(
                        cx.listener(|app, _: &Next, w, cx| {
                            app.move_analysis(|ix, _| ix + 1, w, cx)
                        }),
                    )
                    .on_action(
                        cx.listener(|app, _: &First, w, cx| app.move_analysis(|_, _| 0, w, cx)),
                    )
                    .on_action(
                        cx.listener(|app, _: &Last, w, cx| {
                            app.move_analysis(|_, last| last, w, cx)
                        }),
                    )
                    .child(reveal_focused(
                        &ui.list_focus,
                        &ui.list_revealed,
                        &ui.scroll,
                    ))
                    .child(items)
                    .vertical_scrollbar(&scroll),
            )
    }

    fn analysis_row(&self, ix: usize, view: &WeakEntity<Self>, cx: &App) -> Option<Button> {
        let locale = Locale::get(cx);
        let result = self.analysis.result.as_ref()?;
        let channel = result.report.channels.get(ix)?;
        let measured = &channel.mix;
        let name = result.names.get(ix)?.clone();
        let loudness = measured.integrated_lufs;
        let peak = measured.true_peak.map(|spot| spot.value);
        let spoken = |value: Option<f64>, unit: &str| {
            with_unit(value, unit)
                .unwrap_or_else(|| choice(locale, unit, m::NOT_MEASURABLE.in_locale(locale)))
        };
        let mut summary = format!(
            "{name}, {}, {}",
            spoken(loudness, "LUFS"),
            spoken(peak, "dBTP")
        );
        let masked = channel
            .masking
            .as_ref()
            .map(|masking| masking.percent.map(percent));
        if let Some(masked) = &masked {
            let masked = masked
                .as_deref()
                .unwrap_or(m::NOT_MEASURABLE.in_locale(locale));
            summary.push_str(", ");
            summary.push_str(&choice(locale, m::MASKED.in_locale(locale), masked));
        }
        let summary = SharedString::from(summary);
        let number = |width: f32, value: Option<String>| {
            div()
                .flex_none()
                .w(unit(width))
                .text_right()
                .font_family(MONO)
                .child(value.unwrap_or_else(|| "—".into()))
        };
        let selected = ix == self.analysis.selected_ix();
        let view = view.clone();
        Some(
            Button::new(("analysis-row", ix))
                .ghost()
                .xsmall()
                .tab_stop(false)
                .role(Role::ListBoxOption)
                .selected(selected)
                .aria_selected(selected)
                .w_full()
                .h(unit(ROW_HEIGHT))
                .pl_2()
                .pr_4()
                .text_size(BODY_SIZE)
                .accessibility_label(summary.clone())
                .tooltip(summary)
                .on_click(move |_, window, cx| {
                    view.update(cx, |app, cx| app.select_analysis(ix, window, cx))
                        .ok();
                })
                .child(
                    row()
                        .w_full()
                        .gap_2()
                        .child(div().flex_1().min_w_0().truncate().child(name))
                        .child(number(NUMBER_WIDTH, loudness.and_then(decimal)))
                        .child(number(NUMBER_WIDTH, peak.and_then(decimal)))
                        .child(number(MASKED_WIDTH, masked.flatten())),
                ),
        )
    }

    /// The beat of the next of these places after the playhead, or of the first.
    fn next_place(
        &self,
        report: &AnalysisReport,
        frames: impl Iterator<Item = u64> + Clone,
    ) -> Option<f64> {
        let tempo = self.session.tempo();
        let now = tempo.time_at(self.transport.beat).unwrap_or(Time::ZERO);
        let after = now.seconds() + REACHED.as_secs_f64();
        let mut times = frames.map(|frame| report.time_at(frame));
        let first = times.clone().next()?;
        let time = times.find(|time| time.seconds() > after).unwrap_or(first);
        Some(tempo.beat_at(time))
    }

    fn analysis_details(
        &self,
        result: &Measured,
        ix: usize,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = Locale::get(cx);
        let channel = &result.report.channels[ix];
        let measured = &channel.mix;
        let tempo = self.session.tempo();
        let beat =
            |spot: Option<Spot>| spot.map(|spot| tempo.beat_at(result.report.time_at(spot.frame)));
        let value = |spot: Option<Spot>| spot.map(|spot| spot.value);
        let mut details = vec![
            Detail::new(
                "analysis-integrated",
                m::INTEGRATED,
                with_unit(measured.integrated_lufs, "LUFS"),
            ),
            Detail::new(
                "analysis-short-term",
                m::SHORT_TERM,
                with_unit(value(measured.loudest), "LUFS"),
            )
            .at("analysis-go-short-term", beat(measured.loudest)),
            Detail::new(
                "analysis-true-peak",
                m::TRUE_PEAK,
                with_unit(value(measured.true_peak), "dBTP"),
            )
            .at("analysis-go-true-peak", beat(measured.true_peak)),
            Detail::new("analysis-rms", m::RMS, with_unit(measured.rms_db, "dBFS")),
            Detail::new(
                "analysis-crest",
                m::CREST,
                with_unit(measured.crest_db, "dB"),
            ),
            Detail::new(
                "analysis-correlation",
                m::CORRELATION,
                measured.correlation.map(correlation),
            ),
            Detail::new(
                "analysis-lowest-correlation",
                m::LOWEST_CORRELATION,
                value(measured.lowest_correlation).map(correlation),
            )
            .at(
                "analysis-go-lowest-correlation",
                beat(measured.lowest_correlation),
            ),
            Detail {
                help: Some(m::WIDTH_HELP),
                ..Detail::new(
                    "analysis-width",
                    m::WIDTH,
                    measured.width_percent.map(percent),
                )
            },
        ];
        // Only the mix is clipped on its way out; channels have room above full scale.
        if ix == 0 && !measured.overs.is_empty() {
            details.push(
                Detail {
                    warning: true,
                    ..Detail::new(
                        "analysis-overs",
                        m::OVERS,
                        Some(m::overs_found(locale, measured.overs.len())),
                    )
                }
                .at(
                    "analysis-go-overs",
                    self.next_place(&result.report, measured.overs.iter().copied()),
                ),
            );
        }
        let name = result.names[ix].clone();
        column()
            .flex_none()
            .child(
                div()
                    .id("analysis-title")
                    .role(Role::Heading)
                    .test_support()
                    .aria_label(name.clone())
                    .pb_1()
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .child(name),
            )
            .children(
                details
                    .into_iter()
                    .map(|detail| detail_row(detail, tempo, p, locale, cx)),
            )
    }

    /// How much of the channel the others cover, and which. Master has no others.
    fn analysis_masking(
        &self,
        result: &Measured,
        ix: usize,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let locale = Locale::get(cx);
        let report = &result.report;
        let channel = &report.channels[ix];
        if matches!(channel.id, ChannelId::Master | ChannelId::Mastering) {
            return None;
        }
        let section = column()
            .flex_none()
            .child(heading(m::MASKING.in_locale(locale)).pb_1());
        let Some(masking) = &channel.masking else {
            let text = m::NOTHING_TO_COMPARE.in_locale(locale);
            return Some(
                section.child(
                    div()
                        .id("analysis-no-masking")
                        .role(Role::Status)
                        .test_support()
                        .aria_label(text)
                        .text_color(p.secondary)
                        .child(text),
                ),
            );
        };
        let starts = masking.passages.iter().map(|passage| passage.frames.start);
        let masked = Detail {
            help: Some(m::MASKING_HELP),
            ..Detail::new("analysis-masked", m::MASKED, masking.percent.map(percent))
        }
        .at("analysis-go-masked", self.next_place(report, starts));
        let maskers = masking
            .maskers
            .iter()
            .filter(|(_, share)| *share >= MIN_MASKER_PERCENT)
            .take(MAX_MASKERS)
            .enumerate()
            .filter_map(|(order, &(masker, share))| {
                let ix = report.channels.iter().position(|c| c.id == masker)?;
                let name = SharedString::from(m::masked_by(locale, &result.names[ix]));
                let label = SharedString::from(choice(locale, &name, &percent(share)));
                Some(
                    row()
                        .h_6()
                        .gap_2()
                        .child(
                            Button::new(("analysis-masker", order))
                                .ghost()
                                .xsmall()
                                .tab_stop(true)
                                .flex_1()
                                .min_w_0()
                                // The highlight reaches past the text, which keeps its column.
                                .mx_neg_1()
                                .px_1()
                                .text_size(BODY_SIZE)
                                .accessibility_label(label.clone())
                                .tooltip(label)
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.select_analysis(ix, window, cx)
                                }))
                                .child(
                                    row()
                                        .w_full()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_color(p.secondary)
                                                .child(name),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .font_family(MONO)
                                                .child(percent(share)),
                                        ),
                                ),
                        )
                        .child(div().flex_none().w(unit(POSITION_WIDTH))),
                )
            })
            .collect::<Vec<_>>();
        Some(
            section
                .child(detail_row(masked, self.session.tempo(), p, locale, cx))
                .children(maskers),
        )
    }

    fn analysis_graph(
        &self,
        result: &Measured,
        ix: usize,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let title = m::LOUDNESS_GRAPH.text(cx);
        let report = &result.report;
        let section = column().flex_none().gap_1().child(heading(title));
        if report.channels[ix].mix.short_term_lufs.is_empty() {
            let text = m::TOO_SHORT.text(cx);
            return section.child(
                div()
                    .id("analysis-too-short")
                    .role(Role::Status)
                    .test_support()
                    .aria_label(text)
                    .text_color(p.secondary)
                    .child(text),
            );
        }
        let span = report.time_at(0).seconds()
            ..report
                .time_at(report.frames.end - report.frames.start)
                .seconds();
        let playhead = self.session.tempo().time_at(self.transport.beat).ok();
        let playhead = playhead
            .map(|time| ((time.seconds() - span.start) / (span.end - span.start)) as f32)
            .filter(|fraction| (0. ..=1.).contains(fraction));
        let measured_bounds = self.analysis.graph_bounds.clone();
        let report = report.clone();
        section.child(
            loudness_frame(p).child(
                div()
                    .id("analysis-graph")
                    .role(Role::Group)
                    .test_support()
                    .aria_label(title)
                    .flex_1()
                    .min_w_0()
                    .bg(p.well)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|app, event: &MouseDownEvent, window, cx| {
                            app.seek_measured(event.position.x, window, cx)
                        }),
                    )
                    .child(
                        canvas(
                            move |bounds, _, _| measured_bounds.set(bounds),
                            move |bounds, _, window, _| {
                                let measured = &report.channels[ix].mix;
                                let seconds = span.end - span.start;
                                paint_loudness(bounds, measured, seconds, playhead, p, window);
                            },
                        )
                        .size_full(),
                    ),
            ),
        )
    }
}

pub(crate) fn analysis_failed(error: AnalysisError) -> Notice {
    match error {
        AnalysisError::Empty => m::EMPTY.into(),
        AnalysisError::Unmeasurable => crate::messages::mastering::UNMEASURABLE.into(),
        AnalysisError::PeakCeiling => crate::messages::mastering::PEAK_CEILING.into(),
        AnalysisError::MasterMuted => m::MASTER_MUTED.into(),
        AnalysisError::MissingMedia { .. } => m::MISSING_MEDIA.into(),
        error => Notice::detail(m::FAILED, error),
    }
}

fn heading(text: &'static str) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(text)
}

pub(crate) fn status_line(
    id: &'static str,
    role: Role,
    text: SharedString,
    p: Palette,
) -> AnyElement {
    div()
        .id(id)
        .role(role)
        .test_support()
        .aria_label(text.clone())
        .text_color(p.secondary)
        .child(text)
        .into_any_element()
}

/// The marks beside a graph of the short-term loudness, which is the next child.
fn loudness_frame(p: Palette) -> Div {
    row().h(unit(GRAPH_HEIGHT)).items_stretch().gap_1().child(
        column()
            .flex_none()
            .justify_between()
            .items_end()
            .font_family(MONO)
            .text_size(CAPTION_SIZE)
            .line_height(relative(1.))
            .text_color(p.secondary)
            .children(GRAPH_MARKS),
    )
}

fn octave_mark(mark: &'static str, p: Palette) -> Div {
    div()
        .text_center()
        .text_size(CAPTION_SIZE)
        .text_color(p.secondary)
        .child(mark)
}

fn detail_row(
    detail: Detail,
    tempo: &TempoMap,
    p: Palette,
    locale: Locale,
    cx: &mut Context<FoilApp>,
) -> Div {
    let name = detail.name.in_locale(locale);
    let spoken = detail
        .value
        .as_deref()
        .unwrap_or(m::NOT_MEASURABLE.in_locale(locale));
    let label = choice(locale, name, spoken);
    let help = detail.help.map(|help| help.in_locale(locale));
    let go = detail.go.map(|(id, beat)| {
        let position = transport::loop_position(tempo, beat);
        let label = SharedString::from(m::go_to(locale, &position));
        button(id, position)
            .w_full()
            .font_family(MONO)
            .tab_stop(true)
            .accessibility_label(label.clone())
            .tooltip(label)
            .on_click(cx.listener(move |app, _, window, cx| app.go_to_measured(beat, window, cx)))
    });
    row()
        .h_6()
        .gap_2()
        .child(
            row()
                .id(detail.id)
                .role(Role::Label)
                .test_support()
                .aria_label(label)
                .flex_1()
                .min_w_0()
                .gap_2()
                .when_some(help, |row, help| {
                    row.tooltip(move |window, cx| Tooltip::new(help).build(window, cx))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(p.secondary)
                        .child(name),
                )
                .child(
                    div()
                        .flex_none()
                        .font_family(MONO)
                        .when(detail.warning, |value| value.text_color(p.warn))
                        .child(detail.value.unwrap_or_else(|| "—".into())),
                ),
        )
        .child(div().flex_none().w(unit(POSITION_WIDTH)).children(go))
}

fn analysis_octaves(channel: &ChannelAnalysis, p: Palette, cx: &App) -> Div {
    let locale = Locale::get(cx);
    let title = m::OCTAVES.in_locale(locale);
    column().flex_none().gap_1().child(heading(title)).child(
        row()
            .id("analysis-octaves")
            .role(Role::Group)
            .test_support()
            .aria_label(title)
            .gap_1()
            .children(OCTAVE_MARKS.into_iter().enumerate().map(|(ix, mark)| {
                let db = channel.mix.octaves_db.map(|levels| levels[ix]);
                let mut value = with_unit(db.map(f64::from), "dB")
                    .unwrap_or_else(|| m::NOT_MEASURABLE.in_locale(locale).into());
                let masked = channel
                    .masking
                    .as_ref()
                    .and_then(|masking| masking.octaves_percent[ix])
                    .filter(|percent| *percent >= MIN_OCTAVE_PERCENT);
                if let Some(percent) = masked {
                    value = m::octave_masked(locale, &value, percent);
                }
                let value = SharedString::from(value);
                column()
                    .id(("analysis-octave", ix))
                    .role(Role::Meter)
                    .test_support()
                    .aria_label(octave_name(OCTAVES_HZ[ix]))
                    .aria_value(value.clone())
                    .tooltip(move |window, cx| Tooltip::new(value.clone()).build(window, cx))
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div().relative().h(unit(OCTAVES_HEIGHT)).bg(p.well).child(
                            div()
                                .absolute()
                                .bottom_0()
                                .w_full()
                                .h(relative(db.map_or(0., level)))
                                .bg(p.secondary)
                                .children(masked.map(|percent| {
                                    div().w_full().h(relative(percent / 100.)).bg(p.faint)
                                })),
                        ),
                    )
                    .child(octave_mark(mark, p))
            })),
    )
}

/// The highest short-term loudness in every two pixels, each window at its middle.
fn loudness_points(lufs: &[f32], seconds: f64, width: f32) -> Vec<(f32, f32)> {
    const COLUMN: f32 = 2.;
    let steps = f64::from(STEPS_PER_SECOND) * seconds;
    let mut points: Vec<(f32, f32)> = Vec::new();
    for (window, &lufs) in lufs.iter().enumerate() {
        let middle = (window + WINDOW_STEPS / 2) as f64 / steps;
        let x = (middle as f32 * width / COLUMN).floor() * COLUMN;
        match points.last_mut() {
            Some((last, highest)) if *last == x => *highest = highest.max(lufs),
            _ => points.push((x, lufs)),
        }
    }
    points
}

fn paint_loudness(
    bounds: Bounds<Pixels>,
    measured: &MixMeasurement,
    seconds: f64,
    playhead: Option<f32>,
    p: Palette,
    window: &mut Window,
) {
    let line = px(1.);
    let (width, height) = (bounds.size.width, bounds.size.height);
    let y = |db: f32| bounds.top() + (height - line) * (1. - level(db));
    let horizontal = |db: f32, color: Hsla, window: &mut Window| {
        let origin = point(bounds.left(), y(db));
        window.paint_quad(fill(Bounds::new(origin, size(width, line)), color));
    };
    for mark in 0..GRAPH_MARKS.len() {
        horizontal(mark as f32 * -12., p.hairline, window);
    }
    if let Some(lufs) = measured.integrated_lufs {
        horizontal(lufs as f32, p.secondary, window);
    }
    let points = loudness_points(&measured.short_term_lufs, seconds, width.into());
    let mut path = PathBuilder::stroke(px(2.));
    if let Some(&(x, lufs)) = points.first() {
        // One window alone is still a mark.
        path.move_to(point(bounds.left() + px(x - 1.), y(lufs)));
    }
    for (x, lufs) in points {
        path.line_to(point(bounds.left() + px(x + 1.), y(lufs)));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, p.text);
    }
    if let Some(fraction) = playhead {
        let origin = point(bounds.left() + (width - line) * fraction, bounds.top());
        window.paint_quad(fill(Bounds::new(origin, size(line, height)), p.playhead));
    }
}

#[cfg(test)]
impl FoilApp {
    pub(crate) fn measured_frames(&self) -> Option<std::ops::Range<u64>> {
        let result = self.analysis.result.as_ref()?;
        Some(result.report.frames.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::{correlation, decimal, loudness_points};

    #[test]
    fn numbers_have_a_real_minus_and_no_negative_zero() {
        assert_eq!(decimal(-23.04).as_deref(), Some("−23.0"));
        assert_eq!(decimal(-0.04).as_deref(), Some("0.0"));
        assert_eq!(decimal(f64::NEG_INFINITY), None);
        assert_eq!(correlation(0.618), "+0.62");
        assert_eq!(correlation(-0.001), "+0.00");
        assert_eq!(correlation(-1.), "−1.00");
    }

    #[test]
    fn the_graph_keeps_the_highest_value_of_a_column() {
        // 100 s in 100 pixels: twenty windows to a column.
        let mut lufs = vec![-30.; 971];
        lufs[405] = -10.;
        let points = loudness_points(&lufs, 100., 100.);
        assert!(points.len() <= 50, "{}", points.len());
        assert_eq!(points[0].0, 0.);
        let loud: Vec<_> = points.iter().filter(|(_, lufs)| *lufs == -10.).collect();
        // The window that starts at 40.5 s has its middle at 42 s.
        assert_eq!(loud, [&(42., -10.)]);
    }
}
