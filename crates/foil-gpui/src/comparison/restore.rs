use std::collections::{BTreeMap, BTreeSet, HashMap, btree_map::Entry};

use foil_audio::AuditionSide;
use foil_project::{
    review::music::{ChannelProperty, ClipProperty, MusicChange, MusicChangeKey, MusicChangeKind},
    session::{
        ChannelId, ClipId,
        versions::{
            ChangeSelection, RestoreIssue, RestoreReason, SongSnapshot, VersionError, VersionOp,
        },
    },
};

use super::{
    music::{MusicComparison, RestorePreview},
    music_copy as copy,
    versions::DialogKind,
    *,
};
use crate::messages::{Locale, history as h};

/// What confirming the dialog would do, checked against one revision of the working copy.
pub(super) struct RestorePlan {
    pub(super) selection: ChangeSelection,
    songs: [SongSnapshot; 2],
    source: SharedString,
    selected: Vec<ChangeGroup>,
    issues: Vec<RestoreIssue>,
    needed: Vec<ChangeGroup>,
    /// Tracks that would return without this many of their clips.
    partial_tracks: Vec<(ChannelId, usize)>,
}

/// Rows of one property on one track. A clip can carry thousands of notes.
struct ChangeGroup {
    kind: MusicChangeKind,
    key: MusicChangeKey,
    track: Option<ChannelId>,
    count: usize,
}

impl RestorePlan {
    pub(super) fn blocked(&self) -> bool {
        !self.issues.is_empty()
    }

    fn missing(&self) -> BTreeSet<MusicChangeKey> {
        self.issues
            .iter()
            .flat_map(|issue| issue.changes.iter().copied())
            .collect()
    }
}

fn groups<'a>(rows: impl Iterator<Item = &'a MusicChange>) -> Vec<ChangeGroup> {
    let mut groups = Vec::<ChangeGroup>::new();
    let mut known = HashMap::new();
    for row in rows {
        let (kind, key) = (row.kind(), row.key());
        let track = row.affected_tracks().next();
        let id = (
            copy::sign(kind),
            copy::property(key).in_locale(Locale::En),
            track,
        );
        let ix = *known.entry(id).or_insert_with(|| {
            groups.push(ChangeGroup {
                kind,
                key,
                track,
                count: 0,
            });
            groups.len() - 1
        });
        groups[ix].count += 1;
    }
    groups
}

/// Tracks picked from A whose own clips stay behind.
fn partial_tracks(
    rows: &[MusicChange],
    picked: &BTreeSet<MusicChangeKey>,
) -> Vec<(ChannelId, usize)> {
    let mut tracks = BTreeMap::new();
    for row in rows {
        if let MusicChangeKey::Channel(id, ChannelProperty::Presence) = row.key()
            && row.kind() == MusicChangeKind::Removed
            && picked.contains(&row.key())
        {
            tracks.insert(id, 0);
        }
    }
    for row in rows {
        if let MusicChangeKey::Clip(_, ClipProperty::Presence) = row.key()
            && !picked.contains(&row.key())
            && let Some(track) = row.before().and_then(|side| side.track)
            && let Entry::Occupied(mut count) = tracks.entry(track)
        {
            *count.get_mut() += 1;
        }
    }
    tracks.retain(|_, count| *count > 0);
    tracks.into_iter().collect()
}

fn track_name(songs: &[SongSnapshot; 2], id: ChannelId) -> &str {
    songs
        .iter()
        .rev()
        .flat_map(|song| song.channels().iter().chain(song.mastering()))
        .find(|channel| channel.id() == id)
        .map_or("—", |channel| channel.name())
}

fn clip_name(songs: &[SongSnapshot; 2], id: ClipId) -> &str {
    songs
        .iter()
        .rev()
        .flat_map(|song| song.clips())
        .find(|clip| clip.id() == id)
        .map_or("—", |clip| clip.name())
}

pub(super) fn reason(locale: Locale, reason: RestoreReason, songs: &[SongSnapshot; 2]) -> String {
    use RestoreReason as R;
    let track = |id| track_name(songs, id);
    let clip = |id| clip_name(songs, id);
    match reason {
        R::Track(id) => copy::needs_track(locale, track(id)),
        R::Return(id) => copy::needs_return(locale, track(id)),
        R::Group(id) => copy::needs_group(locale, track(id)),
        R::Sidechain(id) => copy::needs_sidechain(locale, track(id)),
        R::Inserts(id) => copy::whole_inserts(locale, track(id)),
        R::Instrument(id) => copy::whole_instrument(locale, track(id)),
        R::Frozen(id) => copy::whole_freeze(locale, track(id)),
        R::Send(source, target) => copy::whole_send(locale, track(source), track(target)),
        R::Clip(id) => copy::needs_clip(locale, clip(id)),
        R::ClipContents(id) => copy::needs_contents(locale, clip(id)),
        R::ClipAlignment(id) => copy::whole_placement(locale, clip(id)),
        R::TakeAlignment(_) => copy::TAKE_ALIGNMENT.in_locale(locale).into(),
        R::ClipOverlap(a, b) => copy::overlap(locale, clip(a), clip(b)),
        R::TooManyLayers(id) => copy::too_many_layers(locale, track(id)),
        R::StretchRange(id) => copy::stretch_range(locale, clip(id)),
        R::ClipSource(id) => copy::outside_source(locale, clip(id)),
        R::ClipEvents(id) => copy::outside_clip(locale, clip(id)),
        R::Take(_) => copy::NEEDS_TAKE.in_locale(locale).into(),
        R::Fades(a, b) if a == b => copy::clip_fades(locale, clip(a)),
        R::Fades(a, b) => copy::crossfade(locale, clip(a), clip(b)),
        R::Media(_) => copy::RELINKED.in_locale(locale).into(),
        R::TrackLimit => copy::TRACK_LIMIT.in_locale(locale).into(),
        R::ReturnLimit => copy::RETURN_LIMIT.in_locale(locale).into(),
        R::GroupLimit => copy::GROUP_LIMIT.in_locale(locale).into(),
        R::RoutingCycle => copy::ROUTING_CYCLE.in_locale(locale).into(),
        R::TimeRange => copy::TIME_LIMIT.in_locale(locale).into(),
    }
}

fn group_list(
    id: &'static str,
    songs: &[SongSnapshot; 2],
    groups: &[ChangeGroup],
    p: Palette,
    cx: &App,
) -> impl IntoElement {
    let lines: Vec<_> = groups
        .iter()
        .map(|group| {
            copy::change_group(
                Locale::get(cx),
                group.kind,
                copy::property(group.key),
                group.track.map(|track| track_name(songs, track)),
                group.count,
            )
        })
        .collect();
    div()
        .id(id)
        .role(Role::Label)
        .test_support()
        .aria_label(lines.join("\n"))
        .child(
            column()
                .max_h_20()
                .overflow_y_scrollbar()
                .text_color(p.secondary)
                .children(lines),
        )
}

impl MusicComparison {
    /// Reports whether every listed row is picked.
    fn all_picked(&self) -> bool {
        self.visible_len() != 0
            && self
                .visible_rows()
                .all(|row| self.restore_picked.contains(&row.key()))
    }
}

impl FoilApp {
    pub(super) fn pick_change(
        &mut self,
        key: MusicChangeKey,
        picked: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(music) = &mut self.comparison.music {
            music.pick([key], picked);
            self.update_restore_preview(cx);
            cx.notify();
        }
    }

    pub(super) fn toggle_all_changes(&mut self, cx: &mut Context<Self>) {
        if let Some(music) = &mut self.comparison.music {
            let picked = !music.all_picked();
            if picked || music.is_filtered() {
                // Rows hidden by the filter keep their state.
                let keys: Vec<_> = music.visible_rows().map(MusicChange::key).collect();
                music.pick(keys, picked);
            } else {
                // Also forgets choices that no longer differ.
                music.clear_picks();
            }
            self.update_restore_preview(cx);
            cx.notify();
        }
    }

    fn toggle_restore_preview(&mut self, cx: &mut Context<Self>) {
        let Some(music) = &mut self.comparison.music else {
            return;
        };
        let on = !music.preview.is_on();
        music.preview = if on {
            RestorePreview::Waiting
        } else {
            RestorePreview::Off
        };
        music.reset_prepared();
        if on {
            self.select_audition_side(AuditionSide::B, cx);
            self.update_restore_preview(cx);
        } else {
            self.refresh_music_comparison(cx);
        }
        cx.notify();
    }

    /// Renders the result of the current choice again if the user is listening to it.
    pub(super) fn update_restore_preview(&mut self, cx: &mut Context<Self>) {
        let Some(music) = self
            .comparison
            .music
            .as_ref()
            .filter(|music| music.preview.is_on())
        else {
            return;
        };
        if music.merge.is_some() {
            self.show_merge_result(cx);
            return;
        }
        let preview = if music.is_loading() {
            RestorePreview::Waiting
        } else if music.picked().is_empty() {
            RestorePreview::Off
        } else {
            match self.change_selection(music) {
                Some(selection) => match self
                    .session
                    .prepare_version(VersionOp::RestoreChanges(selection))
                {
                    Ok(restored) => RestorePreview::Ready(restored.song().clone()),
                    Err(VersionError::Blocked(_)) => {
                        RestorePreview::Blocked(copy::PREVIEW_BLOCKED.into())
                    }
                    Err(error) => RestorePreview::Blocked(h::version_error(error)),
                },
                None => RestorePreview::Waiting,
            }
        };
        if let Some(music) = &mut self.comparison.music {
            music.preview = preview;
            music.reset_prepared();
        }
        self.refresh_music_comparison(cx);
    }

    fn change_selection(&self, music: &MusicComparison) -> Option<ChangeSelection> {
        let source = music.restore_source().filter(|_| music.is_current(self))?;
        Some(ChangeSelection::new(
            &self.session,
            source,
            music.picked().clone(),
        ))
    }

    pub(super) fn request_change_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.version_blocked(cx).is_some() {
            return;
        }
        self.after_plugin_flush(window, cx, |app, result, window, cx| {
            match result.and_then(|()| app.restore_plan()) {
                Ok(plan) => {
                    let focus = app.comparison.versions.restore_changes_focus.clone();
                    app.open_version_dialog(
                        DialogKind::RestoreChanges(Box::new(plan)),
                        focus,
                        window,
                        cx,
                    );
                }
                Err(error) => app.version_failed(error, cx),
            }
        });
    }

    fn restore_plan(&self) -> Result<RestorePlan, messages::Notice> {
        let (music, selection) = self
            .comparison
            .music
            .as_ref()
            .and_then(|music| Some((music, self.change_selection(music)?)))
            .ok_or(h::STALE)?;
        let picked = music.picked();
        let issues = match self
            .session
            .prepare_version(VersionOp::RestoreChanges(selection.clone()))
        {
            Ok(_) => Vec::new(),
            Err(VersionError::Blocked(issues)) => issues,
            Err(error) => return Err(h::version_error(error)),
        };
        let rows = music.rows();
        let mut plan = RestorePlan {
            selection,
            songs: music.songs().clone(),
            source: music.source_label(),
            selected: groups(rows.iter().filter(|row| picked.contains(&row.key()))),
            issues,
            needed: Vec::new(),
            partial_tracks: partial_tracks(rows, picked),
        };
        let missing = plan.missing();
        plan.needed = groups(rows.iter().filter(|row| missing.contains(&row.key())));
        Ok(plan)
    }

    /// Adds the rows named by the plan to the user's selection and checks it again.
    fn include_needed_changes(&mut self, cx: &mut Context<Self>) {
        let Some(DialogKind::RestoreChanges(plan)) = self.comparison.versions.dialog_kind() else {
            return;
        };
        let missing = plan.missing();
        if let Some(music) = &mut self.comparison.music {
            music.pick(missing, true);
        }
        self.update_restore_preview(cx);
        match self.restore_plan() {
            Ok(plan) => self
                .comparison
                .versions
                .set_dialog_kind(DialogKind::RestoreChanges(Box::new(plan))),
            Err(error) => self.version_failed(error, cx),
        }
        cx.notify();
    }

    pub(super) fn restore_changes_form(
        &self,
        plan: &RestorePlan,
        pending: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = Locale::get(cx);
        let missing = plan.missing().len();
        column()
            .gap_2()
            .child(copy::restore_scope(
                locale,
                &plan.source,
                self.session.versions().current().name(),
            ))
            .child(group_list(
                "restore-selected",
                &plan.songs,
                &plan.selected,
                p,
                cx,
            ))
            .children(plan.partial_tracks.iter().map(|&(track, clips)| {
                status_label(
                    SharedString::from(format!("restore-partial-track-{track:?}")),
                    copy::without_clips(locale, track_name(&plan.songs, track), clips),
                    p.text,
                )
            }))
            .when(plan.blocked(), |form| {
                let reasons: Vec<_> = plan
                    .issues
                    .iter()
                    .map(|issue| reason(locale, issue.reason, &plan.songs))
                    .collect();
                form.child(heading(copy::BLOCKED.text(cx)))
                    .child(
                        div()
                            .id("restore-issues")
                            .role(Role::Alert)
                            .test_support()
                            .aria_label(reasons.join("\n"))
                            .child(column().max_h_20().overflow_y_scrollbar().children(reasons)),
                    )
                    .when(missing > 0, |form| {
                        form.child(heading(copy::NEEDED.text(cx)))
                            .child(group_list(
                                "restore-needed",
                                &plan.songs,
                                &plan.needed,
                                p,
                                cx,
                            ))
                            .child(
                                row().child(
                                    button("restore-include", copy::include(locale, missing))
                                        .outline()
                                        .disabled(pending)
                                        .on_click(cx.listener(|app, _, _, cx| {
                                            app.include_needed_changes(cx)
                                        })),
                                ),
                            )
                    })
                    .when(
                        plan.issues.iter().any(|issue| issue.changes.is_empty()),
                        |form| form.child(muted(copy::UNCHECK.text(cx), p)),
                    )
            })
    }

    pub(super) fn restore_changes_bar(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let Some(music) = &self.comparison.music else {
            return column();
        };
        let blocked = self.version_blocked(cx);
        let count = music.picked().len();
        column()
            .flex_none()
            .gap_1()
            // The open dialog is itself the reason, and a new line would shift the list behind it.
            .when_some(
                blocked.filter(|_| !self.version_dialog_open()),
                |bar, reason| {
                    bar.child(status_label(
                        "restore-blocked",
                        reason.text(cx),
                        p.secondary,
                    ))
                },
            )
            .child(
                row()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        button(
                            "restore-pick-all",
                            match (music.is_filtered(), music.all_picked()) {
                                (false, false) => copy::PICK_ALL,
                                (false, true) => copy::CLEAR_PICKS,
                                (true, false) => copy::PICK_SHOWN,
                                (true, true) => copy::CLEAR_SHOWN,
                            }
                            .text(cx),
                        )
                        .outline()
                        .disabled(music.visible_len() == 0)
                        .on_click(cx.listener(|app, _, _, cx| app.toggle_all_changes(cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        button("restore-preview", copy::PREVIEW_RESTORE.text(cx))
                            .outline()
                            .selected(music.preview.is_on())
                            .toggled(music.preview.is_on())
                            .disabled(count == 0 && !music.preview.is_on())
                            .on_click(cx.listener(|app, _, _, cx| app.toggle_restore_preview(cx))),
                    )
                    .child(
                        button("history-restore-changes", copy::RESTORE_CHANGES.text(cx))
                            .primary()
                            .track_focus(&self.comparison.versions.restore_changes_focus)
                            .disabled(blocked.is_some() || count == 0)
                            .on_click(
                                cx.listener(|app, _, w, cx| app.request_change_restore(w, cx)),
                            ),
                    ),
            )
    }
}
