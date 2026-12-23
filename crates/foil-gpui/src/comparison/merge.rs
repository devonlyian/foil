use std::collections::HashMap;

use foil_audio::AuditionSide;
use foil_project::{
    review::music::{ChannelProperty, ClipProperty, MusicChange, MusicChangeKey},
    session::versions::{
        BranchId, MergeChoice, MergeConflict, MergePlan, RestoreReason, VersionError, VersionOp,
    },
};

use super::{
    music::{HistorySource, MusicComparison, RestorePreview, music_id, row_title},
    music_copy as copy,
    restore::reason,
    *,
};
use crate::messages::{Locale, Notice, history as h};

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Conflicts,
    Incoming,
}

/// A comparison with another branch that ends in a merge. B plays the result.
pub(super) struct MergeReview {
    branch: BranchId,
    /// Outdated while the comparison is loading, but its choices still carry over.
    plan: Option<MergePlan>,
    error: Option<Notice>,
    view: Option<View>,
    conflicts: Vec<ConflictRow>,
    incoming: usize,
    /// Tells the results of different choices apart for rendering.
    step: u64,
    pub(super) applying: bool,
    list: UniformListScrollHandle,
}

/// What a conflict shows, as indices into the comparison's rows.
struct ConflictRow {
    conflict: usize,
    title: usize,
    /// The other branch and the working copy.
    values: [Option<usize>; 2],
}

impl ConflictRow {
    /// A whole track or clip describes a conflict better than one of its notes.
    fn new(
        conflict: usize,
        keys: &[MusicChangeKey],
        rows: &[MusicChange],
        at: &HashMap<MusicChangeKey, usize>,
    ) -> Option<Self> {
        let is_track = |key: &&MusicChangeKey| {
            matches!(key, MusicChangeKey::Channel(_, ChannelProperty::Presence))
        };
        let is_clip =
            |key: &&MusicChangeKey| matches!(key, MusicChangeKey::Clip(_, ClipProperty::Presence));
        let objects = || {
            let tracks = keys.iter().filter(is_track);
            tracks.chain(keys.iter().filter(is_clip))
        };
        let title = *at.get(objects().chain(keys).next()?)?;
        let present = |side: usize, ix: usize| {
            let row = &rows[ix];
            [row.before(), row.after()][side].is_some()
        };
        let values = [0, 1].map(|side| {
            std::iter::once(title)
                .chain(objects().filter_map(|key| at.get(key).copied()))
                .find(|&ix| present(side, ix))
        });
        Some(Self {
            conflict,
            title,
            values,
        })
    }
}

impl MergeReview {
    pub(super) fn new(branch: BranchId) -> Self {
        Self {
            branch,
            plan: None,
            error: None,
            view: None,
            conflicts: Vec::new(),
            incoming: 0,
            step: 0,
            applying: false,
            list: UniformListScrollHandle::new(),
        }
    }

    pub(super) const fn branch(&self) -> BranchId {
        self.branch
    }

    pub(super) const fn plan(&self) -> Option<&MergePlan> {
        self.plan.as_ref()
    }

    pub(super) const fn step(&self) -> u64 {
        self.step
    }

    pub(super) fn finish(&mut self, plan: Result<MergePlan, VersionError>) {
        match plan {
            Ok(plan) => {
                self.plan = Some(plan);
                self.error = None;
            }
            Err(error) => {
                self.plan = None;
                self.error = Some(h::version_error(error));
            }
        }
    }

    fn view(&self) -> View {
        self.view.unwrap_or(if self.conflicts.is_empty() {
            View::Incoming
        } else {
            View::Conflicts
        })
    }

    fn scroll_target(&self) -> Option<&UniformListScrollHandle> {
        (self.view() == View::Conflicts).then_some(&self.list)
    }
}

impl MusicComparison {
    /// The plan for the rows on screen.
    pub(super) fn merge_plan(&self) -> Option<&MergePlan> {
        self.merge
            .as_ref()
            .and_then(MergeReview::plan)
            .filter(|_| !self.is_loading())
    }

    pub(super) fn conflict_scroll(&self) -> Option<&UniformListScrollHandle> {
        self.merge.as_ref().and_then(MergeReview::scroll_target)
    }
}

impl FoilApp {
    pub(super) fn request_merge(
        &mut self,
        branch: BranchId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.version_blocked(cx).is_some() {
            return;
        }
        self.after_plugin_flush(window, cx, move |app, result, window, cx| match result {
            Ok(()) => {
                app.compare_history(HistorySource::Branch(branch), true, window, cx);
                app.select_audition_side(AuditionSide::B, cx);
            }
            Err(error) => app.version_failed(error, cx),
        });
    }

    /// Plays and lists what the choices made so far lead to.
    pub(super) fn show_merge_result(&mut self, cx: &mut Context<Self>) {
        let Some(music) = &mut self.comparison.music else {
            return;
        };
        let loading = music.is_loading();
        let rows = music.shared_rows();
        let Some(merge) = &mut music.merge else {
            return;
        };
        let mut taken = Default::default();
        let preview = match (&merge.plan, &merge.error) {
            (Some(plan), _) if !loading => {
                let at: HashMap<_, _> = rows.iter().map(MusicChange::key).zip(0..).collect();
                merge.conflicts = plan
                    .conflicts()
                    .filter_map(|(ix, conflict)| ConflictRow::new(ix, conflict.rows(), &rows, &at))
                    .collect();
                merge.incoming = plan.incoming().len();
                taken = plan.taken();
                RestorePreview::Ready(plan.song().clone())
            }
            (_, Some(error)) if !loading => RestorePreview::Blocked(error.clone()),
            _ => RestorePreview::Waiting,
        };
        merge.step += 1;
        music.preview = preview;
        music.set_picked(taken);
        music.reset_prepared();
        self.refresh_change_filter(cx);
        self.refresh_music_comparison(cx);
    }

    fn choose_version(
        &mut self,
        conflict: usize,
        choice: MergeChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.version_pending() {
            return;
        }
        let Some(music) = &mut self.comparison.music else {
            return;
        };
        if music.is_loading() {
            return;
        }
        let Some(plan) = music.merge.as_mut().and_then(|merge| merge.plan.as_mut()) else {
            return;
        };
        let first = plan
            .conflict(conflict)
            .and_then(|conflict| conflict.rows().first().copied());
        if let Err(error) = plan.choose(conflict, choice) {
            self.version_failed(h::version_error(error), cx);
            return;
        }
        let kept = plan.conflicts().any(|(_, conflict)| {
            conflict.rows().first().copied() == first && conflict.choice() == Some(choice)
        });
        if !kept {
            // The pressed button is now disabled or gone.
            self.comparison.music_focus.focus(window, cx);
        }
        self.show_merge_result(cx);
        cx.notify();
    }

    fn show_merge_view(&mut self, view: View, cx: &mut Context<Self>) {
        let music = self.comparison.music.as_mut();
        if let Some(merge) = music.and_then(|music| music.merge.as_mut()) {
            merge.view = Some(view);
            cx.notify();
        }
    }

    fn apply_merge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.version_blocked(cx).is_some() {
            return;
        }
        self.after_plugin_flush(window, cx, |app, result, window, cx| {
            let requested = result.and_then(|()| {
                let music = app.comparison.music.as_ref();
                let plan = music
                    .filter(|music| music.is_current(app))
                    .and_then(MusicComparison::merge_plan)
                    .cloned()
                    .ok_or(h::STALE)?;
                app.request_version(VersionOp::Merge(Box::new(plan)), window, cx)
            });
            match requested {
                Ok(applying) => {
                    let music = app.comparison.music.as_mut();
                    if let Some(merge) = music.and_then(|music| music.merge.as_mut()) {
                        merge.applying = applying;
                    }
                }
                Err(error) => app.version_failed(error, cx),
            }
        });
    }

    pub(super) fn merge_failed(&mut self) {
        let music = self.comparison.music.as_mut();
        if let Some(merge) = music.and_then(|music| music.merge.as_mut()) {
            merge.applying = false;
        }
    }

    /// Leaves the review once its merge is part of the song.
    pub(super) fn merge_succeeded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(music) = &mut self.comparison.music else {
            return;
        };
        if music.merge.as_ref().is_some_and(|merge| merge.applying) {
            // The branch choice was reset, which removes the button that opened the review.
            music.return_focus = Some(self.comparison.versions.branch_focus.clone());
            self.close_music_comparison(window, cx);
        }
    }

    pub(super) fn merge_changes(
        &self,
        music: &MusicComparison,
        merge: &MergeReview,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = Locale::get(cx);
        let ready = music.merge_plan().is_some();
        let [conflicts, incoming] = if ready {
            [merge.conflicts.len(), merge.incoming]
        } else {
            [0; 2]
        };
        let tabs = [
            (
                "merge-view-conflicts",
                copy::conflicts(locale, conflicts),
                View::Conflicts,
            ),
            (
                "merge-view-incoming",
                copy::incoming(locale, incoming),
                View::Incoming,
            ),
        ];
        let list = if !ready || music.rows().is_empty() || merge.view() == View::Incoming {
            self.music_change_list(p, None, cx)
        } else {
            self.conflict_list(merge, p, cx)
        };
        column()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap_1()
            .child(
                row()
                    .flex_none()
                    .flex_wrap()
                    .gap_1()
                    .children(tabs.map(|(id, label, view)| {
                        button(id, label)
                            .outline()
                            .selected(merge.view() == view)
                            .toggled(merge.view() == view)
                            .disabled(!ready)
                            .on_click(
                                cx.listener(move |app, _, _, cx| app.show_merge_view(view, cx)),
                            )
                    })),
            )
            .child(list)
    }

    fn conflict_list(&self, merge: &MergeReview, p: Palette, cx: &mut Context<Self>) -> Div {
        if merge.conflicts.is_empty() {
            return column().child(status_label(
                "merge-conflicts-empty",
                copy::NO_CONFLICTS.text(cx),
                p.secondary,
            ));
        }
        let view = cx.weak_entity();
        let count = merge.conflicts.len();
        let list = uniform_list("merge-conflicts", count, move |range, _, cx| {
            let Some(entity) = view.upgrade() else {
                return Vec::new();
            };
            let app = entity.read(cx);
            let Some((music, merge, plan)) = app
                .comparison
                .music
                .as_ref()
                .and_then(|music| Some((music, music.merge.as_ref()?, music.merge_plan()?)))
            else {
                return Vec::new();
            };
            range
                .filter_map(|ix| {
                    let row = merge.conflicts.get(ix)?;
                    Some((row, plan.conflict(row.conflict)?))
                })
                .map(|(row, conflict)| conflict_row(app, music, row, conflict, &view, p, cx))
                .collect()
        })
        .size_full()
        .track_scroll(&merge.list);
        let scroll = merge.list.0.borrow().base_handle.clone();
        column()
            .flex_1()
            .min_h_0()
            .relative()
            .child(list)
            .vertical_scrollbar(&scroll)
    }

    pub(super) fn merge_bar(
        &self,
        music: &MusicComparison,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = Locale::get(cx);
        let plan = music.merge_plan();
        let unresolved = plan.map_or(0, MergePlan::unresolved);
        let (status, ready): (SharedString, _) = if let Some(blocked) = self.version_blocked(cx) {
            (blocked.text(cx).into(), false)
        } else if let Some(plan) = plan {
            if plan.is_empty() {
                (copy::NOTHING_TO_MERGE.text(cx).into(), false)
            } else if unresolved > 0 {
                (copy::undecided(locale, unresolved).into(), false)
            } else {
                (copy::ONE_UNDO.text(cx).into(), true)
            }
        } else if let RestorePreview::Blocked(error) = &music.preview {
            (error.render(cx), false)
        } else {
            (copy::LOADING_ROWS.text(cx).into(), false)
        };
        let branch = self.session.versions().current().name();
        // The button moves below the status only where both do not fit.
        row()
            .flex_none()
            .flex_wrap()
            .gap_1()
            .child(status_label("merge-status", status, p.secondary).max_w_full())
            .child(div().flex_1())
            .child(
                button("history-merge-apply", copy::merge_into(locale, branch))
                    .primary()
                    .min_w_0()
                    .max_w_full()
                    .disabled(!ready)
                    .on_click(cx.listener(|app, _, w, cx| app.apply_merge(w, cx))),
            )
    }
}

fn conflict_row(
    app: &FoilApp,
    music: &MusicComparison,
    row: &ConflictRow,
    conflict: &MergeConflict,
    view: &WeakEntity<FoilApp>,
    p: Palette,
    cx: &App,
) -> impl IntoElement + use<> {
    let locale = Locale::get(cx);
    let rows = music.rows();
    let first = conflict.rows()[0];
    let explain = |blocked: RestoreReason| reason(locale, blocked, music.songs());
    let title = conflict.reason().map_or_else(
        || {
            let title = row_title(music, &rows[row.title], locale);
            copy::with_count(locale, title, conflict.rows().len())
        },
        explain,
    );
    let values = [0, 1].map(|side| {
        row.values[side]
            .and_then(|ix| {
                let change = &rows[ix];
                let value = [change.before(), change.after()][side]?;
                let tempo = music.songs()[side].tempo();
                Some(copy::value(change.key(), value, tempo, locale))
            })
            .unwrap_or_else(|| "—".into())
    });
    let sides = [0, 1].map(|side| format!("{}: {}", music.labels()[side], values[side]));
    // What the working copy has can be selected there; the other version only has a place.
    let locate = rows[row.values[1].unwrap_or(row.title)].key();
    let locate_view = view.clone();
    let choice = |id, label: messages::Message, choice, value: Option<&str>, blocked| {
        let view = view.clone();
        let number = row.conflict;
        let label = label.text(cx);
        let blocked: Option<RestoreReason> = blocked;
        let hint = blocked.map(explain).or_else(|| {
            (choice == MergeChoice::Both).then(|| copy::KEEP_BOTH_HINT.text(cx).to_owned())
        });
        button(music_id(id, first), label)
            .outline()
            .selected(conflict.choice() == Some(choice))
            .toggled(conflict.choice() == Some(choice))
            .disabled(blocked.is_some() || app.version_pending())
            .accessibility_label(match value {
                Some(value) => format!("{label}: {title} · {value}"),
                None => format!("{label}: {title}"),
            })
            .when_some(hint, |button, hint| button.tooltip(hint))
            .on_click(move |_, window, cx| {
                view.update(cx, |app, cx| app.choose_version(number, choice, window, cx))
                    .ok();
            })
    };
    column()
        .id(music_id("merge-conflict", first))
        .w_full()
        .min_w_0()
        .h_20()
        .justify_center()
        .px_1()
        .gap_1()
        .border_t_1()
        .border_color(p.hairline)
        // Unlike other located rows, this one contains buttons with the selected fill.
        .when(music.is_located(locate), |row| row.bg(p.control))
        .child(
            super::row()
                .gap_1()
                .min_w_0()
                .child(
                    div()
                        .id(music_id("merge-title", first))
                        .test_support()
                        .role(Role::Label)
                        .aria_label(title.clone())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(title.clone()),
                )
                .child(
                    button(music_id("merge-locate", first), m::LOCATE.text(cx))
                        .accessibility_label(format!("{}: {title}", m::LOCATE.text(cx)))
                        .tooltip(if app.recording_busy() {
                            copy::LOCATE_RECORDING.text(cx).to_owned()
                        } else {
                            format!("{title}\n{}\n{}", sides[1], sides[0])
                        })
                        .disabled(app.recording_busy())
                        .flex_none()
                        .on_click(move |_, w, cx| {
                            locate_view
                                .update(cx, |app, cx| app.locate_music_row(locate, w, cx))
                                .ok();
                        }),
                ),
        )
        .child(
            super::row()
                .gap_2()
                .min_w_0()
                .text_color(p.secondary)
                .children([1, 0].map(|side| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(sides[side].clone())
                })),
        )
        .child(
            super::row()
                .gap_1()
                .min_w_0()
                .child(choice(
                    "merge-current",
                    copy::KEEP_CURRENT,
                    MergeChoice::Current,
                    Some(&values[1]),
                    None,
                ))
                .child(choice(
                    "merge-incoming",
                    copy::USE_INCOMING,
                    MergeChoice::Incoming,
                    Some(&values[0]),
                    conflict.incoming_blocked(),
                ))
                .when(conflict.is_separable(), |row| {
                    row.child(choice(
                        "merge-both",
                        copy::KEEP_BOTH,
                        MergeChoice::Both,
                        None,
                        conflict.both_blocked(),
                    ))
                }),
        )
}
