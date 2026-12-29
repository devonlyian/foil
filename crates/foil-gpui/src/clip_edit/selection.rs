use super::RangeEnds;
use crate::arrange::FoilApp;
use foil_project::{
    session::{
        ChannelId, Clip, ClipId,
        editing::{ClipAction, ClipDelta, Selection},
    },
    time::Time,
};
use gpui_kit::{Context, Window};
use std::{ops::Range, sync::Arc};

impl FoilApp {
    pub(crate) fn set_clip_selection(
        &mut self,
        selection: Option<Selection>,
        primary: Option<ClipId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editing) = &self.clip_edit else {
            return;
        };
        let mut next_primary = None;
        let mut channel = self.selected;
        let mut range = None;
        let selection = match selection {
            Some(Selection::Clips(mut ids)) => {
                ids.sort_unstable();
                ids.dedup();
                ids.retain(|id| self.time.clip(*id).is_some());
                next_primary = primary
                    .filter(|id| ids.binary_search(id).is_ok())
                    .or_else(|| self.first_selected_clip(&ids));
                next_primary.map(|id| {
                    channel = self.time.clip(id).unwrap().channel();
                    self.last_clips.insert(channel, id);
                    Selection::Clips(ids)
                })
            }
            Some(Selection::Range { tracks, time }) if self.valid_clip_range(&tracks, &time) => {
                channel = tracks[0];
                range = Some(RangeEnds {
                    anchor: (channel, time.start),
                    active: (*tracks.last().unwrap(), time.end),
                });
                Some(Selection::Range { tracks, time })
            }
            _ => None,
        };
        if editing.primary != next_primary {
            self.audio_view = Default::default();
        }
        if editing.primary != next_primary || self.selected != channel {
            self.end_adjustment_drag(window, cx);
        }
        let editing = self.clip_edit.as_mut().unwrap();
        editing.selection = selection;
        editing.primary = next_primary;
        editing.range = range;
        self.selected = channel;
        self.reconcile_piano(cx);
        self.sync_take_track();
        self.refresh_music_comparison(cx);
    }

    fn first_selected_clip(&self, ids: &[ClipId]) -> Option<ClipId> {
        ids.iter().copied().min_by_key(|&id| {
            let clip = self.time.clip(id).unwrap();
            (
                self.time.track_index(clip.channel()),
                clip.time_range().unwrap().start,
                id,
            )
        })
    }

    fn valid_clip_range(&self, tracks: &[ChannelId], time: &Range<Time>) -> bool {
        time.start < time.end
            && tracks.first().is_some_and(|&first| {
                self.time
                    .track_index(first)
                    .is_some_and(|ix| self.time.tracks()[ix..].starts_with(tracks))
            })
    }

    pub(crate) fn clip_selected(&self, id: ClipId) -> bool {
        if let Some(editing) = &self.clip_edit {
            matches!(&editing.selection, Some(Selection::Clips(ids)) if ids.binary_search(&id).is_ok())
        } else {
            self.last_clips.get(&self.selected) == Some(&id)
        }
    }

    pub(crate) fn clear_clip_selection(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(editing) = &self.clip_edit else {
            return false;
        };
        if editing.selection.is_none() && editing.range.is_none() {
            return false;
        }
        let timeline_focus = window
            .focused(cx)
            .is_some_and(|focus| editing.timeline_focus.contains(&focus, window));
        self.set_clip_selection(None, None, window, cx);
        if timeline_focus {
            self.focus_clip_selection(window, cx);
        }
        self.refresh_waveforms(window);
        cx.notify();
        true
    }

    pub(crate) fn toggle_clip(
        &mut self,
        id: ClipId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.time.clip(id).is_none() {
            return false;
        }
        let Some(editing) = &mut self.clip_edit else {
            return false;
        };
        let mut ids = match editing.selection.take() {
            Some(Selection::Clips(ids)) => ids,
            _ => Vec::new(),
        };
        let primary = match ids.binary_search(&id) {
            Ok(ix) => {
                ids.remove(ix);
                editing.primary
            }
            Err(ix) => {
                ids.insert(ix, id);
                Some(id)
            }
        };
        self.set_clip_selection(Some(Selection::Clips(ids)), primary, window, cx);
        true
    }

    pub(crate) fn toggle_clip_selection(
        &mut self,
        id: ClipId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.toggle_clip(id, window, cx) {
            return;
        }
        self.focus_visible_clip_selection(Some(id), window, cx);
        self.refresh_waveforms(window);
        cx.notify();
    }

    fn reveal_clip_selection(&mut self, window: &Window) {
        let tempo = self.session.tempo();
        let first_track = self.selected;
        let (beats, last_track) = if let Some(clip) = self.selected_clip() {
            (clip.beat_range(tempo), first_track)
        } else if let Some(Selection::Range { time, tracks }) = self
            .clip_edit
            .as_ref()
            .and_then(|editing| editing.selection.as_ref())
        {
            (
                tempo.beat_at(time.start)..tempo.beat_at(time.end),
                *tracks.last().unwrap(),
            )
        } else {
            return;
        };

        if !self.timeline_tracks_visible(first_track, last_track, window) {
            self.reveal_timeline_channel(first_track, window);
        }
        let view = self.time.viewport();
        if beats.end <= view.first || beats.start >= view.first + view.span {
            self.reveal_beat(beats.start);
        }
    }

    pub(crate) fn focus_clip_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reveal_clip_selection(window);
        if !self.layout(window).show_arrange {
            self.focus.focus(window, cx);
        } else if let Some(id) = self.clip_id() {
            self.focus_timeline_clip(id, window, cx);
        } else if self.selected.can_send()
            && self.time.first_clip(self.selected).is_none()
            && self
                .clip_edit
                .as_ref()
                .is_some_and(|editing| editing.selection.is_none())
        {
            self.focus_timeline_channel(self.selected, window, cx);
        } else {
            self.time.focus_ruler(window, cx);
        }
    }

    /// Selects what a freeze or bounce put in the song, or what undoing it brought back.
    pub(crate) fn select_printed_clips(
        &mut self,
        clips: &[ClipId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let timeline_focus = self.focus.is_focused(window)
            || self.clip_edit.as_ref().is_some_and(|editing| {
                window
                    .focused(cx)
                    .is_some_and(|focus| editing.timeline_focus.contains(&focus, window))
            });
        self.set_clip_selection(Some(Selection::Clips(clips.to_vec())), None, window, cx);
        if timeline_focus {
            self.focus_clip_selection(window, cx);
        } else {
            self.reveal_clip_selection(window);
        }
    }

    pub(crate) fn reconcile_clip_selection(
        &mut self,
        delta: Option<&ClipDelta>,
        undo: bool,
        lost_channel: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editing) = &self.clip_edit else {
            return;
        };
        let prior_primary = editing.primary;
        let prior_selection = editing.selection.as_ref();
        let lost_primary = prior_primary.is_some_and(|id| self.time.clip(id).is_none());
        let (selection, focus_header, should_focus) = match delta {
            Some(delta) if matches!(delta.action(), ClipAction::Fade | ClipAction::Crossfade) => {
                return;
            }
            Some(delta) if !undo && delta.action() == ClipAction::Comp => {
                let ids: Vec<_> = delta
                    .result_ids()
                    .iter()
                    .copied()
                    .filter(|&id| {
                        self.time
                            .clip(id)
                            .is_some_and(|clip| clip.channel() == self.selected)
                    })
                    .collect();
                let selection = if ids.is_empty() {
                    prior_selection.cloned()
                } else {
                    Some(Selection::Clips(ids))
                };
                (selection, false, false)
            }
            Some(delta) if !undo => {
                if delta.action() == ClipAction::Delete {
                    (None, true, true)
                } else {
                    let selection = delta
                        .result_range()
                        .filter(|_| {
                            matches!(
                                delta.action(),
                                ClipAction::Move | ClipAction::Duplicate | ClipAction::Paste
                            )
                        })
                        .cloned()
                        .unwrap_or_else(|| Selection::Clips(delta.result_ids().to_vec()));
                    (Some(selection), false, true)
                }
            }
            Some(delta) if undo_affects_selection(delta, prior_selection, self.selected) => {
                let id = delta
                    .input_ids()
                    .first()
                    .copied()
                    .or_else(|| self.time.first_clip(self.selected));
                (id.map(|id| Selection::Clips(vec![id])), id.is_none(), true)
            }
            _ => match prior_selection {
                Some(Selection::Clips(ids))
                    if ids.iter().any(|id| self.time.clip(*id).is_none()) =>
                {
                    let all_gone = ids.iter().all(|id| self.time.clip(*id).is_none());
                    (Some(Selection::Clips(ids.clone())), all_gone, lost_primary)
                }
                Some(Selection::Range { tracks, time }) if !self.valid_clip_range(tracks, time) => {
                    (None, lost_channel, true)
                }
                _ if lost_channel => (None, true, true),
                _ => return,
            },
        };
        let timeline_focus = window
            .focused(cx)
            .is_some_and(|focus| editing.timeline_focus.contains(&focus, window));
        let layout = self.layout(window);
        let editor_focus = (!layout.show_arrange
            && layout.show_dock
            && self.panels.dock == Some(crate::layout::Dock::Edit)
            && !self.showing_takes())
        .then(|| self.audio_editor_ruler_focus())
        .filter(|focus| focus.is_rendered(window));
        let editor_focused = editor_focus
            .as_ref()
            .is_some_and(|focus| focus.is_focused(window));
        self.set_clip_selection(selection, prior_primary, window, cx);
        if !should_focus {
            return;
        }
        if self.typing(window, cx)
            || self.composing(cx)
            || self.audio_modal()
            || self.import.modal()
            || self.mixer.overlay_open()
            || self.replacing()
            || ((undo || delta.is_none())
                && !timeline_focus
                && !editor_focused
                && !self.focus.is_focused(window))
        {
            self.reveal_clip_selection(window);
        } else if let Some(focus) = editor_focus {
            focus.focus(window, cx);
        } else if focus_header && layout.show_arrange {
            self.focus_timeline_channel(self.selected, window, cx);
        } else {
            self.focus_clip_selection(window, cx);
        }
    }
}

fn undo_affects_selection(
    delta: &ClipDelta,
    selection: Option<&Selection>,
    channel: ChannelId,
) -> bool {
    match selection {
        Some(Selection::Clips(ids)) => delta
            .before()
            .iter()
            .chain(delta.after())
            .any(|(clip, _)| ids.binary_search(&clip.id()).is_ok()),
        Some(Selection::Range { tracks, time }) => {
            let intersection = |(clip, _): &(Arc<Clip>, f32)| {
                if !tracks.contains(&clip.channel()) {
                    return None;
                }
                let span = clip.time_range()?;
                let start = time.start.max(span.start);
                let end = time.end.min(span.end);
                if start >= end {
                    return None;
                }
                let source =
                    clip.source_time_range()?.start.ticks() + (start.ticks() - span.start.ticks());
                Some((
                    clip.id(),
                    clip.channel(),
                    clip.take_id(),
                    start,
                    end,
                    source,
                ))
            };
            delta
                .before()
                .iter()
                .filter_map(intersection)
                .ne(delta.after().iter().filter_map(intersection))
        }
        None => {
            // Delete leaves no selection, but its original row still identifies the edit.
            delta.action() == ClipAction::Delete
                && (matches!(delta.input_range(), Some(Selection::Range { tracks, .. }) if tracks.contains(&channel))
                    || delta
                        .before()
                        .iter()
                        .any(|(clip, _)| clip.channel() == channel))
        }
    }
}
