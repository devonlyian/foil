//! The reference in the Analysis panel: a finished song to compare the mix with. The project
//! keeps the list; what is open and measured belongs to the view.

use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use foil_audio::{ReferenceAudio, ReferenceAudioError};
use foil_dsp::analysis::MixMeasurement;
use foil_project::{
    session::references::{Reference, ReferenceError, ReferenceId},
    time::{TICKS_PER_SECOND, Time},
};

use super::*;
use crate::{
    messages::{notice, reference as r},
    timeline::paint_focus,
};

use crate::listening::{Job, Subject};

/// The short-term loudness needs three seconds, so a comparison starts no later.
const MIN_TICKS: u64 = 3 * TICKS_PER_SECOND;
const VALUE_WIDTH: f32 = 80.;
/// How often a finished file looks whether the document can take it.
const LOCKED_POLL: Duration = Duration::from_millis(50);
/// Half the height of the balance.
const BALANCE_DB: f64 = 12.;

const START: &str = "FoilReferenceStart";
actions!(
    foil_reference,
    [StartEarlier, StartLater, StartMuchEarlier, StartMuchLater]
);

pub(super) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("left", StartEarlier, Some(START)),
        KeyBinding::new("right", StartLater, Some(START)),
        KeyBinding::new("shift-left", StartMuchEarlier, Some(START)),
        KeyBinding::new("shift-right", StartMuchLater, Some(START)),
        KeyBinding::new("home", First, Some(START)),
        KeyBinding::new("end", Last, Some(START)),
    ]);
}

pub(super) struct ReferenceState {
    selected: Option<ReferenceId>,
    /// The selected reference, once it is open and measured.
    loaded: Option<Loaded>,
    /// The part of it that is compared with the loop.
    passage: Option<Passage>,
    picking: Option<Task<()>>,
    opening: Option<Job>,
    error: Option<Notice>,
    choice_focus: FocusHandle,
    start_focus: FocusHandle,
    start_revealed: Rc<Cell<bool>>,
    graph_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Around the controls for listening.
    listen_focus: FocusHandle,
    listen_revealed: Rc<Cell<bool>>,
}

struct Loaded {
    audio: Arc<ReferenceAudio>,
    whole: Arc<MixMeasurement>,
}

struct Passage {
    range: Range<Time>,
    measured: Option<MixMeasurement>,
    job: Job,
}

/// What a file is opened for.
#[derive(Clone, Copy)]
enum Opening {
    New,
    Listed(ReferenceId),
    /// The new place of a listed file.
    Locate(ReferenceId),
}

impl Opening {
    const fn changes_list(self) -> bool {
        !matches!(self, Self::Listed(_))
    }
}

impl ReferenceState {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            selected: None,
            loaded: None,
            passage: None,
            picking: None,
            opening: None,
            error: None,
            choice_focus: cx.focus_handle().tab_stop(true),
            start_focus: cx.focus_handle().tab_stop(true),
            start_revealed: Rc::default(),
            graph_bounds: Rc::default(),
            listen_focus: cx.focus_handle(),
            listen_revealed: Rc::default(),
        }
    }

    /// Another branch has the same references, but not the same loop.
    pub(super) fn reset(&mut self) {
        self.passage = None;
    }

    fn select(&mut self, id: Option<ReferenceId>) {
        self.selected = id;
        self.loaded = None;
        self.passage = None;
        self.opening = None;
        self.error = None;
    }

    pub(super) const fn is_open(&self) -> bool {
        self.loaded.is_some()
    }
}

/// The file names. Files of the same name also show their folder.
fn names(references: &[Reference]) -> Vec<String> {
    let part =
        |part: Option<&std::ffi::OsStr>| part.unwrap_or_default().to_string_lossy().into_owned();
    references
        .iter()
        .map(|reference| {
            let path = reference.path();
            let name = part(path.file_name());
            let same = |other: &&Reference| other.path().file_name() == path.file_name();
            if references.iter().filter(same).count() > 1 {
                format!("{name} ({})", part(path.parent().and_then(Path::file_name)))
            } else {
                name
            }
        })
        .collect()
}

fn clock(time: Time) -> String {
    let millis = u128::from(time.ticks()) * 1_000 / u128::from(TICKS_PER_SECOND);
    transport::elapsed_time(Duration::from_millis(millis as u64))
}

/// With a sign, also for zero.
fn signed(value: f64) -> Option<String> {
    let text = decimal(value)?;
    Some(if text.starts_with('−') {
        text
    } else {
        format!("+{text}")
    })
}

fn last_start(audio: &ReferenceAudio) -> Time {
    Time::from_ticks(audio.duration().ticks().saturating_sub(MIN_TICKS))
}

fn pick(
    app: &mut FoilApp,
    id: Option<ReferenceId>,
    window: &mut Window,
    cx: &mut Context<FoilApp>,
) {
    app.select_reference(id, window, cx);
}

impl FoilApp {
    /// A version operation or a file operation holds the document.
    fn references_locked(&self) -> bool {
        self.version_pending() || self.document.busy.is_some()
    }

    fn select_reference(
        &mut self,
        id: Option<ReferenceId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = &self.analysis.reference;
        if id.is_some() && id == state.selected && state.is_open() {
            return;
        }
        self.stop_listening(cx);
        self.analysis.reference.select(id);
        if let Some(id) = id
            && let Some(reference) = self.session.reference(id)
        {
            let path = reference.path().to_owned();
            self.open_reference(path, Opening::Listed(id), window, cx);
        }
        cx.notify();
    }

    fn pick_reference_file(
        &mut self,
        opening: Opening,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(r::PICKER.text(cx).into()),
        });
        self.analysis.reference.picking = Some(cx.spawn_in(window, async move |view, cx| {
            let paths = paths.await;
            view.update_in(cx, |app, window, cx| {
                let state = &mut app.analysis.reference;
                state.picking = None;
                match paths {
                    Ok(Ok(paths)) => {
                        if let Some(path) = paths.and_then(|paths| paths.into_iter().next()) {
                            app.open_reference(path, opening, window, cx);
                        }
                    }
                    Ok(Err(error)) => {
                        state.error = Some(notice!(project::picker_error, error = error => detail));
                    }
                    Err(_) => state.error = Some(project::PICKER_LOST.into()),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Opens and measures a file. Until that succeeds, the list and the comparison stay.
    fn open_reference(
        &mut self,
        path: PathBuf,
        opening: Opening,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cancelled = Arc::new(AtomicBool::new(false));
        let token = Arc::clone(&cancelled);
        let current = Arc::clone(&cancelled);
        let work = cx.background_spawn(async move {
            let cancelled = || token.load(Ordering::Relaxed);
            let audio = ReferenceAudio::open(&path, cancelled)?;
            let whole = audio.measure(Time::ZERO..audio.duration(), cancelled)?;
            Ok((audio, whole))
        });
        let task = cx.spawn_in(window, async move |view, cx| {
            let opened = work.await;
            // A save or a version operation may have begun meanwhile. The list waits for its end.
            while opened.is_ok()
                && opening.changes_list()
                && view
                    .update(cx, |app, _| app.references_locked())
                    .unwrap_or(false)
            {
                cx.background_executor().timer(LOCKED_POLL).await;
            }
            view.update_in(cx, |app, window, cx| {
                let state = &mut app.analysis.reference;
                if state.opening.take_if(|job| job.is(&current)).is_some() {
                    app.opened_reference(opening, opened, window, cx);
                }
            })
            .ok();
        });
        let state = &mut self.analysis.reference;
        state.error = None;
        state.opening = Some(Job {
            cancelled,
            _task: task,
        });
        cx.notify();
    }

    fn opened_reference(
        &mut self,
        opening: Opening,
        opened: Result<(ReferenceAudio, MixMeasurement), ReferenceAudioError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
        let (audio, whole) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                self.analysis.reference.error = Some(Notice::detail(r::OPEN_FAILED, error));
                return;
            }
        };
        let id = match opening {
            Opening::Listed(id) => id,
            Opening::New => {
                let added = self.session.add_reference(audio.path());
                let Some(id) = self.changed_references(added, window, cx) else {
                    return;
                };
                id
            }
            Opening::Locate(id) => {
                let located = self
                    .session
                    .locate_reference(id, audio.path())
                    .and_then(|()| self.shorten_reference_start(id, last_start(&audio)));
                if self.changed_references(located, window, cx).is_none() {
                    return;
                }
                id
            }
        };
        self.stop_listening(cx);
        let state = &mut self.analysis.reference;
        state.select(Some(id));
        state.loaded = Some(Loaded {
            audio: Arc::new(audio),
            whole: Arc::new(whole),
        });
        self.refresh_reference_passage(cx);
    }

    /// Keeps the start within a file that is shorter than the one before.
    fn shorten_reference_start(
        &mut self,
        id: ReferenceId,
        last: Time,
    ) -> Result<(), ReferenceError> {
        let reference = self.session.reference(id).ok_or(ReferenceError::Missing)?;
        let start = reference.start().min(last);
        self.session.set_reference_start(id, start)
    }

    /// Follows up a change of the project's list, or shows why there was none.
    fn changed_references<T>(
        &mut self,
        change: Result<T, ReferenceError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<T> {
        cx.notify();
        match change {
            Ok(value) => {
                self.sync_title(window, cx);
                self.schedule_autosave(window, cx);
                Some(value)
            }
            Err(error) => {
                self.analysis.reference.error = Some(Notice::detail(r::NOT_ADDED, error));
                None
            }
        }
    }

    /// The file can no longer be read as it was opened.
    pub(crate) fn fail_reference(&mut self, error: ReferenceAudioError, cx: &App) {
        self.stop_listening(cx);
        let state = &mut self.analysis.reference;
        state.loaded = None;
        state.passage = None;
        state.error = Some(Notice::detail(r::OPEN_FAILED, error));
    }

    fn remove_reference(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.analysis.reference.selected else {
            return;
        };
        let removed = self.session.remove_reference(id);
        if self.changed_references(removed, window, cx).is_some() {
            self.stop_listening(cx);
            self.analysis.reference.select(None);
            // The button goes away.
            self.analysis.reference.choice_focus.focus(window, cx);
        }
    }

    pub(crate) fn listening_reference(&self) -> Option<(ReferenceId, Time, &Arc<ReferenceAudio>)> {
        let (loaded, start) = self.open_reference_start()?;
        Some((self.analysis.reference.selected?, start, &loaded.audio))
    }

    /// The open reference and where a comparison with part of the song starts in it.
    fn open_reference_start(&self) -> Option<(&Loaded, Time)> {
        let state = &self.analysis.reference;
        let loaded = state.loaded.as_ref()?;
        let start = self.session.reference(state.selected?)?.start();
        Some((loaded, start.min(last_start(&loaded.audio))))
    }

    fn move_reference_start(
        &mut self,
        move_to: impl FnOnce(Time) -> Time,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.analysis.reference.selected else {
            return;
        };
        let Some((loaded, start)) = self.open_reference_start() else {
            return;
        };
        let moved = move_to(start).min(last_start(&loaded.audio));
        if moved == start || self.references_locked() {
            return;
        }
        let set = self.session.set_reference_start(id, moved);
        if self.changed_references(set, window, cx).is_some() {
            self.stop_listening(cx);
            self.refresh_reference_passage(cx);
        }
    }

    /// Moves the start to the time under a pointer on the graph.
    fn point_reference_start(&mut self, x: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        self.analysis.reference.start_focus.focus(window, cx);
        let bounds = self.analysis.reference.graph_bounds.get();
        let Some((loaded, _)) = self.open_reference_start() else {
            return;
        };
        if bounds.size.width <= px(0.) {
            return;
        }
        let fraction = ((x - bounds.left()) / bounds.size.width).clamp(0., 1.);
        let ticks = loaded.audio.duration().ticks() as f64 * f64::from(fraction);
        self.move_reference_start(|_| Time::from_ticks(ticks as u64), window, cx);
    }

    /// The part of the reference to compare with, if only the loop was analyzed.
    fn reference_passage(&self) -> Option<Range<Time>> {
        let result = self
            .analysis
            .result
            .as_ref()
            .filter(|result| result.looped)?;
        let (loaded, start) = self.open_reference_start()?;
        let report = &result.report;
        let end = report.time_at(report.frames.end - report.frames.start);
        let ticks = end.ticks() - report.time_at(0).ticks();
        let end = Time::from_ticks(start.ticks() + ticks);
        Some(start..end.min(loaded.audio.duration()))
    }

    /// Measures the part again if another one is compared now.
    pub(super) fn refresh_reference_passage(&mut self, cx: &mut Context<Self>) {
        let wanted = self.reference_passage();
        let state = &mut self.analysis.reference;
        let current = state.passage.as_ref().map(|passage| &passage.range);
        if wanted.as_ref() == current {
            return;
        }
        state.passage = None;
        let (Some(range), Some(loaded)) = (wanted, &state.loaded) else {
            return;
        };
        let audio = Arc::clone(&loaded.audio);
        let cancelled = Arc::new(AtomicBool::new(false));
        let token = Arc::clone(&cancelled);
        let part = range.clone();
        let current = Arc::clone(&cancelled);
        let work = cx
            .background_spawn(async move { audio.measure(part, || token.load(Ordering::Relaxed)) });
        let task = cx.spawn(async move |view, cx| {
            let measured = work.await;
            view.update(cx, |app, cx| {
                let state = &mut app.analysis.reference;
                let Some(passage) = state
                    .passage
                    .as_mut()
                    .filter(|passage| passage.job.is(&current))
                else {
                    return;
                };
                match measured {
                    Ok(measured) => passage.measured = Some(measured),
                    Err(error) => app.fail_reference(error, cx),
                }
                cx.notify();
            })
            .ok();
        });
        state.passage = Some(Passage {
            range,
            measured: None,
            job: Job {
                cancelled,
                _task: task,
            },
        });
        cx.notify();
    }

    pub(super) fn reference_controls(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let state = &self.analysis.reference;
        let references = self.session.references();
        let locked = self.references_locked();
        let none = r::NONE.text(cx).to_owned();
        let mut chosen = none.clone();
        let mut choices = vec![(none, state.selected.is_none(), Some(None))];
        for (reference, name) in references.iter().zip(names(references)) {
            let selected = state.selected == Some(reference.id());
            if selected {
                chosen.clone_from(&name);
            }
            choices.push((name, selected, Some(Some(reference.id()))));
        }
        let label = choice(Locale::get(cx), r::REFERENCE.text(cx), &chosen);
        let status = if state.opening.is_some() {
            Some(status_line(
                "reference-opening",
                Role::Status,
                r::OPENING.text(cx).into(),
                p,
            ))
        } else {
            let error = state.error.as_ref();
            error.map(|error| status_line("reference-error", Role::Alert, error.render(cx), p))
        };
        let lost = state
            .selected
            .filter(|_| state.loaded.is_none() && state.opening.is_none());
        column()
            .gap_2()
            .child(
                row()
                    .gap_2()
                    .child(
                        div().flex_1().min_w_0().child(choice_button(
                            button("reference-choice", chosen)
                                .w_full()
                                .min_w_0()
                                .dropdown_caret(true)
                                .track_focus(&state.choice_focus),
                            label,
                            choices,
                            false,
                            pick,
                            cx,
                        )),
                    )
                    .child(
                        button("reference-add", r::ADD.text(cx))
                            .outline()
                            .flex_none()
                            .px_2()
                            .tab_stop(true)
                            .disabled(locked)
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.pick_reference_file(Opening::New, window, cx);
                            })),
                    )
                    .when(state.selected.is_some(), |controls| {
                        controls.child(
                            button("reference-remove", r::REMOVE.text(cx))
                                .flex_none()
                                .px_2()
                                .tab_stop(true)
                                .disabled(locked)
                                .tooltip(r::REMOVE_HELP.text(cx))
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.remove_reference(window, cx);
                                })),
                        )
                    }),
            )
            .children(status)
            .children(lost.map(|id| {
                row().child(
                    button("reference-locate", project::LOCATE.text(cx))
                        .outline()
                        .px_2()
                        .tab_stop(true)
                        .disabled(locked)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            // The button goes away while the file opens.
                            app.analysis.reference.choice_focus.focus(window, cx);
                            app.pick_reference_file(Opening::Locate(id), window, cx);
                        })),
                )
            }))
    }

    pub(super) fn reference_comparison(&self, p: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let (loaded, start) = self.open_reference_start()?;
        let selected = self.analysis.reference.selected?;
        let references = self.session.references();
        let ix = references
            .iter()
            .position(|reference| reference.id() == selected)?;
        let title = SharedString::from(names(references).swap_remove(ix));
        let locale = Locale::get(cx);
        let result = self.analysis.result.as_ref();
        let passage = self.analysis.reference.passage.as_ref();
        let scope = match (result, passage) {
            (None, _) => r::NEEDS_ANALYSIS.in_locale(locale).into(),
            (Some(_), None) => r::WHOLE.in_locale(locale).into(),
            (Some(_), Some(Passage { range, .. })) => {
                let length = Time::from_ticks(range.end.ticks() - range.start.ticks());
                SharedString::from(r::passage(locale, &clock(range.start), &clock(length)))
            }
        };
        let reference = match passage {
            Some(passage) => passage.measured.as_ref(),
            None => Some(&*loaded.whole),
        };
        let mix = result.map(|result| &result.report.channels[0].mix);
        Some(
            column()
                .flex_none()
                .gap_4()
                .child(
                    column()
                        .child(
                            div()
                                .id("reference-title")
                                .role(Role::Heading)
                                .test_support()
                                .aria_label(title.clone())
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(title),
                        )
                        .child(
                            div()
                                .id("reference-scope")
                                .role(Role::Status)
                                .test_support()
                                .aria_label(scope.clone())
                                .text_color(p.secondary)
                                .child(scope),
                        )
                        .children(mix.map(|mix| reference_table(mix, reference, p, locale))),
                )
                .children(mix.map(|mix| reference_balance(mix, reference, p, locale)))
                .when(!loaded.whole.short_term_lufs.is_empty(), |section| {
                    section.child(self.reference_start(loaded, start, p, cx))
                })
                .child({
                    let state = &self.analysis.reference;
                    column()
                        .flex_none()
                        .relative()
                        .track_focus(&state.listen_focus)
                        .child(reveal_focused(
                            &state.listen_focus,
                            &state.listen_revealed,
                            &self.analysis.scroll,
                        ))
                        .child(self.listening_controls(Subject::Reference, p, cx))
                }),
        )
    }

    fn reference_start(
        &self,
        loaded: &Loaded,
        start: Time,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.analysis.reference;
        let title = r::START.text(cx);
        let position = SharedString::from(clock(start));
        let measured_bounds = Rc::clone(&state.graph_bounds);
        let focus = state.start_focus.clone();
        let whole = Arc::clone(&loaded.whole);
        let seconds = loaded.audio.duration().seconds();
        let fraction = (start.seconds() / seconds) as f32;
        let step = |seconds: i64| {
            move |start: Time| {
                Time::from_ticks(
                    start
                        .ticks()
                        .saturating_add_signed(seconds * TICKS_PER_SECOND as i64),
                )
            }
        };
        column()
            .flex_none()
            .relative()
            .gap_1()
            .child(reveal_focused(
                &state.start_focus,
                &state.start_revealed,
                &self.analysis.scroll,
            ))
            .child(
                row()
                    .gap_2()
                    .child(heading(title).flex_1())
                    .child(div().flex_none().font_family(MONO).child(position.clone())),
            )
            .child(
                loudness_frame(p).child(
                    div()
                        .id("reference-start")
                        .role(Role::Slider)
                        .test_support()
                        .aria_label(title)
                        .aria_value(position)
                        .flex_1()
                        .min_w_0()
                        .bg(p.well)
                        .track_focus(&state.start_focus)
                        .key_context(START)
                        .on_action(cx.listener(move |app, _: &StartEarlier, w, cx| {
                            app.move_reference_start(step(-1), w, cx)
                        }))
                        .on_action(cx.listener(move |app, _: &StartLater, w, cx| {
                            app.move_reference_start(step(1), w, cx)
                        }))
                        .on_action(cx.listener(move |app, _: &StartMuchEarlier, w, cx| {
                            app.move_reference_start(step(-10), w, cx)
                        }))
                        .on_action(cx.listener(move |app, _: &StartMuchLater, w, cx| {
                            app.move_reference_start(step(10), w, cx)
                        }))
                        .on_action(cx.listener(|app, _: &First, w, cx| {
                            app.move_reference_start(|_| Time::ZERO, w, cx)
                        }))
                        .on_action(cx.listener(|app, _: &Last, w, cx| {
                            app.move_reference_start(|_| Time::from_ticks(u64::MAX), w, cx)
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|app, event: &MouseDownEvent, window, cx| {
                                app.point_reference_start(event.position.x, window, cx)
                            }),
                        )
                        .child(
                            canvas(
                                move |bounds, _, _| measured_bounds.set(bounds),
                                move |bounds, _, window, _| {
                                    paint_loudness(
                                        bounds,
                                        &whole,
                                        seconds,
                                        Some(fraction),
                                        p,
                                        window,
                                    );
                                    paint_focus(bounds, &focus, p, window);
                                },
                            )
                            .size_full(),
                        ),
                ),
            )
    }
}

/// Scrolls to the section it covers when the keyboard moves the focus into it.
pub(crate) fn reveal_focused(
    focus: &FocusHandle,
    revealed: &Rc<Cell<bool>>,
    scroll: &ScrollHandle,
) -> impl IntoElement + use<> {
    let (focus, revealed, scroll) = (focus.clone(), Rc::clone(revealed), scroll.clone());
    canvas(
        |_, _, _| {},
        move |section, _, window, cx| {
            let focused = focus.contains_focused(window, cx);
            if revealed.replace(focused) || !focused || !window.last_input_was_keyboard() {
                return;
            }
            // The next layout uses the offset, so it changes after this paint.
            window.defer(cx, move |window, cx| {
                if !focus.contains_focused(window, cx) {
                    return;
                }
                let view = scroll.bounds();
                let above = section.top() - view.top();
                let below = section.bottom() - view.bottom();
                let mut offset = scroll.offset();
                offset.y -= below.max(px(0.)).min(above);
                scroll.set_offset(offset);
                window.refresh();
            });
        },
    )
    .absolute()
    .inset_0()
}

/// The values of the mix beside those of the reference. Without the latter it is being measured.
fn reference_table(
    mix: &MixMeasurement,
    reference: Option<&MixMeasurement>,
    p: Palette,
    locale: Locale,
) -> Div {
    type Read = fn(&MixMeasurement) -> Option<String>;
    let rows: [(&str, Message, Read); 5] = [
        ("reference-integrated", m::INTEGRATED, |mix| {
            with_unit(mix.integrated_lufs, "LUFS")
        }),
        ("reference-short-term", m::SHORT_TERM, |mix| {
            with_unit(mix.loudest.map(|spot| spot.value), "LUFS")
        }),
        ("reference-true-peak", m::TRUE_PEAK, |mix| {
            with_unit(mix.true_peak.map(|spot| spot.value), "dBTP")
        }),
        ("reference-crest", m::CREST, |mix| {
            with_unit(mix.crest_db, "dB")
        }),
        ("reference-width", m::WIDTH, |mix| {
            mix.width_percent.map(percent)
        }),
    ];
    let column_title = |title: Message| {
        div()
            .flex_none()
            .w(unit(VALUE_WIDTH))
            .text_right()
            .truncate()
            .child(title.in_locale(locale))
    };
    let number = |value: Option<String>| {
        div()
            .flex_none()
            .w(unit(VALUE_WIDTH))
            .text_right()
            .font_family(MONO)
            .child(value.unwrap_or_else(|| "—".into()))
    };
    let unknown = m::NOT_MEASURABLE.in_locale(locale);
    let pending = if reference.is_some() {
        unknown
    } else {
        r::MEASURING.in_locale(locale)
    };
    column()
        .child(
            row()
                .h_6()
                .gap_2()
                .text_color(p.secondary)
                .child(div().flex_1())
                .child(column_title(r::MIX))
                .child(column_title(r::REFERENCE)),
        )
        .children(rows.map(|(id, name, read)| {
            let name = name.in_locale(locale);
            let (mix, reference) = (read(mix), reference.and_then(read));
            let label = r::row(
                locale,
                name,
                mix.as_deref().unwrap_or(unknown),
                reference.as_deref().unwrap_or(pending),
            );
            row()
                .id(id)
                .role(Role::Label)
                .test_support()
                .aria_label(label)
                .h_6()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(p.secondary)
                        .child(name),
                )
                .child(number(mix))
                .child(number(reference))
        }))
}

/// How much more of its energy the mix has in each octave than the reference. Each side is
/// relative to its own sum, so their loudness does not count.
fn reference_balance(
    mix: &MixMeasurement,
    reference: Option<&MixMeasurement>,
    p: Palette,
    locale: Locale,
) -> Div {
    let title = r::BALANCE.in_locale(locale);
    let help = r::BALANCE_HELP.in_locale(locale);
    let pending = if reference.is_some() {
        m::NOT_MEASURABLE
    } else {
        r::MEASURING
    };
    let octave = |measured: &MixMeasurement, ix: usize| {
        let db = measured.octaves_db.map(|levels| f64::from(levels[ix]));
        db.filter(|db| db.is_finite())
    };
    column()
        .flex_none()
        .gap_1()
        .child(
            heading(title)
                .id("reference-balance-title")
                .tooltip(move |window, cx| Tooltip::new(help).build(window, cx)),
        )
        .child(
            row()
                .id("reference-balance")
                .role(Role::Group)
                .test_support()
                .aria_label(title)
                .aria_description(help)
                .gap_1()
                .children(OCTAVE_MARKS.into_iter().enumerate().map(|(ix, mark)| {
                    let sides =
                        octave(mix, ix).zip(reference.and_then(|reference| octave(reference, ix)));
                    let value = sides
                        .and_then(|(mix, reference)| {
                            Some(r::octave(
                                locale,
                                &signed(mix - reference)?,
                                &with_unit(Some(mix), "dB")?,
                                &with_unit(Some(reference), "dB")?,
                            ))
                        })
                        .unwrap_or_else(|| pending.in_locale(locale).into());
                    let value = SharedString::from(value);
                    let difference = sides.map_or(0., |(mix, reference)| mix - reference);
                    let height = (difference.abs() / BALANCE_DB).min(1.) as f32 / 2.;
                    let half = relative(0.5);
                    column()
                        .id(("reference-octave", ix))
                        .role(Role::Meter)
                        .test_support()
                        .aria_label(octave_name(OCTAVES_HZ[ix]))
                        .aria_value(value.clone())
                        .tooltip(move |window, cx| Tooltip::new(value.clone()).build(window, cx))
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .relative()
                                .h(unit(OCTAVES_HEIGHT))
                                .bg(p.well)
                                .child(
                                    div()
                                        .absolute()
                                        .w_full()
                                        .h(relative(height))
                                        .bg(p.secondary)
                                        .map(|bar| {
                                            if difference < 0. {
                                                bar.top(half)
                                            } else {
                                                bar.bottom(half)
                                            }
                                        }),
                                )
                                .child(div().absolute().top(half).w_full().h(px(1.)).bg(p.outline)),
                        )
                        .child(octave_mark(mark, p))
                })),
        )
}

#[cfg(test)]
mod tests {
    use super::signed;

    #[test]
    fn differences_always_have_a_sign() {
        assert_eq!(signed(3.04).as_deref(), Some("+3.0"));
        assert_eq!(signed(-0.04).as_deref(), Some("+0.0"));
        assert_eq!(signed(-3.).as_deref(), Some("−3.0"));
        assert_eq!(signed(f64::NAN), None);
    }
}
