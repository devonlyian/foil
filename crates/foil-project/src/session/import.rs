use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    ops::Range,
};

use super::timing::{AudioPlacement, AudioWarp, FileTiming, warp_error};
use super::*;
use crate::time::TimeError;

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
        let mut channel = Channel::plain(id, names.next_audio());
        channel.tempo_mode = self.new_audio_tempo();
        Ok(channel)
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

    /// Where each file of `batch` would be heard, in batch order, or why it cannot be imported.
    pub fn import_ranges(&self, batch: &ImportBatch) -> Result<Vec<Range<Time>>, EditError> {
        let delta = self.prepare_import(batch.clone())?;
        Ok(delta
            .clips
            .iter()
            .filter_map(|clip| clip.time_range())
            .collect())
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
            tempos,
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
        // A file already in the song keeps the tempo it has there, whatever the new probe says.
        let mut known_media: HashMap<_, _> = self
            .media
            .iter()
            .filter(|media| !media.offline)
            .map(|media| {
                let known = (media.id, media.file_timing.clone());
                (Arc::clone(&media.fingerprint), known)
            })
            .collect();
        let (mut next_channel, mut next_clip, mut next_media) =
            (self.next_channel, self.next_clip, self.next_media);
        let mut start = at;
        let new_mode = self.new_audio_tempo();
        // Every clip of a sequence lands on the one chosen or new track.
        let mode = match placement {
            Placement::Sequence { target: Some(id) } => {
                self.channel(id).map_or(new_mode, Channel::tempo_mode)
            }
            _ => new_mode,
        };
        for (index, source) in sources.into_iter().enumerate() {
            let duration = source.duration()?;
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
                let mut channel = Channel::plain(id, channel_names.reserve(name));
                channel.tempo_mode = new_mode;
                delta.channels.push(channel);
                id
            };
            let rate_hz = source.rate_hz();
            let known = known_media.get(&source);
            let file_timing = match known {
                Some((_, timing)) => timing.clone(),
                None => tempos
                    .get(index)
                    .copied()
                    .flatten()
                    .map(FileTiming::Constant),
            };
            let clip_id = ClipId::Project(clip_number);
            let failed = |error| match error {
                TimeError::Overflow => EditError::TimeOverflow(source.canonical_path.clone()),
                error => warp_error(clip_id, error),
            };
            let source_range = Time::ZERO..duration;
            let audio = AudioPlacement::at(source_range.clone(), start, mode, self.tempo())
                .map_err(failed)?;
            let warp =
                AudioWarp::new(&audio, mode, file_timing.as_ref(), self.tempo()).map_err(failed)?;
            let time = warp.song_range(source_range).map_err(failed)?;
            let end = time.end;
            if limit.is_some_and(|limit| end > limit) {
                return Err(EditError::Overlap(source.canonical_path));
            }
            // Only a chosen track can have audio underneath: it goes on top of what it covers.
            let layer = match placement {
                Placement::Sequence { target: Some(id) } if layers => self
                    .clips
                    .iter()
                    .filter(|clip| {
                        clip.channel == id
                            && clip.time_range().is_some_and(|other| {
                                other.start < time.end && time.start < other.end
                            })
                    })
                    .map(|clip| clip.layer())
                    .max()
                    .map(|top| top.checked_add(1).ok_or(EditError::Exhausted))
                    .transpose()?
                    .unwrap_or(0),
                _ => 0,
            };
            let media_id = if let Some(&(id, _)) = known {
                id
            } else {
                let id = MediaId(next_id(&mut next_media)?);
                let fingerprint = Arc::new(source);
                known_media.insert(Arc::clone(&fingerprint), (id, file_timing.clone()));
                delta.media.push(MediaSource {
                    id,
                    fingerprint,
                    offline: false,
                    rendered: false,
                    file_timing,
                });
                id
            };
            delta.clips.push(Arc::new(Clip {
                id: clip_id,
                channel,
                name: clip_names.reserve(base_name),
                span: ClipSpan::Wav {
                    time,
                    placement: audio,
                    warp,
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
