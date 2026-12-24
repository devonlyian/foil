use std::time::Duration;

use foil_audio::{
    EXPORT_RATES_HZ, ExportDepth, ExportJob, ExportJournal, ExportRange, ExportSettings, peak_db,
};
use foil_project::time::{TICKS_PER_SECOND, Time};
use gpui_kit::{
    assets::IconName,
    base::FocusTrapElement as _,
    component::{Disableable as _, button::ButtonVariants as _, tooltip::Tooltip},
};

use super::*;
use crate::{
    arrange::{button, row},
    import::{RequestFocus, import_backdrop, import_card},
    messages::{import::file_name, output, transport},
    mixer::icon_button,
    output::choice_row,
    theme::{MONO, unit},
};

mod midi_file;

const DEPTHS: [ExportDepth; 3] = [ExportDepth::Pcm16, ExportDepth::Pcm24, ExportDepth::Float32];
const DEFAULT_RATE_HZ: u32 = 48_000;
/// The choices of Auto tail, in seconds. Zero is off.
const TAILS: [u32; 5] = [0, 2, 5, 10, 30];
/// Audio per background step; progress and cancellation are checked between steps.
const STEP_SECONDS: u64 = 10;
/// Room for the progress action and file name before the name is shortened.
const EXPORT_NAME_WIDTH: f32 = 200.;

/// Where running exports are recorded, so the next launch can remove what a killed one left.
/// `None` keeps no records, as in tests.
pub(crate) struct ExportRecords(pub(crate) Option<ExportJournal>);
impl Global for ExportRecords {}

#[derive(Default)]
pub(crate) struct ExportState {
    dialog: Option<ExportDialog>,
    running: Option<Running>,
    /// The file dialog wait, then the render loop. Dropping it abandons either.
    task: Option<Task<()>>,
    outcome: Option<Outcome>,
}

struct ExportDialog {
    restore: Option<FocusHandle>,
    loop_only: bool,
    /// Applies to the whole song only.
    tail_seconds: u32,
    rate_hz: u32,
    depth: ExportDepth,
    error: Option<Notice>,
    picking: bool,
}

struct Running {
    file: SharedString,
    done_frames: u64,
    total_frames: u64,
    canceling: bool,
    /// New, Open or Close was refused; the status says so in place of the file name.
    refused: bool,
}

enum Outcome {
    Finished(Notice),
    Failed(Notice),
}

enum Step {
    Continue,
    Cancel,
    Stale,
}

impl ExportState {
    pub(crate) fn modal(&self) -> bool {
        self.dialog.is_some()
    }
}

fn pick_range(app: &mut FoilApp, loop_only: bool, _: &mut Window, cx: &mut Context<FoilApp>) {
    app.edit_export_dialog(cx, |dialog| dialog.loop_only = loop_only);
}

fn pick_tail(app: &mut FoilApp, tail_seconds: u32, _: &mut Window, cx: &mut Context<FoilApp>) {
    app.edit_export_dialog(cx, |dialog| dialog.tail_seconds = tail_seconds);
}

fn pick_rate(app: &mut FoilApp, rate_hz: u32, _: &mut Window, cx: &mut Context<FoilApp>) {
    app.edit_export_dialog(cx, |dialog| dialog.rate_hz = rate_hz);
}

fn pick_depth(app: &mut FoilApp, depth: ExportDepth, _: &mut Window, cx: &mut Context<FoilApp>) {
    app.edit_export_dialog(cx, |dialog| dialog.depth = depth);
}

impl FoilApp {
    pub(crate) fn exporting(&self) -> bool {
        self.document.export.running.is_some() || self.midi_export_stage().is_some()
    }

    pub(crate) fn allows_export(&self) -> bool {
        self.allows_document() && !self.exporting() && self.session.end_time() != Time::ZERO
    }

    pub(crate) fn open_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refuse_during_recording(cx) || !self.allows_export() {
            return;
        }
        let rate_hz = self
            .audio
            .as_ref()
            .and_then(|audio| audio.status.actual.as_ref())
            .map(|config| config.choice.rate_hz)
            .filter(|rate_hz| EXPORT_RATES_HZ.contains(rate_hz))
            .unwrap_or(DEFAULT_RATE_HZ);
        self.document.export.dialog = Some(ExportDialog {
            restore: window.focused(cx),
            loop_only: false,
            tail_seconds: 0,
            rate_hz,
            depth: ExportDepth::Pcm24,
            error: None,
            picking: false,
        });
        self.document.export.outcome = None;
        self.document.trap.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn close_export(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(dialog) = self.document.export.dialog.take() else {
            return self.cancel_midi_export(cx);
        };
        if dialog.picking {
            self.document.export.task = None;
        }
        RequestFocus(dialog.restore).restore(&self.focus, window, cx);
        cx.notify();
        true
    }

    fn edit_export_dialog(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut ExportDialog)) {
        if let Some(dialog) = &mut self.document.export.dialog {
            edit(dialog);
            dialog.error = None;
            cx.notify();
        }
    }

    /// The range the dialog exports. A loop range that has disappeared falls back to the song.
    fn export_range(&self, dialog: &ExportDialog) -> ExportRange {
        self.loop_region().filter(|_| dialog.loop_only).map_or(
            ExportRange::Song {
                tail_seconds: dialog.tail_seconds,
            },
            ExportRange::Span,
        )
    }

    fn confirm_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.after_plugin_flush(window, cx, |app, result, window, cx| match result {
            Ok(()) => app.confirm_export_after_flush(window, cx),
            Err(error) => {
                if let Some(dialog) = &mut app.document.export.dialog {
                    dialog.error = Some(error);
                    cx.notify();
                }
            }
        });
    }

    fn confirm_export_after_flush(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.document.export.dialog.as_ref().filter(|d| !d.picking) else {
            return;
        };
        let settings = ExportSettings {
            range: self.export_range(dialog),
            rate_hz: dialog.rate_hz,
            depth: dialog.depth,
        };
        // The job pins this revision; edits made while the file dialog is open are not exported.
        let job = ExportJob::prepare(&self.session, &settings);
        let suggested = m::export_file(&self.project_name());
        let dir = self
            .document
            .path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(dirs::document_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let Some(dialog) = &mut self.document.export.dialog else {
            return;
        };
        let job = match job {
            Ok(job) => job,
            Err(error) => {
                dialog.error = Some(match error {
                    foil_audio::ExportError::Empty => m::EXPORT_EMPTY.into(),
                    error => notice!(m::export_error, error = error => detail),
                });
                cx.notify();
                return;
            }
        };
        dialog.error = None;
        dialog.picking = true;
        let selection = cx.prompt_for_new_path(&dir, Some(&suggested));
        self.document.export.task = Some(cx.spawn_in(window, async move |view, cx| {
            let selected = selection.await;
            view.update_in(cx, move |app, window, cx| {
                let Some(dialog) = &mut app.document.export.dialog else {
                    return;
                };
                dialog.picking = false;
                match selected {
                    Ok(Ok(Some(path))) => {
                        app.close_export(window, cx);
                        app.render_export(job, path, window, cx);
                        return;
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(e)) => {
                        dialog.error = Some(notice!(m::picker_error, error = e => detail))
                    }
                    Err(_) => dialog.error = Some(m::PICKER_LOST.into()),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Renders `job` to `path` in background steps while editing and playback continue.
    pub(crate) fn render_export(
        &mut self,
        job: ExportJob,
        mut path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_extension = path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("wav"));
        if !has_extension {
            path.as_mut_os_string().push(".wav");
        }
        let file: SharedString = file_name(&path).into();
        // The file dialog confirmed replacing the chosen name, not the one with `.wav` added.
        if !has_extension && path.symlink_metadata().is_ok() {
            self.document.export.outcome = Some(Outcome::Failed(
                notice!(m::export_exists, captured_file = file => ref),
            ));
            cx.notify();
            return;
        }
        let origin = self.session.origin();
        let step_frames = u64::from(job.rate_hz()) * STEP_SECONDS;
        self.document.export.running = Some(Running {
            file: file.clone(),
            done_frames: 0,
            total_frames: job.frame_count(),
            canceling: false,
            refused: false,
        });
        self.document.export.outcome = None;
        let journal = cx
            .try_global::<ExportRecords>()
            .and_then(|records| records.0.clone());
        self.document.export.task = Some(cx.spawn_in(window, async move |view, cx| {
            let start = cx.background_spawn(async move { job.start(&path, journal.as_ref()) });
            let outcome = match start.await {
                Err(error) => Outcome::Failed(notice!(m::export_file_error, captured_file = file => ref, error = error => detail)),
                Ok(mut run) => loop {
                    let done = run.done_frames();
                    let step = view
                        .update_in(cx, |app, _, cx| app.export_step(origin, done, cx))
                        .unwrap_or(Step::Stale);
                    match step {
                        Step::Stale => {
                            // Nobody shows the result; remove the unfinished file off the
                            // foreground thread.
                            cx.background_spawn(async move { drop(run) }).detach();
                            return;
                        }
                        Step::Cancel => {
                            break match cx.background_spawn(async move { run.discard() }).await {
                                Ok(()) => Outcome::Finished(m::EXPORT_CANCELED.into()),
                                Err(error) => {
                                    Outcome::Failed(notice!(m::export_cancel_error, captured_file = file => ref, error = error => detail))
                                }
                            };
                        }
                        Step::Continue if run.is_complete() => {
                            break match cx.background_spawn(async move { run.finish() }).await {
                                Ok(summary) if summary.clipped() => Outcome::Finished(
                                    notice!(m::exported_clipped, captured_file = file => ref, peak = peak_db(summary.peak) => copy),
                                ),
                                Ok(_) => Outcome::Finished(notice!(m::exported, captured_file = file => ref)),
                                Err(error) => {
                                    Outcome::Failed(notice!(m::export_file_error, captured_file = file => ref, error = error => detail))
                                }
                            };
                        }
                        Step::Continue => {
                            match cx
                                .background_spawn(async move { run.advance(step_frames) })
                                .await
                            {
                                Ok(next) => run = next,
                                Err(error) => {
                                    break Outcome::Failed(
                                        notice!(m::export_file_error, captured_file = file => ref, error = error => detail),
                                    );
                                }
                            }
                        }
                    }
                },
            };
            view.update_in(cx, |app, _, cx| {
                if app.session.origin() != origin {
                    return;
                }
                let export = &mut app.document.export;
                export.running = None;
                export.task = None;
                export.outcome = Some(outcome);
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn export_step(&mut self, origin: u64, done_frames: u64, cx: &mut Context<Self>) -> Step {
        if self.session.origin() != origin {
            return Step::Stale;
        }
        let Some(running) = &mut self.document.export.running else {
            return Step::Stale;
        };
        if running.canceling {
            return Step::Cancel;
        }
        running.done_frames = done_frames;
        cx.notify();
        Step::Continue
    }

    /// Removes unfinished exports that a killed launch left beside their destinations. Files
    /// that remain are reported in the toolbar and tried again at the next launch.
    pub(crate) fn sweep_exports(&mut self, cx: &mut Context<Self>) {
        let Some(journal) = cx
            .try_global::<ExportRecords>()
            .and_then(|records| records.0.clone())
        else {
            return;
        };
        let sweep = cx.background_spawn(async move { journal.sweep() });
        // The sweep is per launch, not per project: it continues if the project is replaced.
        cx.spawn(async move |view, cx| {
            let leftovers = sweep.await;
            let count = leftovers.len();
            let Some(first) = leftovers.into_iter().next() else {
                return;
            };
            let message = notice!(m::leftover_exports, captured_first = first => ref, captured_count = count => copy);
            view.update(cx, |app, cx| {
                let export = &mut app.document.export;
                if export.running.is_none() {
                    export.outcome = Some(Outcome::Failed(message));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Refuses a command that would replace or close the project while an export runs.
    /// The refusal sits in the export status beside Cancel, where the way out is.
    pub(crate) fn refuse_during_export(&mut self, cx: &mut Context<Self>) -> bool {
        if self.midi_export_stage() == Some(MidiExportStage::Publishing) {
            return true;
        }
        self.cancel_midi_export(cx);
        let Some(running) = &mut self.document.export.running else {
            return false;
        };
        running.refused = true;
        cx.notify();
        true
    }

    /// Stops at the next step boundary and removes the unfinished file.
    pub(crate) fn cancel_export(&mut self, cx: &mut Context<Self>) {
        if self.cancel_midi_export(cx) {
            return;
        }
        if let Some(running) = &mut self.document.export.running
            && !running.canceling
        {
            running.canceling = true;
            cx.notify();
        }
    }

    /// Title-bar status and actions. At narrow widths, the filename gives way to progress.
    pub(crate) fn export_feedback(&self, compact: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let export = &self.document.export;
        let p = palette(cx);
        if let Some(stage) = self.midi_export_stage() {
            return self.midi_export_feedback(stage, compact, cx);
        }
        if let Some(running) = &export.running {
            let label: SharedString = if running.canceling {
                m::EXPORT_CANCELING.text(cx).into()
            } else {
                let progress = m::exporting(
                    crate::messages::Locale::get(cx),
                    &running.file,
                    running.done_frames,
                    running.total_frames,
                );
                if running.refused {
                    format!("{progress} {}", m::EXPORT_BLOCKS.text(cx)).into()
                } else {
                    progress.into()
                }
            };
            let action: SharedString = if running.canceling {
                m::EXPORT_CANCELING.text(cx).into()
            } else if running.refused {
                m::EXPORT_BLOCKS.text(cx).into()
            } else if compact {
                m::EXPORTING.text(cx).into()
            } else {
                m::exporting_file(crate::messages::Locale::get(cx), &running.file).into()
            };
            // Preserve the percentage and Cancel. Filenames can truncate, but the refusal
            // explains a blocked action and must remain readable.
            let tip: SharedString = if running.canceling || running.refused {
                action.clone()
            } else {
                m::exporting_file(crate::messages::Locale::get(cx), &running.file).into()
            };
            let mut items = vec![
                div()
                    .id("export-progress")
                    .role(Role::Status)
                    .test_support()
                    .aria_label(label)
                    .min_w_0()
                    .map(|action| {
                        if running.refused {
                            action.flex_none()
                        } else {
                            action.max_w(unit(EXPORT_NAME_WIDTH)).truncate()
                        }
                    })
                    .text_color(p.secondary)
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .child(action)
                    .into_any_element(),
            ];
            if !running.canceling {
                items.push(
                    div()
                        .id("export-percent")
                        .test_support()
                        .flex_none()
                        .font_family(MONO)
                        .text_color(p.secondary)
                        .child(m::export_percent(running.done_frames, running.total_frames))
                        .into_any_element(),
                );
            }
            items.push(
                // Reserve space for the status and percentage in narrow windows.
                if compact {
                    icon_button("export-cancel", IconName::Close, m::EXPORT_CANCEL.text(cx))
                } else {
                    button("export-cancel", m::CANCEL.text(cx))
                        .accessibility_label(m::EXPORT_CANCEL.text(cx))
                }
                .flex_none()
                .tab_stop(true)
                .disabled(running.canceling)
                .on_click(cx.listener(|app, _, _, cx| app.cancel_export(cx)))
                .into_any_element(),
            );
            return items;
        }
        let Some(outcome) = export.outcome.as_ref() else {
            return Vec::new();
        };
        let (role, label) = match outcome {
            Outcome::Finished(label) => (Role::Status, label.render(cx)),
            Outcome::Failed(label) => (Role::Alert, label.render(cx)),
        };
        vec![
            div()
                .id("export-status")
                .role(role)
                .test_support()
                .aria_label(label.clone())
                .min_w_0()
                .truncate()
                .text_color(p.secondary)
                .tooltip({
                    let label = label.clone();
                    move |window, cx| Tooltip::new(label.clone()).build(window, cx)
                })
                .child(label)
                .into_any_element(),
        ]
    }

    pub(crate) fn export_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.document.export.dialog.as_ref()?;
        let p = palette(cx);
        let tempo = *self.session.tempo();
        let loop_region = self.loop_region();
        let (span, tail_seconds) = match self.export_range(dialog) {
            ExportRange::Song { tail_seconds } => (None, tail_seconds),
            ExportRange::Span(span) => (Some(span), 0),
        };
        let locale = crate::messages::Locale::get(cx);
        let loop_item = match &loop_region {
            Some(region) => (
                transport::loop_bounds(
                    crate::messages::Locale::get(cx),
                    tempo,
                    tempo.beat_at(region.start),
                    tempo.beat_at(region.end),
                ),
                span.is_some(),
                Some(true),
            ),
            None => (m::EXPORT_NO_LOOP.text(cx).to_owned(), false, None),
        };
        let range_label = if span.is_some() {
            loop_item.0.clone()
        } else {
            m::EXPORT_WHOLE.text(cx).to_owned()
        };
        let range_items = vec![
            (
                m::EXPORT_WHOLE.text(cx).to_owned(),
                span.is_none(),
                Some(false),
            ),
            loop_item,
        ];
        let tail_items = TAILS
            .iter()
            .map(|&seconds| {
                (
                    m::tail(locale, seconds),
                    seconds == tail_seconds,
                    Some(seconds),
                )
            })
            .collect();
        let picking = dialog.picking;
        let tail_disabled = picking || span.is_some();
        let rate_items = EXPORT_RATES_HZ
            .iter()
            .map(|&rate_hz| {
                (
                    output::rate(rate_hz),
                    rate_hz == dialog.rate_hz,
                    Some(rate_hz),
                )
            })
            .collect();
        let depth_items = DEPTHS
            .iter()
            .map(|&depth| {
                (
                    m::depth(crate::messages::Locale::get(cx), depth).to_owned(),
                    depth == dialog.depth,
                    Some(depth),
                )
            })
            .collect();
        let span = span.unwrap_or(Time::ZERO..self.session.end_time());
        let length_ticks = span.end.ticks().saturating_sub(span.start.ticks());
        let length = transport::elapsed_time(Duration::from_millis(
            length_ticks / (TICKS_PER_SECOND / 1000),
        ));
        Some(
            import_backdrop(p)
                .id("export-dialog")
                .role(Role::Dialog)
                .test_support()
                .aria_label(m::EXPORT_TITLE.text(cx))
                .child(
                    import_card(p)
                        .key_context("FoilExport")
                        .focus_trap("export-dialog", &self.document.trap)
                        .on_action(cx.listener(|app, _: &StartExport, window, cx| {
                            if app.document.trap.is_focused(window) {
                                app.confirm_export(window, cx);
                            } else {
                                cx.propagate();
                            }
                        }))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(m::EXPORT_TITLE.text(cx)),
                        )
                        .child(choice_row(
                            "export-range",
                            m::EXPORT_RANGE.text(cx),
                            range_label,
                            range_items,
                            picking,
                            pick_range,
                            cx,
                        ))
                        .child(choice_row(
                            "export-tail",
                            m::EXPORT_TAIL.text(cx),
                            m::tail(locale, tail_seconds),
                            tail_items,
                            tail_disabled,
                            pick_tail,
                            cx,
                        ))
                        .child(choice_row(
                            "export-rate",
                            output::RATE.text(cx),
                            output::rate(dialog.rate_hz),
                            rate_items,
                            picking,
                            pick_rate,
                            cx,
                        ))
                        .child(choice_row(
                            "export-depth",
                            m::EXPORT_DEPTH.text(cx),
                            m::depth(crate::messages::Locale::get(cx), dialog.depth).to_owned(),
                            depth_items,
                            picking,
                            pick_depth,
                            cx,
                        ))
                        .child(
                            div()
                                .text_color(p.secondary)
                                .child(m::export_length(crate::messages::Locale::get(cx), &length)),
                        )
                        .when_some(
                            dialog.error.as_ref().map(|error| error.render(cx)),
                            |card, error| {
                                card.child(
                                    div()
                                        .id("export-error")
                                        .role(Role::Alert)
                                        .test_support()
                                        .aria_label(error.clone())
                                        .child(error),
                                )
                            },
                        )
                        .child(
                            row()
                                .gap_2()
                                .justify_end()
                                .child(
                                    button("export-close", m::CANCEL.text(cx))
                                        .tab_stop(true)
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.close_export(window, cx);
                                        })),
                                )
                                .child(
                                    button("export-start", m::EXPORT_START.text(cx))
                                        .tab_stop(true)
                                        .primary()
                                        .disabled(picking)
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.confirm_export(window, cx)
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}
