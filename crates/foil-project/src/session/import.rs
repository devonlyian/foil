use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

use super::*;

impl SourceInfo {
    pub(super) fn duration(&self) -> Result<Time, EditError> {
        let invalid = || EditError::InvalidSource(self.canonical_path.clone());
        if !self.path().is_absolute() || !matches!(self.channels, 1 | 2) || self.total_frames == 0 {
            return Err(invalid());
        }
        let duration =
            Time::from_frames(self.total_frames, self.rate_hz).map_err(|err| match err {
                crate::time::TimeError::Overflow => {
                    EditError::TimeOverflow(self.canonical_path.clone())
                }
                _ => invalid(),
            })?;
        let data_bytes = u128::from(self.total_frames)
            * u128::from(self.channels)
            * u128::from(self.format.bits_per_sample() / 8);
        if 44 + data_bytes + data_bytes % 2 > u128::from(self.byte_len) {
            return Err(invalid());
        }
        Ok(duration)
    }

    fn display_stem(&self, id: u64) -> Cow<'_, str> {
        self.path().file_stem().map_or_else(
            || Cow::Owned(format!("Audio {id}")),
            |stem| stem.to_string_lossy(),
        )
    }
}

#[derive(Default)]
pub(super) struct Names {
    used: HashSet<Arc<str>>,
    next_suffix: HashMap<Arc<str>, usize>,
}

impl Names {
    pub(super) fn new(names: impl Iterator<Item = Arc<str>>) -> Self {
        Self {
            used: names.collect(),
            next_suffix: HashMap::new(),
        }
    }

    fn next_audio(&self) -> Arc<str> {
        (1..)
            .map(|number| format!("Audio {number}"))
            .find(|name| !self.used.contains(name.as_str()))
            .expect("finite track names")
            .into()
    }

    pub(super) fn reserve(&mut self, base: Arc<str>) -> Arc<str> {
        if self.used.insert(Arc::clone(&base)) {
            return base;
        }
        let suffix = self.next_suffix.entry(Arc::clone(&base)).or_insert(2);
        loop {
            let name: Arc<str> = format!("{base} ({suffix})").into();
            *suffix += 1;
            if self.used.insert(Arc::clone(&name)) {
                return name;
            }
        }
    }
}

pub(super) fn next_id(next: &mut u64) -> Result<u64, EditError> {
    let id = *next;
    *next = id.checked_add(1).ok_or(EditError::Exhausted)?;
    Ok(id)
}

impl Session {
    pub(super) fn source_count(&self) -> usize {
        self.channels
            .iter()
            .take_while(|channel| channel.id.is_source())
            .count()
    }

    pub(super) fn check_track_limit(&self, new_channels: usize) -> Result<(), EditError> {
        let required = self.source_count().saturating_add(new_channels);
        if required > MAX_SOURCE_TRACKS {
            return Err(EditError::TrackLimit {
                required,
                limit: MAX_SOURCE_TRACKS,
            });
        }
        Ok(())
    }

    pub(super) fn prepare_audio_track(&self) -> Result<Channel, EditError> {
        if self.is_demo() {
            return Err(EditError::Unavailable);
        }
        self.check_track_limit(1)?;
        let mut next_channel = self.next_channel;
        let id = ChannelId::Track(next_id(&mut next_channel)?);
        let names = Names::new(self.channels.iter().map(Channel::shared_name));
        Ok(Channel::plain(id, names.next_audio()))
    }

    pub(super) fn write_audio_track(&mut self, channel: &Channel, forward: bool) {
        let end = self.source_count();
        if forward {
            self.init_track_values(channel);
            Arc::make_mut(&mut self.channels).insert(end, channel.clone());
        } else {
            Arc::make_mut(&mut self.channels).remove(end - 1);
            self.remove_track_values(channel.id);
        }
    }

    pub(super) fn init_track_values(&mut self, channel: &Channel) {
        let values = &mut Arc::make_mut(&mut self.mix).values;
        values.insert(Param::Gain(channel.id), channel.gain_db);
        values.insert(Param::Pan(channel.id), channel.pan);
        if let ChannelId::Track(id) = channel.id {
            self.next_channel = self.next_channel.max(id + 1);
        }
    }

    pub(super) fn remove_track_values(&mut self, id: ChannelId) {
        let values = &mut Arc::make_mut(&mut self.mix).values;
        values.remove(&Param::Gain(id));
        values.remove(&Param::Pan(id));
    }

    pub(super) fn prepare_import(&self, batch: ImportBatch) -> Result<ImportDelta, EditError> {
        if self.is_demo() {
            return Err(EditError::Unavailable);
        }
        let ImportBatch {
            origin,
            base_revision,
            sources,
            at,
            placement,
            layers,
        } = batch;
        if origin != self.origin || base_revision != self.revision {
            return Err(EditError::StaleImport);
        }
        if sources.is_empty() {
            return Err(EditError::EmptyImport);
        }
        let new_channels = match placement {
            Placement::SeparateTracks => sources.len(),
            Placement::Sequence { target: None } => 1,
            Placement::Sequence { target: Some(id) } => {
                if !self.channel(id).is_some_and(Channel::is_audio_track) {
                    return Err(EditError::InvalidTarget(id));
                }
                0
            }
        };
        self.check_track_limit(new_channels)?;
        let channel_ix = self.source_count();
        let (mut target, limit) = match placement {
            Placement::SeparateTracks | Placement::Sequence { target: None } => (None, None),
            Placement::Sequence { target: Some(id) } => {
                // A sequence is contiguous, so only the first existing interval at or after
                // the insertion point can be the first collision in the new batch.
                let limit = (!layers)
                    .then(|| {
                        self.clips
                            .iter()
                            .filter(|clip| clip.channel == id)
                            .filter_map(|clip| clip.time_range())
                            .filter(|time| time.end > at)
                            .map(|time| time.start)
                            .min()
                    })
                    .flatten();
                (Some(id), limit)
            }
        };
        let mut delta = ImportDelta {
            channel_ix,
            clip_ix: self.clips.len(),
            media_ix: self.media.len(),
            channels: Vec::with_capacity(new_channels),
            clips: Vec::with_capacity(sources.len()),
            media: Vec::new(),
            before_end: self.end_time,
            after_end: self.end_time,
        };
        let mut channel_names = if new_channels == 0 {
            Names::default()
        } else {
            Names::new(self.channels.iter().map(Channel::shared_name))
        };
        let mut clip_names = Names::new(self.clips.iter().map(|clip| clip.shared_name()));
        let mut media_ids: HashMap<_, _> = self
            .media
            .iter()
            .filter(|media| !media.offline)
            .map(|media| (Arc::clone(&media.fingerprint), media.id))
            .collect();
        let (mut next_channel, mut next_clip, mut next_media) =
            (self.next_channel, self.next_clip, self.next_media);
        let mut start = at;
        for source in sources {
            let end = start
                .checked_add(source.duration()?)
                .map_err(|_| EditError::TimeOverflow(source.canonical_path.clone()))?;
            if limit.is_some_and(|limit| end > limit) {
                return Err(EditError::Overlap(source.canonical_path));
            }
            let clip_number = next_id(&mut next_clip)?;
            let base_name: Arc<str> = Arc::from(source.display_stem(clip_number).as_ref());
            let channel = if let Some(id) = target {
                id
            } else {
                let track_number = next_id(&mut next_channel)?;
                let id = ChannelId::Track(track_number);
                let name = if source.path().file_stem().is_some() {
                    Arc::clone(&base_name)
                } else {
                    Arc::from(format!("Audio {track_number}"))
                };
                delta
                    .channels
                    .push(Channel::plain(id, channel_names.reserve(name)));
                id
            };
            // Only a chosen track can have audio underneath: it goes on top of what it covers.
            let layer = match placement {
                Placement::Sequence { target: Some(id) } if layers => self
                    .clips
                    .iter()
                    .filter(|clip| {
                        clip.channel == id
                            && clip
                                .time_range()
                                .is_some_and(|time| time.start < end && start < time.end)
                    })
                    .map(|clip| clip.layer())
                    .max()
                    .map(|top| top.checked_add(1).ok_or(EditError::Exhausted))
                    .transpose()?
                    .unwrap_or(0),
                _ => 0,
            };
            let rate_hz = source.rate_hz();
            let media_id = if let Some(&id) = media_ids.get(&source) {
                id
            } else {
                let id = MediaId(next_id(&mut next_media)?);
                let fingerprint = Arc::new(source);
                media_ids.insert(Arc::clone(&fingerprint), id);
                delta.media.push(MediaSource {
                    id,
                    fingerprint,
                    offline: false,
                    rendered: false,
                });
                id
            };
            delta.clips.push(Arc::new(Clip {
                id: ClipId::Project(clip_number),
                channel,
                name: clip_names.reserve(base_name),
                span: ClipSpan::Wav {
                    time: start..end,
                    source_start: Time::ZERO,
                    rate_hz,
                    take: None,
                    fade_in_ticks: 0,
                    fade_out_ticks: 0,
                    layer,
                },
                material: Material::Wav(media_id),
                volume: Vec::new(),
                muted: false,
            }));
            delta.after_end = delta.after_end.max(end);
            if matches!(placement, Placement::Sequence { .. }) {
                target = Some(channel);
                start = end;
            }
        }
        let channels = if delta.channels.is_empty() {
            Cow::Borrowed(self.channels.as_slice())
        } else {
            Cow::Owned(
                self.channels
                    .iter()
                    .chain(&delta.channels)
                    .cloned()
                    .collect(),
            )
        };
        let clips = self.clips.iter().chain(&delta.clips);
        check_layers(&channels, clips.map(Arc::as_ref), &self.crossfades)?;
        Ok(delta)
    }

    pub(super) fn write_import(&mut self, delta: &ImportDelta, forward: bool) {
        if forward {
            if !delta.channels.is_empty() {
                Arc::make_mut(&mut self.channels).splice(
                    delta.channel_ix..delta.channel_ix,
                    delta.channels.iter().cloned(),
                );
            }
            Arc::make_mut(&mut self.clips).extend(delta.clips.iter().cloned());
            if !delta.media.is_empty() {
                Arc::make_mut(&mut self.media).extend(delta.media.iter().cloned());
            }
            for channel in &delta.channels {
                self.init_track_values(channel);
            }
            let values = &mut Arc::make_mut(&mut self.mix).values;
            for clip in &delta.clips {
                values.insert(clip.param(), 0.);
                if let ClipId::Project(id) = clip.id {
                    self.next_clip = self.next_clip.max(id + 1);
                }
            }
            if let Some(media) = delta.media.last() {
                self.next_media = self.next_media.max(media.id.get() + 1);
            }
            self.end_time = delta.after_end;
        } else {
            // Undo is LIFO: later users of any newly created MediaId were undone first.
            // Sources borrowed from older imports are not part of this delta.
            if !delta.channels.is_empty() {
                Arc::make_mut(&mut self.channels)
                    .drain(delta.channel_ix..delta.channel_ix + delta.channels.len());
            }
            Arc::make_mut(&mut self.clips).truncate(delta.clip_ix);
            if !delta.media.is_empty() {
                Arc::make_mut(&mut self.media).truncate(delta.media_ix);
            }
            for channel in &delta.channels {
                self.remove_track_values(channel.id);
            }
            let values = &mut Arc::make_mut(&mut self.mix).values;
            for clip in &delta.clips {
                values.remove(&clip.param());
            }
            self.end_time = delta.before_end;
        }
    }
}

#[cfg(test)]
mod tests;
