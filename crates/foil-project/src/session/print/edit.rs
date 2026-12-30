//! Puts printed audio into the song, and originals back, as single edits.

use super::{
    frozen::{FirstPrint, FrozenSource},
    *,
};
use crate::session::{
    import::{Names, next_id},
    timing::{AudioPlacement, AudioTempo, AudioWarp, FileTiming, warp_error},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrintAction {
    Freeze,
    Unfreeze,
    BounceTracks,
    BounceSelection,
    MuteParts,
    UnmuteParts,
}

/// A finished print, or an edit that goes with one, checked against one revision of the working copy.
#[derive(Debug, Clone)]
pub struct PrintEdit {
    base: Base,
    delta: Arc<PrintDelta>,
}

#[derive(Debug, Clone)]
pub struct PrintDelta {
    before: SongSnapshot,
    after: SongSnapshot,
    action: PrintAction,
    tracks: Vec<ChannelId>,
    inputs: Vec<ClipId>,
    results: Vec<ClipId>,
}

impl PrintDelta {
    pub const fn action(&self) -> PrintAction {
        self.action
    }

    /// The tracks this was asked for, in the order of the song.
    pub fn tracks(&self) -> &[ChannelId] {
        &self.tracks
    }

    /// Whether it only turns MIDI clips off or on.
    pub fn mutes_parts(&self) -> bool {
        matches!(
            self.action,
            PrintAction::MuteParts | PrintAction::UnmuteParts
        )
    }

    /// Whether it would only add a step to the history.
    pub(in crate::session) fn is_empty(&self) -> bool {
        self.inputs.is_empty() && self.results.is_empty()
    }

    /// The clips it replaced or rendered, which an Undo brings back.
    pub fn inputs(&self) -> &[ClipId] {
        &self.inputs
    }

    /// The clips it put on the timeline.
    pub fn results(&self) -> &[ClipId] {
        &self.results
    }

    pub fn channel(&self, id: ChannelId) -> Option<&Channel> {
        let songs = [&self.before, &self.after];
        songs
            .into_iter()
            .flat_map(SongSnapshot::channels)
            .find(|channel| channel.id == id)
    }

    pub(in crate::session) const fn song(&self, forward: bool) -> &SongSnapshot {
        if forward { &self.after } else { &self.before }
    }

    pub(crate) fn rebase_recordings(delta: &mut Arc<Self>, changes: &RecordingRebases<'_>) {
        if versions::refers_to([&delta.before, &delta.after], changes) {
            let delta = Arc::make_mut(delta);
            delta.before.rebase(changes);
            delta.after.rebase(changes);
        }
    }
}

impl PrintPlan {
    /// Puts the rendered files in the song. `files` are in the order of [`Self::parts`], each with
    /// the frames of tail it kept.
    pub fn complete(self, files: Vec<(SourceInfo, u64)>) -> Result<PrintEdit, EditError> {
        if files.len() != self.parts.len() {
            return Err(EditError::Invalid);
        }
        let mut draft = self.base.song.open();
        let mut paths: HashSet<_> = draft
            .media
            .iter()
            .map(|media| media.fingerprint().path().to_owned())
            .collect();
        for (part, (file, tail)) in self.parts.iter().zip(&files) {
            if !self.accepts(part, file, *tail)? || !paths.insert(file.path().to_owned()) {
                return Err(EditError::InvalidSource(file.canonical_path.clone()));
            }
        }
        let inputs = self.parts.iter().flat_map(|part| part.clips.iter());
        let inputs = inputs.copied().collect();
        let mut results = Vec::with_capacity(files.len());
        let mut copy = None;
        for (part, (file, tail)) in self.parts.iter().zip(files) {
            let tail = Time::from_frames(tail, self.rate_hz);
            let end = tail.and_then(|tail| part.span.end.checked_add(tail));
            let time = part.span.start..end.map_err(|_| EditError::ClipBounds)?;
            results.push(match self.kind {
                PrintKind::Freeze => draft.freeze(part.track, file, time)?,
                PrintKind::BounceTracks => draft.bounce_track(part.track, file, time)?,
                PrintKind::BounceSelection if part.point == PrintPoint::Events => {
                    draft.bounce_events(part, file, time)?
                }
                PrintKind::BounceSelection => {
                    // The parts of one instrument go to one track.
                    let target = match copy {
                        Some((track, target)) if track == part.track => target,
                        _ => draft.add_parts_track(part.track)?,
                    };
                    copy = Some((part.track, target));
                    draft.bounce_part(part, target, file, time)?
                }
            });
        }
        let action = match self.kind {
            PrintKind::Freeze => PrintAction::Freeze,
            PrintKind::BounceTracks => PrintAction::BounceTracks,
            PrintKind::BounceSelection => PrintAction::BounceSelection,
        };
        let mut tracks: Vec<_> = self.parts.iter().map(|part| part.track).collect();
        tracks.dedup();
        PrintEdit::new(self.base, draft, action, tracks, inputs, results)
    }

    fn accepts(&self, part: &PrintPart, file: &SourceInfo, tail: u64) -> Result<bool, EditError> {
        file.duration()?;
        let bounds = |_| EditError::ClipBounds;
        let frames = part.frames(self.rate_hz).map_err(bounds)?;
        let padding = part.padding(self.rate_hz).map_err(bounds)?;
        let longest = u64::from(self.tail.seconds()) * u64::from(self.rate_hz);
        Ok(file.format == PcmFormat::F32
            && file.rate_hz == self.rate_hz
            && file.channels == part.channels
            && frames.start < frames.end
            && match self.tail {
                Tail::Auto(_) => tail <= longest,
                Tail::Off | Tail::Fixed(_) => tail == longest,
            }
            && file.total_frames == frames.end - frames.start + tail + padding)
    }
}

impl PrintEdit {
    fn new(
        base: Base,
        mut draft: Session,
        action: PrintAction,
        tracks: Vec<ChannelId>,
        inputs: Vec<ClipId>,
        results: Vec<ClipId>,
    ) -> Result<Self, EditError> {
        draft.end_time = draft
            .clips
            .iter()
            .filter_map(|clip| clip.time_range())
            .map(|time| time.end)
            .max()
            .unwrap_or(Time::ZERO);
        if let Some(owner) = draft.frozen_fault() {
            return Err(EditError::PrintDependency(owner));
        }
        if !draft.valid_fades() || draft.clips_overlap() {
            return Err(EditError::Invalid);
        }
        let clips = draft.clips.iter().map(Arc::as_ref);
        check_layers(&draft.channels, clips, &draft.crossfades)?;
        Ok(Self {
            delta: Arc::new(PrintDelta {
                before: base.song.clone(),
                after: draft.song_snapshot(),
                action,
                tracks,
                inputs,
                results,
            }),
            base,
        })
    }

    /// Brings the originals of frozen tracks back. Edits of the printed audio move to a muted
    /// track below.
    pub fn unfreeze(session: &Session, tracks: &[ChannelId]) -> Result<Self, EditError> {
        if session.is_demo() {
            return Err(EditError::Unavailable);
        }
        if tracks.is_empty() {
            return Err(EditError::EmptySelection);
        }
        let chosen: HashSet<_> = tracks.iter().copied().collect();
        if chosen.len() != tracks.len() || !tracks.iter().all(|&id| session.is_frozen(id)) {
            return Err(EditError::Invalid);
        }
        let kept = tracks.iter().filter(|&&id| session.keeps_frozen_edits(id));
        session.check_track_limit(kept.count())?;
        let base = Base::read(session);
        let mut draft = base.song.open();
        let on_chosen = |clip: &&Arc<Clip>| chosen.contains(&clip.channel);
        let clips = |session: &Session| -> Vec<_> {
            let mut clips: Vec<_> = session.clips.iter().filter(on_chosen).collect();
            clips.sort_unstable_by_key(|clip| (clip.time_range().map(|time| time.start), clip.id));
            clips.into_iter().map(|clip| clip.id).collect()
        };
        let inputs = clips(session);
        let tracks: Vec<_> = session
            .channels()
            .iter()
            .map(Channel::id)
            .filter(|id| chosen.contains(id))
            .collect();
        for &track in &tracks {
            draft.unfreeze(track)?;
        }
        let results = clips(&draft);
        Self::new(base, draft, PrintAction::Unfreeze, tracks, inputs, results)
    }
}

impl PrintEdit {
    /// Turns MIDI clips off or on again without touching their notes.
    pub fn mute_parts(session: &Session, clips: &[ClipId], muted: bool) -> Result<Self, EditError> {
        if clips.is_empty() {
            return Err(EditError::EmptySelection);
        }
        let chosen: HashSet<_> = clips.iter().copied().collect();
        let is_part = |&id: &ClipId| session.clip(id).is_some_and(|clip| clip.is_midi());
        if chosen.len() != clips.len() || !clips.iter().all(is_part) {
            return Err(EditError::Invalid);
        }
        let base = Base::read(session);
        let mut draft = base.song.open();
        let mut inputs = Vec::new();
        for clip in Arc::make_mut(&mut draft.clips) {
            if chosen.contains(&clip.id) && clip.muted != muted {
                inputs.push(clip.id);
                *clip = Arc::new(Clip {
                    muted,
                    ..Clip::clone(clip)
                });
            }
        }
        let changed = inputs.iter().filter_map(|&id| session.clip(id));
        let changed: HashSet<_> = changed.map(|clip| clip.channel).collect();
        let channels = session.channels().iter().map(Channel::id);
        let tracks = channels.filter(|id| changed.contains(id)).collect();
        let action = if muted {
            PrintAction::MuteParts
        } else {
            PrintAction::UnmuteParts
        };
        Self::new(base, draft, action, tracks, inputs.clone(), inputs)
    }
}

impl Session {
    pub(in crate::session) fn prepare_print(
        &self,
        edit: PrintEdit,
    ) -> Result<Arc<PrintDelta>, EditError> {
        if !edit.base.is_current(self) {
            return Err(EditError::StalePrint);
        }
        Ok(edit.delta)
    }

    /// Audio may be layered; MIDI parts of one track may not share time.
    fn clips_overlap(&self) -> bool {
        let mut spans: Vec<_> = self
            .clips
            .iter()
            .filter(|clip| clip.is_midi())
            .filter_map(|clip| Some((clip.channel, clip.time_range()?)))
            .collect();
        spans.sort_unstable_by_key(|(track, time)| (*track, time.start));
        spans
            .windows(2)
            .any(|pair| pair[0].0 == pair[1].0 && pair[0].1.end > pair[1].1.start)
    }

    fn add_print(
        &mut self,
        track: ChannelId,
        name: Arc<str>,
        file: SourceInfo,
        time: Range<Time>,
    ) -> Result<FirstPrint, EditError> {
        let clip = ClipId::Project(next_id(&mut self.next_clip)?);
        let media = MediaId(next_id(&mut self.next_media)?);
        let mode = self.channel(track).ok_or(EditError::Invalid)?.tempo_mode();
        let length = Time::from_ticks(time.end.ticks() - time.start.ticks());
        // The file sounds as this map plays it, so a stretched track plays it unchanged until
        // the tempo does.
        let file_timing = FileTiming::Recorded {
            map: self.tempo.clone(),
            song_start: time.start,
            source_start: Time::ZERO,
        };
        let failed = |error| warp_error(clip, error);
        let placement = AudioPlacement::at(Time::ZERO..length, time.start, mode, &self.tempo)
            .map_err(failed)?;
        let warp =
            AudioWarp::new(&placement, mode, Some(&file_timing), &self.tempo).map_err(failed)?;
        let span = ClipSpan::Wav {
            time: time.clone(),
            placement,
            warp,
            rate_hz: file.rate_hz,
            take: None,
            fade_in_ticks: 0,
            fade_out_ticks: 0,
            layer: 0,
        };
        Arc::make_mut(&mut self.media).push(MediaSource {
            id: media,
            fingerprint: Arc::new(file),
            offline: false,
            rendered: true,
            file_timing: Some(file_timing),
        });
        // The newest IDs, so both lists stay sorted.
        Arc::make_mut(&mut self.clips).push(Arc::new(Clip {
            id: clip,
            channel: track,
            name: Arc::clone(&name),
            span,
            material: Material::Wav(media),
            volume: Vec::new(),
            muted: false,
        }));
        let values = &mut Arc::make_mut(&mut self.mix).values;
        values.insert(Param::ClipGain(clip), 0.);
        Ok(FirstPrint {
            clip,
            media,
            time,
            name,
        })
    }

    fn freeze(
        &mut self,
        track: ChannelId,
        file: SourceInfo,
        time: Range<Time>,
    ) -> Result<ClipId, EditError> {
        let name = self.channel(track).ok_or(EditError::Invalid)?.shared_name();
        // A hidden take could no longer cover a clip elsewhere, nor a take elsewhere a hidden clip.
        let shared = self.clips.iter().any(|clip| {
            clip.take_id()
                .and_then(|id| self.take(id))
                .is_some_and(|take| (clip.channel == track) != (take.track == track))
        });
        if shared {
            return Err(EditError::SharedTakes(track));
        }
        let content = self.detach_content(track);
        let archive = ChannelId::Track(next_id(&mut self.next_channel)?);
        let print = self.add_print(track, name, file, time)?;
        let clip = print.clip;
        let frozen = FrozenSource {
            archive,
            print,
            content,
        };
        Arc::make_mut(&mut self.mix)
            .frozen
            .insert(track, Arc::new(frozen));
        Ok(clip)
    }

    fn unfreeze(&mut self, track: ChannelId) -> Result<(), EditError> {
        let edited = self.keeps_frozen_edits(track);
        let frozen = Arc::make_mut(&mut self.mix)
            .frozen
            .remove(&track)
            .ok_or(EditError::Invalid)?;
        if frozen
            .content
            .media()
            .any(|id| self.media(id).is_none_or(MediaSource::is_offline))
        {
            return Err(EditError::OfflineOriginal(track));
        }
        if edited {
            // The edits have to sound as they did on the frozen track.
            let shown = self.channel(track).ok_or(EditError::Invalid)?;
            let (play_overlaps, tempo_mode) = (shown.play_overlaps(), shown.tempo_mode());
            let copy = self.add_track_below(track, "Freeze")?;
            if let Some(row) = Arc::make_mut(&mut self.channels)
                .iter_mut()
                .find(|row| row.id == copy)
            {
                row.play_overlaps = play_overlaps;
                row.tempo_mode = tempo_mode;
            }
            self.move_clips(track, copy);
            self.silence(copy);
        } else {
            self.detach_content(track);
        }
        self.attach_content(track, frozen.content.clone());
        Ok(())
    }

    fn bounce_track(
        &mut self,
        track: ChannelId,
        file: SourceInfo,
        time: Range<Time>,
    ) -> Result<ClipId, EditError> {
        if let Some(owner) = self.mix.frozen_listener(track) {
            return Err(EditError::PrintDependency(owner));
        }
        let copy = self.add_track_below(track, "Bounce")?;
        let mix = Arc::make_mut(&mut self.mix);
        if mix.solo.contains(&track) {
            mix.solo.insert(copy);
        }
        // What listened to the original would hear nothing from it any more.
        for unit in mix.units.values_mut() {
            if unit.sidechain() == Some(track) {
                unit.set_sidechain(Some(copy));
            }
        }
        self.silence(track);
        let name = self.channel(copy).ok_or(EditError::Invalid)?.shared_name();
        Ok(self.add_print(copy, name, file, time)?.clip)
    }

    /// Puts one clip in the place of the clips of `part`. Their takes and the track stay as they
    /// are.
    fn bounce_events(
        &mut self,
        part: &PrintPart,
        file: SourceInfo,
        time: Range<Time>,
    ) -> Result<ClipId, EditError> {
        let first = part.clips.first().and_then(|&id| self.clip(id));
        let name = first.ok_or(EditError::Invalid)?.shared_name();
        let gone = |id| part.clips.contains(&id);
        Arc::make_mut(&mut self.clips).retain(|clip| !gone(clip.id));
        if self.crossfades.iter().any(|fade| gone(fade.left)) {
            let kept = self.crossfades.iter().copied();
            self.crossfades = kept.filter(|fade| !gone(fade.left)).collect();
        }
        let values = &mut Arc::make_mut(&mut self.mix).values;
        for &id in &part.clips {
            values.remove(&Param::ClipGain(id));
        }
        Ok(self.add_print(part.track, name, file, time)?.clip)
    }

    /// Adds a track for parts that already went through the fader of `track`.
    fn add_parts_track(&mut self, track: ChannelId) -> Result<ChannelId, EditError> {
        let copy = self.add_track_below(track, "Bounce")?;
        let mix = Arc::make_mut(&mut self.mix);
        if mix.solo.contains(&track) {
            mix.solo.insert(copy);
        }
        for param in [Param::Gain(copy), Param::Pan(copy)] {
            mix.values.insert(param, 0.);
            mix.envelopes.remove(&param);
        }
        Ok(copy)
    }

    fn bounce_part(
        &mut self,
        part: &PrintPart,
        target: ChannelId,
        file: SourceInfo,
        time: Range<Time>,
    ) -> Result<ClipId, EditError> {
        let mut name = None;
        for clip in Arc::make_mut(&mut self.clips) {
            if part.clips.contains(&clip.id) {
                name = Some(clip.shared_name());
                Arc::make_mut(clip).muted = true;
            }
        }
        let name = name.ok_or(EditError::Invalid)?;
        Ok(self.add_print(target, name, file, time)?.clip)
    }

    /// Adds an audio track for printed audio with the mix of `old`, except its solo, right below
    /// it.
    fn add_track_below(&mut self, old: ChannelId, label: &str) -> Result<ChannelId, EditError> {
        let ix = self
            .channels
            .iter()
            .position(|row| row.id == old)
            .ok_or(EditError::Invalid)?;
        let mut channel = self.prepare_audio_track()?;
        self.init_track_values(&channel);
        let old = self.channels[ix].clone();
        let mut names = Names::new(self.channels.iter().map(Channel::shared_name));
        channel.name = names.reserve(format!("{} ({label})", old.name).into());
        channel.tempo_mode = AudioTempo::Fixed;
        let mix = Arc::clone(&self.mix);
        copy_mix(
            &mix,
            &old,
            Arc::make_mut(&mut self.mix),
            &mut channel,
            |_| true,
        );
        let id = channel.id;
        Arc::make_mut(&mut self.channels).insert(ix + 1, channel);
        Ok(id)
    }

    /// Mutes a track so that no solo and no button of a muted group lets it through.
    fn silence(&mut self, id: ChannelId) {
        let mix = Arc::make_mut(&mut self.mix);
        mix.muted.insert(id);
        mix.solo.remove(&id);
        mix.open.remove(&id);
        mix.set_solo_safe(id, false);
    }
}

/// Gives `channel` the fader, curves, mute, solo safe, sends and output of `old`, as far as the
/// song has the channels it plays into. Solo is left out.
pub(in crate::session) fn copy_mix(
    from: &Mix,
    old: &Channel,
    to: &mut Mix,
    channel: &mut Channel,
    exists: impl Fn(ChannelId) -> bool,
) {
    let id = channel.id;
    for (old, new) in [
        (Param::Gain(old.id), Param::Gain(id)),
        (Param::Pan(old.id), Param::Pan(id)),
    ] {
        if let Some(&value) = from.values.get(&old) {
            to.values.insert(new, value);
        }
        if let Some(envelope) = from.envelopes.get(&old) {
            to.envelopes.insert(new, envelope.clone());
        }
    }
    if from.muted.contains(&old.id) {
        to.muted.insert(id);
    }
    if from.open.contains(&old.id) {
        to.open.insert(id);
    }
    to.set_solo_safe(id, from.solo_safe(old.id));
    channel.sends = old
        .sends
        .iter()
        .copied()
        .filter(|&(target, _)| exists(target))
        .collect();
    if exists(old.output) {
        channel.output = old.output;
    }
    for &(target, _) in channel.sends.iter() {
        let value = |param| from.values.get(&param).copied();
        if let (Some(level), Some(pan), Some(mode)) = (
            value(Param::Send(old.id, target)),
            value(Param::SendPan(old.id, target)),
            from.send_mode(old.id, target),
        ) {
            to.set_send(id, target, level, pan, mode);
        }
    }
}
