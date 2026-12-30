use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};

use foil_audio::{
    EXPORT_RATES_HZ, ExportDepth, ExportError, ExportJob, ExportJournal, ExportRange,
    ExportSettings, ExportSummary, peak_db,
};
use foil_dsp::loudness::LoudnessMeasurement;
use foil_project::{
    session::{Channel, ChannelId},
    time::{TICKS_PER_SECOND, Time},
};
use gpui_kit::{
    assets::IconName,
    base::FocusTrapElement as _,
    component::{
        Disableable as _, Sizable as _, button::ButtonVariants as _, checkbox::Checkbox,
        scroll::ScrollableElement as _, tooltip::Tooltip,
    },
};

use super::*;
use crate::{
    analysis::decimal,
    arrange::{button, column, row},
    import::{RequestFocus, import_backdrop, import_card},
    messages::{Locale, import::file_name, mastering, output, sentence, transport},
    mixer::icon_button,
    output::choice_row,
    theme::{BODY_SIZE, MONO, unit},
};

mod midi_file;

const DEPTHS: [ExportDepth; 3] = [ExportDepth::Pcm16, ExportDepth::Pcm24, ExportDepth::Float32];
const DEFAULT_RATE_HZ: u32 = 48_000;
/// The choices of Auto tail, in seconds. Zero is off.
const TAILS: [u32; 5] = [0, 2, 5, 10, 30];
/// Audio per background step; progress is reported between steps.
const STEP_SECONDS: u64 = 10;
/// Room for six and a half channels of a stem export: a list that scrolls cuts a row.
const STEMS_HEIGHT: f32 = 122.;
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
    /// The channels that get a file of their own. `None` exports the mix.
    stems: Option<BTreeSet<ChannelId>>,
    loop_only: bool,
    /// Applies to the whole song only.
    tail_seconds: u32,
    rate_hz: u32,
    depth: ExportDepth,
    /// Whether a mix runs through the mastering stage; stems never do.
    mastering: bool,
    error: Option<Notice>,
    picking: bool,
}

struct Running {
    file: SharedString,
    done_frames: u64,
    total_frames: u64,
    /// Also read by the render step in flight.
    canceling: Arc<AtomicBool>,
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

/// What a finished export says. The folder of stems may have been numbered to make it unique.
fn exported(file: SharedString, summary: &ExportSummary) -> Notice {
    let peak = peak_db(summary.peak);
    if summary.stems > 0 {
        let folder = file_name(&summary.path);
        let (count, clipped) = (summary.stems, summary.clipped_files);
        if summary.clipped() {
            notice!(m::exported_stems_clipped, captured_folder = folder => ref, captured_clipped = clipped => copy, captured_count = count => copy, captured_peak = peak => copy)
        } else {
            notice!(m::exported_stems, captured_folder = folder => ref, captured_count = count => copy)
        }
    } else {
        let clipped = summary.clipped();
        let (loudness, target) = (summary.loudness, summary.target_lufs);
        Notice::formatted(move |locale| {
            let mut text = if clipped {
                m::exported_clipped(locale, &file, peak)
            } else {
                m::exported(locale, &file)
            };
            if let Some(loudness) = loudness {
                append_loudness(&mut text, locale, loudness, target);
            }
            text
        })
    }
}

/// The measured loudness and true peak of a mix, and how far it missed the mastering target.
fn append_loudness(
    text: &mut String,
    locale: Locale,
    loudness: LoudnessMeasurement,
    target_lufs: Option<f32>,
) {
    let lufs = loudness.integrated_lufs();
    if let Some(lufs) = lufs.and_then(decimal) {
        text.push_str(" · ");
        text.push_str(&lufs);
        text.push_str(" LUFS");
    }
    text.push_str(" · ");
    text.push_str(
        decimal(loudness.true_peak_dbtp())
            .as_deref()
            .unwrap_or("−∞"),
    );
    text.push_str(" dBTP");
    let Some((lufs, target)) = lufs.zip(target_lufs) else {
        return;
    };
    let above = lufs - f64::from(target);
    if above.abs() > 0.1
        && let Some(distance) = decimal(above.abs())
    {
        let off_target = if above < 0. {
            sentence!(locale, mastering::OFF_TARGET_LOW, distance)
        } else {
            sentence!(locale, mastering::OFF_TARGET_HIGH, distance)
        };
        text.push_str(" · ");
        text.push_str(&off_target);
    }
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

    /// The rate of the output device, or 48 kHz.
    pub(crate) fn render_rate(&self) -> u32 {
        self.audio
            .as_ref()
            .and_then(|audio| audio.status.actual.as_ref())
            .map(|config| config.choice.rate_hz)
            .filter(|rate_hz| EXPORT_RATES_HZ.contains(rate_hz))
            .unwrap_or(DEFAULT_RATE_HZ)
    }

    /// The chosen range, then the whole song and the loop to choose from. Without a loop range,
    /// `looped` falls back to the song.
    pub(crate) fn range_choices(
        &self,
        looped: bool,
        cx: &App,
    ) -> (String, Vec<(String, bool, Option<bool>)>) {
        let whole = m::EXPORT_WHOLE.text(cx).to_owned();
        let Some(region) = self.loop_region() else {
            let none = m::EXPORT_NO_LOOP.text(cx).to_owned();
            return (
                whole.clone(),
                vec![(whole, true, Some(false)), (none, false, None)],
            );
        };
        let tempo = self.session.tempo();
        let bounds = transport::loop_bounds(
            crate::messages::Locale::get(cx),
            tempo,
            tempo.beat_at(region.start),
            tempo.beat_at(region.end),
        );
        (
            if looped { &bounds } else { &whole }.clone(),
            vec![(whole, !looped, Some(false)), (bounds, looped, Some(true))],
        )
    }

    /// Opens the dialog for one file of the mix, or for one file of each chosen channel.
    pub(crate) fn open_export(&mut self, stems: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.refuse_during_recording(cx) || !self.allows_export() {
            return;
        }
        let rate_hz = self.render_rate();
        self.document.export.dialog = Some(ExportDialog {
            restore: window.focused(cx),
            stems: stems.then(|| self.active_channels()),
            loop_only: false,
            tail_seconds: 0,
            rate_hz,
            depth: ExportDepth::Pcm24,
            mastering: true,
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

    fn all_channels(&self) -> BTreeSet<ChannelId> {
        self.session.channels().iter().map(Channel::id).collect()
    }

    /// Every channel the mix hears, without Master.
    fn active_channels(&self) -> BTreeSet<ChannelId> {
        let mut channels = self.all_channels();
        channels.retain(|&id| {
            id != ChannelId::Master && !self.session.silenced(id) && !self.session.send_only(id)
        });
        channels
    }

    fn choose_stem(&mut self, id: ChannelId, chosen: bool, cx: &mut Context<Self>) {
        self.edit_export_dialog(cx, |dialog| {
            if let Some(stems) = &mut dialog.stems {
                if chosen {
                    stems.insert(id);
                } else {
                    stems.remove(&id);
                }
            }
        });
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
            mastering: dialog.mastering,
            range: self.export_range(dialog),
            rate_hz: dialog.rate_hz,
            depth: dialog.depth,
        };
        // The job pins this revision; edits made while the file dialog is open are not exported.
        let name = self.project_name();
        let job = match &dialog.stems {
            Some(stems) => ExportJob::prepare_stems(&self.session, &settings, stems, &name),
            None => ExportJob::prepare(&self.session, &settings),
        };
        let suggested = m::export_file(&name);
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
                    foil_audio::ExportError::NoStems => m::EXPORT_NO_STEMS.into(),
                    foil_audio::ExportError::SilencedStems => m::EXPORT_SILENCED_STEMS.into(),
                    error => notice!(m::export_error, error = error => detail),
                });
                cx.notify();
                return;
            }
        };
        dialog.error = None;
        dialog.picking = true;
        if job.folder().is_some() {
            let selection = cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some(m::EXPORT_FOLDER.text(cx).into()),
            });
            let selection = async move {
                let picked = selection.await;
                picked.map(|paths| paths.map(|paths| paths.and_then(|mut paths| paths.pop())))
            };
            self.export_to_selection(job, selection, window, cx);
        } else {
            let selection = cx.prompt_for_new_path(&dir, Some(&suggested));
            self.export_to_selection(job, selection, window, cx);
        }
    }

    /// Runs `job` once the file dialog returns a file, or the folder that receives the stems.
    fn export_to_selection<E: 'static>(
        &mut self,
        job: ExportJob,
        selection: impl Future<Output = Result<anyhow::Result<Option<PathBuf>>, E>> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
                        let folder = job.folder().map(|name| SharedString::from(name.to_owned()));
                        match folder {
                            Some(folder) => app.run_export(job, path, folder, window, cx),
                            None => app.render_export(job, path, window, cx),
                        }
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

    /// Renders the mix of `job` to `path`, which may lack its extension.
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
        self.run_export(job, path, file, window, cx);
    }

    /// Renders `job` in background steps while editing and playback continue. `file` names it in
    /// the toolbar.
    fn run_export(
        &mut self,
        job: ExportJob,
        path: PathBuf,
        file: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let origin = self.session.origin();
        let step_frames = u64::from(job.rate_hz()) * STEP_SECONDS;
        let canceling = Arc::new(AtomicBool::new(false));
        self.document.export.running = Some(Running {
            file: file.clone(),
            done_frames: 0,
            total_frames: job.frame_count(),
            canceling: Arc::clone(&canceling),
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
                                Ok(summary) => Outcome::Finished(exported(file, &summary)),
                                Err(error) => {
                                    Outcome::Failed(notice!(m::export_file_error, captured_file = file => ref, error = error => detail))
                                }
                            };
                        }
                        Step::Continue => {
                            let cancel = Arc::clone(&canceling);
                            match cx
                                .background_spawn(async move {
                                    run.advance_cancellable(step_frames, || cancel.load(Relaxed))
                                })
                                .await
                            {
                                Ok(next) => run = next,
                                Err(ExportError::Cancelled) => {
                                    break Outcome::Finished(m::EXPORT_CANCELED.into());
                                }
                                Err(error) if canceling.load(Relaxed) => {
                                    break Outcome::Failed(
                                        notice!(m::export_cancel_error, captured_file = file => ref, error = error => detail),
                                    );
                                }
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
        if running.canceling.load(Relaxed) {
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
            && !running.canceling.swap(true, Relaxed)
        {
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
            let canceling = running.canceling.load(Relaxed);
            let label: SharedString = if canceling {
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
            let action: SharedString = if canceling {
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
            let tip: SharedString = if canceling || running.refused {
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
            if !canceling {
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
                .disabled(canceling)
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

    /// The channels to choose from, Master first, and buttons that choose many at once.
    fn stem_choices(
        &self,
        chosen: &BTreeSet<ChannelId>,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = crate::messages::Locale::get(cx);
        let (master, others): (Vec<_>, Vec<_>) = self
            .session
            .channels()
            .iter()
            .partition(|channel| channel.id() == ChannelId::Master);
        let list = column()
            .id("export-stems")
            .role(Role::Group)
            .test_support()
            .aria_label(m::STEMS_CHANNELS.text(cx))
            .gap_1()
            .max_h(unit(STEMS_HEIGHT))
            // Enter starts the export here too; Space changes the choice.
            .on_action(cx.listener(|app, _: &StartExport, window, cx| {
                app.confirm_export(window, cx);
            }))
            .children(master.into_iter().chain(others).map(|channel| {
                let id = channel.id();
                let label = if self.session.silenced(id) {
                    m::stem_muted(locale, channel.name()).into()
                } else {
                    SharedString::from(channel.shared_name())
                };
                Checkbox::new(format!("export-stem-{id:?}"))
                    .small()
                    .text_size(BODY_SIZE)
                    .checked(chosen.contains(&id))
                    .disabled(disabled)
                    .label(label)
                    .on_click(cx.listener(move |app, checked, _, cx| {
                        app.choose_stem(id, *checked, cx);
                    }))
            }))
            .overflow_y_scrollbar();
        let select = |id, label: &'static str, channels: fn(&Self) -> BTreeSet<ChannelId>| {
            button(id, label)
                .outline()
                .tab_stop(true)
                .disabled(disabled)
                .on_click(cx.listener(move |app, _, _, cx| {
                    let channels = channels(app);
                    app.edit_export_dialog(cx, |dialog| dialog.stems = Some(channels));
                }))
        };
        column().gap_2().child(list).child(
            row()
                .gap_2()
                .child(div().w_24().child(m::STEMS_SELECT.text(cx)))
                .child(select(
                    "export-select-all",
                    m::STEMS_ALL.text(cx),
                    Self::all_channels,
                ))
                .child(select(
                    "export-select-active",
                    m::STEMS_ACTIVE.text(cx),
                    Self::active_channels,
                ))
                .child(select("export-select-none", m::STEMS_NONE.text(cx), |_| {
                    BTreeSet::new()
                })),
        )
    }

    pub(crate) fn export_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.document.export.dialog.as_ref()?;
        let p = palette(cx);
        let (span, tail_seconds) = match self.export_range(dialog) {
            ExportRange::Song { tail_seconds } => (None, tail_seconds),
            ExportRange::Span(span) => (Some(span), 0),
        };
        let locale = crate::messages::Locale::get(cx);
        let (range_label, range_items) = self.range_choices(dialog.loop_only, cx);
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
        let title = if dialog.stems.is_some() {
            m::STEMS_TITLE.text(cx)
        } else {
            m::EXPORT_TITLE.text(cx)
        };
        let stems = dialog
            .stems
            .as_ref()
            .map(|chosen| self.stem_choices(chosen, picking, cx));
        let mastering_choice = self.session.mastering_on().then(|| {
            if dialog.stems.is_some() {
                let note = mastering::STEMS_DRY.text(cx);
                div()
                    .id("export-stems-unmastered")
                    .test_support()
                    .aria_label(note)
                    .text_color(p.secondary)
                    .child(note)
                    .into_any_element()
            } else {
                div()
                    // Enter starts the export here too; Space changes the choice.
                    .on_action(cx.listener(|app, _: &StartExport, window, cx| {
                        app.confirm_export(window, cx);
                    }))
                    .child(
                        Checkbox::new("export-mastering")
                            .small()
                            .text_size(BODY_SIZE)
                            .checked(dialog.mastering)
                            .disabled(picking)
                            .label(mastering::INCLUDE.text(cx))
                            .on_click(cx.listener(|app, checked, _, cx| {
                                let mastering = *checked;
                                app.edit_export_dialog(cx, |dialog| dialog.mastering = mastering);
                            })),
                    )
                    .into_any_element()
            }
        });
        Some(
            import_backdrop(p)
                .id("export-dialog")
                .role(Role::Dialog)
                .test_support()
                .aria_label(title)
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
                                .child(title),
                        )
                        .children(stems)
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
                        .children(mastering_choice)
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

#[cfg(test)]
mod tests {
    use super::{ExportDepth, ExportSummary, Locale, exported, m, peak_db};
    use foil_dsp::loudness::LoudnessMeter;

    #[test]
    fn a_clipping_warning_keeps_the_measurement_and_target_distance() {
        let mut meter = LoudnessMeter::new(48_000).unwrap();
        let samples: Vec<_> = (0..48_000)
            .flat_map(|frame| [(frame as f32 * std::f32::consts::TAU / 48.).sin() * 0.2; 2])
            .collect();
        meter.add_frames(&samples).unwrap();
        let loudness = meter.finish().unwrap();
        let level = loudness.integrated_lufs().unwrap() as f32;
        for (difference, suffix) in [
            (2., " · 2.0 LU below the target"),
            (-2., " · 2.0 LU above the target"),
            (0.099, ""),
            (-0.099, ""),
            (0.101, " · 0.1 LU below the target"),
            (-0.101, " · 0.1 LU above the target"),
        ] {
            let summary = ExportSummary {
                path: "mix.wav".into(),
                frame_count: 48_000,
                rate_hz: 48_000,
                depth: ExportDepth::Pcm24,
                peak: 2.,
                clipped_files: 1,
                stems: 0,
                loudness: Some(loudness),
                target_lufs: Some(level + difference),
            };
            let text = exported("mix.wav".into(), &summary).in_locale(Locale::En);
            assert!(text.starts_with(&m::exported_clipped(Locale::En, "mix.wav", peak_db(2.))));
            assert!(text.contains(" LUFS · "));
            assert!(text.ends_with(&format!(" dBTP{suffix}")), "{text}");
        }
    }
}
