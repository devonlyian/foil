use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

use super::*;
use crate::{
    session::{
        Channel, Clip, ClipSpan, Crossfade, Material, MediaId, MediaSource, Take, check_layers,
    },
    time::{Time, TimeError},
};

pub(in crate::session) fn warp_error(id: ClipId, error: TimeError) -> EditError {
    match error {
        TimeError::InvalidTempo => EditError::StretchRange(id),
        _ => EditError::ClipBounds,
    }
}

fn anchor(start: Time, mode: AudioTempo, map: &TempoMap) -> Result<AudioAnchor, TimeError> {
    match mode {
        AudioTempo::Fixed => Ok(AudioAnchor::Time(start)),
        AudioTempo::Follow | AudioTempo::Stretch => AudioAnchor::quarter_at(map, start),
    }
}

impl AudioPlacement {
    pub fn at(
        source: Range<Time>,
        start: Time,
        mode: AudioTempo,
        map: &TempoMap,
    ) -> Result<Self, TimeError> {
        Self::new(source, anchor(start, mode, map)?, None, 1_000_000)
    }
    pub fn reanchor(
        &self,
        start: Time,
        mode: AudioTempo,
        map: &TempoMap,
    ) -> Result<Self, TimeError> {
        let at = match self.anchor() {
            AudioAnchor::Pinned { warp, .. } => AudioAnchor::Pinned {
                start,
                warp: warp.clone(),
            },
            _ => anchor(start, mode, map)?,
        };
        Self::new(
            self.source(),
            at,
            self.take_timing().cloned(),
            self.speed_ppm(),
        )
    }
}

impl AudioWarp {
    pub fn song_range(&self, source: Range<Time>) -> Result<Range<Time>, TimeError> {
        let range = self.song_at(source.start)?..self.song_at(source.end)?;
        if range.is_empty() {
            return Err(TimeError::Overflow);
        }
        Ok(range)
    }
}

impl FileTiming {
    pub fn validate_duration(&self, duration: Time) -> Result<(), TimeError> {
        self.validate()?;
        match self {
            Self::Grid(beats) if beats.last().is_some_and(|beat| beat.source() >= duration) => {
                Err(TimeError::Overflow)
            }
            Self::Recorded { source_start, .. } if *source_start >= duration => {
                Err(TimeError::Overflow)
            }
            _ => Ok(()),
        }
    }
}

impl Session {
    pub fn frozen_tracks_using(&self, media: MediaId) -> impl Iterator<Item = ChannelId> + '_ {
        self.mix.frozen.iter().filter_map(move |(&id, frozen)| {
            frozen
                .content
                .media()
                .any(|source| source == media)
                .then_some(id)
        })
    }
    pub(super) fn set_track_mode(
        &mut self,
        id: ChannelId,
        mode: AudioTempo,
    ) -> Result<(), EditError> {
        let index = self
            .channels
            .iter()
            .position(|c| c.id() == id && c.is_audio_track())
            .ok_or(EditError::InvalidTarget(id))?;
        if self.channels[index].tempo_mode() == mode {
            return Ok(());
        }
        Arc::make_mut(&mut self.channels)[index].tempo_mode = mode;
        for clip in Arc::make_mut(&mut self.clips)
            .iter_mut()
            .filter(|c| c.channel() == id)
        {
            let clip = Arc::make_mut(clip);
            if let ClipSpan::Wav {
                time, placement, ..
            } = &mut clip.span
            {
                *placement = placement
                    .reanchor(time.start, mode, &self.tempo)
                    .map_err(|e| warp_error(clip.id, e))?;
            }
        }
        for take in Arc::make_mut(&mut self.takes)
            .iter_mut()
            .filter(|take| take.track() == id)
        {
            take.placement = take
                .placement
                .reanchor(take.time.start, mode, &self.tempo)
                .map_err(EditError::InvalidTiming)?;
        }
        self.reproject_audio()
    }

    pub(super) fn set_speed(&mut self, id: ClipId, speed: u32) -> Result<(), EditError> {
        let index = self
            .clips
            .binary_search_by_key(&id, |clip| clip.id())
            .map_err(|_| EditError::ClipBounds)?;
        let clip = Arc::make_mut(&mut Arc::make_mut(&mut self.clips)[index]);
        let ClipSpan::Wav { placement, .. } = &mut clip.span else {
            return Err(EditError::ClipBounds);
        };
        if placement.speed_ppm() == speed {
            return Ok(());
        }
        *placement = AudioPlacement::new(
            placement.source(),
            placement.anchor().clone(),
            placement.take_timing().cloned(),
            speed,
        )
        .map_err(|e| warp_error(id, e))?;
        self.reproject_audio()
    }

    pub(super) fn set_file_timing(
        &mut self,
        id: MediaId,
        timing: Option<FileTiming>,
    ) -> Result<(), EditError> {
        let index = self
            .media
            .binary_search_by_key(&id, MediaSource::id)
            .map_err(|_| EditError::Invalid)?;
        if let Some(timing) = &timing {
            timing
                .validate_duration(self.media[index].fingerprint().duration()?)
                .map_err(EditError::InvalidTiming)?;
        }
        // An explicit file tempo supersedes per-pass recorded clocks, but not pinned passages.
        fn clear_pass(placement: &mut AudioPlacement) -> Result<(), EditError> {
            if placement.take_timing().is_some()
                && !matches!(placement.anchor(), AudioAnchor::Pinned { .. })
            {
                *placement = AudioPlacement::new(
                    placement.source(),
                    placement.anchor().clone(),
                    None,
                    placement.speed_ppm(),
                )
                .map_err(EditError::InvalidTiming)?;
            }
            Ok(())
        }
        let clear = |clips: &mut [Arc<Clip>], takes: &mut [Take]| -> Result<(), EditError> {
            for clip in clips
                .iter_mut()
                .filter(|clip| matches!(clip.material(),Material::Wav(media) if *media==id))
            {
                if clip.placement().is_some_and(|p| p.take_timing().is_some())
                    && let ClipSpan::Wav { placement, .. } = &mut Arc::make_mut(clip).span
                {
                    clear_pass(placement)?;
                }
            }
            for take in takes.iter_mut().filter(|take| take.media() == id) {
                clear_pass(&mut take.placement)?;
            }
            Ok(())
        };
        Arc::make_mut(&mut self.media)[index].file_timing = timing;
        clear(
            Arc::make_mut(&mut self.clips).as_mut_slice(),
            Arc::make_mut(&mut self.takes).as_mut_slice(),
        )?;
        if !self.mix.frozen.is_empty() {
            for frozen in Arc::make_mut(&mut self.mix)
                .frozen
                .values_mut()
                .filter(|f| f.content.media().any(|source| source == id))
            {
                let content = &mut Arc::make_mut(frozen).content;
                clear(&mut content.clips, &mut content.takes)?;
            }
        }
        self.reproject_audio()
    }

    pub(in crate::session) fn reproject_audio(&mut self) -> Result<(), EditError> {
        let map = &self.tempo;
        if self.clips.iter().any(|c| c.placement().is_some()) || !self.takes.is_empty() {
            let channels = &self.channels;
            project(
                |id| {
                    channels
                        .iter()
                        .find(|c| c.id() == id && c.is_audio_track())
                        .map(Channel::tempo_mode)
                        .ok_or(EditError::InvalidTarget(id))
                },
                Arc::make_mut(&mut self.clips).as_mut_slice(),
                Arc::make_mut(&mut self.takes).as_mut_slice(),
                &self.crossfades,
                &self.media,
                map,
            )?;
            if let Some((left, right)) = self.fade_faults().first() {
                return Err(EditError::TimingFade(*left, *right));
            }
            self.check_layers()?;
        }
        if !self.mix.frozen.is_empty() {
            for (&owner, frozen) in &mut Arc::make_mut(&mut self.mix).frozen {
                let content = &mut Arc::make_mut(frozen).content;
                let mode = content.tempo_mode;
                project(
                    |_| Ok(mode),
                    &mut content.clips,
                    &mut content.takes,
                    &content.crossfades,
                    &self.media,
                    map,
                )?;
                if content.play_overlaps {
                    let mut track = Channel::plain(owner, "".into());
                    track.play_overlaps = true;
                    check_layers(
                        &[track],
                        content.clips.iter().map(Arc::as_ref),
                        &content.crossfades,
                    )?;
                }
            }
        }
        self.end_time = self
            .clips
            .iter()
            .filter_map(|clip| clip.time_range().map(|r| r.end))
            .max()
            .unwrap_or(Time::ZERO);
        Ok(())
    }
}

fn project(
    mode: impl Fn(ChannelId) -> Result<AudioTempo, EditError>,
    clips: &mut [Arc<Clip>],
    takes: &mut [Take],
    fades: &[Crossfade],
    media: &[MediaSource],
    map: &TempoMap,
) -> Result<(), EditError> {
    let source = |id| {
        media
            .binary_search_by_key(&id, MediaSource::id)
            .ok()
            .map(|i| &media[i])
            .ok_or(EditError::ClipBounds)
    };
    for take in &mut *takes {
        let file = source(take.media())?;
        let original = take.placement.source();
        if original.end > file.fingerprint().duration()? {
            return Err(EditError::ClipBounds);
        }
        let warp = AudioWarp::new(
            &take.placement,
            mode(take.track())?,
            file.file_timing(),
            map,
        )
        .map_err(EditError::InvalidTiming)?;
        take.time = warp
            .song_range(original)
            .map_err(EditError::InvalidTiming)?;
        take.warp = warp;
    }
    let mut outgoing = HashMap::with_capacity(fades.len());
    let mut incoming = HashSet::with_capacity(fades.len());
    for fade in fades {
        if outgoing.insert(fade.left, fade.right).is_some() || !incoming.insert(fade.right) {
            return Err(EditError::TimingFade(fade.left, fade.right));
        }
    }
    // Traverse each linked chain left to right, independently of clip ID and layer order.
    let mut joined = 0;
    for index in 0..clips.len() {
        if incoming.contains(&clips[index].id()) {
            continue;
        }
        let mut ix = index;
        let mut boundary = None;
        loop {
            let clip = &clips[ix];
            let Material::Wav(media) = *clip.material() else {
                break;
            };
            let file = source(media)?;
            let id = clip.id();
            let mode = mode(clip.channel())?;
            let placement = clip.placement().ok_or(EditError::ClipBounds)?;
            let range = placement.source();
            let bounds = if let Some(take) = clip.take_id() {
                let ix = takes
                    .binary_search_by_key(&take, Take::id)
                    .map_err(|_| EditError::ClipBounds)?;
                if takes[ix].media() != media {
                    return Err(EditError::ClipBounds);
                }
                takes[ix].source_time_range()
            } else {
                Time::ZERO..file.fingerprint().duration()?
            };
            if range.start < bounds.start || range.end > bounds.end {
                return Err(EditError::ClipBounds);
            }
            let adjusted;
            let effective = if let Some(at) = boundary {
                adjusted = placement
                    .reanchor(at, mode, map)
                    .map_err(|e| warp_error(id, e))?;
                &adjusted
            } else {
                placement
            };
            let warp = AudioWarp::new(effective, mode, file.file_timing(), map)
                .map_err(|e| warp_error(id, e))?;
            let time = warp.song_range(range).map_err(|e| warp_error(id, e))?;
            let end = time.end;
            if let Some((a, b)) = clip.fades()
                && a.ticks().saturating_add(b.ticks()) > end.ticks() - time.start.ticks()
            {
                return Err(EditError::TimingFade(id, id));
            }
            if (clip.time_range().as_ref() != Some(&time) || clip.audio_warp() != Some(&warp))
                && let ClipSpan::Wav {
                    time: cached,
                    warp: clock,
                    ..
                } = &mut Arc::make_mut(&mut clips[ix]).span
            {
                *cached = time;
                *clock = warp;
            }
            let Some(&next) = outgoing.get(&id) else {
                break;
            };
            ix = clips
                .binary_search_by_key(&next, |c| c.id())
                .map_err(|_| EditError::TimingFade(id, next))?;
            joined += 1;
            boundary = Some(end);
        }
    }
    if joined != fades.len() {
        return Err(EditError::FadeBounds);
    }
    Ok(())
}
