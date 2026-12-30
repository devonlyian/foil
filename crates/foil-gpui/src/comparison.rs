use gpui_kit::{
    assets::IconName,
    base::{InteractiveElementExt as _, TestSupportExt},
    component::{
        Disableable, Selectable, Sizable, button::ButtonVariants, checkbox::Checkbox,
        scroll::ScrollableElement,
    },
    prelude::*,
    *,
};

use crate::{
    arrange::{FoilApp, button, column, row, text_input},
    layout::{Layout, Side},
    messages::{self, comparison as m},
    theme::{BODY_SIZE, KOREAN, MONO, Palette, palette, unit},
    timeline::{AxisScale, TimeAxis},
};

use foil_project::{
    review::{PROPOSAL_BRANCH, Preview, REQUEST, ReviewState, Row, Status},
    session::{Automation, ChangeId, Command, RANGE},
    time::TempoMap,
};

mod audition;
mod filter;
mod graph;
mod merge;
mod music;
pub(crate) mod music_copy;
pub(crate) use music_copy::CATALOG as CHANGES_CATALOG;
mod passage;
mod restore;
mod versions;

pub(crate) use music::{ComparisonInput, change_clip, mark_label, music_id};

const CONTEXT: &str = "FoilComparison";

actions!(foil_comparison, [PageUp, PageDown]);

pub(crate) fn bind_keys(cx: &mut App) {
    versions::bind_keys(cx);
    cx.bind_keys([
        // Keep native press/release activation for focused checkboxes and buttons.
        KeyBinding::new("space", NoAction, Some(CONTEXT)),
        KeyBinding::new("pageup", PageUp, Some(CONTEXT)),
        KeyBinding::new("pagedown", PageDown, Some(CONTEXT)),
    ]);
}

pub(crate) struct Comparison {
    assistant_scroll: ScrollHandle,
    history_scroll: ScrollHandle,
    details: bool,
    versions: versions::VersionHistory,
    music: Option<music::MusicComparison>,
    filter: filter::ChangeFilter,
    audition: audition::AuditionState,
    range: Option<std::ops::Range<foil_project::time::Time>>,
    music_focus: FocusHandle,
    music_scroll: ScrollHandle,
    locating_music: bool,
    pub(crate) music_location: Option<crate::arrange::MusicLocation>,
}

impl Comparison {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        Self {
            assistant_scroll: ScrollHandle::new(),
            history_scroll: ScrollHandle::new(),
            details: false,
            versions: versions::VersionHistory::new(window, cx),
            music: None,
            filter: filter::ChangeFilter::new(window, cx),
            audition: audition::AuditionState::default(),
            range: None,
            music_focus: cx.focus_handle(),
            music_scroll: ScrollHandle::new(),
            locating_music: false,
            music_location: None,
        }
    }

    fn scroll(&self, history: bool) -> &ScrollHandle {
        if history {
            &self.history_scroll
        } else {
            &self.assistant_scroll
        }
    }

    fn page(&self, history: bool, direction: f32) -> bool {
        let scroll = self.scroll(history);
        let offset = scroll.offset();
        let next = (offset.y - scroll.bounds().size.height * direction)
            .clamp(-scroll.max_offset().y, Pixels::ZERO);
        if offset.y == next {
            return false;
        }
        scroll.set_offset(point(offset.x, next));
        true
    }
}

impl FoilApp {
    pub(crate) fn comparison(
        &self,
        l: Layout,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let review = self.session.review(self.transport.beat);
        let history = self.panels.side == Some(Side::History);
        if history && !self.session.is_demo() {
            return if self.music_history_open() {
                self.music_history(p, cx).into_any_element()
            } else {
                self.version_history(p, cx).into_any_element()
            };
        }
        let scroll = self.comparison.scroll(history);
        let inset = unit(if l.right > 0. && l.right < 320. {
            8.
        } else {
            12.
        });
        let content = column()
            .min_w_0()
            .w_full()
            .flex_none()
            .px(inset)
            .py_2()
            .gap_1()
            .when(history, |d| d.child(self.project_history(p, cx)))
            .when(review.is_none() && !history, |d| {
                d.child(status_label(
                    "no-proposal",
                    m::NO_PROPOSAL.text(cx),
                    p.secondary,
                ))
            })
            .when_some(review, |content, review| {
                content
                    .child(
                        column()
                            .gap_1()
                            .child(
                                row()
                                    .justify_between()
                                    .child(heading(m::PROPOSAL.text(cx)))
                                    .child(muted(m::SCOPE.text(cx), p)),
                            )
                            .child(
                                div()
                                    .font_family(KOREAN)
                                    .text_size(BODY_SIZE)
                                    .child(REQUEST),
                            )
                            .child(
                                div()
                                    .font_family(MONO)
                                    .text_color(p.secondary)
                                    .child(m::branch(PROPOSAL_BRANCH)),
                            ),
                    )
                    .child(self.audition(review, p, cx))
                    .child(
                        column()
                            .child(diff_header(p, cx))
                            .children(review.rows.map(|row| self.diff_row(row, p, cx))),
                    )
                    .when(
                        review
                            .rows
                            .iter()
                            .any(|row| row.status != Status::Discarded),
                        |d| {
                            d.when_some(self.session.review(RANGE.end), |d, at_end| {
                                let [vocal, piano] = at_end.rows;
                                d.child(plot(
                                    review,
                                    [vocal.current_db, piano.current_db],
                                    self.transport.beat,
                                    self.session.tempo(),
                                    p,
                                    cx,
                                ))
                            })
                        },
                    )
                    .child(self.proposal_details(p, cx))
                    .when(!history, |d| {
                        d.child(
                            column().gap_1().child(
                                text_input(&self.draft, cx)
                                    .xsmall()
                                    .id("draft")
                                    .bg(p.control)
                                    .accessibility_id("draft")
                                    .aria_label(m::FOLLOW_UP.text(cx)),
                            ),
                        )
                    })
            });

        column()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .key_context(CONTEXT)
            .on_action(cx.listener(move |app, _: &PageUp, _, cx| {
                if app.comparison.page(history, -1.) {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(move |app, _: &PageDown, _, cx| {
                if app.comparison.page(history, 1.) {
                    cx.notify();
                }
            }))
            .child(
                column()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        column()
                            .id("comparison-scroll")
                            .lock_scroll_axis()
                            .test_support()
                            .flex_1()
                            .min_h_0()
                            .track_scroll(scroll)
                            .overflow_y_scroll()
                            .child(content),
                    )
                    .vertical_scrollbar(scroll),
            )
            .when_some(review, |d, review| {
                d.child(self.review_decisions(review, p, cx).px(inset))
            })
            .into_any_element()
    }

    fn audition(&self, review: ReviewState, p: Palette, cx: &mut Context<Self>) -> Div {
        let [vocal, piano] = review.rows;
        column()
            .gap_1()
            .child(
                row()
                    .gap_1()
                    .child(
                        button("before", m::A_BEFORE.text(cx))
                            .outline()
                            .px_2()
                            .selected(!review.preview)
                            .on_click(cx.listener(|app, _, _, cx| {
                                if app
                                    .session
                                    .review(app.transport.beat)
                                    .is_some_and(|review| review.preview)
                                {
                                    app.session.set_preview(false);
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        button("preview", m::B_PREVIEW.text(cx))
                            .outline()
                            .px_2()
                            .selected(review.preview)
                            .on_click(cx.listener(|app, _, _, cx| {
                                if app
                                    .session
                                    .review(app.transport.beat)
                                    .is_some_and(|review| !review.preview)
                                {
                                    app.session.set_preview(true);
                                    cx.notify();
                                }
                            })),
                    )
                    .when(review.pending != 0, |d| {
                        let count = SharedString::from(m::selection(
                            crate::messages::Locale::get(cx),
                            review.selected,
                            review.pending,
                        ));
                        d.child(
                            div()
                                .id("selection-count")
                                .test_support()
                                .role(Role::Label)
                                .aria_label(count.clone())
                                .flex_1()
                                .min_w_0()
                                .text_right()
                                .text_color(p.secondary)
                                .child(count),
                        )
                    }),
            )
            .when(review.pending != 0, |d| {
                d.child(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .children(
                            m::phase(crate::messages::Locale::get(cx), review.phase).map(|phase| {
                                status_label(
                                    "preview-status",
                                    phase,
                                    if review.phase == Preview::Active {
                                        p.ink
                                    } else {
                                        p.secondary
                                    },
                                )
                            }),
                        )
                        .children(
                            m::included(
                                crate::messages::Locale::get(cx),
                                vocal.included,
                                piano.included,
                            )
                            .map(|included| {
                                status_label("preview-included", included, p.secondary)
                            }),
                        ),
                )
            })
    }

    fn diff_row(&self, r: Row, p: Palette, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = r.id;
        let pending = r.status == Status::Pending;
        let located = self.located == Some(id);
        let label = m::parameter(id);
        let next_value = if r.status == Status::Applied {
            r.working_db
        } else {
            r.proposed.db
        };
        let active_color = if r.active { p.ink } else { p.text };
        let state = if located {
            p.selected
        } else if pending && r.checked {
            p.control
        } else {
            p.panel
        };
        let dial = |content| value_cell(content).font_family(MONO);

        column()
            .id(row_id("change", id))
            .rounded_sm()
            .px_1()
            .py_1()
            .bg(state)
            .border_t_1()
            .border_color(p.hairline)
            .child(
                row()
                    .gap_1()
                    .child(
                        Checkbox::new(row_id("check", id))
                            .accessibility_id(row_id("check", id))
                            .accessibility_label(m::include(crate::messages::Locale::get(cx), id))
                            .checked(pending && r.checked)
                            .disabled(!pending)
                            .xsmall()
                            .size_6()
                            .items_center()
                            .justify_center()
                            .flex_none()
                            .on_change(cx.listener(move |app, checked, _, cx| {
                                app.session.set_checked(id, *checked);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_weight(FontWeight::MEDIUM)
                            .child(label),
                    )
                    .child(dial(m::db(r.expected_db)).text_color(p.secondary))
                    .child(
                        dial(m::db(next_value))
                            .text_color(active_color)
                            .when(r.active, |d| d.font_weight(FontWeight::SEMIBOLD)),
                    ),
            )
            .child(
                row()
                    .ml_7()
                    .gap_1()
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .child(
                                row()
                                    .flex_wrap()
                                    .gap_x_1()
                                    .child(muted(messages::mixer::eq_band(r), p))
                                    .child(
                                        div()
                                            .text_color(if r.active { p.ink } else { p.secondary })
                                            .child(m::row_state(
                                                crate::messages::Locale::get(cx),
                                                r,
                                            )),
                                    ),
                            )
                            .when(r.status != Status::Discarded && r.block.is_none(), |d| {
                                let delta = r.active.then_some(r.current_db - r.working_db);
                                d.child(
                                    div()
                                        .text_color(if r.active { p.ink } else { p.secondary })
                                        .child(m::playhead(
                                            crate::messages::Locale::get(cx),
                                            r.current_db,
                                            delta,
                                        )),
                                )
                            }),
                    )
                    .when(r.status != Status::Discarded, |d| {
                        d.child(
                            button(row_id("locate", id), m::LOCATE.text(cx))
                                .accessibility_label(m::locate(
                                    crate::messages::Locale::get(cx),
                                    id,
                                ))
                                .selected(located)
                                .on_click(cx.listener(move |app, _, w, cx| app.locate(id, w, cx))),
                        )
                    }),
            )
            .when_some(r.block, |d, block| {
                let message =
                    SharedString::from(m::block(crate::messages::Locale::get(cx), r, block));
                d.child(
                    status_label(row_id("blocked", id), message, p.text)
                        .ml_7()
                        .mt_1(),
                )
            })
    }

    fn review_decisions(&self, review: ReviewState, p: Palette, cx: &mut Context<Self>) -> Div {
        let pending = review.pending > 0;
        let mut footer = column()
            .flex_none()
            .gap_1()
            .py_2()
            .border_t_1()
            .border_color(p.hairline);
        if pending && !review.can_apply {
            let hint = if review.selected == 0 {
                m::SELECT_TO_APPLY.text(cx)
            } else {
                m::RESTORE_OR_UNCHECK.text(cx)
            };
            footer = footer.child(muted(hint, p));
        }
        footer.child(
            row()
                .flex_wrap()
                .gap_1()
                .when(pending, |d| {
                    d.child(
                        button("apply-selected", m::APPLY_SELECTED.text(cx))
                            .primary()
                            .px_2()
                            .disabled(!review.can_apply)
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.execute(Command::ApplySelected, window, cx)
                            })),
                    )
                    .child(
                        button("discard", m::DISCARD.text(cx))
                            .outline()
                            .px_2()
                            .tooltip(m::DISCARD_HINT.text(cx))
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.execute(Command::Discard, window, cx)
                            })),
                    )
                })
                .when(!pending, |d| {
                    let applied = review
                        .rows
                        .iter()
                        .filter(|r| r.status == Status::Applied)
                        .count();
                    d.child(status_label(
                        "comparison-result",
                        m::result(
                            crate::messages::Locale::get(cx),
                            applied,
                            review.rows.len() - applied,
                        ),
                        p.text,
                    ))
                })
                .when(self.located.is_some(), |d| {
                    d.child(div().flex_1()).child(
                        button("close-comparison", m::CLOSE_COMPARISON.text(cx))
                            .on_click(cx.listener(|app, _, w, cx| app.close_comparison(w, cx))),
                    )
                }),
        )
    }

    fn proposal_details(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        column()
            .child(
                button("proposal-details", m::DETAILS.text(cx))
                    .icon(if self.comparison.details {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .aria_expanded(self.comparison.details)
                    .justify_start()
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.comparison.details = !app.comparison.details;
                        cx.notify();
                    })),
            )
            .when(self.comparison.details, |d| {
                d.child(
                    column().gap_1().px_1().py_1().children(
                        [
                            m::HYPOTHESIS.text(cx),
                            m::UNLOCKED.text(cx),
                            m::PERMISSION.text(cx),
                            m::NO_ANALYSIS.text(cx),
                        ]
                        .map(|text| muted(text, p)),
                    ),
                )
            })
    }

    fn project_history(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let history = self.session.history();
        let past = history.past();
        let future = history.future();
        column()
            .border_t_1()
            .border_color(p.hairline)
            .pt_2()
            .gap_1()
            .child(
                row()
                    .gap_1()
                    .child(heading(m::EDIT_HISTORY.text(cx)).flex_1())
                    .child(
                        button("history-undo", messages::UNDO.text(cx))
                            .outline()
                            .disabled(past.is_empty() || self.version_pending())
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.execute(Command::Undo, window, cx)
                            })),
                    )
                    .child(
                        button("history-redo", messages::REDO.text(cx))
                            .outline()
                            .disabled(future.is_empty() || self.version_pending())
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.execute(Command::Redo, window, cx)
                            })),
                    ),
            )
            .when(past.is_empty() && future.is_empty(), |d| {
                d.child(muted(m::HISTORY_EMPTY.text(cx), p))
            })
            .children(past.iter().enumerate().map(|(ix, edit)| {
                history_entry(
                    messages::history::description(
                        crate::messages::Locale::get(cx),
                        &self.session,
                        edit,
                    ),
                    (ix + 1 == past.len()).then_some(m::NEXT_UNDO.text(cx)),
                    p,
                )
            }))
            .children(future.iter().enumerate().map(|(ix, edit)| {
                history_entry(
                    messages::history::description(
                        crate::messages::Locale::get(cx),
                        &self.session,
                        edit,
                    ),
                    Some(if ix == 0 {
                        m::NEXT_REDO.text(cx)
                    } else {
                        m::UNDONE.text(cx)
                    }),
                    p,
                )
                .text_color(p.secondary)
            }))
    }
}

fn row_id(prefix: &str, id: ChangeId) -> SharedString {
    format!("{prefix}-{id:?}").into()
}

fn heading(text: &'static str) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(text)
}

fn muted(text: impl Into<SharedString>, p: Palette) -> Div {
    div().text_color(p.secondary).child(text.into())
}

fn status_label(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    color: Hsla,
) -> impl IntoElement + Styled {
    let text = text.into();
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(text.clone())
        .text_color(color)
        .child(text)
}

fn history_entry(text: String, marker: Option<&'static str>, p: Palette) -> Div {
    row()
        .items_start()
        .gap_2()
        .py_1()
        .border_t_1()
        .border_color(p.hairline)
        .child(div().flex_1().min_w_0().child(text))
        .children(marker.map(|marker| muted(marker, p).flex_none()))
}

const DIFF_VALUE_WIDTH: f32 = 72.;

fn value_cell(text: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .w(unit(DIFF_VALUE_WIDTH))
        .text_right()
        .child(text.into())
}

fn diff_header(p: Palette, cx: &App) -> Div {
    row()
        .gap_1()
        .px_1()
        .pb_1()
        .text_color(p.secondary)
        .child(div().pl_7().flex_1().min_w_0().child(m::PARAMETER.text(cx)))
        .child(value_cell(m::BEFORE_VALUE.text(cx)))
        .child(value_cell(m::PROPOSED_VALUE.text(cx)))
}

const PLOT_FIRST_BEAT: f64 = RANGE.start - 4.;
const PLOT_SPAN: f64 = RANGE.end + 4. - PLOT_FIRST_BEAT;
const PLOT_HEIGHT: f32 = 80.;
const GAIN_ZERO: f32 = 8.;
const UNITS_PER_DB: f32 = 32.;
const GAIN_TICKS: [(f32, &str); 3] = [(0., "0"), (-1., "−1"), (-2., "−2")];

fn plot_y(db: f32) -> f32 {
    GAIN_ZERO - db * UNITS_PER_DB
}

fn plot(
    review: ReviewState,
    resume: [f32; 2],
    beat: f64,
    tempo: &TempoMap,
    p: Palette,
    cx: &App,
) -> impl IntoElement {
    let axis = TimeAxis::new(PLOT_FIRST_BEAT, PLOT_SPAN, 1., tempo, AxisScale::Beats);
    let tempo = tempo.clone();
    let time_label = |start, label| {
        div()
            .absolute()
            .left(relative(axis.x(start) - 1. / 6.))
            .w(relative(1. / 3.))
            .text_center()
            .child(label)
    };
    let ticks = div()
        .flex_none()
        .w_6()
        .h_full()
        .relative()
        .text_right()
        .children(GAIN_TICKS.map(|(db, text)| {
            div()
                .absolute()
                .right_0()
                .top(unit(plot_y(db) - 8.))
                .child(text)
        }));
    column()
        .id("comparison-plot")
        .test_support()
        .gap_1()
        .child(heading(m::GRAPH.text(cx)))
        .child(
            row()
                .h(unit(PLOT_HEIGHT))
                .gap_1()
                .font_family(MONO)
                .text_color(p.secondary)
                .child(ticks)
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            paint_plot(bounds, review.rows, resume, beat, &tempo, p, window);
                        },
                    )
                    .flex_1()
                    .h_full(),
                ),
        )
        .child(
            div()
                .ml_7()
                .h_4()
                .relative()
                .font_family(MONO)
                .text_color(p.secondary)
                .child(time_label(RANGE.start, m::RANGE_START.text(cx)))
                .child(time_label(RANGE.end, m::RANGE_END.text(cx))),
        )
        .child(
            row()
                .gap_2()
                .flex_wrap()
                .children(
                    review
                        .rows
                        .into_iter()
                        .filter(|r| r.curve.is_some())
                        .map(|r| {
                            let style = Stroke::new(r);
                            row()
                                .gap_1()
                                .child(
                                    canvas(
                                        |_, _, _| {},
                                        move |bounds, _, window, _| {
                                            let zoom = window.rem_size() / 16.;
                                            let width = bounds.size.width / zoom;
                                            stroke(
                                                window,
                                                bounds.origin,
                                                zoom,
                                                point(0., 4.),
                                                point(width, 4.),
                                                style,
                                                style.color(p),
                                            );
                                            if style.square {
                                                plot_square(
                                                    window,
                                                    bounds.origin,
                                                    zoom,
                                                    point(width / 2., 4.),
                                                    style.color(p),
                                                );
                                            }
                                        },
                                    )
                                    .w_5()
                                    .h_2(),
                                )
                                .child(div().text_color(style.color(p)).child(m::parameter(r.id)))
                        }),
                )
                .when(
                    review.rows.iter().any(|r| {
                        r.status != Status::Discarded && r.block.is_none() && r.curve.is_none()
                    }),
                    |d| d.child(muted(m::WORKING_BASELINE.text(cx), p)),
                ),
        )
        .child(muted(
            m::resumes(crate::messages::Locale::get(cx), resume[0], resume[1]),
            p,
        ))
}

#[derive(Clone, Copy)]
struct Stroke {
    pattern: Option<(f32, f32)>,
    thickness: f32,
    square: bool,
    active: bool,
}

impl Stroke {
    fn new(row: Row) -> Self {
        let piano = row.id == ChangeId::PianoEq;
        let stored = !row.included;
        Self {
            pattern: if stored {
                None
            } else if piano {
                Some((2., 3.))
            } else {
                Some((7., 4.))
            },
            thickness: 1.5,
            square: piano && stored,
            active: row.active,
        }
    }

    fn color(self, p: Palette) -> Hsla {
        if self.active { p.ink } else { p.secondary }
    }
}

fn plot_points(axis: &TimeAxis, curve: Automation, resume: f32) -> [Point<f32>; 6] {
    let start = axis.x(curve.start);
    let end = axis.x(curve.end);
    let base_y = plot_y(resume);
    let range_y = plot_y(curve.db);
    [
        point(0., base_y),
        point(start, base_y),
        point(start, range_y),
        point(end, range_y),
        point(end, base_y),
        point(axis.x(PLOT_FIRST_BEAT + PLOT_SPAN), base_y),
    ]
}

fn paint_plot(
    bounds: Bounds<Pixels>,
    rows: [Row; 2],
    resume: [f32; 2],
    beat: f64,
    tempo: &TempoMap,
    p: Palette,
    window: &mut Window,
) {
    let zoom = window.rem_size() / 16.;
    let width = bounds.size.width / zoom;
    let axis = TimeAxis::new(PLOT_FIRST_BEAT, PLOT_SPAN, width, tempo, AxisScale::Beats);
    let start = axis.x(RANGE.start);
    let end = axis.x(RANGE.end);
    let origin = bounds.origin;
    let mut rect =
        |x, y, w, h, color| plot_rect(window, origin, zoom, point(x, y), size(w, h), color);
    rect(start, 0., end - start, PLOT_HEIGHT, p.control);
    for (db, _) in GAIN_TICKS {
        rect(0., plot_y(db), width, 1., p.hairline);
    }
    for x in [start, end] {
        rect(x, 0., 1., PLOT_HEIGHT, p.outline);
    }
    if (PLOT_FIRST_BEAT..PLOT_FIRST_BEAT + PLOT_SPAN).contains(&beat) {
        rect(axis.x(beat), 0., 1., PLOT_HEIGHT, p.faint);
    }
    // Paint applied curves first so an active preview is not obscured where
    // the two bands meet the working baseline.
    for active in [false, true] {
        for (row, resume) in rows.into_iter().zip(resume) {
            if row.active != active {
                continue;
            }
            let Some(curve) = row.curve else { continue };
            let style = Stroke::new(row);
            let points = plot_points(&axis, curve, resume);
            for (ix, pair) in points.windows(2).enumerate() {
                let color = if (1..=3).contains(&ix) {
                    style.color(p)
                } else {
                    p.secondary
                };
                stroke(window, origin, zoom, pair[0], pair[1], style, color);
            }
            if style.square {
                let center = point((points[2].x + points[3].x) / 2., points[2].y);
                plot_square(window, origin, zoom, center, style.color(p));
            }
        }
    }
}

fn stroke(
    window: &mut Window,
    origin: Point<Pixels>,
    zoom: Pixels,
    a: Point<f32>,
    b: Point<f32>,
    style: Stroke,
    color: Hsla,
) {
    let horizontal = a.y == b.y;
    let (start, end, fixed) = if horizontal {
        (a.x.min(b.x), a.x.max(b.x), a.y)
    } else {
        (a.y.min(b.y), a.y.max(b.y), a.x)
    };
    let thickness = style.thickness;
    let (mark, gap) = style.pattern.unwrap_or((end - start, 0.));
    let mut at = start;
    while at < end {
        let length = mark.min(end - at);
        if horizontal {
            plot_rect(
                window,
                origin,
                zoom,
                point(at, fixed - thickness / 2.),
                size(length, thickness),
                color,
            );
        } else {
            plot_rect(
                window,
                origin,
                zoom,
                point(fixed - thickness / 2., at),
                size(thickness, length),
                color,
            );
        }
        at += mark + gap;
    }
}

fn plot_square(
    window: &mut Window,
    origin: Point<Pixels>,
    zoom: Pixels,
    center: Point<f32>,
    color: Hsla,
) {
    plot_rect(
        window,
        origin,
        zoom,
        center - point(2., 2.),
        size(4., 4.),
        color,
    );
}

fn plot_rect(
    window: &mut Window,
    origin: Point<Pixels>,
    zoom: Pixels,
    at: Point<f32>,
    extent: Size<f32>,
    color: Hsla,
) {
    window.paint_quad(fill(
        Bounds::new(
            origin + point(zoom * at.x, zoom * at.y),
            size(zoom * extent.width, zoom * extent.height),
        ),
        color,
    ));
}

#[cfg(test)]
mod tests {
    use super::{
        AxisScale, ChangeId, PLOT_FIRST_BEAT, PLOT_SPAN, TempoMap, TimeAxis, plot_points, plot_y,
        point,
    };
    use foil_project::session::Session;

    #[test]
    fn plot_gains_share_one_linear_axis_with_the_grid() {
        let mut session = Session::demo();
        session.set_checked(ChangeId::PianoEq, true);
        let rows = session.review(18.).expect("demo review").rows;
        let axis = TimeAxis::new(
            PLOT_FIRST_BEAT,
            PLOT_SPAN,
            240.,
            &TempoMap::demo(),
            AxisScale::Beats,
        );
        for (row, offset) in rows.into_iter().zip([48., 64.]) {
            let points = plot_points(&axis, row.curve.unwrap(), 0.);
            assert_eq!(
                points,
                [
                    point(0., plot_y(0.)),
                    point(40., plot_y(0.)),
                    point(40., plot_y(0.) + offset),
                    point(200., plot_y(0.) + offset),
                    point(200., plot_y(0.)),
                    point(240., plot_y(0.)),
                ]
            );
        }
    }

    #[test]
    fn plot_uses_the_return_value_at_the_end_boundary() {
        let session = Session::demo();
        let curve = session.review(18.).expect("demo review").rows[0]
            .curve
            .unwrap();
        let axis = TimeAxis::new(
            PLOT_FIRST_BEAT,
            PLOT_SPAN,
            300.,
            &TempoMap::demo(),
            AxisScale::Beats,
        );
        let points = plot_points(&axis, curve, -0.5);
        assert_eq!(points[3], point(250., 56.));
        assert_eq!(points[4], point(250., 24.));
        assert_eq!(points[5], point(300., 24.));
    }
}
