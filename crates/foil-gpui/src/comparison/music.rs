use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::Arc,
};

use foil_audio::{AuditionRate, AuditionSide, AuditionState as Playback, AuditionStatus};
use foil_project::{
    review::{
        music::{
            self as diff, ChangeSide, ComparisonCacheKey, ComparisonMode, ComparisonSideKey,
            ComparisonVersion, MusicChange, MusicChangeKey, MusicRange, MusicValue,
        },
        proposal::{EditProposal, GroupId, ProposalRow},
    },
    session::{
        ChannelId, ClipId, Session,
        editing::Selection,
        versions::{BranchId, CheckpointId, MergePlan, RestoreSource, SongSnapshot},
    },
    time::{MIDI_PPQ, TempoMap, Time},
};
use uuid::Uuid;

use super::{merge::MergeReview, music_copy as copy, *};
use crate::messages::{Locale, Message, Notice, assistant as assistant_copy};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HistorySource {
    Checkpoint(CheckpointId),
    Branch(BranchId),
}

/// In Assistant and extension review, pass all proposal rows, including the unchecked
/// ones, but give B only the checked candidate. In History, B is the whole working mix
/// and checks only choose what to restore from A.
pub(crate) struct ComparisonInput {
    key: ComparisonCacheKey,
    songs: [SongSnapshot; 2],
    labels: [SharedString; 2],
    rows: Arc<[MusicChange]>,
    preview_rows: Option<BTreeMap<MusicChangeKey, MusicChange>>,
    history: Option<HistorySource>,
    merging: bool,
    /// The tool request that owns this comparison; `None` for the Assistant and History.
    extension_request: Option<Uuid>,
}

impl ComparisonInput {
    pub(crate) fn new(
        key: ComparisonCacheKey,
        songs: [SongSnapshot; 2],
        labels: [SharedString; 2],
        rows: Arc<[MusicChange]>,
    ) -> Self {
        Self {
            key,
            songs,
            labels,
            rows,
            preview_rows: None,
            history: None,
            merging: false,
            extension_request: None,
        }
    }

    /// A and B of an edit proposal, with B holding the checked groups. Also returns B
    /// and the rows that separate it from A. `preview_generation` must change whenever
    /// B is built again, so that earlier listening does not count for it.
    pub(crate) fn proposal(
        session: &Session,
        proposal: &EditProposal,
        checked: &BTreeSet<GroupId>,
        rows: Arc<[MusicChange]>,
        preview_generation: u64,
        rate_hz: u32,
    ) -> Result<(Self, Session, Vec<ProposalRow>), Notice> {
        let a = proposal.base().clone();
        let (candidate, preview_rows) = proposal.preview_with(checked).map_err(|error| {
            crate::messages::notice!(crate::messages::clip_edit::edit_error, cause = error => ref)
        })?;
        let b = candidate.song_snapshot();
        let affected = preview_rows
            .iter()
            .map(|row| row.change())
            .filter(|change| change.key() != MusicChangeKey::Tempo)
            .flat_map(MusicChange::affected_tracks)
            .collect();
        let checked_rows = proposal
            .groups()
            .iter()
            .filter(|group| checked.contains(&group.id()))
            .flat_map(|group| group.rows())
            .map(|row| row.change().key())
            .collect();
        let pulses = proposal.scope().request().pulses();
        let tempo = if a.clips().is_empty() {
            b.tempo()
        } else {
            a.tempo()
        };
        let at = |pulse| {
            tempo
                .time_at_pulse(pulse)
                .map_err(|_| Notice::from(assistant_copy::INVALID_SCOPE))
        };
        let time = at(pulses.start)?..at(pulses.end)?;
        let book = session.versions();
        let branch = book.active_branch();
        let working = ComparisonVersion::Working {
            origin: session.origin(),
            revision: session.revision(),
        };
        let preview = ComparisonVersion::Preview {
            request_id: proposal.scope().request().request_id(),
            revision: preview_generation,
        };
        let mut key = ComparisonCacheKey::new(
            book.project_id(),
            ComparisonSideKey::new(branch, working, &a),
            ComparisonSideKey::new(branch, preview, &b),
            MusicRange::new(time, Some(pulses)),
            affected,
            rate_hz,
            ComparisonMode::Context,
        );
        key.checked = checked_rows;
        let labels = [
            book.current().name().to_owned().into(),
            book.current().name().to_owned().into(),
        ];
        let projected = preview_rows
            .iter()
            .map(|row| (row.id().original_key(), row.change().clone()))
            .collect();
        let input = Self::new(key, [a, b], labels, rows).with_preview_rows(projected);
        Ok((input, candidate, preview_rows))
    }

    /// A and B as this comparison renders them.
    pub(crate) fn songs(&self) -> &[SongSnapshot; 2] {
        &self.songs
    }

    /// Gives the comparison to one tool request instead of the Assistant.
    pub(crate) fn with_extension(mut self, request: Uuid) -> Self {
        self.extension_request = Some(request);
        self
    }

    /// Rows of the checked candidate, keyed by the stable original review row.
    /// Candidate-only object IDs can move when an earlier group is unchecked.
    pub(crate) fn with_preview_rows(
        mut self,
        preview_rows: BTreeMap<MusicChangeKey, MusicChange>,
    ) -> Self {
        self.preview_rows = Some(preview_rows);
        self
    }

    fn preview_row<'a>(&'a self, row: &'a MusicChange) -> Option<&'a MusicChange> {
        if self.history.is_some() {
            return Some(row);
        }
        let key = row.key();
        if !self.key.checked.contains(&key) {
            return None;
        }
        match &self.preview_rows {
            Some(rows) => rows.get(&key),
            None => Some(row),
        }
    }

    fn track_index(&self) -> BTreeMap<ChannelId, Vec<usize>> {
        track_index(
            self.rows
                .iter()
                .enumerate()
                .filter_map(|(ix, row)| match &self.preview_rows {
                    Some(_) => self.preview_row(row).map(|row| (ix, row)),
                    None => Some((ix, row)),
                }),
        )
    }
}

/// Listening to the working copy (A) against the result of restoring the picked rows
/// or of a merge (B).
#[derive(Default)]
pub(super) enum RestorePreview {
    #[default]
    Off,
    /// The rows are being compared again after an edit.
    Waiting,
    Ready(SongSnapshot),
    Blocked(Notice),
}

impl RestorePreview {
    pub(super) const fn is_on(&self) -> bool {
        !matches!(self, Self::Off)
    }
}

pub(super) struct MusicComparison {
    input: ComparisonInput,
    origin: u64,
    revision: u64,
    history: Option<HistorySource>,
    book_generation: u64,
    pub(super) return_focus: Option<FocusHandle>,
    located: Option<MusicChangeKey>,
    // Locate temporarily changes the edit selection; that is not a request to
    // render a different range. A subsequent manual selection still wins.
    location_selection: Option<(Option<Selection>, Option<Range<Time>>)>,
    solo: bool,
    prepared: Option<(Range<Time>, ComparisonMode, AuditionRate)>,
    track_rows: BTreeMap<ChannelId, Vec<usize>>,
    /// Indices of the rows that match the filter, if one is set.
    matches: Option<Vec<usize>>,
    /// Rows the user chose to restore. New differences never join on their own.
    pub(super) restore_picked: BTreeSet<MusicChangeKey>,
    pub(super) preview: RestorePreview,
    pub(super) merge: Option<MergeReview>,
    loading_rows: Option<Task<()>>,
    list: UniformListScrollHandle,
}

impl MusicComparison {
    fn new(input: ComparisonInput, app: &FoilApp) -> Self {
        let track_rows = input.track_index();
        let history = input.history;
        let solo = matches!(input.key.mode, ComparisonMode::Solo(_));
        let merge = match history {
            Some(HistorySource::Branch(branch)) if input.merging => Some(MergeReview::new(branch)),
            _ => None,
        };
        Self {
            input,
            origin: app.session.origin(),
            revision: app.session.revision(),
            history,
            book_generation: app.session.versions().generation(),
            return_focus: None,
            located: None,
            location_selection: None,
            solo,
            prepared: None,
            track_rows,
            matches: None,
            restore_picked: BTreeSet::new(),
            preview: if merge.is_some() {
                RestorePreview::Waiting
            } else {
                RestorePreview::Off
            },
            merge,
            loading_rows: None,
            list: UniformListScrollHandle::new(),
        }
    }

    pub(super) fn rows(&self) -> &[MusicChange] {
        &self.input.rows
    }

    pub(super) fn shared_rows(&self) -> Arc<[MusicChange]> {
        Arc::clone(&self.input.rows)
    }

    pub(super) fn labels(&self) -> &[SharedString; 2] {
        &self.input.labels
    }

    pub(super) fn is_located(&self, key: MusicChangeKey) -> bool {
        self.located == Some(key)
    }

    pub(super) const fn is_filtered(&self) -> bool {
        self.matches.is_some()
    }

    pub(super) fn visible_len(&self) -> usize {
        self.matches
            .as_ref()
            .map_or(self.input.rows.len(), Vec::len)
    }

    fn visible_row(&self, ix: usize) -> Option<&MusicChange> {
        let ix = match &self.matches {
            Some(matches) => *matches.get(ix)?,
            None => ix,
        };
        self.input.rows.get(ix)
    }

    pub(super) fn visible_rows(&self) -> impl Iterator<Item = &MusicChange> {
        (0..self.visible_len()).filter_map(|ix| self.visible_row(ix))
    }

    pub(super) fn scroll_to_first(&self) {
        if self.visible_len() != 0 {
            self.list.scroll_to_item(0, ScrollStrategy::Top);
        }
    }

    pub(super) fn songs(&self) -> &[SongSnapshot; 2] {
        &self.input.songs
    }

    pub(super) fn source_label(&self) -> SharedString {
        self.input.labels[0].clone()
    }

    /// Picked rows that still differ.
    pub(super) fn picked(&self) -> &BTreeSet<MusicChangeKey> {
        &self.input.key.checked
    }

    /// Shows these rows as part of B without making them a choice of the user.
    pub(super) fn set_picked(&mut self, keys: BTreeSet<MusicChangeKey>) {
        self.input.key.checked = keys;
    }

    pub(super) fn pick(&mut self, keys: impl IntoIterator<Item = MusicChangeKey>, picked: bool) {
        for key in keys {
            if picked {
                self.restore_picked.insert(key);
                self.input.key.checked.insert(key);
            } else {
                self.restore_picked.remove(&key);
                self.input.key.checked.remove(&key);
            }
        }
    }

    pub(super) fn clear_picks(&mut self) {
        self.restore_picked.clear();
        self.input.key.checked.clear();
    }

    pub(super) fn restore_source(&self) -> Option<RestoreSource> {
        self.history.map(|source| match source {
            HistorySource::Checkpoint(id) => RestoreSource::Checkpoint(id),
            HistorySource::Branch(id) => RestoreSource::Branch(id),
        })
    }

    pub(super) fn is_loading(&self) -> bool {
        self.loading_rows.is_some()
    }

    /// Forces the next refresh to render the current pair of songs.
    pub(super) fn reset_prepared(&mut self) {
        self.prepared = None;
    }

    /// The songs behind A and B with their names.
    fn audible(&self, locale: Locale) -> [(&SongSnapshot, SharedString); 2] {
        let [version, working] = &self.input.songs;
        let [version_name, working_name] = &self.input.labels;
        let restored = match &self.preview {
            RestorePreview::Off => {
                return [
                    (version, version_name.clone()),
                    (working, working_name.clone()),
                ];
            }
            RestorePreview::Ready(song) => song,
            RestorePreview::Waiting | RestorePreview::Blocked(_) => working,
        };
        let name = if self.merge.is_some() {
            format!("{working_name} + {version_name}")
        } else {
            copy::restored(locale, working_name, self.picked().len())
        };
        [(working, working_name.clone()), (restored, name.into())]
    }

    /// Whether the listed rows describe the present working copy.
    pub(super) fn is_current(&self, app: &FoilApp) -> bool {
        self.loading_rows.is_none()
            && self.origin == app.session.origin()
            && self.revision == app.session.revision()
            && self.book_generation == app.session.versions().generation()
    }

    fn time_range(&self, app: &FoilApp) -> Range<Time> {
        if self.history.is_some() {
            app.comparison_selection(self)
                .or_else(|| app.audio_loop())
                .unwrap_or_else(|| match &self.preview {
                    RestorePreview::Ready(song) => {
                        Time::ZERO..self.input.songs[1].end_time().max(song.end_time())
                    }
                    _ => self.input.key.range.time.clone(),
                })
        } else {
            self.input.key.range.time.clone()
        }
    }
}

impl FoilApp {
    fn comparison_selection(&self, comparison: &MusicComparison) -> Option<Range<Time>> {
        let selection = self
            .clip_edit
            .as_ref()
            .and_then(|edit| edit.selection.as_ref());
        if let Some((located, prior)) = &comparison.location_selection
            && located.as_ref() == selection
        {
            return prior.clone();
        }
        match selection? {
            Selection::Range { time, .. } => {
                // Selection is already absolute Time, derived from working beats by the ruler.
                Some(time.clone())
            }
            Selection::Clips(_) => None,
        }
    }

    fn history_input(&self, source: HistorySource, merging: bool) -> Option<ComparisonInput> {
        let book = self.session.versions();
        let (branch, version, song, title) = match source {
            HistorySource::Checkpoint(id) => {
                let item = book.checkpoint(id)?;
                let branch = book.branch(item.branch())?;
                (
                    item.branch(),
                    ComparisonVersion::Checkpoint(id),
                    item.song(),
                    format!("{} · {}", branch.name(), item.label()),
                )
            }
            HistorySource::Branch(id) if id != book.active_branch() => {
                let branch = book.branch(id)?;
                (
                    id,
                    ComparisonVersion::Working {
                        origin: id.get(),
                        revision: book.generation(),
                    },
                    branch.working()?,
                    branch.name().to_owned(),
                )
            }
            HistorySource::Branch(_) => return None,
        };
        let a = song.clone();
        let b = self.session.song_snapshot();
        let tracks = a
            .channels()
            .iter()
            .chain(a.mastering())
            .chain(b.channels())
            .chain(b.mastering())
            .map(|channel| channel.id())
            .collect();
        let key = ComparisonCacheKey::new(
            book.project_id(),
            ComparisonSideKey::new(branch, version, &a),
            ComparisonSideKey::new(
                book.active_branch(),
                ComparisonVersion::Working {
                    origin: self.session.origin(),
                    revision: self.session.revision(),
                },
                &b,
            ),
            MusicRange::new(Time::ZERO..a.end_time().max(b.end_time()), None),
            tracks,
            self.comparison_rate().rate_hz,
            ComparisonMode::Context,
        );
        let labels = [title.into(), book.current().name().to_owned().into()];
        Some(ComparisonInput {
            history: Some(source),
            merging,
            ..ComparisonInput::new(key, [a, b], labels, Arc::from([]))
        })
    }

    fn load_history_rows(&mut self, cx: &mut Context<Self>) {
        let Some(music) = &mut self.comparison.music else {
            return;
        };
        let Some(history) = music.history else { return };
        let [before, after] = music.input.songs.clone();
        let identity = (history, music.origin, music.revision, music.book_generation);
        let merge = music.merge.as_ref().map(|merge| {
            let request = self.session.merge_request(merge.branch());
            (request, merge.plan().cloned())
        });
        let work = cx.background_spawn(async move {
            let rows: Arc<[_]> = diff::compare(&before, &after).into();
            let tracks = track_index(rows.iter().enumerate());
            let plan = merge.map(|(request, earlier)| {
                let mut plan = request?.plan()?;
                if let Some(earlier) = earlier {
                    plan.adopt(&earlier)?;
                }
                Ok(plan)
            });
            (rows, tracks, plan)
        });
        music.loading_rows = Some(cx.spawn(async move |view, cx| {
            let (rows, tracks, plan) = work.await;
            let _closed_window = view.update(cx, |app, cx| {
                if identity.1 != app.session.origin()
                    || identity.2 != app.session.revision()
                    || identity.3 != app.session.versions().generation()
                {
                    return;
                }
                let Some(music) = &mut app.comparison.music else {
                    return;
                };
                if music.history != Some(identity.0) {
                    return;
                }
                music.input.key.checked = rows
                    .iter()
                    .map(MusicChange::key)
                    .filter(|key| music.restore_picked.contains(key))
                    .collect();
                music.input.rows = rows;
                music.track_rows = tracks;
                music.loading_rows = None;
                if let (Some(merge), Some(plan)) = (&mut music.merge, plan) {
                    merge.finish(plan);
                }
                if music.merge.is_none() {
                    app.refresh_change_filter(cx);
                }
                app.update_restore_preview(cx);
                cx.notify();
            });
        }));
    }

    pub(super) fn refresh_change_filter(&mut self, cx: &App) {
        let query = self.comparison.filter.query().to_lowercase();
        let Some(music) = &mut self.comparison.music else {
            return;
        };
        let incoming = music
            .merge
            .is_some()
            .then(|| music.merge_plan().map(MergePlan::incoming))
            .map(Option::unwrap_or_default);
        let narrowed = incoming.is_some() || !query.is_empty();
        music.matches = (music.history.is_some() && narrowed).then(|| {
            let locale = Locale::get(cx);
            let words: Vec<_> = query.split_whitespace().collect();
            let listed = |row: &MusicChange| {
                incoming
                    .as_ref()
                    .is_none_or(|incoming| incoming.contains(&row.key()))
            };
            music
                .input
                .rows
                .iter()
                .enumerate()
                .filter(|(_, row)| listed(row))
                .filter(|(_, row)| {
                    // The words can name the property, track and position in any order.
                    words.is_empty() || {
                        let title = row_title(music, row, locale).to_lowercase();
                        words.iter().all(|word| title.contains(word))
                    }
                })
                .map(|(ix, _)| ix)
                .collect()
        });
    }

    pub(super) fn compare_history(
        &mut self,
        source: HistorySource,
        merging: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.version_pending() {
            return;
        }
        let Some(input) = self.history_input(source, merging) else {
            return;
        };
        self.clear_change_filter(window, cx);
        self.set_music_comparison(input, cx);
        if let Some(review) = &mut self.comparison.music {
            let versions = &self.comparison.versions;
            review.return_focus = Some(if merging {
                versions.merge_focus.clone()
            } else {
                versions.comparison_focus(source)
            });
        }
        self.comparison.music_focus.focus(window, cx);
    }

    /// Install the checked mix only if its A side still identifies this working copy.
    pub(crate) fn set_music_comparison(
        &mut self,
        input: super::ComparisonInput,
        cx: &mut Context<Self>,
    ) {
        // Only a rebuilt candidate of the same proposal owner keeps anything of the old one.
        let same_owner = self.comparison.music.as_ref().is_some_and(|old| {
            old.history.is_none()
                && input.history.is_none()
                && old.input.extension_request == input.extension_request
        });
        if input.history.is_none() {
            let book = self.session.versions();
            let active = book.active_branch();
            let verified = input.key.project_id == book.project_id()
                && input.key.before.branch == active
                && input.key.after.branch == active
                && input.key.before.version
                    == (ComparisonVersion::Working {
                        origin: self.session.origin(),
                        revision: self.session.revision(),
                    });
            if !verified {
                if same_owner {
                    self.clear_music_comparison(cx);
                    cx.notify();
                }
                return;
            }
        }
        let mut review = MusicComparison::new(input, self);
        if let Some(old) = self.comparison.music.take() {
            // A new checked subset retains review navigation and A/B intent;
            // replacing the comparison of another owner does not.
            if same_owner && old.origin == review.origin {
                review.list = old.list;
                review.located = old.located;
                review.solo = old.solo;
            } else {
                self.clear_music_comparison(cx);
            }
        }
        self.comparison.music = Some(review);
        self.load_history_rows(cx);
        self.refresh_music_comparison(cx);
        self.ensure_audio_clock(cx);
        cx.notify();
    }

    pub(crate) fn has_music_comparison(&self) -> bool {
        self.comparison.music.is_some()
    }

    pub(crate) fn assistant_owns_comparison(&self) -> bool {
        self.comparison
            .music
            .as_ref()
            .is_some_and(|music| music.history.is_none() && music.input.extension_request.is_none())
    }

    pub(crate) fn extension_owns_comparison(&self, request: Uuid) -> bool {
        self.comparison
            .music
            .as_ref()
            .is_some_and(|music| music.input.extension_request == Some(request))
    }

    /// Why a proposal shown in the comparison cannot be applied by what is heard now.
    /// The caller checks first that the comparison is its own.
    pub(crate) fn proposal_audition_blocked(
        &self,
        master_muted: bool,
        audible: bool,
        tracks: &BTreeSet<ChannelId>,
    ) -> Option<Notice> {
        if master_muted {
            return Some(assistant_copy::MASTER_MUTED.into());
        }
        if !audible
            || self
                .comparison_solo_track()
                .is_some_and(|solo| tracks.iter().any(|&track| track != solo))
        {
            return Some(assistant_copy::TARGET_EXCLUDED.into());
        }
        self.comparison_audition_issue()
            .or_else(|| (!self.comparison_heard_b()).then(|| assistant_copy::HEAR_B.into()))
    }

    pub(crate) fn comparison_solo_track(&self) -> Option<ChannelId> {
        let music = self.comparison.music.as_ref()?;
        let (_, mode, _) = music.prepared.as_ref()?;
        match mode {
            ComparisonMode::Context => None,
            ComparisonMode::Solo(track) => Some(*track),
        }
    }

    pub(crate) fn comparison_audition_issue(&self) -> Option<Notice> {
        self.comparison
            .audition
            .blocked
            .clone()
            .or_else(|| self.listen_blocked().map(Notice::from))
            .or_else(|| self.comparison.audition.feedback())
    }

    pub(crate) fn comparison_heard_b(&self) -> bool {
        self.comparison.music.as_ref().is_some_and(|music| {
            music.revision == self.session.revision()
                && music.origin == self.session.origin()
                && self.comparison.audition.heard_b()
                && self.comparison.audition.rate == Some(self.comparison_rate())
        })
    }

    pub(crate) fn comparison_rate(&self) -> AuditionRate {
        let mut rate = self
            .audio
            .as_ref()
            .and_then(|audio| audio.engine.as_ref())
            .map_or(
                AuditionRate {
                    rate_hz: 48_000,
                    analysis_only: true,
                },
                foil_audio::AudioEngine::audition_rate,
            );
        if rate.analysis_only {
            rate.rate_hz = 48_000;
        }
        rate
    }

    /// Why no comparison can be heard now, whatever it compares.
    pub(crate) fn output_busy(&self) -> Option<Message> {
        if self.recording_busy() || self.recording_permission_pending() || self.recording_modal() {
            Some(copy::LISTEN_WHILE_RECORDING)
        } else if self.audio_modal() {
            Some(copy::LISTEN_WHILE_OUTPUT_CHANGES)
        } else if self
            .audio
            .as_ref()
            .is_some_and(|audio| audio.status.panic_latched)
        {
            Some(copy::LISTEN_AFTER_PANIC)
        } else if self
            .audio
            .as_ref()
            .is_some_and(|audio| audio.status.monitoring)
        {
            Some(copy::LISTEN_WHILE_MONITORING)
        } else if self
            .midi_route()
            .is_some_and(|route| self.midi_monitored(route.track))
        {
            Some(copy::LISTEN_WHILE_MIDI_INPUT)
        } else {
            None
        }
    }

    fn listen_blocked(&self) -> Option<Message> {
        self.output_busy().or_else(|| {
            let rate = self.comparison.audition.rate;
            rate.is_some_and(|rate| rate.analysis_only)
                .then_some(copy::ANALYSIS_ONLY)
        })
    }

    pub(crate) fn refresh_music_comparison(&mut self, cx: &mut Context<Self>) -> bool {
        if self.comparison.locating_music {
            return false;
        }
        let Some(music) = &self.comparison.music else {
            return false;
        };
        if music.origin != self.session.origin() {
            self.clear_music_comparison(cx);
            return true;
        }
        let rate = self.comparison_rate();
        if let Some(source) = music.history
            && (music.revision != self.session.revision()
                || music.book_generation != self.session.versions().generation())
        {
            let Some(input) = self.history_input(source, music.merge.is_some()) else {
                self.clear_music_comparison(cx);
                return true;
            };
            let current = self.comparison.music.take().expect("active comparison");
            let mut next = MusicComparison::new(input, self);
            next.restore_picked = current.restore_picked;
            if current.preview.is_on() {
                next.preview = RestorePreview::Waiting;
            }
            next.merge = current.merge;
            next.return_focus = current.return_focus;
            next.located = current.located;
            next.location_selection = current.location_selection;
            next.solo = current.solo;
            next.list = current.list;
            self.comparison.music = Some(next);
            self.load_history_rows(cx);
        } else if music.revision != self.session.revision() {
            return false;
        }
        let music = self.comparison.music.as_ref().expect("active comparison");
        if matches!(
            music.preview,
            RestorePreview::Waiting | RestorePreview::Blocked(_)
        ) {
            let changed = self.comparison.audition.has_request();
            if changed {
                self.invalidate_music_comparison(cx);
                cx.notify();
            }
            return changed;
        }
        let range = music.time_range(self);
        let mode = if music.solo && self.selected.can_solo() {
            ComparisonMode::Solo(self.selected)
        } else {
            ComparisonMode::Context
        };
        let prepared = (range, mode, rate);
        if music.prepared.as_ref() == Some(&prepared) && self.comparison.audition.has_request() {
            return false;
        }
        let mut key = music.input.key.clone();
        if music.history.is_some() {
            // Checks choose what to restore; B always represents the actual working mix.
            key.checked.clear();
            key.range = MusicRange::new(prepared.0.clone(), None);
        }
        key.mode = mode;
        let mut songs = music.input.songs.clone();
        if let RestorePreview::Ready(song) = &music.preview {
            let version = match &music.merge {
                // Two ways to merge can take the same rows.
                Some(merge) => ComparisonVersion::Preview {
                    request_id: key.project_id,
                    revision: merge.step(),
                },
                // The working copy, the version and the picked rows identify the restored song.
                None => key.before.version,
            };
            key.after = ComparisonSideKey::new(key.before.branch, version, song);
            key.before = music.input.key.after.clone();
            key.checked = music.picked().clone();
            songs = [songs[1].clone(), song.clone()];
        }
        self.comparison.range = Some(prepared.0.clone());
        let music = self.comparison.music.as_mut().expect("active comparison");
        music.prepared = Some(prepared);
        let rate_changed = self.comparison.audition.rate.is_some_and(|old| old != rate);
        if rate_changed {
            self.comparison.audition.invalidate(cx);
        }
        let changed = self.comparison.audition.prepare(key, &songs, rate, cx);
        if changed {
            self.stop_music_output(false);
            cx.notify();
        }
        changed
    }

    fn listen_comparison(&mut self, cx: &mut Context<Self>) {
        self.refresh_music_comparison(cx);
        if self.listen_blocked().is_some() {
            return;
        }
        let Some(pair) = self.comparison.audition.pair().cloned() else {
            return;
        };
        self.stop_piano_preview(cx);
        self.cancel_listening_preparation();
        let state = &mut self.comparison.audition;
        let Some(engine) = self.audio.as_mut().and_then(|audio| audio.engine.as_mut()) else {
            return;
        };
        match engine.start_audition(pair, state.looping) {
            Ok(()) => {
                engine.select_audition(state.side);
                self.sync_audio_status(cx);
                self.comparison.audition.started(
                    self.audio
                        .as_ref()
                        .and_then(|audio| audio.status.audition.as_ref()),
                );
            }
            Err(error) => {
                state.blocked = Some(Notice::detail(copy::PLAY_FAILED, error));
            }
        }
        self.ensure_audio_clock(cx);
        cx.notify();
    }

    pub(crate) fn observe_music_comparison(&mut self) {
        let status = self
            .audio
            .as_ref()
            .and_then(|audio| audio.status.audition.as_ref());
        self.comparison.audition.observe(status);
    }

    fn listening_status(&self) -> Option<&AuditionStatus> {
        self.comparison
            .audition
            .playback(self.audio.as_ref()?.status.audition.as_ref())
    }

    pub(crate) fn music_audition_playing(&self) -> bool {
        self.listening_status()
            .is_some_and(|status| matches!(status.state, Playback::Playing | Playback::Buffering))
    }

    /// Stop is not Close: the normal transport must not start by itself.
    pub(crate) fn stop_music_output(&mut self, restore: bool) -> bool {
        let Some(audio) = &mut self.audio else {
            return false;
        };
        let Some(engine) = &mut audio.engine else {
            return false;
        };
        if audio.status.audition.is_none() {
            return false;
        }
        if restore {
            engine.stop_audition();
        } else {
            engine.stop();
        }
        // Leave polling the cached status to sync_audio_status, so meters and
        // cursor changes are consumed there rather than lost here.
        true
    }

    pub(crate) fn invalidate_music_comparison(&mut self, cx: &mut Context<Self>) {
        if self.has_music_comparison() {
            self.stop_music_output(false);
            self.comparison.audition.invalidate(cx);
        }
    }

    pub(crate) fn clear_music_comparison(&mut self, cx: &App) {
        self.stop_music_output(false);
        self.comparison.music = None;
        self.comparison.range = None;
        self.comparison.music_scroll.set_offset(Point::default());
        std::mem::take(&mut self.comparison.audition).release(cx);
        self.clear_music_location();
    }

    pub(crate) fn close_music_comparison(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(music) = &self.comparison.music else {
            return false;
        };
        let focus = music.return_focus.clone();
        if self.stop_music_output(true) {
            self.sync_audio_status(cx);
        }
        let location = self.take_music_location();
        self.clear_music_comparison(cx);
        let located_focus =
            location.and_then(|location| self.restore_music_location(location, window, cx));
        // The History trigger is retained but remounts on the next draw. Checking
        // is_rendered here would find the closing review row instead of the trigger.
        focus
            .or_else(|| located_focus.filter(|focus| focus.is_rendered(window)))
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
        cx.notify();
        true
    }

    pub(super) fn select_audition_side(&mut self, side: AuditionSide, cx: &mut Context<Self>) {
        self.comparison.audition.side = side;
        if let Some(engine) = self.audio.as_ref().and_then(|audio| audio.engine.as_ref()) {
            engine.select_audition(side);
        }
        cx.notify();
    }

    pub(super) fn locate_music_row(
        &mut self,
        key: MusicChangeKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.recording_busy() {
            return;
        }
        let Some(music) = &self.comparison.music else {
            return;
        };
        let Some(row) = music.input.rows.iter().find(|row| row.key() == key) else {
            return;
        };
        let projected = music.input.preview_row(row).unwrap_or(row);
        let mut target = projected.after().or_else(|| projected.before()).cloned();
        if let Some(side) = &mut target {
            side.range = copy::located(projected, side, self.session.tempo());
        }
        let target_key = projected.key();
        let range = self.comparison_selection(music);
        self.save_music_location(window, cx);
        self.comparison.locating_music = true;
        if let Some(side) = target {
            self.reveal_music_change(target_key, &side, window, cx);
        }
        if let Some(music) = &mut self.comparison.music {
            music.located = Some(key);
            music.location_selection = Some((
                self.clip_edit
                    .as_ref()
                    .and_then(|edit| edit.selection.clone()),
                range,
            ));
        }
        self.comparison.locating_music = false;
        self.refresh_music_comparison(cx);
        cx.notify();
    }

    fn music_marks_visible(&self, music: &MusicComparison) -> bool {
        // Marks carry the values of the working copy, which is not what a restore preview plays.
        self.comparison.audition.side == AuditionSide::B
            && !music.preview.is_on()
            && music.origin == self.session.origin()
            && music.revision == self.session.revision()
    }

    pub(crate) fn track_comparison_changes(
        &self,
        track: ChannelId,
    ) -> impl Iterator<Item = &MusicChange> {
        self.comparison
            .music
            .iter()
            .filter(|music| self.music_marks_visible(music))
            .flat_map(move |music| {
                music
                    .track_rows
                    .get(&track)
                    .into_iter()
                    .flatten()
                    .filter_map(move |&ix| music.input.preview_row(&music.input.rows[ix]))
            })
    }

    pub(crate) fn comparison_parameter_mark(
        &self,
        key: MusicChangeKey,
        cx: &App,
    ) -> Option<String> {
        let change = match key {
            MusicChangeKey::Tempo => {
                let music = self.comparison.music.as_ref()?;
                if !self.music_marks_visible(music) {
                    return None;
                }
                let row = music.input.rows.iter().find(|change| change.key() == key)?;
                music.input.preview_row(row)?
            }
            MusicChangeKey::Channel(track, _) => self
                .track_comparison_changes(track)
                .find(|change| change.key() == key)?,
            MusicChangeKey::Clip(clip, _) => self
                .track_comparison_changes(self.session.clip(clip)?.channel())
                .find(|change| change.key() == key)?,
            _ => return None,
        };
        let side = change.after().or_else(|| change.before())?;
        Some(mark_label(change, side, self.side_tempo(change, side)?, cx))
    }

    /// The tempo map of the version that `side` of a compared change belongs to.
    fn side_tempo(&self, change: &MusicChange, side: &ChangeSide) -> Option<&TempoMap> {
        let [version, working] = &self.comparison.music.as_ref()?.input.songs;
        let before = change
            .before()
            .is_some_and(|before| std::ptr::eq(before, side));
        Some(if before { version } else { working }.tempo())
    }

    /// Where a side of a compared change sits on the working timeline, in quarter notes, and
    /// how it reads. MIDI keeps its musical position; audio keeps its time.
    pub(crate) fn comparison_mark(
        &self,
        change: &MusicChange,
        side: &ChangeSide,
        cx: &App,
    ) -> Option<(Range<f64>, String)> {
        let range = side.range.as_ref()?;
        let beats = match &range.pulses {
            Some(pulses) => {
                let beat = |pulse| pulse as f64 / MIDI_PPQ as f64;
                beat(pulses.start)..beat(pulses.end)
            }
            None => {
                let tempo = self.session.tempo();
                tempo.beat_at(range.time.start)..tempo.beat_at(range.time.end)
            }
        };
        let label = mark_label(change, side, self.side_tempo(change, side)?, cx);
        Some((beats, label))
    }

    pub(crate) fn music_comparison_rendering(&self) -> bool {
        self.comparison.audition.progress().is_some()
    }

    pub(crate) fn panic_music_comparison(&mut self, cx: &mut Context<Self>) {
        if self.has_music_comparison() {
            self.stop_music_output(false);
            self.comparison.audition.clear_playback();
            self.sync_audio_status(cx);
        }
    }
}

fn track_index<'a>(
    changes: impl IntoIterator<Item = (usize, &'a MusicChange)>,
) -> BTreeMap<ChannelId, Vec<usize>> {
    let mut by_track = BTreeMap::<_, Vec<_>>::new();
    for (ix, change) in changes {
        for track in change.affected_tracks() {
            let rows = by_track.entry(track).or_default();
            if rows.last() != Some(&ix) {
                rows.push(ix);
            }
        }
    }
    by_track
}

pub(crate) fn music_id(prefix: &str, key: MusicChangeKey) -> SharedString {
    format!("{prefix}-{key:?}").into()
}

pub(crate) fn mark_label(
    change: &MusicChange,
    side: &ChangeSide,
    tempo: &foil_project::time::TempoMap,
    cx: &App,
) -> String {
    format!(
        "{} {}",
        copy::sign(change.kind()),
        copy::value(change, side, tempo, Locale::get(cx))
    )
}

pub(crate) fn change_clip(key: MusicChangeKey, side: &ChangeSide) -> Option<ClipId> {
    match &side.value {
        MusicValue::Note { clip, .. } | MusicValue::Cc { clip, .. } => Some(*clip),
        _ => match key {
            MusicChangeKey::Clip(clip, _) | MusicChangeKey::Crossfade(clip, _) => Some(clip),
            _ => None,
        },
    }
}

impl FoilApp {
    pub(super) fn music_history_open(&self) -> bool {
        self.comparison
            .music
            .as_ref()
            .is_some_and(|music| music.history.is_some())
    }

    pub(crate) fn music_audition_controls(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let Some(review) = &self.comparison.music else {
            return column();
        };
        let state = &self.comparison.audition;
        let locale = Locale::get(cx);
        let range = self
            .comparison
            .range
            .as_ref()
            .unwrap_or(&review.input.key.range.time);
        let playing = self.music_audition_playing();
        let blocked = self.listen_blocked();
        let mut controls = column()
            .gap_1()
            .child(
                row()
                    .gap_1()
                    .flex_wrap()
                    .children(
                        [
                            ("audition-a", m::A_BEFORE, AuditionSide::A),
                            ("audition-b", m::B_PREVIEW, AuditionSide::B),
                        ]
                        .map(|(id, label, side)| {
                            button(id, label.text(cx))
                                .outline()
                                .selected(state.side == side)
                                .toggled(state.side == side)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.select_audition_side(side, cx)
                                }))
                        }),
                    )
                    .child(
                        button(
                            "audition-listen",
                            if playing {
                                messages::transport::STOP
                            } else {
                                copy::LISTEN
                            }
                            .text(cx),
                        )
                        .outline()
                        .disabled(!playing && (blocked.is_some() || state.pair().is_none()))
                        .on_click(cx.listener(|app, _, _, cx| {
                            if app.music_audition_playing() {
                                app.stop_music_output(false);
                                app.sync_audio_status(cx);
                                cx.notify();
                            } else {
                                app.listen_comparison(cx);
                            }
                        })),
                    )
                    .child(
                        button("audition-loop", messages::transport::LOOP.text(cx))
                            .outline()
                            .selected(state.looping)
                            .toggled(state.looping)
                            .disabled(playing)
                            .when(playing, |button| button.tooltip(copy::LOOP_HINT.text(cx)))
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.comparison.audition.looping = !app.comparison.audition.looping;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                row()
                    .gap_1()
                    .flex_wrap()
                    .children(
                        [
                            ("audition-context", copy::CONTEXT, false),
                            ("audition-solo", copy::SOLO, true),
                        ]
                        .map(|(id, text, solo)| {
                            button(id, text.text(cx))
                                .outline()
                                .selected(review.solo == solo)
                                .disabled(solo && !self.selected.can_solo())
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    if let Some(music) = &mut app.comparison.music {
                                        music.solo = solo;
                                        app.refresh_music_comparison(cx);
                                        cx.notify();
                                    }
                                }))
                        }),
                    )
                    .when(review.solo, |row| {
                        row.child(muted(
                            self.session
                                .channel(self.selected)
                                .map_or(copy::SELECT_SOLO.text(cx), |track| track.name())
                                .to_owned(),
                            p,
                        ))
                    }),
            )
            .child(
                row().gap_2().items_start().children(
                    review
                        .audible(locale)
                        .into_iter()
                        .enumerate()
                        .map(|(ix, (song, title))| {
                            let absent = self.comparison_solo_track().is_some_and(|track| {
                                !song.channels().iter().any(|channel| channel.id() == track)
                            });
                            let silence = state.pair().is_some_and(|pair| {
                                pair.report().original[ix].true_peak_dbtp() == f64::NEG_INFINITY
                            });
                            column()
                                .gap_1()
                                .flex_1()
                                .min_w_0()
                                .child(status_label(
                                    if ix == 0 {
                                        "audition-title-a"
                                    } else {
                                        "audition-title-b"
                                    },
                                    format!("{} · {title}", if ix == 0 { "A" } else { "B" }),
                                    p.text,
                                ))
                                .child(
                                    status_label(
                                        if ix == 0 {
                                            "audition-range-a"
                                        } else {
                                            "audition-range-b"
                                        },
                                        copy::range(locale, range, song.tempo()),
                                        p.secondary,
                                    )
                                    .font_family(MONO),
                                )
                                .when(absent || silence, |d| {
                                    d.child(muted(
                                        if absent { copy::ABSENT } else { copy::SILENT }.text(cx),
                                        p,
                                    ))
                                })
                        }),
                ),
            );
        // Both sides play the same elapsed time, whatever bars that is in each.
        let [(a, _), (b, _)] = review.audible(locale);
        if a.tempo() != b.tempo() {
            controls = controls.child(status_label(
                "audition-alignment",
                copy::ALIGNED_BY_TIME.text(cx),
                p.secondary,
            ));
        }
        if let Some(issue) = self.comparison_audition_issue() {
            let id = if state.blocked.is_some() {
                "audition-listen-error"
            } else if blocked.is_some() {
                "audition-blocked"
            } else {
                "audition-render-error"
            };
            controls = controls.child(status_label(id, issue.render(cx), p.secondary));
        }
        if let Some(progress) = state.progress() {
            controls = controls.child(
                row()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        status_label(
                            "audition-progress",
                            copy::progress(locale, progress),
                            p.secondary,
                        )
                        .flex_1(),
                    )
                    .child(
                        button("audition-cancel", messages::import::CANCEL.text(cx)).on_click(
                            cx.listener(|app, _, _, cx| {
                                app.comparison.audition.cancel(cx);
                                cx.notify();
                            }),
                        ),
                    ),
            );
        }
        if state.feedback().is_some() {
            controls = controls.child(
                button("audition-retry", messages::import::RETRY.text(cx)).on_click(cx.listener(
                    |app, _, _, cx| {
                        app.comparison.audition.invalidate(cx);
                        app.refresh_music_comparison(cx);
                    },
                )),
            );
        }
        if let Some(pair) = state.pair() {
            let report = pair.report();
            controls = controls
                .child(status_label(
                    "audition-match",
                    if report.matched {
                        copy::MATCHED
                    } else {
                        copy::UNMATCHED
                    }
                    .text(cx),
                    p.secondary,
                ))
                .child(
                    row().gap_2().items_start().children(
                        [
                            (copy::ORIGINAL_MEASUREMENT, report.original),
                            (copy::ADJUSTED_MEASUREMENT, report.adjusted),
                        ]
                        .map(|(heading, measurements)| {
                            column()
                                .gap_1()
                                .flex_1()
                                .min_w_0()
                                .child(muted(heading.text(cx), p))
                                .children(measurements.into_iter().enumerate().map(
                                    |(ix, measurement)| {
                                        let side = if ix == 0 { "A" } else { "B" };
                                        let lufs = measurement
                                            .integrated_lufs()
                                            .map_or("—".into(), |db| format!("{db:.1}"));
                                        let peak = measurement.true_peak_dbtp();
                                        let dbtp = if peak == f64::NEG_INFINITY {
                                            "−∞".into()
                                        } else {
                                            format!("{peak:.1}")
                                        };
                                        div()
                                            .font_family(MONO)
                                            .child(format!("{side} · {lufs} LUFS · {dbtp} dBTP"))
                                    },
                                ))
                        }),
                    ),
                );
        }
        let playback = self.listening_status().and_then(|status| {
            Some(match status.state {
                Playback::Buffering => copy::BUFFERING.text(cx).to_owned(),
                Playback::Playing => {
                    copy::listening(locale, status.offset_frames, state.rate?.rate_hz)
                }
                Playback::Ended => copy::ENDED.text(cx).to_owned(),
                Playback::Stopped | Playback::Fault => return None,
            })
        });
        if let Some(playback) = playback {
            controls = controls.child(status_label("audition-playback", playback, p.secondary));
        }
        if self.comparison_heard_b() {
            controls = controls.child(status_label(
                "audition-heard-b",
                copy::HEARD_B.text(cx),
                p.secondary,
            ));
        }
        controls
    }

    /// Renders the same rows for History and Assistant. The caller's check action
    /// is separate from Locate, and may rebuild B (e.g. with dependency groups).
    pub(crate) fn music_change_list(
        &self,
        p: Palette,
        on_check: Option<OnCheck>,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(music) = &self.comparison.music else {
            return column();
        };
        let filter = music
            .history
            .is_some()
            .then(|| self.comparison.filter.render(p, cx));
        if music.input.rows.is_empty() {
            // Keep a filter being typed mounted while an edit is compared again.
            let filter = filter.filter(|_| music.is_loading());
            return column().gap_1().children(filter).child(status_label(
                "music-diff-empty",
                if music.loading_rows.is_some() {
                    copy::LOADING_ROWS
                } else {
                    copy::EMPTY_CHANGES
                }
                .text(cx),
                p.secondary,
            ));
        }
        let count = music.visible_len();
        let view = cx.weak_entity();
        let list = uniform_list("music-change-rows", count, move |range, _, cx| {
            let Some(entity) = view.upgrade() else {
                return Vec::new();
            };
            let app = entity.read(cx);
            let Some(music) = &app.comparison.music else {
                return Vec::new();
            };
            range
                .filter_map(|ix| music.visible_row(ix))
                .map(|change| music_diff_row(app, music, change, &view, on_check, p, cx))
                .collect()
        })
        .size_full()
        .track_scroll(&music.list);
        let scroll = music.list.0.borrow().base_handle.clone();
        let locale = Locale::get(cx);
        let filtered = !self.comparison.filter.query().is_empty();
        let total = if music.merge.is_some() {
            filtered.then(|| copy::shown_count(locale, count))
        } else {
            let total = m::selection(locale, music.input.key.checked.len(), music.rows().len());
            Some(if music.is_filtered() {
                copy::shown(locale, &total, count)
            } else {
                total
            })
        };
        let columns = if music.preview.is_on() {
            music.input.labels.join(" / ")
        } else {
            "A / B".to_owned()
        };
        column()
            .key_context(CONTEXT)
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap_1()
            .child(
                row()
                    .items_start()
                    .gap_1()
                    .justify_between()
                    .child(
                        div().flex_none().children(total.map(|total| {
                            status_label("music-selection-count", total, p.secondary)
                        })),
                    )
                    .child(muted(columns, p).min_w_0().truncate()),
            )
            .children(filter)
            .when(count == 0, |list| {
                list.child(status_label(
                    "music-filter-empty",
                    if filtered {
                        copy::NO_MATCHES
                    } else {
                        copy::NO_INCOMING
                    }
                    .text(cx),
                    p.secondary,
                ))
            })
            .child(
                column()
                    .min_h_0()
                    .flex_1()
                    .relative()
                    .child(list)
                    .vertical_scrollbar(&scroll),
            )
    }

    pub(super) fn music_history(&self, p: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let scroll = &self.comparison.music_scroll;
        let music = self.comparison.music.as_ref();
        let merge = music.and_then(|music| Some((music, music.merge.as_ref()?)));
        // Kept out of the scrolling measurements so that a reason is visible in any window.
        let hint = match music.map(|music| &music.preview) {
            Some(RestorePreview::Blocked(reason)) => reason.render(cx),
            Some(_) if let Some((music, _)) = merge => {
                let [other, current] = &music.input.labels;
                copy::merge_hint(Locale::get(cx), current, other).into()
            }
            Some(RestorePreview::Ready(_) | RestorePreview::Waiting) => {
                copy::PREVIEW_CHECKS.text(cx).into()
            }
            Some(RestorePreview::Off) | None => copy::HISTORY_CHECKS.text(cx).into(),
        };
        column()
            .id("music-comparison")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap_1()
            .p_2()
            .key_context(CONTEXT)
            .track_focus(&self.comparison.music_focus)
            .on_action(cx.listener(|app, _: &PageUp, _, cx| app.page_music_rows(-1., cx)))
            .on_action(cx.listener(|app, _: &PageDown, _, cx| app.page_music_rows(1., cx)))
            .child(
                row()
                    .gap_1()
                    .child(
                        heading(
                            if merge.is_some() {
                                copy::MERGE
                            } else {
                                copy::COMPARE
                            }
                            .text(cx),
                        )
                        .flex_1(),
                    )
                    .when(merge.is_none(), |row| {
                        row.child(
                            button("history-bring-bars", copy::BRING_BARS.text(cx))
                                .outline()
                                .track_focus(&self.comparison.versions.passage_focus)
                                .disabled(self.version_blocked(cx).is_some())
                                .on_click(cx.listener(|app, _, w, cx| app.request_passage(w, cx))),
                        )
                    })
                    .child(
                        button("music-comparison-close", m::CLOSE_COMPARISON.text(cx)).on_click(
                            cx.listener(|app, _, w, cx| {
                                app.close_music_comparison(w, cx);
                            }),
                        ),
                    ),
            )
            .child(
                column()
                    .relative()
                    .max_h(relative(0.55))
                    // In short windows the measurements scroll so that rows stay selectable.
                    .min_h_0()
                    .child(
                        column()
                            .id("music-audition-scroll")
                            .overflow_y_scroll()
                            .track_scroll(scroll)
                            .child(self.music_audition_controls(p, cx)),
                    )
                    .vertical_scrollbar(scroll),
            )
            .child(status_label("restore-hint", hint, p.secondary))
            .map(|panel| match merge {
                Some((music, merge)) => panel
                    .child(self.merge_changes(music, merge, p, cx).min_h_40())
                    .child(self.merge_bar(music, p, cx)),
                None => panel
                    .child(
                        self.music_change_list(
                            p,
                            Some(|app, key, checked, _, cx| app.pick_change(key, checked, cx)),
                            cx,
                        )
                        .min_h_40(),
                    )
                    .child(self.restore_changes_bar(p, cx)),
            })
    }

    fn page_music_rows(&self, direction: f32, cx: &mut Context<Self>) {
        if let Some(review) = &self.comparison.music {
            let list = review.conflict_scroll().unwrap_or(&review.list);
            let scroll = &list.0.borrow().base_handle;
            let offset = scroll.offset();
            let y = (offset.y - scroll.bounds().size.height * direction)
                .clamp(-scroll.max_offset().y, Pixels::ZERO);
            scroll.set_offset(point(offset.x, y));
            cx.notify();
        }
    }
}

type OnCheck = fn(&mut FoilApp, MusicChangeKey, bool, &mut Window, &mut Context<FoilApp>);

/// The property, track and position that name a row in the list and its filter.
pub(super) fn row_title(music: &MusicComparison, change: &MusicChange, locale: Locale) -> String {
    let projected = music.input.preview_row(change);
    let visible = projected.unwrap_or(change);
    let target = visible
        .after()
        .zip(Some(&music.input.songs[1]))
        .or_else(|| visible.before().zip(Some(&music.input.songs[0])));
    let location = target
        .map(|(side, song)| {
            let track = match (&music.input.preview_rows, projected, &side.value) {
                // An unchecked provisional track ID may be reused in B.
                (Some(_), None, MusicValue::Channel { name, .. }) => Some(name.as_ref()),
                (Some(_), None, _) => side.track.and_then(|id| {
                    music.input.songs[0]
                        .channels()
                        .iter()
                        .find(|channel| channel.id() == id)
                        .map(|channel| channel.name())
                }),
                _ => side
                    .track
                    .and_then(|id| song.channels().iter().find(|channel| channel.id() == id))
                    .map(|channel| channel.name()),
            };
            let at = copy::located(visible, side, song.tempo())
                .map(|range| copy::position(range.time.start, song.tempo()));
            match (track, at) {
                (Some(track), Some(at)) => format!("{track} · {at}"),
                (Some(track), None) => track.to_owned(),
                (None, Some(at)) => at,
                (None, None) => String::new(),
            }
        })
        .unwrap_or_default();
    format!(
        "{} · {location}",
        copy::property(change.key()).in_locale(locale)
    )
}

fn music_diff_row(
    app: &FoilApp,
    music: &MusicComparison,
    change: &MusicChange,
    view: &WeakEntity<FoilApp>,
    on_check: Option<OnCheck>,
    p: Palette,
    cx: &App,
) -> impl IntoElement + use<> {
    let key = change.key();
    let checked = music.input.key.checked.contains(&key);
    let projected = music.input.preview_row(change);
    let restoring = music.preview.is_on();
    let preview = app.comparison.audition.side == AuditionSide::B
        && projected.is_some()
        && (!restoring || checked && matches!(music.preview, RestorePreview::Ready(_)));
    // A restore preview plays the version's values as B.
    let heard = usize::from(!restoring);
    let visible = projected.unwrap_or(change);
    let locale = Locale::get(cx);
    let sides = [visible.before(), visible.after()];
    let values = [0, 1].map(|ix| {
        sides[ix].map_or_else(
            || "—".to_owned(),
            |side| copy::value(visible, side, music.input.songs[ix].tempo(), locale),
        )
    });
    let title = row_title(music, change, locale);
    let [first, second] = if restoring {
        music.input.labels.each_ref().map(SharedString::as_ref)
    } else {
        ["A", "B"]
    };
    let summary = format!("{title} · {first}: {} · {second}: {}", values[0], values[1]);
    let check_view = view.clone();
    let locate_view = view.clone();
    column()
        .id(music_id("music-change", key))
        .w_full()
        .min_w_0()
        .h_16()
        .justify_center()
        .px_1()
        .gap_1()
        .border_t_1()
        .border_color(p.hairline)
        .when(music.located == Some(key), |row| row.bg(p.selected))
        .child(
            row()
                .gap_1()
                .min_w_0()
                .when_some(on_check, |row, on_check| {
                    row.child(
                        Checkbox::new(music_id("music-check", key))
                            .xsmall()
                            .size_6()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .accessibility_id(music_id("music-check", key))
                            .accessibility_label(summary.clone())
                            .checked(checked)
                            .on_change(move |checked, w, cx| {
                                check_view
                                    .update(cx, |app, cx| on_check(app, key, *checked, w, cx))
                                    .ok();
                            }),
                    )
                })
                .child(div().flex_1().min_w_0().truncate().child(title))
                .child(
                    button(music_id("music-locate", key), m::LOCATE.text(cx))
                        .accessibility_label(summary.clone())
                        .tooltip(if app.recording_busy() {
                            copy::LOCATE_RECORDING.text(cx).into()
                        } else {
                            summary
                        })
                        .disabled(app.recording_busy())
                        .flex_none()
                        .on_click(move |_, w, cx| {
                            locate_view
                                .update(cx, |app, cx| app.locate_music_row(key, w, cx))
                                .ok();
                        }),
                ),
        )
        .child(
            row()
                .gap_2()
                .when(on_check.is_some(), |row| row.pl_7())
                .min_w_0()
                .children(values.into_iter().enumerate().map(|(ix, value)| {
                    let highlighted = ix == heard && preview;
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(MONO)
                        .text_color(if highlighted { p.ink } else { p.secondary })
                        .when(highlighted, |d| {
                            d.border_1().border_dashed().border_color(p.ink)
                        })
                        .child(if highlighted {
                            let kind = if restoring {
                                copy::reversed(visible.kind())
                            } else {
                                visible.kind()
                            };
                            format!("{} {value}", copy::sign(kind))
                        } else {
                            value
                        })
                })),
        )
}

#[cfg(test)]
mod projection_tests {
    use super::{
        ComparisonCacheKey, ComparisonInput, ComparisonMode, ComparisonSideKey, ComparisonVersion,
        MusicChangeKey, MusicRange, Time, diff,
    };
    use foil_project::session::{
        Command, Session,
        midi::{MidiClipInput, MidiEdit, MidiOp, NoteInput},
    };
    use std::{
        collections::{BTreeMap, BTreeSet},
        sync::Arc,
    };

    #[test]
    fn comparison_checked_rows_follow_candidate_ids_without_rekeying_the_review() {
        let session = Session::empty();
        let a = session.song_snapshot();
        let candidate = |names: &[&str]| {
            let mut draft = a.open();
            let edit = MidiEdit::new(
                &draft,
                names
                    .iter()
                    .map(|name| MidiOp::AddTrack {
                        name: (*name).into(),
                        clips: vec![MidiClipInput::new(
                            *name,
                            0,
                            960,
                            vec![NoteInput::new(0, 60, 0, 960, 96)],
                            vec![],
                        )],
                    })
                    .collect(),
            );
            draft.execute(Command::Midi(edit)).unwrap();
            draft.song_snapshot()
        };

        let full = candidate(&["Excluded", "Included"]);
        let b = candidate(&["Included"]);
        let included_track = |song: &foil_project::session::versions::SongSnapshot| {
            song.channels()
                .iter()
                .find(|track| track.name() == "Included")
                .unwrap()
                .id()
        };
        let original_track = included_track(&full);
        let projected_track = included_track(&b);
        let original: Arc<[_]> = diff::compare(&a, &full).into();
        let stable = original
            .iter()
            .find(|row| {
                matches!(row.key(), MusicChangeKey::Note(..))
                    && row.affected_tracks().next() == Some(original_track)
            })
            .unwrap();
        let projected = diff::compare(&a, &b)
            .into_iter()
            .find(|row| matches!(row.key(), MusicChangeKey::Note(..)))
            .unwrap();
        let branch = session.versions().active_branch();
        let identity = ComparisonVersion::Working {
            origin: session.origin(),
            revision: session.revision(),
        };
        let mut key = ComparisonCacheKey::new(
            session.versions().project_id(),
            ComparisonSideKey::new(branch, identity, &a),
            ComparisonSideKey::new(branch, identity, &b),
            MusicRange::new(Time::ZERO..b.end_time(), None),
            BTreeSet::from([projected_track]),
            48_000,
            ComparisonMode::Context,
        );
        key.checked.insert(stable.key());
        let mapping = BTreeMap::from([(stable.key(), projected)]);
        let input = ComparisonInput::new(key, [a, b], ["A".into(), "B".into()], original)
            .with_preview_rows(mapping);

        let by_track = input.track_index();
        assert!(!by_track.contains_key(&original_track));
        let rows = &by_track[&projected_track];
        let &[ix] = rows.as_slice() else {
            panic!("expected exactly one checked row")
        };
        let full_row = &input.rows[ix];
        let preview_row = input.preview_row(full_row).unwrap();
        assert_ne!(full_row.key(), preview_row.key());
        assert_eq!(full_row.affected_tracks().next(), Some(original_track));
        assert_eq!(preview_row.affected_tracks().next(), Some(projected_track));
    }
}
