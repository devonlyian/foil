use std::collections::BTreeSet;

use foil_ai::{
    coordinator::{Charge, State},
    tools::{PermissionMode, ReplyKind},
};
use foil_project::{
    review::proposal::{GroupStatus, last_onset_notes},
    session::ChannelId,
    time::Time,
};
use gpui_kit::{
    base::TestSupportExt,
    component::{
        ActiveTheme, Disableable, Selectable, Sizable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::Textarea,
        menu::{DropdownMenu, PopupMenuItem},
        scroll::ScrollableElement,
        text::{MarkdownExtensions, TextView, TextViewStyle},
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};

use super::{
    COMPOSE_CONTEXT, Publishing, SubmitPrompt, continuation,
    review::PendingReview,
    scope::{Target, music_at, replaceable_tempo, target_allowed},
};
use crate::{
    arrange::{FoilApp, button, column, row, text_input},
    comparison::mark_label,
    editor::piano::pitch_name,
    messages::{self, Locale, Message, assistant as m},
    output::choice_button,
    theme::{BROWSER_TITLE_SIZE, Palette, VALUE_SIZE, palette},
};

pub(super) fn caption(text: impl Into<SharedString>, p: Palette) -> Div {
    div()
        .min_w_0()
        .text_xs()
        .text_color(p.secondary)
        .child(text.into())
}

/// Ends lines with a hard break: Markdown would join lines that a model only wrapped. Fenced
/// code stays as written, because spaces after a `\` break a copied command.
pub(super) fn markdown_lines(text: &str) -> SharedString {
    let mut out = String::with_capacity(text.len());
    let mut fence = None;
    for line in text.lines() {
        let code = fence.is_some();
        fence = match fence {
            // A block can start on the line of its list item.
            None => fence_run(line, " \t>-*+.)0123456789")
                .filter(|&(mark, _, info)| mark == '~' || !info.contains('`'))
                .map(|(mark, len, _)| (mark, len)),
            Some((mark, len)) => fence.filter(|_| {
                !fence_run(line, " \t>").is_some_and(|(end, end_len, rest)| {
                    end == mark && end_len >= len && rest.trim().is_empty()
                })
            }),
        };
        out.push_str(line);
        out.push_str(if code || fence.is_some() {
            "\n"
        } else {
            "  \n"
        });
    }
    out.truncate(out.trim_end().len());
    out.into()
}

/// The code fence that starts `line` after `prefix` characters: its mark, length and the rest.
fn fence_run<'a>(line: &'a str, prefix: &str) -> Option<(char, usize, &'a str)> {
    let line = line.trim_start_matches(|c| prefix.contains(c));
    let mark = line
        .chars()
        .next()
        .filter(|mark| matches!(mark, '`' | '~'))?;
    let rest = line.trim_start_matches(mark);
    let len = line.len() - rest.len();
    (len >= 3).then_some((mark, len, rest))
}

fn is_web(url: &str) -> bool {
    url.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")
    })
}

/// Markdown from a model or another app. It can’t load anything by being shown, and only a
/// click on a web link leaves Foil.
fn explanation(id: impl Into<ElementId>, text: SharedString, cx: &App) -> impl IntoElement {
    let rem = cx.theme().font_size;
    let style = TextViewStyle::default().heading_font_size(move |level, _| {
        let size = if level <= 2 {
            BROWSER_TITLE_SIZE
        } else {
            VALUE_SIZE
        };
        size.to_pixels(rem)
    });
    div().id(id).test_support().min_w_0().child(
        TextView::markdown("markdown", text)
            .style(style)
            .markdown_extensions(MarkdownExtensions::default().raw_html(false))
            .image_source(|_| {
                ImageSource::from(|_: &mut Window, _: &mut App| {
                    Some(Err(ImageCacheError::Asset("images are not loaded".into())))
                })
            })
            .link(|link, _| is_web(&link.url).then(|| link.clone()))
            .link_tooltip(|url, window, cx| Tooltip::new(url.clone()).build(window, cx)),
    )
}

pub(super) fn status(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    p: Palette,
) -> impl IntoElement {
    let text = text.into();
    caption(text.clone(), p)
        .id(id)
        .role(Role::Status)
        .test_support()
        .aria_label(text)
}

fn command(id: impl Into<ElementId>, label: Message, cx: &App) -> Button {
    button(id, label.text(cx)).px_2().tab_stop(true)
}

fn action(id: impl Into<ElementId>, label: Message, cx: &App) -> Button {
    command(id, label, cx).outline()
}

fn field(
    id: &'static str,
    label: Message,
    state: &Entity<gpui_kit::component::input::InputState>,
    p: Palette,
    cx: &App,
) -> Div {
    column()
        .gap_1()
        .min_w_0()
        .child(caption(label.text(cx), p))
        .child(
            text_input(state, cx)
                .xsmall()
                .id(id)
                .aria_label(label.text(cx)),
        )
}

impl FoilApp {
    pub(crate) fn assistant_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.assistant;
        let p = palette(cx);
        let locale = Locale::get(cx);
        let external = state
            .review
            .as_ref()
            .is_some_and(|review| review.client().is_some());
        let working = if external && !state.busy() {
            State::Review
        } else {
            state.coordinator.state()
        };
        let run: SharedString = match state.publishing {
            Some(Publishing::Checkpoint) => m::WAIT_CHECKPOINT.text(cx).into(),
            Some(Publishing::Branch) => m::WAIT_BRANCH.text(cx).into(),
            None => state.coordinator.stream_progress().map_or_else(
                || m::state(working).text(cx).into(),
                |progress| m::stream_progress(locale, progress).into(),
            ),
        };
        let open_review = state.review.is_some() && !state.disclose;
        let mut body = column()
            .min_w_0()
            .w_full()
            .pl_3()
            // As wide as the scrollbar, so that it covers nothing.
            .pr_4()
            .py_3()
            .gap_2();
        if let Some(notice) = &state.notice {
            body = body.child(status("assistant-notice", notice.render(cx), p));
        }
        if let Some(review) = &state.review
            && open_review
        {
            let stale = review.stale(self.session.revision());
            body = body.child(self.assistant_results(p, cx));
            if stale {
                body = body.child(status("assistant-needs-review", m::STALE.text(cx), p));
                if review.conflict_current(self.session.revision()) {
                    body = body.child(self.assistant_conflicts(p, cx));
                }
            } else if self.assistant_owns_comparison() {
                body = body.child(self.music_audition_controls(p, cx)).child(
                    self.music_change_list(p, Some(Self::check_assistant_group), cx)
                        .h_48()
                        .flex_none(),
                );
            } else {
                body = body.child(
                    action("assistant-show-comparison", m::SHOW_COMPARISON, cx)
                        .disabled(self.assistant_recording_busy())
                        .on_click(
                            cx.listener(|app, _, _, cx| app.install_assistant_comparison(cx)),
                        ),
                );
            }
            // Below the controls, which stay in place when a measurement ends.
            if !stale {
                body = body.children(review.measured(p, cx));
            }
        }
        if open_review
            && let Some(review) = &state.review
            && !review.explanation().trim().is_empty()
        {
            let title = m::EXPLANATION.text(cx);
            body = body
                .child(
                    caption(title, p)
                        .id("assistant-review-explanation")
                        .role(Role::Heading)
                        .test_support()
                        .aria_label(title),
                )
                .child(explanation(
                    "assistant-review-text",
                    review.explanation().clone(),
                    cx,
                ));
        }
        if state.disclose {
            body = body.child(self.assistant_disclosure(p, cx));
        } else if !state.busy() {
            body = body.child(self.assistant_setup(p, cx));
        }
        if let Some(usage) = state.coordinator.usage() {
            body = body.child(status("assistant-usage", m::usage(locale, usage), p));
        }
        if let Some(request) = &state.request
            && !request.tools.is_empty()
        {
            body = body.child(status(
                "assistant-tools",
                request
                    .tools
                    .iter()
                    .map(|&tool| m::tool(tool).text(cx))
                    .collect::<Vec<_>>()
                    .join(" · "),
                p,
            ));
        }
        for (ix, exchange) in state.conversation.iter().enumerate().rev() {
            let reply = exchange
                .reply
                .as_ref()
                .filter(|reply| {
                    !reply.trim().is_empty()
                        && (!open_review
                            || state
                                .review
                                .as_ref()
                                .is_none_or(|review| *reply != review.explanation()))
                })
                .cloned();
            body = body.child(
                column()
                    .gap_1()
                    .child(caption(m::QUESTION.text(cx), p))
                    .child(exchange.request.clone())
                    .when_some(reply, |panel, reply| {
                        panel
                            .child(caption(m::EXPLANATION.text(cx), p))
                            .child(explanation(("assistant-reply", ix), reply, cx))
                    }),
            );
        }
        if continuation(state).is_some_and(|turn| turn.kind() == ReplyKind::Plan)
            && !state.busy()
            && !state.disclose
        {
            body = body
                .child(action("assistant-run-plan", m::RUN_PLAN, cx).on_click(
                    cx.listener(|app, _, window, cx| app.assistant_run_plan(window, cx)),
                ));
        }
        let scroll = &state.scroll;
        column()
            .id("assistant-panel")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(
                column()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("assistant-scroll")
                            .test_support()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(scroll)
                            .child(body),
                    )
                    .vertical_scrollbar(scroll),
            )
            .child(
                column()
                    .flex_none()
                    .border_t_1()
                    .border_color(p.hairline)
                    .p_2()
                    .gap_1()
                    .child(status("assistant-status", run, p))
                    .child(self.assistant_decisions(p, cx)),
            )
            .into_any_element()
    }

    fn assistant_setup(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let state = &self.assistant;
        let selected = state.mode;
        let mode_toolbar = row().flex_wrap().gap_1().children(
            [
                PermissionMode::Ask,
                PermissionMode::Review,
                PermissionMode::Plan,
                PermissionMode::Agent,
            ]
            .into_iter()
            .map(|mode| {
                action(("assistant-mode", mode as usize), m::mode(mode), cx)
                    .selected(selected == mode)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.assistant.mode = mode;
                        app.assistant.run_plan = false;
                        cx.notify();
                    }))
            }),
        );
        let locale = Locale::get(cx);
        let open = state.setup_open;
        let scope = &state.scope;
        let mut setup = column()
            .min_w_0()
            .gap_2()
            .child(status(
                "assistant-authority",
                m::authority(
                    locale,
                    self.session.versions().current().name(),
                    self.session.revision(),
                ),
                p,
            ))
            .child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .child(caption(m::MODE.text(cx), p))
                    .child(mode_toolbar),
            )
            .child(caption(m::permissions(state.mode).text(cx), p))
            .child(
                action("assistant-request-settings", m::REQUEST_SETTINGS, cx)
                    .selected(open)
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.assistant.setup_open = !app.assistant.setup_open;
                        cx.notify();
                    })),
            );
        if open {
            setup = setup.child(state.selector.clone());
            let follow = state
                .review
                .as_ref()
                .is_some_and(|review| review.can_follow(self.session.revision()))
                && state.mode == PermissionMode::Agent;
            if follow {
                setup = setup.child(
                    Checkbox::new("assistant-follow-up")
                        .checked(state.follow_up)
                        .label(m::FOLLOW.text(cx))
                        .on_click(cx.listener(|app, checked, _, cx| {
                            app.assistant.follow_up = *checked;
                            cx.notify();
                        })),
                );
            }
            if !follow || !state.follow_up {
                setup = setup.child(self.assistant_scope_controls(p, cx));
            }
            setup = setup.child(field("assistant-budget", m::USD, &scope.budget, p, cx));
            if continuation(state).is_some() && !state.run_plan {
                setup = setup.child(
                    Checkbox::new("assistant-continue")
                        .checked(state.continue_turn)
                        .label(m::CONTINUE.text(cx))
                        .on_click(cx.listener(|app, checked, _, cx| {
                            app.assistant.continue_turn = *checked;
                            cx.notify();
                        })),
                );
            }
            if matches!(state.coordinator.state(), State::Failed | State::Stopped)
                && state
                    .request
                    .as_ref()
                    .is_some_and(|request| request.ever_sent)
                && state.request_current()
            {
                setup = setup.child(
                    action("assistant-retry", m::RETRY, cx)
                        .on_click(cx.listener(|app, _, _, cx| app.assistant_repeat(cx))),
                );
            }
        }
        setup
    }

    fn assistant_scope_controls(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let state = &self.assistant;
        let scope = &state.scope;
        let new = matches!(scope.target, Target::New);
        let mix = matches!(scope.target, Target::Mix);
        let locale = Locale::get(cx);
        let target = match &scope.target {
            Target::Unset if state.mode != PermissionMode::Agent => m::CHOOSE_TRACK.text(cx).into(),
            Target::Unset => m::NO_TRACK.text(cx).into(),
            Target::New => m::NEW_PIANO.text(cx).into(),
            Target::Mix => m::WHOLE_MIX.text(cx).into(),
            Target::Tracks(tracks) => tracks
                .iter()
                .filter_map(|&track| self.session.channel(track))
                .map(|channel| channel.name())
                .collect::<Vec<_>>()
                .join(", "),
        };
        let tracks = self
            .session
            .channels()
            .iter()
            .filter(|channel| target_allowed(&self.session, channel.id(), state.mode))
            .map(|channel| (channel.id(), channel.name().to_owned()))
            .collect::<Vec<_>>();
        let weak = cx.weak_entity();
        let options = [(m::WHOLE_MIX, Target::Mix), (m::NEW_PIANO, Target::New)]
            .map(|(label, target)| (label.text(cx), target));
        let mut controls = column().gap_2().min_w_0().child(
            row()
                .flex_wrap()
                .gap_1()
                .child(
                    button("assistant-target", target.clone())
                        .outline()
                        .px_2()
                        .tab_stop(true)
                        .dropdown_menu(move |mut menu, _, _| {
                            for (label, target) in &options {
                                let view = weak.clone();
                                let target = target.clone();
                                menu = menu.item(PopupMenuItem::new(*label).on_click(
                                    move |_, window, cx| {
                                        view.update(cx, |app, cx| {
                                            app.assistant_target(target.clone(), window, cx)
                                        })
                                        .ok();
                                    },
                                ));
                            }
                            for (track, name) in &tracks {
                                let view = weak.clone();
                                let track = *track;
                                menu = menu.item(PopupMenuItem::new(name.clone()).on_click(
                                    move |_, window, cx| {
                                        view.update(cx, |app, cx| {
                                            app.assistant_target(
                                                Target::Tracks(BTreeSet::from([track])),
                                                window,
                                                cx,
                                            )
                                        })
                                        .ok();
                                    },
                                ));
                            }
                            menu
                        }),
                )
                .child(
                    action("assistant-use-selection", m::USE_SELECTION, cx).on_click(
                        cx.listener(|app, _, w, cx| app.assistant_scope_selection(w, cx)),
                    ),
                ),
        );
        if mix {
            let (range, ranges) = self.range_choices(scope.loop_only, cx);
            let label =
                messages::effects::choice(locale, messages::project::EXPORT_RANGE.text(cx), &range);
            controls = controls.child(row().child(choice_button(
                button("assistant-mix-range", range).dropdown_caret(true),
                label,
                ranges,
                false,
                pick_mix_range,
                cx,
            )));
        } else if !matches!(scope.target, Target::Unset) {
            let (start, end) = if new {
                (m::START, m::LENGTH)
            } else {
                (m::EXACT_START, m::EXACT_END)
            };
            controls = controls.child(
                row()
                    .items_start()
                    .gap_2()
                    .child(field("assistant-range-start", start, &scope.start, p, cx).flex_1())
                    .child(field("assistant-range-end", end, &scope.end, p, cx).flex_1()),
            );
        }
        if let Ok(resolved) = scope.resolve(&self.session, self.loop_region(), state.mode, cx) {
            let map = self.session.tempo();
            let cursor = map.time_at(self.transport.beat).unwrap_or(Time::ZERO);
            let (_, bpm, meter) = music_at(map, cursor);
            controls = controls.child(status(
                "assistant-scope",
                m::scope(
                    locale,
                    &target,
                    resolved.pulses.start,
                    resolved.pulses.end,
                    meter,
                    resolved.tempo.map_or(bpm, f64::from),
                ),
                p,
            ));
        }
        if new {
            if replaceable_tempo(&self.session).is_some() {
                controls = controls.child(field("assistant-tempo", m::TEMPO, &scope.tempo, p, cx));
            }
            controls = controls.child(field("assistant-key", m::KEY, &scope.key, p, cx));
        } else if !mix && !matches!(scope.target, Target::Unset) {
            controls = controls.child(
                action("assistant-locks", m::LOCKS, cx)
                    .selected(scope.locks_open)
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.assistant.scope.locks_open = !app.assistant.scope.locks_open;
                        cx.notify();
                    })),
            );
            if scope.locks_open {
                controls = controls.child(self.assistant_locks(p, cx));
            }
        }
        controls
    }

    fn assistant_locks(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let form = &self.assistant.scope;
        let selected_track =
            matches!(&form.target, Target::Tracks(tracks) if tracks.contains(&self.selected))
                .then_some(self.selected);
        let selected_clip = self.clip_id().filter(|id| {
            self.session
                .clip(*id)
                .is_some_and(|clip| clip.pulse_range().is_some())
        });
        let (_, events) = self.piano.assistant_selection();
        let events = events.clone();
        let locale = Locale::get(cx);
        let mut locks = column()
            .gap_1()
            .child(
                Checkbox::new("assistant-lock-track")
                    .label(m::LOCK_TRACK.text(cx))
                    .disabled(selected_track.is_none())
                    .checked(selected_track.is_some_and(|id| form.locked_tracks.contains(&id)))
                    .on_click(cx.listener(move |app, checked, _, cx| {
                        if let Some(track) = selected_track {
                            toggle(&mut app.assistant.scope.locked_tracks, track, *checked);
                            cx.notify();
                        }
                    })),
            )
            .child(
                Checkbox::new("assistant-lock-clip")
                    .label(m::LOCK_CLIP.text(cx))
                    .disabled(selected_clip.is_none())
                    .checked(selected_clip.is_some_and(|id| form.locked_clips.contains(&id)))
                    .on_click(cx.listener(move |app, checked, _, cx| {
                        if let Some(clip) = selected_clip {
                            toggle(&mut app.assistant.scope.locked_clips, clip, *checked);
                            cx.notify();
                        }
                    })),
            )
            .child(
                Checkbox::new("assistant-lock-events")
                    .label(m::LOCK_EVENTS.text(cx))
                    .disabled(events.is_empty())
                    .checked(
                        !events.is_empty()
                            && events.iter().all(|id| form.locked_events.contains(id)),
                    )
                    .on_click(cx.listener(move |app, checked, _, cx| {
                        for &event in events.iter() {
                            toggle(&mut app.assistant.scope.locked_events, event, *checked);
                        }
                        cx.notify();
                    })),
            )
            .child(
                Checkbox::new("assistant-protect-last")
                    .label(m::PROTECT_LAST.text(cx))
                    .checked(form.protect_last)
                    .on_click(cx.listener(|app, checked, _, cx| {
                        app.assistant.scope.protect_last = *checked;
                        cx.notify();
                    })),
            );
        let mode = self.assistant.mode;
        if let Ok(resolved) = form.resolve(&self.session, self.loop_region(), mode, cx) {
            locks = locks.child(caption(
                m::locked(
                    locale,
                    resolved.locked_tracks.len(),
                    resolved.locked_clips.len(),
                    resolved.locked_events.len(),
                ),
                p,
            ));
            if form.protect_last {
                let notes = last_onset_notes(&self.session, &resolved.clips, resolved.pulses);
                if notes.is_empty() {
                    locks = locks.child(caption(m::NOTHING_LOCKED.text(cx), p));
                }
                for (_, note, pulse) in notes {
                    locks = locks.child(caption(
                        m::protected(locale, note.id.0, &pitch_name(note.pitch), pulse),
                        p,
                    ));
                }
            }
        }
        locks
    }

    fn assistant_disclosure(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let state = &self.assistant;
        let (Some(disclosure), Some(request)) = (state.coordinator.disclosure(), &state.request)
        else {
            return column();
        };
        let locale = Locale::get(cx);
        let target = match &disclosure.music.targets {
            foil_ai::coordinator::Targets::NewInstrument { .. } => m::NEW_PIANO.text(cx).to_owned(),
            foil_ai::coordinator::Targets::Mix => m::WHOLE_MIX.text(cx).to_owned(),
            foil_ai::coordinator::Targets::Tracks(ids) => ids
                .iter()
                .map(|id| {
                    request
                        .base
                        .song()
                        .channels()
                        .iter()
                        .find(|channel| channel.id() == ChannelId::Track(id.0))
                        .map_or_else(|| format!("#{}", id.0), |channel| channel.name().to_owned())
                })
                .collect::<Vec<_>>()
                .join(", "),
        };
        let scope = &disclosure.music;
        let route = format!(
            "{} · {}",
            messages::connections::provider(disclosure.provider).text(cx),
            disclosure.model
        );
        column()
            .min_w_0()
            .gap_2()
            .child(status("assistant-disclosure", m::DISCLOSURE.text(cx), p))
            .child(status("assistant-disclosure-provider", route, p))
            .when_some(disclosure.endpoint.map(str::to_owned), |panel, endpoint| {
                panel.child(caption(endpoint, p))
            })
            .child(caption(
                m::authority(
                    locale,
                    self.session.versions().current().name(),
                    request.project.revision,
                ),
                p,
            ))
            .child(caption(m::permissions(disclosure.mode).text(cx), p))
            .child(status(
                "assistant-disclosure-scope",
                m::scope(
                    locale,
                    &target,
                    scope.range.start,
                    scope.range.end,
                    scope.meter,
                    request.tempo.map_or(scope.tempo_bpm, f64::from),
                ),
                p,
            ))
            .when(scope.timing.truncated(), |panel| {
                panel.child(status(
                    "assistant-timing-truncated",
                    m::TIMING_TRUNCATED.text(cx),
                    p,
                ))
            })
            .when_some(request.requested_key.clone(), |panel, key| {
                panel.child(caption(m::key(locale, &key), p))
            })
            // The mix has nothing to lock.
            .when(request.mix.is_none(), |panel| {
                panel.child(caption(
                    m::locked(
                        locale,
                        scope.locked_tracks.len(),
                        scope.locked_clips.len(),
                        scope.locked_events.len(),
                    ),
                    p,
                ))
            })
            .when(!scope.locked_events.is_empty(), |panel| {
                let snapshot = request.base.song();
                let locked = request.base.scope().locked_events();
                panel.children(
                    snapshot
                        .clips()
                        .iter()
                        .filter_map(|clip| {
                            let (Some(range), foil_project::session::Material::Midi(phrase)) =
                                (clip.pulse_range(), clip.material())
                            else {
                                return None;
                            };
                            Some((range.start, phrase))
                        })
                        .flat_map(|(offset, phrase)| {
                            phrase
                                .notes()
                                .iter()
                                .filter(|note| locked.contains(&note.id))
                                .map(move |note| {
                                    caption(
                                        m::protected(
                                            locale,
                                            note.id.0,
                                            &pitch_name(note.pitch),
                                            offset + note.start_pulse,
                                        ),
                                        p,
                                    )
                                })
                        }),
                )
            })
            .children(
                disclosure
                    .categories
                    .iter()
                    .map(|&category| caption(m::category(category).text(cx), p)),
            )
            .child(caption(m::NEVER_SENT.text(cx), p))
            .child(caption(
                m::limits(
                    locale,
                    disclosure.calls,
                    disclosure.wall_time.as_secs(),
                    disclosure.output_tokens_per_call,
                    disclosure.usd_limit,
                ),
                p,
            ))
    }

    fn assistant_results(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let Some(review) = &self.assistant.review else {
            return column();
        };
        let locale = Locale::get(cx);
        let request = review.proposal().scope().request();
        let pulses = request.pulses();
        let bars = |pulse: u64| self.session.tempo().position(pulse).bar();
        let mut results = column()
            .gap_1()
            .when_some(review.client(), |results, client| {
                let author = messages::external::author(locale, client);
                results.child(status("assistant-author", author, p))
            })
            .child(caption(
                m::authority(
                    locale,
                    self.session.versions().current().name(),
                    request.revision(),
                ),
                p,
            ))
            .child(caption(
                m::review_range(
                    locale,
                    bars(pulses.start),
                    bars(pulses.end - 1),
                    pulses.start,
                    pulses.end,
                ),
                p,
            ))
            .child(status(
                "assistant-checked-groups",
                m::selected(locale, review.checked().len(), review.count()),
                p,
            ));
        if review.proposal().is_mix() {
            return results
                .child(caption(m::WHOLE_SONG.text(cx), p))
                .children(self.assistant_mix_edits(review, p, cx));
        }
        if let Some(stats) = review.stats() {
            results = results.child(caption(m::MEASURED.text(cx), p));
            for (side, stats) in ["A", "B"].into_iter().zip(stats) {
                let pitch = stats.pitch.map_or_else(
                    || "—".into(),
                    |(min, max)| format!("{}–{}", pitch_name(min), pitch_name(max)),
                );
                let velocity = stats
                    .velocity
                    .map_or_else(|| "—".into(), |(min, max)| format!("{min}–{max}"));
                results = results.child(caption(
                    format!(
                        "{side} · {}",
                        m::note_stats(locale, stats.count, &pitch, &velocity)
                    ),
                    p,
                ));
            }
        }
        let scope = review.proposal().scope();
        results.child(caption(
            m::locked(
                locale,
                scope.locked_tracks().len(),
                scope.locked_clips().len(),
                scope.locked_events().len(),
            ),
            p,
        ))
    }

    /// Every value the proposal changes. Those that are not checked are dimmed.
    fn assistant_mix_edits(&self, review: &PendingReview, p: Palette, cx: &App) -> Vec<AnyElement> {
        let locale = Locale::get(cx);
        let channels = review.proposal().base().channels();
        review
            .groups()
            .flat_map(|group| group.edits().iter().map(|edit| (group.id(), edit)))
            .enumerate()
            .map(|(ix, (group, edit))| {
                let text = SharedString::from(m::mix_edit(locale, channels, edit));
                caption(text.clone(), p)
                    .id(("assistant-mix-edit", ix))
                    .role(Role::Status)
                    .test_support()
                    .aria_label(text)
                    .when(!review.checked().contains(&group), |line| {
                        line.text_color(p.faint)
                    })
                    .into_any_element()
            })
            .collect()
    }

    fn assistant_conflicts(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let Some(review) = &self.assistant.review else {
            return column();
        };
        let locale = Locale::get(cx);
        let mut conflicts = column().gap_2().child(caption(m::CONFLICT.text(cx), p));
        for (&group, status) in review.conflicts() {
            let GroupStatus::Conflict {
                current,
                proposed,
                reason,
            } = status
            else {
                continue;
            };
            // Removed values are read with the tempo map of the song the proposal started from.
            let value = |change: &foil_project::review::music::MusicChange| {
                let (side, tempo) = match change.after() {
                    Some(side) => (side, self.session.tempo()),
                    None => (change.before()?, review.proposal().base().tempo()),
                };
                Some(mark_label(change, side, tempo, cx))
            };
            let current = current
                .iter()
                .filter_map(value)
                .collect::<Vec<_>>()
                .join(" · ");
            let proposed = proposed
                .iter()
                .filter_map(|row| value(row.change()))
                .collect::<Vec<_>>()
                .join(" · ");
            conflicts = conflicts.child(
                column()
                    .gap_1()
                    .child(m::group(locale, group.get()))
                    .child(caption(
                        m::current_vs_proposed(locale, &current, &proposed),
                        p,
                    ))
                    .when_some(
                        reason
                            .as_ref()
                            .map(|error| super::proposal_error(error.clone()).render(cx)),
                        |panel, reason| panel.child(caption(reason, p)),
                    )
                    .child(
                        action(
                            ("assistant-exclude-group", group.get() as usize),
                            m::EXCLUDE,
                            cx,
                        )
                        .on_click(cx.listener(
                            move |app, _, window, cx| {
                                app.exclude_assistant_group(group, window, cx)
                            },
                        )),
                    ),
            );
        }
        conflicts
    }

    fn assistant_decisions(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let state = &self.assistant;
        if state.busy() {
            return column()
                .gap_1()
                .child(self.assistant_composer(true, cx))
                .child(
                    command("assistant-stop", m::STOP, cx)
                        .primary()
                        .disabled(state.publishing == Some(Publishing::Branch))
                        .on_click(cx.listener(|app, _, _, cx| app.assistant_stop(cx))),
                );
        }
        if state.disclose {
            let needs_cost = state.coordinator.disclosure().is_some_and(|disclosure| {
                disclosure.usd_limit.is_none() && !matches!(disclosure.charge, Charge::Local)
            });
            return column()
                .gap_1()
                .child(self.assistant_composer(true, cx))
                .when_some(state.coordinator.disclosure(), |panel, disclosure| {
                    panel.child(status(
                        "assistant-disclosure-cost",
                        m::cost(Locale::get(cx), disclosure.charge),
                        p,
                    ))
                })
                .when(needs_cost, |panel| {
                    panel.child(
                        Checkbox::new("assistant-cost-consent")
                            .label(m::CHECKBOX_COST.text(cx))
                            .checked(state.accept_cost)
                            .on_click(cx.listener(|app, checked, _, cx| {
                                app.assistant.accept_cost = *checked;
                                cx.notify();
                            })),
                    )
                })
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            action("assistant-edit-request", m::CHANGE_SCOPE, cx).on_click(
                                cx.listener(|app, _, _, cx| {
                                    app.assistant.disclose = false;
                                    app.assistant.setup_open = true;
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            command("assistant-send", m::SEND, cx)
                                .primary()
                                .disabled(needs_cost && !state.accept_cost)
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.assistant_submit(window, cx)
                                })),
                        ),
                );
        }
        if state.branch_name {
            return column()
                .gap_1()
                .child(field(
                    "assistant-branch-name",
                    m::BRANCH_NAME,
                    &state.scope.branch,
                    p,
                    cx,
                ))
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            action("assistant-keep-cancel", messages::preferences::CANCEL, cx)
                                .on_click(cx.listener(|app, _, _, cx| {
                                    app.assistant.branch_name = false;
                                    cx.notify();
                                })),
                        )
                        .child(
                            command("assistant-keep-confirm", m::KEEP_CONFIRM, cx)
                                .primary()
                                .disabled(
                                    self.assistant_recording_busy()
                                        || state.review.as_ref().is_none_or(|review| {
                                            !review.authorized(&state.service)
                                        }),
                                )
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.keep_assistant_branch(window, cx)
                                })),
                        ),
                );
        }
        let mut commands = column().gap_1().child(self.assistant_composer(false, cx));
        let submit = command("assistant-confirm-scope", m::REVIEW_SEND, cx)
            .on_click(cx.listener(|app, _, window, cx| app.assistant_submit(window, cx)));
        let Some(review) = &state.review else {
            return commands.child(submit.primary());
        };
        let submit = submit.outline();
        let blocked = self.assistant_apply_blocked();
        let stale = review.stale(self.session.revision());
        if let Some(reason) = &blocked {
            commands = commands.child(status("assistant-apply-blocked", reason.render(cx), p));
        }
        let action_row = row()
            .gap_1()
            .flex_wrap()
            .child(
                command("assistant-apply", m::APPLY, cx)
                    .primary()
                    .disabled(blocked.is_some())
                    .on_click(
                        cx.listener(|app, _, window, cx| app.apply_assistant_review(window, cx)),
                    ),
            )
            .child(action("assistant-discard", m::DISCARD, cx).on_click(
                cx.listener(|app, _, window, cx| app.discard_assistant_review(window, cx)),
            ))
            .child(
                action("assistant-keep", m::KEEP, cx)
                    .disabled(
                        review.checked().is_empty()
                            || !review.authorized(&state.service)
                            || self.assistant_recording_busy(),
                    )
                    .on_click(cx.listener(|app, _, window, cx| {
                        app.assistant.branch_name = true;
                        app.assistant
                            .scope
                            .branch
                            .focus_handle(cx)
                            .focus(window, cx);
                        cx.notify();
                    })),
            )
            .when(stale, |row| {
                row.child(
                    action("assistant-recompare", m::RECOMPARE, cx)
                        .disabled(self.assistant_recording_busy())
                        .on_click(cx.listener(|app, _, _, cx| app.recompare_assistant(cx))),
                )
                .child(
                    action("assistant-new-request", m::NEW_REQUEST, cx).on_click(cx.listener(
                        |app, _, _, cx| {
                            app.assistant.follow_up = false;
                            app.assistant.setup_open = true;
                            cx.notify();
                        },
                    )),
                )
            });
        commands.child(action_row).child(submit)
    }

    fn assistant_composer(&self, readonly: bool, cx: &mut Context<Self>) -> Div {
        let input = &self.assistant.draft;
        column()
            .key_context(COMPOSE_CONTEXT)
            .on_action(cx.listener(|app, _: &SubmitPrompt, window, cx| {
                if app.assistant.draft.read(cx).is_composing() {
                    cx.propagate();
                } else {
                    app.assistant_submit(window, cx);
                }
            }))
            .child(
                Textarea::new(input)
                    .xsmall()
                    .readonly(readonly)
                    .accessibility_id("assistant-draft")
                    .aria_label(m::QUESTION.text(cx)),
            )
    }
}

fn pick_mix_range(app: &mut FoilApp, loop_only: bool, _: &mut Window, cx: &mut Context<FoilApp>) {
    app.assistant.scope.loop_only = loop_only;
    cx.notify();
}

fn toggle<T: Ord>(values: &mut BTreeSet<T>, id: T, checked: bool) {
    if checked {
        values.insert(id);
    } else {
        values.remove(&id);
    }
}
