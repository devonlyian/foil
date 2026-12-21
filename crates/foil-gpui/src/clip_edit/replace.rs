use std::{collections::BTreeSet, ops::Range};

use foil_project::session::{Session, editing::ClipPreview};
use gpui_kit::{
    base::FocusTrapElement as _,
    component::{button::ButtonVariants as _, scroll::ScrollableElement as _},
};

use super::*;
use crate::{
    arrange::{button, column, row},
    theme::{palette, unit},
};

pub(crate) struct PendingReplace {
    edit: ClipEdit,
    preview: ClipPreview,
    restore: Option<FocusHandle>,
    affected: usize,
    position: Range<Time>,
    tracks: SharedString,
}

impl PendingReplace {
    fn new(
        edit: ClipEdit,
        preview: ClipPreview,
        restore: Option<FocusHandle>,
        session: &Session,
    ) -> Self {
        let affected = preview.replaced().chunk_by(|a, b| a.0 == b.0).count();
        let (time, tracks) =
            if let Some(Selection::Range { tracks, time }) = preview.destination_range() {
                (time.clone(), track_names(session, tracks.iter().copied()))
            } else {
                let mut time = Range {
                    start: Time::from_ticks(u64::MAX),
                    end: Time::ZERO,
                };
                let mut tracks = BTreeSet::new();
                for (track, range) in preview.destinations() {
                    time.start = time.start.min(range.start);
                    time.end = time.end.max(range.end);
                    tracks.insert(*track);
                }
                (time, track_names(session, tracks))
            };
        Self {
            affected,
            position: time,
            tracks: tracks.into(),
            edit,
            preview,
            restore,
        }
    }
}

fn track_names(session: &Session, ids: impl IntoIterator<Item = ChannelId>) -> String {
    let mut names = String::new();
    for channel in ids.into_iter().filter_map(|id| session.channel(id)) {
        if !names.is_empty() {
            names.push_str(", ");
        }
        names.push_str(channel.name());
    }
    names
}

impl FoilApp {
    pub(crate) fn request_clip_edit(
        &mut self,
        edit: ClipEdit,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.clip_pointer_allowed(w, cx) || self.time.gesturing() {
            return;
        }
        self.submit_clip_edit(edit, w, cx);
    }

    pub(super) fn submit_clip_edit(
        &mut self,
        edit: ClipEdit,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.session.preview_clips(&edit) {
            Ok(preview) if preview.is_empty() => {}
            Ok(preview)
                if preview.replacement_count() == 0 && preview.fade_changes().is_empty() =>
            {
                self.execute(Command::EditClips(edit), w, cx)
            }
            Ok(preview) => {
                let restore = w.focused(cx);
                self.cancel_import_for_edit(w, cx);
                let Some(editing) = &mut self.clip_edit else {
                    return;
                };
                editing.pending = Some(PendingReplace::new(edit, preview, restore, &self.session));
                editing.replace_cancel.focus(w, cx);
                cx.notify();
            }
            Err(error) => self.report_clip_error(error, cx),
        }
    }

    pub(crate) fn cancel_replace(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(pending) = self
            .clip_edit
            .as_mut()
            .and_then(|editing| editing.pending.take())
        else {
            return false;
        };
        let reenabled = pending
            .restore
            .as_ref()
            .filter(|focus| !focus.is_rendered(w))
            .cloned();
        self.restore_replace_focus(pending.restore, w, cx);
        if let Some(restore) = reenabled {
            // A disabled trigger can rejoin the focus tree as the dialog closes.
            let fallback = w.focused(cx);
            w.on_next_frame(move |w, cx| {
                if w.focused(cx) == fallback && restore.is_rendered(w) {
                    restore.focus(w, cx);
                }
            });
        }
        cx.notify();
        true
    }

    fn confirm_replace(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self
            .clip_edit
            .as_mut()
            .and_then(|editing| editing.pending.take())
        else {
            return;
        };
        self.restore_replace_focus(pending.restore, w, cx);
        if pending.edit.origin() != self.session.origin()
            || pending.edit.base_revision() != self.session.revision()
        {
            self.report_clip_error(EditError::StaleClipEdit, cx);
        } else {
            self.execute(Command::EditClips(pending.edit), w, cx);
        }
    }

    fn restore_replace_focus(
        &self,
        restore: Option<FocusHandle>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(focus) = restore.filter(|focus| focus.is_rendered(w)) {
            focus.focus(w, cx);
        } else if self.layout(w).show_arrange {
            self.time.focus_ruler(w, cx);
        } else {
            self.focus.focus(w, cx);
        }
    }

    pub(crate) fn replace_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let editing = self.clip_edit.as_ref()?;
        let pending = editing.pending.as_ref()?;
        let p = palette(cx);
        let replacing = pending.preview.replacement_count() != 0;
        let title = if replacing {
            m::REPLACE_TITLE
        } else {
            m::FADE_IMPACT_TITLE
        }
        .text(cx);
        let affected_fades = pending
            .preview
            .fade_changes()
            .iter()
            .filter_map(|&id| self.session.clip(id))
            .map(|clip| clip.name())
            .collect::<Vec<_>>()
            .join(", ");
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .px_4()
                .bg(p.bg.opacity(0.72))
                .child(
                    column()
                        .id("replace-dialog")
                        .test_support()
                        .role(Role::AlertDialog)
                        .aria_label(title)
                        .w(unit(420.))
                        .max_w_full()
                        .p_4()
                        .gap_2()
                        .rounded_lg()
                        .border_1()
                        .border_color(p.outline)
                        .bg(p.panel)
                        .key_context("FoilModal")
                        .capture_key_down(|event, _, cx| {
                            if event.is_held
                                && matches!(event.keystroke.key.as_str(), "enter" | "space")
                            {
                                cx.stop_propagation();
                            }
                        })
                        .focus_trap("replace-dialog-focus", &editing.replace_trap)
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .when(replacing, |dialog| {
                            dialog.child(div().text_sm().child(m::replacement_impact(
                                crate::messages::Locale::get(cx),
                                pending.preview.replacement_count(),
                                pending.affected,
                            )))
                        })
                        .when(!pending.preview.fade_changes().is_empty(), |dialog| {
                            dialog.child(div().text_sm().child(
                                crate::messages::adjustment::affected_fades(
                                    crate::messages::Locale::get(cx),
                                    &affected_fades,
                                ),
                            ))
                        })
                        .when(pending.preview.destination_range().is_some(), |dialog| {
                            dialog.child(div().text_sm().child(m::REPLACE_RANGE.text(cx)))
                        })
                        .when(!pending.position.is_empty(), |dialog| {
                            dialog.child(div().text_xs().text_color(p.secondary).child(
                                m::destination_time(
                                    crate::messages::Locale::get(cx),
                                    &pending.position,
                                    self.session.tempo(),
                                ),
                            ))
                        })
                        .child(
                            div()
                                .id("replace-tracks")
                                .max_h_20()
                                .overflow_y_scrollbar()
                                .text_xs()
                                .text_color(p.secondary)
                                .child(pending.tracks.clone()),
                        )
                        .child(
                            row()
                                .justify_end()
                                .gap_2()
                                .child(
                                    button("cancel-replace", m::CANCEL.text(cx))
                                        .track_focus(&editing.replace_cancel)
                                        .on_click(cx.listener(|app, _, w, cx| {
                                            app.cancel_replace(w, cx);
                                        })),
                                )
                                .child(
                                    button(
                                        "confirm-replace",
                                        if replacing { m::REPLACE } else { m::APPLY_EDIT }.text(cx),
                                    )
                                    .when(replacing, |button| button.danger())
                                    .when(!replacing, |button| button.outline())
                                    .on_click(
                                        cx.listener(|app, _, w, cx| app.confirm_replace(w, cx)),
                                    ),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}
