use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MidiRecordMode {
    #[default]
    Merge,
    Takes,
    Replace,
}

impl MidiRecordMode {
    pub const fn for_schedule(looping: bool) -> Self {
        if looping { Self::Takes } else { Self::Merge }
    }
}

/// One completed or partial recording gate. Input events are relative to its start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MidiRecordedPass {
    start_pulse: u64,
    length_pulses: u64,
    notes: Vec<NoteInput>,
    cc: Vec<CcInput>,
    active: bool,
}

impl MidiRecordedPass {
    pub fn new(
        start_pulse: u64,
        length_pulses: u64,
        notes: Vec<NoteInput>,
        cc: Vec<CcInput>,
    ) -> Self {
        Self {
            start_pulse,
            length_pulses,
            notes,
            cc,
            active: true,
        }
    }

    /// In Takes mode only, keep this pass as a lane without changing playback.
    pub const fn with_activation(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    pub const fn start_pulse(&self) -> u64 {
        self.start_pulse
    }

    pub const fn length_pulses(&self) -> u64 {
        self.length_pulses
    }

    pub fn notes(&self) -> &[NoteInput] {
        &self.notes
    }

    pub fn cc(&self) -> &[CcInput] {
        &self.cc
    }

    pub fn is_empty(&self) -> bool {
        self.notes.is_empty() && self.cc.is_empty()
    }

    fn phrase(&self, next_event: &mut u64) -> Result<MidiPhrase, EditError> {
        let mut allocate = || next_id(next_event).map(EventId);
        let notes = self
            .notes
            .iter()
            .map(|note| Ok(note.with_id(allocate()?)))
            .collect::<Result<_, EditError>>()?;
        let mut cc = BTreeMap::new();
        for point in &self.cc {
            if point.value > 127 {
                return Err(EditError::InvalidMidi);
            }
            cc.insert((point.pulse, point.channel, point.controller), *point);
        }
        let cc = cc
            .into_values()
            .map(|point| Ok(point.with_id(allocate()?)))
            .collect::<Result<_, EditError>>()?;
        MidiPhrase::new(notes, cc, self.length_pulses)
    }
}

/// An immutable MIDI source lane. Its clip and event IDs are source provenance,
/// not addresses into the current arrangement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MidiTake {
    pub(in crate::session) id: TakeId,
    pub(in crate::session) track: ChannelId,
    pub(in crate::session) pulses: Range<u64>,
    pub(in crate::session) kind: TakeKind,
    pub(in crate::session) clips: Vec<MidiTakeClip>,
}

impl MidiTake {
    pub const fn id(&self) -> TakeId {
        self.id
    }
    pub const fn track(&self) -> ChannelId {
        self.track
    }
    pub const fn kind(&self) -> TakeKind {
        self.kind
    }
    pub fn pulse_range(&self) -> Range<u64> {
        self.pulses.clone()
    }
    pub fn clips(&self) -> &[MidiTakeClip] {
        &self.clips
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MidiTakeClip {
    pub(in crate::session) id: ClipId,
    pub(in crate::session) name: Arc<str>,
    pub(in crate::session) pulses: Range<u64>,
    pub(in crate::session) velocity_percent: u16,
    pub(in crate::session) phrase: Arc<MidiPhrase>,
    pub(in crate::session) muted: bool,
}

impl MidiTakeClip {
    pub const fn id(&self) -> ClipId {
        self.id
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn pulse_range(&self) -> Range<u64> {
        self.pulses.clone()
    }
    pub const fn velocity_percent(&self) -> u16 {
        self.velocity_percent
    }
    pub fn phrase(&self) -> &MidiPhrase {
        &self.phrase
    }
    pub const fn muted(&self) -> bool {
        self.muted
    }

    fn slice(
        &self,
        pulses: &Range<u64>,
        keep_ids: bool,
        next_event: &mut u64,
    ) -> Result<Option<Self>, EditError> {
        let start = pulses.start.max(self.pulses.start);
        let end = pulses.end.min(self.pulses.end);
        if start >= end {
            return Ok(None);
        }
        let origin = self.pulses.start;
        let phrase = if keep_ids && (start..end) == self.pulses {
            Arc::clone(&self.phrase)
        } else {
            Arc::new(self.phrase.slice(
                i128::from(start - origin)..i128::from(end - origin),
                self.pulses.end - origin,
                keep_ids,
                next_event,
            )?)
        };
        Ok(Some(Self {
            id: self.id,
            name: Arc::clone(&self.name),
            pulses: start..end,
            velocity_percent: self.velocity_percent,
            phrase,
            muted: self.muted,
        }))
    }
}

impl Session {
    /// Inactive MIDI lanes in creation order, including Original lanes.
    pub fn midi_takes(&self) -> &[MidiTake] {
        &self.midi_takes
    }

    pub fn midi_take(&self, id: TakeId) -> Option<&MidiTake> {
        let ix = self
            .midi_takes
            .binary_search_by_key(&id, MidiTake::id)
            .ok()?;
        self.midi_takes.get(ix)
    }
}

impl Preparation<'_> {
    pub(super) fn record(
        &mut self,
        track: ChannelId,
        pass: &MidiRecordedPass,
        mode: MidiRecordMode,
    ) -> Result<(), EditError> {
        if !self
            .session
            .channel(track)
            .is_some_and(Channel::is_instrument)
        {
            return Err(EditError::InvalidRecordingTrack(track));
        }
        if pass.is_empty() {
            return Ok(());
        }
        span(
            &self.delta.after_tempo,
            pass.start_pulse,
            pass.length_pulses,
        )?;
        let pulses = pass.start_pulse..pass.start_pulse + pass.length_pulses;
        let phrase = pass.phrase(&mut self.delta.next_event)?;
        self.delta.recording_track = Some(track);
        if mode == MidiRecordMode::Merge {
            return self.merge(track, pulses, &phrase);
        }

        let active = mode == MidiRecordMode::Replace || pass.active;
        if active {
            let clips = self.cut(track, &pulses, true)?;
            self.push_take(track, pulses.clone(), TakeKind::Original, clips)?;
        }
        let recorded = MidiTakeClip {
            id: ClipId::Project(next_id(&mut self.delta.next_clip)?),
            name: Arc::from("MIDI Recording"),
            pulses: pulses.clone(),
            velocity_percent: 100,
            phrase: Arc::new(phrase),
            muted: false,
        };
        if active {
            self.promote(track, &pulses, std::slice::from_ref(&recorded))?;
        }
        self.push_take(track, pulses, TakeKind::Recorded, vec![recorded])
    }

    pub(super) fn use_take(&mut self, id: TakeId, pulses: Range<u64>) -> Result<(), EditError> {
        let take = self.session.midi_take(id).ok_or(EditError::InvalidMidi)?;
        if pulses.start >= pulses.end
            || pulses.start < take.pulses.start
            || pulses.end > take.pulses.end
        {
            return Err(EditError::CompBounds);
        }
        self.cut(take.track, &pulses, false)?;
        self.promote(take.track, &pulses, &take.clips)
    }

    fn push_take(
        &mut self,
        track: ChannelId,
        pulses: Range<u64>,
        kind: TakeKind,
        clips: Vec<MidiTakeClip>,
    ) -> Result<(), EditError> {
        self.delta.takes.push(MidiTake {
            id: TakeId(next_id(&mut self.next_take)?),
            track,
            pulses,
            kind,
            clips,
        });
        Ok(())
    }

    fn promote(
        &mut self,
        track: ChannelId,
        pulses: &Range<u64>,
        clips: &[MidiTakeClip],
    ) -> Result<(), EditError> {
        for clip in clips {
            if let Some(mut promoted) = clip.slice(pulses, false, &mut self.delta.next_event)? {
                promoted.id = ClipId::Project(next_id(&mut self.delta.next_clip)?);
                self.set_clip(track, promoted)?;
            }
        }
        Ok(())
    }

    fn take_clip(&self, clip: &Clip) -> MidiTakeClip {
        let Material::Midi(phrase) = clip.material() else {
            unreachable!("instrument clip");
        };
        MidiTakeClip {
            id: clip.id,
            name: clip.shared_name(),
            pulses: clip.pulse_range().expect("MIDI clip"),
            velocity_percent: self.delta.velocity.get(&clip.id).map_or_else(
                || self.session.value(clip.param()).unwrap_or(100.) as u16,
                |&(_, after)| after,
            ),
            phrase: Arc::clone(phrase),
            muted: clip.muted,
        }
    }

    fn cut(
        &mut self,
        track: ChannelId,
        pulses: &Range<u64>,
        preserve: bool,
    ) -> Result<Vec<MidiTakeClip>, EditError> {
        let mut touched = self
            .track_clips(track)
            .filter(|clip| {
                let range = clip.pulse_range().expect("instrument clip");
                range.start < pulses.end && range.end > pulses.start
            })
            .map(|clip| self.take_clip(clip))
            .collect::<Vec<_>>();
        touched.sort_unstable_by_key(|clip| clip.pulses.start);
        let mut originals = Vec::new();
        for clip in touched {
            self.remove_clip(track, clip.id);
            if preserve && let Some(piece) = clip.slice(pulses, true, &mut self.delta.next_event)? {
                originals.push(piece);
            }
            let left = clip.pulses.start < pulses.start;
            if let Some(piece) = clip.slice(
                &(clip.pulses.start..pulses.start),
                true,
                &mut self.delta.next_event,
            )? {
                self.set_clip(track, piece)?;
            }
            if let Some(mut piece) = clip.slice(
                &(pulses.end..clip.pulses.end),
                !left,
                &mut self.delta.next_event,
            )? {
                if left {
                    piece.id = ClipId::Project(next_id(&mut self.delta.next_clip)?);
                }
                self.set_clip(track, piece)?;
            }
        }
        Ok(originals)
    }

    fn remove_clip(&mut self, track: ChannelId, id: ClipId) {
        self.changed.remove(&id);
        if self.session.clip(id).is_some() {
            self.removed.insert(id);
            self.set_velocity(id, 100);
        }
        self.occupied.remove(&track);
    }

    fn set_velocity(&mut self, id: ClipId, after: u16) {
        let before = self.session.value(Param::Velocity(id)).unwrap_or(100.) as u16;
        if before != 100 || after != 100 {
            self.delta.velocity.insert(id, (before, after));
        } else {
            self.delta.velocity.remove(&id);
        }
    }

    fn set_clip(&mut self, track: ChannelId, clip: MidiTakeClip) -> Result<(), EditError> {
        let MidiTakeClip {
            id,
            name,
            pulses,
            velocity_percent,
            phrase,
            muted,
        } = clip;
        let span = span(
            &self.delta.after_tempo,
            pulses.start,
            pulses.end - pulses.start,
        )?;
        self.set_velocity(id, velocity_percent);
        self.changed.insert(
            id,
            Arc::new(Clip {
                id,
                channel: track,
                name,
                span,
                material: Material::Midi(phrase),
                volume: Vec::new(),
                muted,
            }),
        );
        self.occupied.remove(&track);
        Ok(())
    }

    fn merge(
        &mut self,
        track: ChannelId,
        pulses: Range<u64>,
        phrase: &MidiPhrase,
    ) -> Result<(), EditError> {
        #[derive(Clone, Copy)]
        enum Item {
            Clip(usize),
            Note(MidiNote),
            Cc(MidiCc),
        }
        let clips = self.track_clips(track).cloned().collect::<Vec<_>>();
        let mut intervals = Vec::with_capacity(clips.len() + phrase.notes.len() + phrase.cc.len());
        intervals.extend(clips.iter().enumerate().map(|(ix, clip)| {
            let range = clip.pulse_range().expect("instrument clip");
            (range.start, range.end, Item::Clip(ix))
        }));
        intervals.extend(phrase.notes.iter().map(|&note| {
            let start = pulses.start + note.start_pulse;
            (start, start + note.duration_pulses, Item::Note(note))
        }));
        intervals.extend(phrase.cc.iter().map(|&point| {
            let start = pulses.start + point.pulse;
            (start, start + 1, Item::Cc(point))
        }));
        intervals.sort_unstable_by_key(|&(start, _, _)| start);
        let mut components: Vec<(Range<usize>, u64, bool)> = Vec::new();
        let mut first = 0;
        while let Some(&(_, mut end, item)) = intervals.get(first) {
            let mut last = first + 1;
            let mut has_clip = matches!(item, Item::Clip(_));
            while last < intervals.len() && intervals[last].0 < end {
                end = end.max(intervals[last].1);
                has_clip |= matches!(intervals[last].2, Item::Clip(_));
                last += 1;
            }
            // Coalesce disconnected events in the same gap, without absorbing an
            // existing clip unless a recorded event actually intersects it.
            if !has_clip && let Some((range, boundary, false)) = components.last_mut() {
                range.end = last;
                *boundary = end;
            } else {
                components.push((first..last, end, has_clip));
            }
            first = last;
        }
        let mut left = 0;
        let mut components = components.into_iter().peekable();
        while let Some((range, boundary, has_clip)) = components.next() {
            let cluster = &intervals[range];
            let (start, end) = if has_clip {
                (cluster[0].0, boundary)
            } else {
                let right = components
                    .peek()
                    .map_or(pulses.end, |(next, _, _)| intervals[next.start].0);
                (left.max(pulses.start), right.min(pulses.end))
            };
            left = end;
            if matches!(cluster, [(_, _, Item::Clip(_))]) {
                continue;
            }
            let mut kept = None;
            // Nothing that was heard falls silent, and no muted part comes back on its own.
            let mut muted = has_clip;
            let mut notes = Vec::new();
            let mut cc = BTreeMap::new();
            for &(at, _, item) in cluster {
                if let Item::Clip(ix) = item {
                    let clip = self.take_clip(&clips[ix]);
                    self.remove_clip(track, clip.id);
                    muted &= clip.muted;
                    if kept.is_none() {
                        kept = Some((clip.id, clip.name));
                    }
                    let offset = at - start;
                    notes.extend(clip.phrase.notes().iter().map(|note| MidiNote {
                        start_pulse: note.start_pulse + offset,
                        velocity: effective_velocity(note.velocity, clip.velocity_percent),
                        ..*note
                    }));
                    for point in clip.phrase.cc() {
                        let pulse = point.pulse + offset;
                        cc.insert(
                            (pulse, point.channel, point.controller),
                            MidiCc { pulse, ..*point },
                        );
                    }
                }
            }
            for &(at, _, item) in cluster {
                match item {
                    Item::Note(note) => notes.push(MidiNote {
                        start_pulse: at - start,
                        ..note
                    }),
                    Item::Cc(point) => {
                        let pulse = at - start;
                        cc.entry((pulse, point.channel, point.controller))
                            .and_modify(|old| old.value = point.value)
                            .or_insert(MidiCc { pulse, ..point });
                    }
                    Item::Clip(_) => {}
                }
            }
            let (id, name) = match kept {
                Some(clip) => clip,
                None => (
                    ClipId::Project(next_id(&mut self.delta.next_clip)?),
                    Arc::from("MIDI Recording"),
                ),
            };
            self.set_clip(
                track,
                MidiTakeClip {
                    id,
                    name,
                    pulses: start..end,
                    velocity_percent: 100,
                    phrase: Arc::new(MidiPhrase::new(
                        notes,
                        cc.into_values().collect(),
                        end - start,
                    )?),
                    muted,
                },
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
