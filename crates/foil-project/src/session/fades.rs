use std::{collections::HashMap, ops::Range};

use super::{
    ChannelId, Clip, ClipId, EditError, Material, MediaId, MediaSource, Session, Take, TakeId,
};
use crate::time::{TICKS_PER_SECOND, Time};

pub(super) const COMP_FADE_TICKS: u64 = TICKS_PER_SECOND / 200;

/// An equal-power transition at the shared boundary of two WAV clips.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Crossfade {
    pub left: ClipId,
    pub right: ClipId,
    pub before_ticks: u64,
    pub after_ticks: u64,
}

impl Crossfade {
    pub fn duration(self) -> Time {
        Time::from_ticks(self.before_ticks + self.after_ticks)
    }

    pub(super) fn pair(self) -> (ClipId, ClipId) {
        (self.left, self.right)
    }
}

#[derive(Clone, Copy)]
pub(super) struct WavEdge {
    pub id: ClipId,
    pub track: ChannelId,
    pub start: u64,
    pub end: u64,
    pub media: MediaId,
    /// Source positions, in source ticks.
    pub source_start: u64,
    pub source_end: u64,
    pub fade_in: u64,
    pub fade_out: u64,
    /// Song ticks of unused source on either side.
    pub slack_before: u64,
    pub slack_after: u64,
}

impl WavEdge {
    pub fn new<'a>(
        clip: &Clip,
        media: impl FnOnce(MediaId) -> Option<&'a MediaSource>,
        take: impl FnOnce(TakeId) -> Option<&'a Take>,
    ) -> Option<Self> {
        let Material::Wav(id) = *clip.material() else {
            return None;
        };
        let time = clip.time_range()?;
        let source = clip.source_time_range()?;
        let duration = media(id)?.fingerprint().duration().ok()?;
        let bounds = match clip.take_id() {
            Some(id) => take(id)?.source_time_range(),
            None => Time::ZERO..duration,
        };
        let (fade_in, fade_out) = clip.fades()?;
        // Transitions are measured in song time, so the unused source is too.
        let warp = clip.audio_warp()?;
        let first = warp.song_at(source.start).ok()?;
        let last = warp.song_at(source.end).ok()?;
        // Source that would sound before the song starts is limited by the start itself.
        let lead = warp.song_at(bounds.start).map_or(0, Time::ticks);
        let tail = warp.song_at(bounds.end.min(duration)).ok()?;
        Some(Self {
            id: clip.id(),
            track: clip.channel(),
            start: time.start.ticks(),
            end: time.end.ticks(),
            media: id,
            source_start: source.start.ticks(),
            source_end: source.end.ticks(),
            fade_in: fade_in.ticks(),
            fade_out: fade_out.ticks(),
            slack_before: first.ticks().saturating_sub(lead),
            slack_after: tail.ticks().saturating_sub(last.ticks()),
        })
    }

    pub fn length(self) -> u64 {
        self.end - self.start
    }

    pub fn abuts(self, right: Self) -> bool {
        self.track == right.track && self.end == right.start
    }

    pub fn continuous_source(self, right: Self) -> bool {
        self.media == right.media && self.source_end == right.source_start
    }
}

#[derive(Default)]
pub(super) struct CrossfadeSpace(HashMap<ClipId, [u64; 2]>);

impl CrossfadeSpace {
    pub fn reserve(&mut self, fade: Crossfade) {
        self.0.entry(fade.left).or_default()[1] = fade.before_ticks;
        self.0.entry(fade.right).or_default()[0] = fade.after_ticks;
    }

    pub fn limits(&self, left: WavEdge, right: WavEdge) -> [u64; 2] {
        let incoming = self.0.get(&left.id).map_or(0, |sides| sides[0]);
        let outgoing = self.0.get(&right.id).map_or(0, |sides| sides[1]);
        [
            left.length()
                .saturating_sub(left.fade_in.max(incoming))
                .min(right.slack_before),
            right
                .length()
                .saturating_sub(right.fade_out.max(outgoing))
                .min(left.slack_after),
        ]
    }
}

pub(super) fn split_duration(duration: u64, [before, after]: [u64; 2]) -> [u64; 2] {
    let before = (duration / 2).clamp(duration.saturating_sub(after), before.min(duration));
    [before, duration - before]
}

impl Session {
    pub fn crossfade_range(&self, fade: Crossfade) -> Option<Range<Time>> {
        let boundary = self.clip(fade.left)?.time_range()?.end;
        let start = boundary.ticks().checked_sub(fade.before_ticks)?;
        let end = boundary.ticks().checked_add(fade.after_ticks)?;
        Some(Time::from_ticks(start)..Time::from_ticks(end))
    }

    pub fn crossfade_limit(&self, left: ClipId, right: ClipId) -> Result<Time, EditError> {
        let (left, right) = self
            .fade_edges(left, right)
            .ok_or(EditError::CrossfadeBoundary)?;
        let mut space = CrossfadeSpace::default();
        for &fade in self.crossfades.iter() {
            if fade.right == left.id || fade.left == right.id {
                space.reserve(fade);
            }
        }
        let [before, after] = space.limits(left, right);
        Ok(Time::from_ticks(before + after))
    }

    pub(super) fn wav_edge(&self, id: ClipId) -> Option<WavEdge> {
        WavEdge::new(
            self.clip(id)?,
            |media| self.media(media),
            |take| self.take(take),
        )
    }

    pub(super) fn fade_edges(&self, left: ClipId, right: ClipId) -> Option<(WavEdge, WavEdge)> {
        let pair = (self.wav_edge(left)?, self.wav_edge(right)?);
        pair.0.abuts(pair.1).then_some(pair)
    }

    pub(super) fn valid_fades(&self) -> bool {
        self.crossfades
            .windows(2)
            .all(|pair| pair[0].pair() < pair[1].pair())
            && self.fade_faults().is_empty()
    }

    /// Clip pairs whose transition does not fit. A clip whose own fades are too long pairs with itself.
    pub(super) fn fade_faults(&self) -> Vec<(ClipId, ClipId)> {
        let mut faults: Vec<_> = self
            .clips
            .iter()
            .filter(|clip| {
                clip.fades().is_some_and(|(fade_in, fade_out)| {
                    let time = clip.time_range().expect("WAV time span");
                    fade_in
                        .ticks()
                        .checked_add(fade_out.ticks())
                        .is_none_or(|len| len > time.end.ticks() - time.start.ticks())
                })
            })
            .map(|clip| (clip.id(), clip.id()))
            .collect();
        let mut space = CrossfadeSpace::default();
        let mut outgoing = std::collections::HashSet::new();
        let mut incoming = std::collections::HashSet::new();
        for &fade in self.crossfades.iter() {
            let first = outgoing.insert(fade.left) & incoming.insert(fade.right);
            if !first || (fade.before_ticks == 0 && fade.after_ticks == 0) {
                faults.push(fade.pair());
            }
            space.reserve(fade);
        }
        faults.extend(
            self.crossfades
                .iter()
                .filter(|fade| {
                    self.fade_edges(fade.left, fade.right)
                        .is_none_or(|(left, right)| {
                            let [before, after] = space.limits(left, right);
                            left.fade_out != 0
                                || right.fade_in != 0
                                || fade.before_ticks > before
                                || fade.after_ticks > after
                        })
                })
                .map(|fade| fade.pair()),
        );
        faults
    }
}

#[cfg(test)]
mod tests;
