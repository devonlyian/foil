use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use foil_project::session::versions::{
    Branch, BranchId, Checkpoint, CheckpointId, VersionFrom, VersionOp, VersionReason,
};
use gpui_kit::{
    base::FocusTrapElement as _,
    component::{
        button::Button,
        input::{InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
    },
};

use super::{
    graph::{Graph, Item, Mark},
    *,
};
use crate::{
    import::{import_backdrop, import_card},
    messages::{Locale, Message, Notice, history as h},
};

const LIST: &str = "FoilCheckpointList";
actions!(foil_versions, [Previous, Next, First, Last, Restore, Leave]);

pub(super) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", Previous, Some(LIST)),
        KeyBinding::new("down", Next, Some(LIST)),
        KeyBinding::new("home", First, Some(LIST)),
        KeyBinding::new("end", Last, Some(LIST)),
        KeyBinding::new("enter", Restore, Some(LIST)),
        KeyBinding::new("escape", Leave, Some(LIST)),
    ]);
}

pub(super) struct VersionHistory {
    branch: Option<BranchId>,
    checkpoint: Option<CheckpointId>,
    scroll: UniformListScrollHandle,
    list_focus: FocusHandle,
    pub(super) branch_focus: FocusHandle,
    checkpoint_focus: FocusHandle,
    new_branch_focus: FocusHandle,
    restore_focus: FocusHandle,
    switch_focus: FocusHandle,
    compare_checkpoint_focus: FocusHandle,
    compare_branch_focus: FocusHandle,
    pub(super) restore_changes_focus: FocusHandle,
    pub(super) passage_focus: FocusHandle,
    pub(super) merge_focus: FocusHandle,
    trap: FocusHandle,
    input: Entity<InputState>,
    dialog: Option<VersionDialog>,
    checkpoint_state: Cell<Option<CheckpointState>>,
    graph: RefCell<Option<CachedGraph>>,
    _input_events: Subscription,
}

#[derive(Clone, Copy)]
struct CheckpointState {
    key: (u64, u64, u64),
    changed: bool,
}

struct CachedGraph {
    key: (u64, u64),
    graph: Rc<Graph>,
}

struct VersionDialog {
    kind: DialogKind,
    restore: FocusHandle,
    error: Option<Notice>,
}

pub(super) enum DialogKind {
    Checkpoint,
    Branch {
        checkpoint: Option<CheckpointId>,
        from: VersionFrom,
        switch: bool,
    },
    Restore(CheckpointId),
    RestoreChanges(Box<restore::RestorePlan>),
    Passage(Box<passage::PassageForm>),
}

impl VersionHistory {
    pub(super) fn dialog_kind(&self) -> Option<&DialogKind> {
        self.dialog.as_ref().map(|dialog| &dialog.kind)
    }

    /// The open dialog's contents, clearing the error that they caused.
    pub(super) fn edit_dialog(&mut self) -> Option<&mut DialogKind> {
        let dialog = self.dialog.as_mut()?;
        dialog.error = None;
        Some(&mut dialog.kind)
    }

    pub(super) fn set_dialog_kind(&mut self, kind: DialogKind) {
        if let Some(dialog) = &mut self.dialog {
            dialog.kind = kind;
            dialog.error = None;
        }
    }
    pub(super) fn comparison_focus(&self, source: music::HistorySource) -> FocusHandle {
        match source {
            music::HistorySource::Checkpoint(_) => &self.compare_checkpoint_focus,
            music::HistorySource::Branch(_) => &self.compare_branch_focus,
        }
        .clone()
    }

    pub(super) fn new(window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx));
        let input_events =
            cx.subscribe_in(&input, window, |app, _, event, window, cx| match event {
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } => {
                    app.submit_version_dialog(window, cx);
                }
                InputEvent::Change => {
                    if let Some(dialog) = &mut app.comparison.versions.dialog
                        && dialog.error.take().is_some()
                    {
                        cx.notify();
                    }
                }
                _ => (),
            });
        Self {
            branch: None,
            checkpoint: None,
            scroll: UniformListScrollHandle::new(),
            list_focus: cx.focus_handle().tab_stop(true),
            branch_focus: cx.focus_handle().tab_stop(true),
            checkpoint_focus: cx.focus_handle().tab_stop(true),
            new_branch_focus: cx.focus_handle().tab_stop(true),
            restore_focus: cx.focus_handle().tab_stop(true),
            switch_focus: cx.focus_handle().tab_stop(true),
            compare_checkpoint_focus: cx.focus_handle().tab_stop(true),
            compare_branch_focus: cx.focus_handle().tab_stop(true),
            restore_changes_focus: cx.focus_handle().tab_stop(true),
            passage_focus: cx.focus_handle().tab_stop(true),
            merge_focus: cx.focus_handle().tab_stop(true),
            trap: cx.focus_handle(),
            input,
            dialog: None,
            checkpoint_state: Cell::new(None),
            graph: RefCell::new(None),
            _input_events: input_events,
        }
    }
}

impl FoilApp {
    pub(crate) fn version_branch_name(&self) -> SharedString {
        self.session.versions().current().name().to_owned().into()
    }

    pub(crate) fn version_dialog_open(&self) -> bool {
        self.comparison.versions.dialog.is_some()
    }

    pub(crate) fn version_composing(&self, cx: &App) -> bool {
        match self.comparison.versions.dialog_kind() {
            Some(DialogKind::Passage(form)) => form.is_composing(cx),
            Some(_) => self.comparison.versions.input.read(cx).is_composing(),
            None => false,
        }
    }

    pub(crate) fn version_blocked(&self, cx: &App) -> Option<Message> {
        if self.version_pending() {
            return Some(h::WRITING_RECOVERY);
        }
        if self.recording_busy() || self.recording_permission_pending() || self.recording_modal() {
            return Some(h::RECORDING_BLOCKED);
        }
        if self.exporting() {
            return Some(h::EXPORT_BLOCKED);
        }
        (!self.allows_document()
            || self.settings.is_open()
            || self.piano.form_open()
            || self.composing(cx)
            || self.adjustments.dragging()
            || self.time.gesturing()
            || self.time.input_busy()
            || self.takes.link_open()
            || self.takes.swiping()
            || cx.has_active_drag())
        .then_some(h::DOCUMENT_BLOCKED)
    }

    pub(crate) fn version_failed(&mut self, error: Notice, cx: &mut Context<Self>) {
        self.merge_failed();
        if let Some(dialog) = &mut self.comparison.versions.dialog {
            dialog.error = Some(error);
        } else {
            self.document.status = Some(error);
        }
        cx.notify();
    }

    pub(crate) fn version_succeeded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ui = &mut self.comparison.versions;
        ui.branch = None;
        if ui.switch_focus.is_focused(window) {
            ui.branch_focus.focus(window, cx);
        }
        if let Some(VersionDialog {
            kind: DialogKind::RestoreChanges(_),
            restore,
            ..
        }) = &mut ui.dialog
        {
            // Nothing stays selected, which disables the button that opened the dialog.
            *restore = self.comparison.music_focus.clone();
            if let Some(music) = &mut self.comparison.music {
                music.clear_picks();
                music.preview = music::RestorePreview::Off;
            }
        }
        self.merge_succeeded(window, cx);
        self.dismiss_version_dialog(window, cx);
    }

    pub(crate) fn dismiss_version_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.version_dialog_open() {
            return false;
        }
        if !self.version_pending()
            && !self.version_composing(cx)
            && let Some(dialog) = self.comparison.versions.dialog.take()
        {
            // The trigger is disabled in the preceding frame and therefore
            // absent from that frame's focus tree. Use the current panel layout.
            if self.panels.side == Some(Side::History) && self.layout(window).show_side {
                dialog.restore.focus(window, cx);
            } else {
                self.focus.focus(window, cx);
            }
            cx.notify();
        }
        true
    }

    pub(super) fn open_version_dialog(
        &mut self,
        kind: DialogKind,
        restore: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.version_blocked(cx).is_some() {
            return;
        }
        let ui = &mut self.comparison.versions;
        match &kind {
            DialogKind::Passage(form) => form.focus(window, cx),
            DialogKind::Restore(_) | DialogKind::RestoreChanges(_) => ui.trap.focus(window, cx),
            DialogKind::Checkpoint | DialogKind::Branch { .. } => {
                ui.input.update(cx, |input, cx| {
                    input.set_value("", window, cx);
                    input.focus(window, cx);
                });
            }
        }
        ui.dialog = Some(VersionDialog {
            kind,
            restore,
            error: None,
        });
        cx.notify();
    }

    pub(super) fn submit_version_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.version_pending() || self.version_composing(cx) {
            return;
        }
        self.after_plugin_flush(window, cx, |app, result, window, cx| match result {
            Ok(()) => app.submit_version_after_flush(window, cx),
            Err(error) => {
                if let Some(dialog) = &mut app.comparison.versions.dialog {
                    dialog.error = Some(error);
                    cx.notify();
                }
            }
        });
    }

    fn submit_version_after_flush(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut dialog) = self.comparison.versions.dialog.take() else {
            return;
        };
        let op = match &dialog.kind {
            DialogKind::Checkpoint => VersionOp::Checkpoint {
                label: self.comparison.versions.input.read(cx).value().to_string(),
                reason: VersionReason::Manual,
            },
            DialogKind::Branch { from, switch, .. } => VersionOp::CreateBranch {
                name: self.comparison.versions.input.read(cx).value().to_string(),
                from: *from,
                switch: *switch,
            },
            DialogKind::Restore(id) => VersionOp::Restore(*id),
            DialogKind::RestoreChanges(plan) => VersionOp::RestoreChanges(plan.selection.clone()),
            DialogKind::Passage(form) => match form.passage(&self.session, cx) {
                Ok(passage) => VersionOp::BringPassage(passage),
                Err(error) => {
                    dialog.error = Some(error);
                    self.comparison.versions.dialog = Some(dialog);
                    cx.notify();
                    return;
                }
            },
        };
        let result = self.request_version(op, window, cx);
        let mut unchanged = matches!(result, Ok(false));
        dialog.error = result.err();
        if unchanged
            && matches!(
                dialog.kind,
                DialogKind::RestoreChanges(_) | DialogKind::Passage(_)
            )
        {
            dialog.error = Some(music_copy::NO_EFFECT.into());
            unchanged = false;
        }
        self.comparison.versions.dialog = Some(dialog);
        if unchanged {
            self.dismiss_version_dialog(window, cx);
        } else {
            cx.notify();
        }
    }

    fn version_graph(&self) -> Rc<Graph> {
        let book = self.session.versions();
        let key = (self.session.origin(), book.generation());
        let mut cached = self.comparison.versions.graph.borrow_mut();
        match &*cached {
            Some(cached) if cached.key == key => cached.graph.clone(),
            _ => {
                let graph = Rc::new(Graph::new(book));
                *cached = Some(CachedGraph {
                    key,
                    graph: graph.clone(),
                });
                graph
            }
        }
    }

    fn select_version(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        let ui = &mut self.comparison.versions;
        match item {
            Item::Branch(id) => {
                ui.branch = Some(id);
                ui.checkpoint = None;
            }
            Item::Checkpoint(id) => ui.checkpoint = Some(id),
        }
        ui.list_focus.focus(window, cx);
        cx.notify();
    }

    fn move_checkpoint(
        &mut self,
        move_to: impl FnOnce(Option<usize>, usize) -> usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let graph = self.version_graph();
        let ui = &self.comparison.versions;
        let ix = ui
            .checkpoint
            .map(Item::Checkpoint)
            .or(ui.branch.map(Item::Branch))
            .and_then(|item| graph.position(item));
        let next = move_to(ix, graph.rows.len() - 1);
        ui.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
        self.select_version(graph.rows[next].item, window, cx);
    }

    fn restore_checkpoint(&mut self, from_list: bool, window: &mut Window, cx: &mut Context<Self>) {
        let ui = &self.comparison.versions;
        if let Some(id) = ui.checkpoint {
            let restore = if from_list {
                &ui.list_focus
            } else {
                &ui.restore_focus
            }
            .clone();
            self.open_version_dialog(DialogKind::Restore(id), restore, window, cx);
        }
    }

    fn switch_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self
            .comparison
            .versions
            .branch
            .filter(|id| *id != self.session.versions().active_branch())
        else {
            return;
        };
        self.after_plugin_flush(window, cx, move |app, result, window, cx| {
            if let Err(error) =
                result.and_then(|()| app.request_version(VersionOp::Switch(id), window, cx))
            {
                app.version_failed(error, cx);
            }
        });
    }

    pub(super) fn version_history(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let ui = &self.comparison.versions;
        let book = self.session.versions();
        let active = book.current();
        let branch = ui.branch.and_then(|id| book.branch(id)).unwrap_or(active);
        let blocked = self.version_blocked(cx);
        let selected_branch = branch.id();
        let label = SharedString::from(branch.name().to_owned());
        let branches_enabled = book.branches().len() > 1;
        let view = cx.weak_entity();
        let selector = button("history-branch", label.clone())
            .outline()
            .track_focus(&ui.branch_focus)
            .flex_1()
            .min_w_0()
            .justify_start()
            .accessibility_label(format!(
                "{}: {label}",
                if active.id() == selected_branch {
                    h::ACTIVE
                } else {
                    h::BRANCH
                }
                .text(cx)
            ))
            .tooltip(label)
            .disabled(!branches_enabled || blocked.is_some())
            .dropdown_menu(move |mut menu, _, cx| {
                let Some(app) = view.upgrade() else {
                    return menu;
                };
                for branch in app.read(cx).session.versions().branches() {
                    let id = branch.id();
                    let view = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(branch.name().to_owned())
                            .checked(id == selected_branch)
                            .on_click(move |_, _, cx| {
                                view.update(cx, |app, cx| {
                                    app.comparison.versions.branch = Some(id);
                                    cx.notify();
                                })
                                .ok();
                            }),
                    );
                }
                menu
            });
        let checkpoint = ui.checkpoint;
        let state_key = (
            self.session.origin(),
            self.session.revision(),
            book.generation(),
        );
        let changed = match ui.checkpoint_state.get() {
            Some(state) if state.key == state_key => state.changed,
            _ => {
                let changed = self.session.changed_since_checkpoint();
                ui.checkpoint_state.set(Some(CheckpointState {
                    key: state_key,
                    changed,
                }));
                changed
            }
        };
        column()
            .id("version-history")
            .min_h_0()
            .min_w_0()
            .flex_1()
            .key_context(CONTEXT)
            .gap_1()
            .px_2()
            .py_2()
            .child(
                row()
                    .gap_1()
                    .child(heading(h::BRANCH.text(cx)).flex_none())
                    .child(selector)
                    .child(
                        button("history-switch", h::SWITCH.text(cx))
                            .outline()
                            .track_focus(&ui.switch_focus)
                            .disabled(blocked.is_some() || active.id() == branch.id())
                            .on_click(cx.listener(|app, _, w, cx| app.switch_branch(w, cx))),
                    )
                    .when(branch.working().is_some(), |row| {
                        row.child(
                            button("history-compare-branch", music_copy::COMPARE.text(cx))
                                .outline()
                                .track_focus(&ui.compare_branch_focus)
                                .disabled(self.version_pending())
                                .on_click(cx.listener(move |app, _, w, cx| {
                                    app.compare_history(
                                        music::HistorySource::Branch(selected_branch),
                                        false,
                                        w,
                                        cx,
                                    );
                                })),
                        )
                    }),
            )
            .child(
                row()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        button("history-new-branch", h::NEW_BRANCH.text(cx))
                            .outline()
                            .track_focus(&ui.new_branch_focus)
                            .disabled(blocked.is_some())
                            .on_click(cx.listener(move |app, _, w, cx| {
                                app.open_version_dialog(
                                    DialogKind::Branch {
                                        checkpoint,
                                        from: VersionFrom::Working,
                                        switch: false,
                                    },
                                    app.comparison.versions.new_branch_focus.clone(),
                                    w,
                                    cx,
                                )
                            })),
                    )
                    .child(
                        button("history-new-checkpoint", h::NEW_CHECKPOINT.text(cx))
                            .outline()
                            .track_focus(&ui.checkpoint_focus)
                            .disabled(blocked.is_some())
                            .on_click(cx.listener(|app, _, w, cx| {
                                app.open_version_dialog(
                                    DialogKind::Checkpoint,
                                    app.comparison.versions.checkpoint_focus.clone(),
                                    w,
                                    cx,
                                )
                            })),
                    )
                    .when(branch.working().is_some(), |row| {
                        row.child(
                            button("history-merge", music_copy::MERGE_MENU.text(cx))
                                .outline()
                                .track_focus(&ui.merge_focus)
                                .disabled(blocked.is_some())
                                .on_click(cx.listener(move |app, _, w, cx| {
                                    app.request_merge(selected_branch, w, cx)
                                })),
                        )
                    }),
            )
            .child({
                let status = blocked.map_or_else(
                    || {
                        if active.head().is_none() {
                            h::CHECKPOINTS_EMPTY.text(cx)
                        } else if changed {
                            h::CHANGED.text(cx)
                        } else {
                            h::UNCHANGED.text(cx)
                        }
                    },
                    |blocked| blocked.text(cx),
                );
                div()
                    .id("history-checkpoint-status")
                    .role(Role::Label)
                    .aria_label(status)
                    .test_support()
                    .flex_none()
                    .truncate()
                    .text_color(p.secondary)
                    .child(status)
            })
            .child(
                row()
                    .gap_1()
                    .child(heading(h::CHECKPOINTS.text(cx)).flex_1())
                    .child(
                        button("history-compare-checkpoint", music_copy::COMPARE.text(cx))
                            .outline()
                            .accessibility_label(music_copy::CHECKPOINT.text(cx))
                            .track_focus(&ui.compare_checkpoint_focus)
                            .disabled(self.version_pending() || checkpoint.is_none())
                            .on_click(cx.listener(move |app, _, w, cx| {
                                if let Some(id) = checkpoint {
                                    app.compare_history(
                                        music::HistorySource::Checkpoint(id),
                                        false,
                                        w,
                                        cx,
                                    );
                                }
                            })),
                    )
                    .child(
                        button("history-restore", h::RESTORE_MENU.text(cx))
                            .outline()
                            .track_focus(&ui.restore_focus)
                            .disabled(blocked.is_some() || checkpoint.is_none())
                            .on_click(
                                cx.listener(|app, _, w, cx| app.restore_checkpoint(false, w, cx)),
                            ),
                    ),
            )
            .child(self.checkpoint_list(p, cx))
            .child(
                self.project_history(p, cx)
                    .id("history-edits")
                    // As wide as the scrollbar, so that it covers nothing.
                    .pr_4()
                    .max_h_24()
                    .overflow_y_scrollbar(),
            )
    }

    fn checkpoint_list(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let ui = &self.comparison.versions;
        let graph = self.version_graph();
        let view = cx.weak_entity();
        let items = uniform_list("checkpoint-rows", graph.rows.len(), move |range, _, cx| {
            let Some(app) = view.upgrade() else {
                return Vec::new();
            };
            let app = app.read(cx);
            let book = app.session.versions();
            range
                .filter_map(|ix| match graph.rows.get(ix)?.item {
                    Item::Branch(id) => {
                        Some(app.branch_row(book.branch(id)?, (&graph, ix), p, &view, cx))
                    }
                    Item::Checkpoint(id) => {
                        Some(app.checkpoint_row(book.checkpoint(id)?, (&graph, ix), p, &view, cx))
                    }
                })
                .collect()
        })
        .track_scroll(&ui.scroll)
        .size_full();
        let scroll = ui.scroll.0.borrow().base_handle.clone();
        column()
            .id("history-checkpoints")
            .role(Role::ListBox)
            .aria_label(h::CHECKPOINTS.text(cx))
            .test_support()
            .track_focus(&ui.list_focus)
            .min_h_0()
            .flex_1()
            .relative()
            .border_1()
            .border_color(p.hairline)
            .focus_visible(|d| d.border_color(p.accent))
            .key_context(LIST)
            .on_action(cx.listener(|app, _: &Previous, w, cx| {
                app.move_checkpoint(|ix, _| ix.unwrap_or_default().saturating_sub(1), w, cx)
            }))
            .on_action(cx.listener(|app, _: &Next, w, cx| {
                app.move_checkpoint(|ix, last| ix.map_or(0, |ix| (ix + 1).min(last)), w, cx)
            }))
            .on_action(cx.listener(|app, _: &First, w, cx| app.move_checkpoint(|_, _| 0, w, cx)))
            .on_action(
                cx.listener(|app, _: &Last, w, cx| app.move_checkpoint(|_, last| last, w, cx)),
            )
            .on_action(cx.listener(|app, _: &Restore, w, cx| {
                if app.comparison.versions.checkpoint.is_some() {
                    app.restore_checkpoint(true, w, cx);
                } else {
                    app.switch_branch(w, cx);
                }
            }))
            .on_action(cx.listener(|app, _: &Leave, w, cx| {
                app.comparison.versions.checkpoint = None;
                app.focus.focus(w, cx);
                cx.notify();
            }))
            .child(items)
            .vertical_scrollbar(&scroll)
    }

    fn branch_row(
        &self,
        branch: &Branch,
        (graph, ix): (&Graph, usize),
        p: Palette,
        view: &WeakEntity<Self>,
        cx: &App,
    ) -> Button {
        let id = branch.id();
        let ui = &self.comparison.versions;
        let name = SharedString::from(branch.name().to_owned());
        let state = if id == self.session.versions().active_branch() {
            h::WORKING_COPY_ACTIVE
        } else {
            h::WORKING_COPY
        }
        .text(cx);
        let summary = SharedString::from(format!("{name} · {state}"));
        version_row(
            ("history-branch-row", id.get()),
            ui.checkpoint.is_none() && ui.branch == Some(id),
            summary,
            Item::Branch(id),
            view,
        )
        .child(graph.gutter(ix, Mark::Square, p))
        .child(
            version_text()
                .child(div().w_full().truncate().child(name))
                .child(muted(state, p).w_full().truncate()),
        )
    }

    fn checkpoint_row(
        &self,
        item: &Checkpoint,
        (graph, ix): (&Graph, usize),
        p: Palette,
        view: &WeakEntity<Self>,
        cx: &App,
    ) -> Button {
        let locale = Locale::get(cx);
        let book = self.session.versions();
        let id = item.id();
        let label = h::checkpoint_label(locale, item);
        let author = h::checkpoint_author(locale, item.author());
        let branch = book
            .branch(item.branch())
            .map_or("", |branch| branch.name());
        let merged = book.merge_parents(id);
        let merged = merged.iter().filter_map(|&id| {
            let branch = book.checkpoint(id)?.branch();
            Some(book.branch(branch)?.name())
        });
        let parent = h::checkpoint_parents(
            locale,
            item.parent().and_then(|id| book.checkpoint(id)),
            merged,
        );
        let time = i64::try_from(item.created_at_ms())
            .ok()
            .and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok())
            .map(|time| {
                time.to_zoned_datetime(jiff::tz::TimeZone::UTC)
                    .strftime("%Y-%m-%d %H:%M UTC")
                    .to_string()
            })
            .unwrap_or_else(|| "—".into());
        let unsaved = !self.session.checkpoint_is_saved(id);
        let summary =
            SharedString::from(format!("{label} · {branch} · {parent} · {author} · {time}"));
        let mark = match item.reason() {
            VersionReason::Manual | VersionReason::Merge => Mark::Filled,
            _ => Mark::Hollow,
        };
        version_row(
            ("history-checkpoint-row", id.get()),
            self.comparison.versions.checkpoint == Some(id),
            summary,
            Item::Checkpoint(id),
            view,
        )
        .child(graph.gutter(ix, mark, p))
        .child(
            version_text()
                .child(
                    row()
                        .w_full()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(label.into_owned()),
                        )
                        .when(unsaved, |d| {
                            d.child(muted(h::UNSAVED.text(cx), p).flex_none())
                        }),
                )
                .child(muted(format!("{branch} · {parent}"), p).w_full().truncate())
                .child(muted(format!("{author} · {time}"), p).w_full().truncate()),
        )
    }

    pub(crate) fn version_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ui = &self.comparison.versions;
        let dialog = ui.dialog.as_ref()?;
        let p = palette(cx);
        let pending = self.version_pending();
        let title = match &dialog.kind {
            DialogKind::Checkpoint => h::CHECKPOINT_TITLE,
            DialogKind::Branch { .. } => h::NEW_BRANCH_TITLE,
            DialogKind::Restore(_) => h::RESTORE_TITLE,
            DialogKind::RestoreChanges(_) => music_copy::RESTORE_CHANGES_TITLE,
            DialogKind::Passage(_) => music_copy::PASSAGE_TITLE,
        };
        let ready = match &dialog.kind {
            DialogKind::RestoreChanges(plan) => !plan.blocked(),
            DialogKind::Passage(form) => form.passage(&self.session, cx).is_ok(),
            _ => true,
        };
        let (form, submit) = match &dialog.kind {
            DialogKind::Checkpoint => (
                self.version_name_field(h::CHECKPOINT_NAME, cx),
                h::CREATE_CHECKPOINT,
            ),
            &DialogKind::Branch {
                checkpoint,
                from,
                switch,
            } => {
                let source = |id: &'static str, label: SharedString, choice| {
                    button(id, label.clone())
                        .outline()
                        .selected(from == choice)
                        .disabled(pending)
                        .min_w_0()
                        .max_w_full()
                        .tooltip(label)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if let Some(dialog) = &mut app.comparison.versions.dialog
                                && let DialogKind::Branch { from, .. } = &mut dialog.kind
                            {
                                *from = choice;
                                dialog.error = None;
                                cx.notify();
                            }
                        }))
                };
                let checkpoint = checkpoint.and_then(|id| self.session.versions().checkpoint(id));
                let form = self
                    .version_name_field(h::BRANCH_NAME, cx)
                    .child(heading(h::START_FROM.text(cx)))
                    .child(
                        row()
                            .gap_2()
                            .flex_wrap()
                            .child(source(
                                "history-from-working",
                                h::WORKING.text(cx).into(),
                                VersionFrom::Working,
                            ))
                            .when_some(checkpoint, |d, item| {
                                d.child(source(
                                    "history-from-checkpoint",
                                    SharedString::from(
                                        h::checkpoint_label(Locale::get(cx), item).into_owned(),
                                    ),
                                    VersionFrom::Checkpoint(item.id()),
                                ))
                            }),
                    )
                    .child(
                        Checkbox::new("history-switch-after-create")
                            .label(h::SWITCH_AFTER_CREATE.text(cx))
                            .checked(switch)
                            .disabled(pending)
                            .on_click(cx.listener(|app, checked, _, cx| {
                                if let Some(dialog) = &mut app.comparison.versions.dialog
                                    && let DialogKind::Branch { switch, .. } = &mut dialog.kind
                                {
                                    *switch = *checked;
                                    cx.notify();
                                }
                            })),
                    );
                (form, h::CREATE_BRANCH)
            }
            DialogKind::RestoreChanges(plan) => {
                (self.restore_changes_form(plan, pending, p, cx), h::RESTORE)
            }
            DialogKind::Passage(form) => {
                (self.passage_dialog(form, pending, p, cx), music_copy::BRING)
            }
            &DialogKind::Restore(id) => {
                let locale = Locale::get(cx);
                let label = self
                    .session
                    .versions()
                    .checkpoint(id)
                    .map_or("—".into(), |item| h::checkpoint_label(locale, item));
                (
                    column().child(h::restore_scope(
                        locale,
                        &label,
                        self.session.versions().current().name(),
                    )),
                    h::RESTORE,
                )
            }
        };
        Some(
            import_backdrop(p)
                .id("history-dialog")
                .role(Role::Dialog)
                .aria_label(title.text(cx))
                .test_support()
                .px_4()
                .child(
                    import_card(p)
                        .focus_trap("history-dialog-trap", &ui.trap)
                        .child(heading(title.text(cx)))
                        .child(form)
                        .when(pending, |d| d.child(muted(h::WRITING_RECOVERY.text(cx), p)))
                        .when_some(dialog.error.as_ref(), |d, error| {
                            let label = error.render(cx);
                            d.child(
                                div()
                                    .id("history-dialog-error")
                                    .role(Role::Alert)
                                    .test_support()
                                    .aria_label(label.clone())
                                    .max_h_24()
                                    .overflow_y_scrollbar()
                                    .child(label),
                            )
                        })
                        .child(
                            row()
                                .gap_2()
                                .justify_end()
                                .child(
                                    button(
                                        "history-dialog-cancel",
                                        messages::project::CANCEL.text(cx),
                                    )
                                    .disabled(pending)
                                    .on_click(cx.listener(
                                        |app, _, w, cx| {
                                            app.dismiss_version_dialog(w, cx);
                                        },
                                    )),
                                )
                                .child(
                                    button("history-dialog-confirm", submit.text(cx))
                                        .primary()
                                        .disabled(pending || !ready)
                                        .on_click(cx.listener(|app, _, w, cx| {
                                            app.submit_version_dialog(w, cx)
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn version_name_field(&self, label: Message, cx: &App) -> Div {
        column().gap_1().child(label.text(cx)).child(
            text_input(&self.comparison.versions.input, cx)
                .id("history-name")
                .accessibility_id("history-name")
                .aria_label(label.text(cx))
                .disabled(self.version_pending()),
        )
    }
}

fn version_row(
    id: (&'static str, u64),
    selected: bool,
    summary: SharedString,
    item: Item,
    view: &WeakEntity<FoilApp>,
) -> Button {
    let view = view.clone();
    Button::new(id)
        .ghost()
        .xsmall()
        .tab_stop(false)
        .role(Role::ListBoxOption)
        .selected(selected)
        .aria_selected(selected)
        .w_full()
        .h_12()
        .pl_2()
        // As wide as the scrollbar, so that it covers nothing.
        .pr_4()
        .justify_start()
        .accessibility_label(summary.clone())
        .tooltip(summary)
        .on_click(move |_, window, cx| {
            view.update(cx, |app, cx| app.select_version(item, window, cx))
                .ok();
        })
}

fn version_text() -> Div {
    column().flex_1().min_w_0().items_start().text_xs()
}
