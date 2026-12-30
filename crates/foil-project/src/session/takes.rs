use super::{
    editing::{ClipAction, ClipDelta},
    import::next_id,
    timing::{AudioPlacement, AudioWarp, FileTiming, warp_error},
    *,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TakeId(pub(super) u64);

impl TakeId {
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakeKind {
    Recorded,
    Original,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Take {
    pub(super) id: TakeId,
    pub(super) track: ChannelId,
    pub(super) media: MediaId,
    /// The song range `warp` gives the placed source.
    pub(super) time: Range<Time>,
    pub(super) placement: AudioPlacement,
    pub(super) warp: AudioWarp,
    pub(super) gain_db: f32,
    pub(super) kind: TakeKind,
}

impl Take {
    pub const fn id(&self) -> TakeId {
        self.id
    }

    pub const fn track(&self) -> ChannelId {
        self.track
    }

    pub const fn media(&self) -> MediaId {
        self.media
    }

    pub fn time_range(&self) -> Range<Time> {
        self.time.clone()
    }

    pub fn source_start(&self) -> Time {
        self.placement.source().start
    }

    pub fn source_time_range(&self) -> Range<Time> {
        self.placement.source()
    }

    pub fn placement(&self) -> &AudioPlacement {
        &self.placement
    }

    pub fn audio_warp(&self) -> &AudioWarp {
        &self.warp
    }

    pub const fn gain_db(&self) -> f32 {
        self.gain_db
    }

    pub const fn kind(&self) -> TakeKind {
        self.kind
    }

    /// The source heard over `range`, which has to lie inside the take.
    pub(super) fn source_range(&self, range: &Range<Time>) -> Option<Range<Time>> {
        if range.start < self.time.start || range.end > self.time.end {
            return None;
        }
        let source = self.placement.source();
        let position = |at: Time| {
            // The take's edges are exact; rounding through the warp could miss them by a tick.
            if at == self.time.start {
                Some(source.start)
            } else if at == self.time.end {
                Some(source.end)
            } else {
                let at = self.warp.source_at(at).ok()?;
                Some(at.clamp(source.start, source.end))
            }
        };
        let heard = position(range.start)?..position(range.end)?;
        (heard.start < heard.end).then_some(heard)
    }

    /// The intersection played at the take's original track and source alignment.
    pub fn active_range(&self, clip: &Clip) -> Option<Range<Time>> {
        if clip.take_id() != Some(self.id) || clip.channel() != self.track {
            return None;
        }
        let time = clip.time_range()?;
        let start = self.time.start.max(time.start);
        let end = self.time.end.min(time.end);
        if start >= end {
            return None;
        }
        let warp = clip.audio_warp()?;
        if *warp != self.warp {
            // Pieces cut at a manual speed round their own anchors by up to a tick.
            let heard = self.source_range(&(start..end))?;
            for (at, source) in [(start, heard.start), (end, heard.end)] {
                if warp.source_at(at).ok()?.ticks().abs_diff(source.ticks()) > 1 {
                    return None;
                }
            }
            if !moves_alike(warp, &self.warp, start.seconds()..end.seconds()) {
                return None;
            }
        }
        Some(start..end)
    }
}

/// Whether two warps read the same source between the ends of `song`, in seconds. Both move
/// smoothly between their boundaries, so a few positions in every such stretch tell them apart.
fn moves_alike(a: &AudioWarp, b: &AudioWarp, song: Range<f64>) -> bool {
    // Rounded anchors differ by up to a tick.
    let slack = 1.5 / TICKS_PER_SECOND as f64;
    let mut from = song.start;
    while from < song.end {
        let to = [a, b]
            .into_iter()
            .filter_map(|warp| warp.next_boundary(from))
            .fold(song.end, f64::min);
        let alike = [0.25, 0.5, 0.75, 1.].into_iter().all(|share| {
            let at = from + share * (to - from);
            (a.source_seconds(at) - b.source_seconds(at)).abs() <= slack
        });
        if !alike {
            return false;
        }
        from = to;
    }
    true
}

#[derive(Debug, Clone)]
pub struct RecordedTrack {
    track: ChannelId,
    source: SourceInfo,
    source_start: Time,
}

impl RecordedTrack {
    /// `source` must describe a finalized Float32 WAV verified by the caller's probe.
    pub fn new(track: ChannelId, source: SourceInfo, source_start: Time) -> Self {
        Self {
            track,
            source,
            source_start,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RecordedPass {
    origin: u64,
    base_revision: u64,
    time: Range<Time>,
    tracks: Vec<RecordedTrack>,
    active: bool,
}

impl RecordedPass {
    pub fn new(
        origin: u64,
        base_revision: u64,
        time: Range<Time>,
        tracks: Vec<RecordedTrack>,
    ) -> Self {
        Self {
            origin,
            base_revision,
            time,
            tracks,
            active: true,
        }
    }

    /// Inactive passes add source lanes without replacing any clips on the timeline.
    pub fn with_activation(mut self, active: bool) -> Self {
        self.active = active;
        self
    }
}

#[derive(Debug, Clone)]
pub struct CompSelection {
    origin: u64,
    base_revision: u64,
    take: TakeId,
    time: Range<Time>,
    linked_tracks: Option<Vec<ChannelId>>,
}

impl CompSelection {
    pub fn new(session: &Session, take: TakeId, time: Range<Time>) -> Self {
        Self {
            origin: session.origin(),
            base_revision: session.revision(),
            take,
            time,
            linked_tracks: None,
        }
    }

    pub fn with_linked_tracks(mut self, tracks: Vec<ChannelId>) -> Self {
        self.linked_tracks = Some(tracks);
        self
    }
}

#[derive(Debug, Clone)]
pub struct RecordDelta {
    tracks: Vec<ChannelId>,
    media: Vec<MediaSource>,
    takes: Vec<Take>,
    clips: Option<ClipDelta>,
}

impl RecordDelta {
    pub(super) fn next_record_ids(&self, session: &Session) -> (u64, u64) {
        (
            self.clips
                .as_ref()
                .map_or(session.next_clip, ClipDelta::next_clip_id),
            self.takes
                .last()
                .map_or(session.next_take, |take| take.id.get() + 1),
        )
    }

    pub(crate) fn rebase_recordings(delta: &mut Arc<Self>, changes: &RecordingRebases<'_>) {
        if delta
            .media
            .iter()
            .any(|media| changes.replacement(media).is_some())
        {
            for media in &mut Arc::make_mut(delta).media {
                changes.apply(media);
            }
        }
    }

    pub fn tracks(&self) -> &[ChannelId] {
        &self.tracks
    }

    pub fn clips(&self) -> Option<&ClipDelta> {
        self.clips.as_ref()
    }
}

impl Session {
    /// Original lanes in creation order, including inactive and offline takes.
    pub fn takes(&self) -> &[Take] {
        &self.takes
    }

    pub fn take(&self, id: TakeId) -> Option<&Take> {
        self.takes
            .binary_search_by_key(&id, Take::id)
            .ok()
            .map(|ix| &self.takes[ix])
    }

    /// One-based lane number for a recorded take; Original lanes have no number.
    pub fn take_ordinal(&self, id: TakeId) -> Option<usize> {
        let take = self.take(id)?;
        if take.kind != TakeKind::Recorded {
            return None;
        }
        self.recorded_takes(take.track)
            .position(|candidate| candidate.id == id)
            .map(|ix| ix + 1)
    }

    /// Recorded lanes on this track in display order, including offline takes.
    pub fn recorded_takes(&self, track: ChannelId) -> impl Iterator<Item = &Take> + Clone {
        self.takes
            .iter()
            .filter(move |take| take.track == track && take.kind == TakeKind::Recorded)
    }

    pub fn preview_comp(
        &self,
        selection: &CompSelection,
    ) -> Result<Vec<(ChannelId, TakeId, Range<Time>)>, EditError> {
        Ok(self
            .resolve_comp(selection)?
            .into_iter()
            .map(|take| (take.track, take.id, selection.time.clone()))
            .collect())
    }

    /// Counts new hard cuts and clips losing existing fades in the proposed comp.
    pub fn preview_comp_fades(
        &self,
        selection: &CompSelection,
    ) -> Result<(usize, usize), EditError> {
        Ok(self
            .prepare_comp(selection)?
            .and_then(|delta| delta.clips)
            .map_or((0, 0), |clips| {
                (clips.hard_cut_count(), clips.fade_changes().len())
            }))
    }

    fn resolve_comp(&self, selection: &CompSelection) -> Result<Vec<&Take>, EditError> {
        if self.is_demo() {
            return Err(EditError::Unavailable);
        }
        if self.origin != selection.origin || self.revision != selection.base_revision {
            return Err(EditError::StaleComp);
        }
        let take = self.take(selection.take).ok_or(EditError::Invalid)?;
        let time = &selection.time;
        if time.start >= time.end {
            return Err(EditError::CompBounds);
        }
        let covers = |take: &Take| take.time.start <= time.start && time.end <= take.time.end;
        let online = |take: &Take| self.media(take.media).is_some_and(|media| !media.offline);
        let Some(tracks) = &selection.linked_tracks else {
            if !covers(take) {
                return Err(EditError::CompBounds);
            }
            if !online(take) {
                return Err(EditError::OfflineTake);
            }
            return Ok(vec![take]);
        };

        let ordinal = self
            .take_ordinal(take.id)
            .ok_or(EditError::LinkedOriginal)?;
        let mut seen = BTreeSet::new();
        if tracks.len() < 2 || !tracks.contains(&take.track) {
            return Err(EditError::TrackBounds);
        }
        tracks
            .iter()
            .map(|&id| {
                let track = self
                    .channel(id)
                    .filter(|track| track.is_audio_track())
                    .ok_or(EditError::TrackBounds)?;
                if !seen.insert(id) {
                    return Err(EditError::Invalid);
                }
                let failure = |reason| EditError::LinkedComp {
                    track: track.shared_name(),
                    ordinal,
                    start: time.start,
                    end: time.end,
                    reason,
                };
                let target = if id == take.track {
                    take
                } else {
                    self.recorded_takes(id)
                        .nth(ordinal - 1)
                        .ok_or_else(|| failure("is missing"))?
                };
                if !covers(target) {
                    return Err(failure("does not cover the selection"));
                }
                if !online(target) {
                    return Err(failure("is offline"));
                }
                Ok(target)
            })
            .collect()
    }

    pub(super) fn prepare_record_pass(&self, pass: RecordedPass) -> Result<RecordDelta, EditError> {
        if self.is_demo() {
            return Err(EditError::Unavailable);
        }
        let RecordedPass {
            origin,
            base_revision,
            time,
            tracks,
            active,
        } = pass;
        if self.origin != origin || self.revision != base_revision {
            return Err(EditError::StaleRecording);
        }
        if tracks.is_empty() {
            return Err(EditError::EmptyRecording);
        }
        let length = time
            .end
            .ticks()
            .checked_sub(time.start.ticks())
            .filter(|&length| length > 0)
            .ok_or(EditError::ClipBounds)?;
        let length = Time::from_ticks(length);
        let mut seen = BTreeSet::new();
        let mut delta = RecordDelta {
            tracks: Vec::with_capacity(tracks.len()),
            media: Vec::new(),
            takes: Vec::with_capacity(tracks.len()),
            clips: None,
        };
        let mut next_media = self.next_media;
        let mut next_take = self.next_take;
        for RecordedTrack {
            track,
            source,
            source_start,
        } in tracks
        {
            if self.is_frozen(track) {
                return Err(EditError::FrozenTrack(track));
            }
            let mode = self
                .channel(track)
                .filter(|channel| channel.is_audio_track() && seen.insert(track))
                .ok_or(EditError::InvalidRecordingTrack(track))?
                .tempo_mode();
            if source.format() != PcmFormat::F32 {
                return Err(EditError::InvalidSource(source.canonical_path));
            }
            let duration = source.duration()?;
            let source_end = source_start
                .checked_add(length)
                .map_err(|_| EditError::ClipBounds)?;
            if source_end > duration {
                return Err(EditError::ClipBounds);
            }
            // Each pass keeps its own origin on the map it was recorded against.
            let clock = FileTiming::Recorded {
                map: self.tempo().clone(),
                song_start: time.start,
                source_start,
            };
            let (placement, warp) =
                AudioPlacement::at(source_start..source_end, time.start, mode, self.tempo())
                    .and_then(|placed| {
                        let placement = AudioPlacement::new(
                            placed.source(),
                            placed.anchor().clone(),
                            Some(clock),
                            placed.speed_ppm(),
                        )?;
                        let warp = AudioWarp::new(&placement, mode, None, self.tempo())?;
                        Ok((placement, warp))
                    })
                    .map_err(|error| warp_error(ClipId::Project(self.next_clip), error))?;
            let media = if let Some(existing) = self
                .media
                .iter()
                .chain(&delta.media)
                .find(|media| !media.offline && media.fingerprint() == &source)
            {
                existing.id
            } else {
                let id = MediaId(next_id(&mut next_media)?);
                delta.media.push(MediaSource {
                    id,
                    fingerprint: Arc::new(source),
                    offline: false,
                    rendered: false,
                    file_timing: None,
                });
                id
            };
            delta.tracks.push(track);
            delta.takes.push(Take {
                id: TakeId(next_id(&mut next_take)?),
                track,
                media,
                time: time.clone(),
                placement,
                warp,
                gain_db: 0.,
                kind: TakeKind::Recorded,
            });
        }
        if active
            && let Some((clips, originals)) = self.prepare_take_clips(
                ClipAction::Record,
                delta.takes.iter().map(|take| (take, &time)),
                &delta.media,
                &delta.takes,
                &mut next_take,
            )?
        {
            delta.clips = Some(clips);
            delta.takes.extend(originals);
        }
        Ok(delta)
    }

    pub(super) fn prepare_comp(
        &self,
        selection: &CompSelection,
    ) -> Result<Option<RecordDelta>, EditError> {
        let targets = self.resolve_comp(selection)?;
        let mut next_take = self.next_take;
        let Some((clips, originals)) = self.prepare_take_clips(
            ClipAction::Comp,
            targets.iter().map(|&take| (take, &selection.time)),
            &[],
            &[],
            &mut next_take,
        )?
        else {
            return Ok(None);
        };
        let tracks = clips
            .result_ids()
            .iter()
            .map(|id| {
                let ix = clips
                    .after()
                    .binary_search_by_key(id, |(clip, _)| clip.id())
                    .expect("new comp clip is in the delta");
                clips.after()[ix].0.channel()
            })
            .fold(Vec::new(), |mut tracks, track| {
                if tracks.last() != Some(&track) {
                    tracks.push(track);
                }
                tracks
            });
        Ok(Some(RecordDelta {
            tracks,
            media: Vec::new(),
            takes: originals,
            clips: Some(clips),
        }))
    }

    pub(super) fn write_record_delta(&mut self, delta: &RecordDelta, forward: bool) {
        if forward {
            if !delta.media.is_empty() {
                Arc::make_mut(&mut self.media).extend(delta.media.iter().cloned());
            }
            if !delta.takes.is_empty() {
                Arc::make_mut(&mut self.takes).extend(delta.takes.iter().cloned());
            }
            if let Some(media) = delta.media.last() {
                self.next_media = self.next_media.max(media.id.get() + 1);
            }
            if let Some(take) = delta.takes.last() {
                self.next_take = self.next_take.max(take.id.get() + 1);
            }
            if let Some(clips) = delta.clips() {
                self.write_clips(clips, true);
            }
        } else {
            if let Some(clips) = delta.clips() {
                self.write_clips(clips, false);
            }
            // Later references have already been undone; only remove this edit's additions.
            if !delta.takes.is_empty() {
                let takes = Arc::make_mut(&mut self.takes);
                takes.truncate(takes.len() - delta.takes.len());
            }
            if !delta.media.is_empty() {
                let media = Arc::make_mut(&mut self.media);
                media.truncate(media.len() - delta.media.len());
            }
        }
    }
}

#[cfg(test)]
mod tests;
